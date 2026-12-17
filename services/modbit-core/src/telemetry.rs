//! Observability (REQ-PX-139, docs/34): OpenTelemetry export derived from the
//! canonical log and the accounting record, and component health that
//! survives a restart.
//!
//! **Export.** Off unless the device or organization policy names an
//! OTLP/HTTP endpoint (`telemetry_export`; the operator's
//! `MODBIT_OTLP_ENDPOINT` is an organization-layer declaration), and then only
//! to a host the `network` allow-list admits; a policy file that cannot be
//! read stops export. Header values come from the credential broker. When a
//! run ends the Core reads that run's records off the log and turns them into
//! spans — the run, its turns, model requests, tool calls, subagents (linked
//! into the same trace as their parent), compaction epochs and verification
//! runs — with token, cache and cost attributes. Every cost and token count
//! on a run, turn, model-request or subagent span is read from the request's
//! accounting record (REQ-EPR-010), the one recorded with the run's end,
//! children rolled up; nothing is priced again here. Spans carry ids, enums,
//! counts, durations and costs only: no prompt, no file body, no tool
//! argument, no path, no goal text — `otlp::ATTRIBUTES` lists every key that
//! may leave — and every string passes the one redactor on its way out. The
//! sender runs on its own task with hard timeouts; a collector that is slow,
//! dead or wrong costs a run nothing and every loss is a counter. The
//! exporter's place in the log is kept only once everything before it is
//! settled, so a killed Core exports again what it had not delivered (with
//! the same span ids). What was recorded while export was off never leaves,
//! and neither does what another tenant's Core recorded.
//!
//! **Health.** The components a restart used to forget — provider
//! reachability, the terminal broker, the sandbox gateway, the indexes, the
//! exporter — are observed and persisted
//! (`modbit_observability::health`); `GetComponentHealth` reports the last
//! known state with its age and says whether this run has observed it yet.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use modbit_domain::{RunId, TaskId, TenantId};
use modbit_event_store::{EventStore, StoredEvent};
use modbit_observability::health::{HealthState, HealthStore};
use modbit_observability::otlp::{
    Attr, ExportQueue, Headers, Metric, MetricKind, OtlpConfig, Point, Redact, Span,
};
use modbit_protocol::v1 as wire;
use prost::Message;
use sha2::{Digest, Sha256};

use crate::accounting::{AttemptRecord, OutcomeRecord};
use crate::server::{Core, accept, reject};

/// Events read from the log in one pass.
const SCAN_LIMIT: usize = 2_000;
/// Spans the export queue holds.
const QUEUE_SPANS: usize = 2_048;
/// Spans one run may contribute (a runaway run cannot flood the queue or push
/// everything else out of it). What it has beyond them is counted as dropped.
const MAX_SPANS_PER_RUN: usize = QUEUE_SPANS / 2;

/// How often the sender wakes.
fn export_interval() -> Duration {
    std::env::var("MODBIT_OTLP_INTERVAL_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| *v >= 50)
        .map_or(Duration::from_secs(5), Duration::from_millis)
}

/// How long one request may take, when it is not the exporter's own bound: a
/// test keeps one in flight for longer than everything it looks at.
fn request_timeout() -> Option<Duration> {
    let ms = std::env::var("MODBIT_OTLP_TIMEOUT_MS").ok()?;
    let ms = ms.parse::<u64>().ok().filter(|v| *v >= 50)?;
    Some(Duration::from_millis(ms))
}

/// The host, and the scheme, host and port, of an endpoint. One that carries
/// a credential (userinfo) or a query is refused: a credential comes from the
/// broker, under a header.
fn origin_of(endpoint: &str) -> Result<(String, String), &'static str> {
    const NOT_A_URL: &str = "the configured endpoint is not an http(s) URL";
    let (scheme, rest) = endpoint.split_once("://").ok_or(NOT_A_URL)?;
    if scheme != "http" && scheme != "https" {
        return Err(NOT_A_URL);
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') || rest.contains(['?', '#']) {
        return Err(
            "the configured endpoint carries a credential or a query; name the credential's variable under `headers` instead",
        );
    }
    let host = if let Some(v6) = authority.strip_prefix('[') {
        v6.split(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    if host.is_empty() {
        return Err(NOT_A_URL);
    }
    Ok((host.to_owned(), format!("{scheme}://{authority}")))
}

/// Whether `host` is this machine: what goes there crosses no network.
fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Whether a request to `origin` may carry a credential: over TLS, or to
/// this machine.
fn may_carry_credentials(host: &str, origin: &str) -> bool {
    origin.starts_with("https://") || is_loopback(host)
}

/// Whether the policy in force admits exporting to `host`: the machine's
/// telemetry level (`off` forbids it) and the network allow-list (no list
/// means nothing restricts egress).
fn policy_admits(
    cfg: &modbit_policy::config::ResolvedConfig,
    host: &str,
    origin: &str,
) -> Result<(), String> {
    if cfg
        .device
        .as_ref()
        .and_then(|d| d.value.telemetry.as_deref())
        .is_some_and(|level| level.eq_ignore_ascii_case("off"))
    {
        return Err("the device policy sets telemetry to `off`".into());
    }
    let Some(allow) = &cfg.network_allow else {
        return Ok(());
    };
    let hostport = origin.split_once("://").map_or(origin, |(_, r)| r);
    if allow.value.iter().any(|a| a == host || a == hostport) {
        Ok(())
    } else {
        Err(format!(
            "`{host}` is not in the network allow-list in force"
        ))
    }
}

// ---------------------------------------------------------------- the state

/// What the Core holds for observability.
pub struct Telemetry {
    /// Persisted component health.
    pub(crate) health: HealthStore,
    export: Mutex<Option<Active>>,
    disabled_reason: Mutex<String>,
    counters: Mutex<Counters>,
    /// What the last sample of each provider was made from: a sample with
    /// nothing new in it is not an observation.
    providers: Mutex<HashMap<String, modbit_providers::EndpointHealth>>,
}

struct Active {
    queue: Arc<ExportQueue>,
    origin: String,
    /// What this start decided never to export; empty when nothing.
    withheld: String,
}

/// The totals of one request's accounting record.
#[derive(Clone, Copy, Default)]
struct Totals {
    input_tokens: u64,
    output_tokens: u64,
    cached_tokens: u64,
    cost_minor: u64,
}

impl Totals {
    fn of(rec: &OutcomeRecord) -> Self {
        Self {
            input_tokens: rec.cost.input_tokens,
            output_tokens: rec.cost.output_tokens,
            cached_tokens: rec.cost.cached_input_tokens,
            cost_minor: rec.cost.total_minor,
        }
    }
}

#[derive(Default)]
struct Counters {
    /// Per request: its latest record, and the one it had when this process
    /// started (an earlier process exported that much). A later record
    /// supersedes an earlier one and records are never summed, so a request
    /// that ran twice is counted once.
    requests: HashMap<TaskId, (Totals, Totals)>,
    tasks: [u64; 3],
    last_model_ms: u64,
    runs_exported: u64,
}

impl Counters {
    fn sum(&self, f: impl Fn(&Totals) -> u64) -> u64 {
        self.requests
            .values()
            .map(|(now, before)| f(now).saturating_sub(f(before)))
            .sum()
    }

    /// The cost, which an invoice can lower below what an earlier process
    /// exported: then this process's part of it is negative.
    fn cost(&self) -> i64 {
        let signed = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
        self.requests
            .values()
            .map(|(now, before)| signed(now.cost_minor) - signed(before.cost_minor))
            .sum()
    }
}

impl Telemetry {
    /// Telemetry for a Core whose profile is `data_dir`.
    #[must_use]
    pub fn new(data_dir: &Path) -> Self {
        Self {
            health: HealthStore::open(data_dir.join("component-health.json")),
            export: Mutex::new(None),
            disabled_reason: Mutex::new(String::new()),
            counters: Mutex::new(Counters::default()),
            providers: Mutex::new(HashMap::new()),
        }
    }

    /// Record an observation of a component now.
    pub(crate) fn observe(&self, name: &str, state: HealthState, detail: &str) {
        self.health.observe(name, state, detail, now_ms());
    }
}

fn now_ms() -> i64 {
    modbit_domain::Timestamp::now().millis()
}

fn id8(kind: &str, id: &str) -> [u8; 8] {
    let h = Sha256::digest(format!("{kind}:{id}").as_bytes());
    let mut out = [0u8; 8];
    out.copy_from_slice(&h[..8]);
    out
}

fn id16(kind: &str, id: &str) -> [u8; 16] {
    let h = Sha256::digest(format!("{kind}:{id}").as_bytes());
    let mut out = [0u8; 16];
    out.copy_from_slice(&h[..16]);
    out
}

fn ns(ms: i64) -> u64 {
    u64::try_from(ms).unwrap_or(0).saturating_mul(1_000_000)
}

// --------------------------------------------------------------- the spans

/// Everything the span builder reads about one run.
struct RunFacts<'a> {
    task: TaskId,
    trace: [u8; 16],
    /// The parent span of the run span: the subagent span of the parent
    /// request, for a child's run.
    run_parent: Option<[u8; 8]>,
    events: Vec<(&'a StoredEvent, serde_json::Value)>,
}

/// The tasks of `task`'s session that belong to another: a subagent's task to
/// its parent request and, when `reviews` is set, a review task to the
/// request it reviews.
fn parents_of_session(
    store: &EventStore,
    task: &modbit_domain::task::Task,
    reviews: bool,
) -> Result<HashMap<TaskId, TaskId>, modbit_event_store::Error> {
    let mut parent_of: HashMap<TaskId, TaskId> = HashMap::new();
    for other in store.session_tasks(&task.session_id)? {
        for n in store.agent_nodes(&other.task_id)? {
            if n.kind != "SUBAGENT" {
                continue;
            }
            if let Some(child) = n
                .child_task_id
                .or_else(|| crate::spawn::latest_admission(store, &other, n.agent_id).map(|a| a.0))
                && child != other.task_id
            {
                parent_of.insert(child, other.task_id);
            }
        }
    }
    if reviews {
        for e in store.read_session_of_types(&task.session_id, &["ReviewLegActivated"], 0)? {
            if let Some(request) = e.envelope.task_id
                && let Some(review) =
                    TaskId::parse(text(&store.payload(&e.envelope)?["review_task_id"])).ok()
                && review != request
            {
                parent_of.insert(review, request);
            }
        }
    }
    Ok(parent_of)
}

/// The task `task` belongs to in the end: itself when it is no one's.
fn root_in(parent_of: &HashMap<TaskId, TaskId>, task: TaskId) -> TaskId {
    let mut root = task;
    for _ in 0..=8 {
        let Some(p) = parent_of.get(&root) else { break };
        root = *p;
    }
    root
}

/// A task's root: the task, or its parent request when it is a subagent.
fn root_of(store: &EventStore, task: TaskId) -> (TaskId, Option<TaskId>) {
    let Ok(Some(t)) = store.task(&task) else {
        return (task, None);
    };
    let parent_of = parents_of_session(store, &t, false).unwrap_or_default();
    (root_in(&parent_of, task), parent_of.get(&task).copied())
}

fn text(v: &serde_json::Value) -> &str {
    v.as_str().unwrap_or_default()
}

/// A span whose end has not been read yet.
struct Open {
    start_ms: i64,
    attrs: Vec<(String, Attr)>,
    parent: [u8; 8],
    id: [u8; 8],
}

impl Open {
    fn close(self, trace_id: [u8; 16], name: &str, end_ns: u64, ok: bool) -> Span {
        Span {
            trace_id,
            span_id: self.id,
            parent_span_id: Some(self.parent),
            name: name.into(),
            start_ns: ns(self.start_ms),
            end_ns,
            attrs: self.attrs,
            ok,
        }
    }
}

/// A model request's span, with the numbers its attempt has in the
/// accounting record; `None` when the record knows no attempt for it.
fn model_span(
    trace: [u8; 16],
    mut o: Open,
    attempt: Option<&AttemptRecord>,
    currency: &str,
    end_ns: u64,
) -> Span {
    let outcome = attempt.map_or("OPEN", |a| a.outcome.as_str()).to_owned();
    let ok = outcome == "SUCCEEDED";
    o.attrs
        .push(("modbit.model.outcome".into(), Attr::from(outcome)));
    if let Some(a) = attempt {
        o.attrs.extend(attempt_attrs(&[a]));
        o.attrs.push((
            "modbit.usage.reported".into(),
            Attr::from(a.usage != "UNKNOWN"),
        ));
        if let Some(ms) = a.latency_ms {
            o.attrs
                .push(("modbit.model.latency_ms".into(), Attr::from(ms)));
        }
        if !currency.is_empty() {
            o.attrs.push((
                "modbit.cost.currency".into(),
                Attr::from(currency.to_owned()),
            ));
        }
    }
    o.close(trace, "modbit.model_request", end_ns, ok)
}

/// The accounting record a `RequestOutcomeRecorded` event pins.
fn record_of(store: &EventStore, e: &StoredEvent) -> Option<OutcomeRecord> {
    let p = store.payload(&e.envelope).ok()?;
    serde_json::from_slice(&store.objects().get(text(&p["record_ref"])).ok()?).ok()
}

/// The cost and token attributes of a set of attempts, as their request's
/// record holds them.
fn attempt_attrs(attempts: &[&AttemptRecord]) -> Vec<(String, Attr)> {
    let sum = |f: &dyn Fn(&AttemptRecord) -> Option<u64>| {
        attempts.iter().filter_map(|a| f(a)).sum::<u64>()
    };
    let unpriced = attempts
        .iter()
        .filter(|a| a.cost_minor.is_none() && a.held_minor == 0)
        .count();
    vec![
        (
            "gen_ai.usage.input_tokens".into(),
            Attr::from(sum(&|a| a.input_tokens)),
        ),
        (
            "gen_ai.usage.output_tokens".into(),
            Attr::from(sum(&|a| a.output_tokens)),
        ),
        (
            "modbit.tokens.cached".into(),
            Attr::from(sum(&|a| a.cached_input_tokens)),
        ),
        (
            "modbit.cost.minor".into(),
            Attr::from(sum(&|a| a.cost_minor)),
        ),
        (
            "modbit.cost.held_minor".into(),
            Attr::from(sum(&|a| Some(a.held_minor))),
        ),
        (
            "modbit.cost.unpriced_calls".into(),
            Attr::from(unpriced as u64),
        ),
    ]
}

/// The spans of one run, from the log and the accounting record, and how
/// many it had beyond [`MAX_SPANS_PER_RUN`].
#[allow(clippy::too_many_lines)]
fn spans_of_run(core: &Core, store: &EventStore, task: TaskId, run: RunId) -> (Vec<Span>, u64) {
    let Ok(Some(t)) = store.task(&task) else {
        return (vec![], 0);
    };
    let (root, direct_parent) = root_of(store, task);
    let facts_trace = id16("trace", &root.to_string());
    let Ok(mut all) = store.read_session(&t.session_id, 0, usize::MAX) else {
        return (vec![], 0);
    };
    // A handed-off session keeps what its origin recorded under the origin's
    // tenant: not this Core's to export.
    all.retain(|e| e.envelope.tenant_id == core.tenant_id);
    // The record written with this run's end (the same append), so what is
    // exported is the durable record and not a later reading of the log. A
    // review task has none of its own (its cost is on the request it
    // reviews): that one is derived.
    let record = all
        .iter()
        .rev()
        .find(|e| {
            e.envelope.event_type == "RequestOutcomeRecorded"
                && e.envelope.task_id == Some(task)
                && e.envelope.run_id == Some(run)
        })
        .and_then(|e| record_of(store, e))
        .or_else(|| crate::accounting::derive(store, core.tenant_id, task, None));
    let currency = record
        .as_ref()
        .map(|r| r.cost.currency.clone())
        .unwrap_or_default();
    // The record's attempts by the event each was read from.
    let attempts: HashMap<String, &AttemptRecord> = record
        .iter()
        .flat_map(|r| &r.executed_path)
        .flat_map(|l| &l.attempts)
        .map(|a| (a.source.clone(), a))
        .collect();
    let attempt_at = |offset: u64| attempts.get(&format!("event:{offset}")).copied();
    // The run's own events, and the task-level records (a subagent's
    // admission and result, a compaction epoch) written inside its window
    // without a run lineage.
    let own: Vec<&StoredEvent> = all
        .iter()
        .filter(|e| e.envelope.run_id == Some(run) && e.envelope.task_id == Some(task))
        .collect();
    let (first, last) = (
        own.iter().map(|e| e.offset).min().unwrap_or(0),
        own.iter().map(|e| e.offset).max().unwrap_or(0),
    );
    let mine: Vec<&StoredEvent> = all
        .iter()
        .filter(|e| {
            e.envelope.task_id == Some(task)
                && (e.envelope.run_id == Some(run)
                    || (e.envelope.run_id.is_none() && (first..=last).contains(&e.offset)))
        })
        .collect();
    let facts = RunFacts {
        task,
        trace: facts_trace,
        run_parent: direct_parent.map(|_| id8("subagent", &task.to_string())),
        events: mine
            .iter()
            .map(|e| (*e, store.payload(&e.envelope).unwrap_or_default()))
            .collect(),
    };
    let registry = core.gateway.registry();
    let run_s = run.to_string();
    // The attempts of each turn: an attempt is recorded on the run, after the
    // invocation its turn started; one a crash cut off is read from that
    // invocation itself.
    let mut turn_attempts: HashMap<String, Vec<&AttemptRecord>> = HashMap::new();
    {
        let mut invoked_in = String::new();
        for (e, _) in &facts.events {
            let found = match e.envelope.event_type.as_str() {
                "ModelInvocationStarted" => {
                    invoked_in = e
                        .envelope
                        .turn_id
                        .map(|t| t.to_string())
                        .unwrap_or_default();
                    attempt_at(e.offset)
                }
                "RoutingAttemptRecorded" => attempt_at(e.offset),
                _ => None,
            };
            if let Some(a) = found {
                turn_attempts.entry(invoked_in.clone()).or_default().push(a);
            }
        }
    }

    let run_span_id = id8("run", &run_s);
    let mut spans: Vec<Span> = Vec::new();
    let (mut run_start, mut run_end) = (i64::MAX, 0i64);
    let mut run_ok = true;
    let mut terminal = false;
    let mut run_state = String::from("RUNNING");

    // ---- turns, model requests, tool calls, subagents, epochs, verification
    let mut turns: HashMap<String, Open> = HashMap::new();
    let mut turn_order: HashMap<String, u32> = HashMap::new();
    let mut tool_open: HashMap<[u8; 16], Open> = HashMap::new();
    let mut tool_epoch: HashMap<[u8; 16], u64> = HashMap::new();
    let mut model_open: Option<(Open, u64)> = None;
    let mut model_index: HashMap<String, usize> = HashMap::new();
    let mut subagent_open: HashMap<String, Open> = HashMap::new();
    // The last envelope of each child, with its offset and time.
    let mut subagent_result: HashMap<String, (u64, i64, &serde_json::Value)> = HashMap::new();
    // The window of log offsets each turn spans, so a record written inside
    // a turn without a turn lineage (a subagent's admission) is attributed
    // to the turn it happened in.
    let windows: Vec<(u64, u64, String)> = {
        let mut open: HashMap<String, u64> = HashMap::new();
        let mut out = Vec::new();
        for (e, _) in &facts.events {
            let Some(t) = e.envelope.turn_id.map(|t| t.to_string()) else {
                continue;
            };
            match e.envelope.event_type.as_str() {
                "TurnPrepared" => {
                    open.insert(t, e.offset);
                }
                "TurnCompleted" | "TurnFailed" | "TurnInterrupted" => {
                    if let Some(start) = open.remove(&t) {
                        out.push((start, e.offset, t));
                    }
                }
                _ => {}
            }
        }
        out.extend(open.into_iter().map(|(t, start)| (start, u64::MAX, t)));
        out
    };
    // PX-159: a compaction from its request to its outcome — when it started,
    // the transcript's tokens then and its mode — keyed by compaction id.
    let mut compactions: HashMap<String, (i64, u64, String)> = HashMap::new();
    for (e, p) in &facts.events {
        let env = &e.envelope;
        let at = env.occurred_at.0;
        run_start = run_start.min(at);
        // A run ends with its terminal event; what is recorded on it after
        // that (its capacity ticket going back) is not part of its time.
        if !terminal {
            run_end = run_end.max(at);
        }
        let turn_s = env.turn_id.map(|t| t.to_string()).unwrap_or_else(|| {
            windows
                .iter()
                .find(|(a, b, _)| (*a..=*b).contains(&e.offset))
                .map(|(_, _, t)| t.clone())
                .unwrap_or_default()
        });
        let turn_span = if turn_s.is_empty() {
            run_span_id
        } else {
            id8("turn", &turn_s)
        };
        match env.event_type.as_str() {
            "RunCompleted" => {
                terminal = true;
                run_state = "COMPLETED".into();
            }
            "RunFailed" => {
                terminal = true;
                run_ok = false;
                run_state = format!("FAILED:{}", text(&p["failure_code"]));
            }
            "RunCancelled" => {
                terminal = true;
                run_ok = false;
                run_state = "CANCELLED".into();
            }
            "RunSuspended" => run_state = "SUSPENDED".into(),
            "TurnPrepared" => {
                let ordinal = p["ordinal"].as_u64().unwrap_or(0);
                turn_order.insert(turn_s.clone(), u32::try_from(ordinal).unwrap_or(0));
                turns.insert(
                    turn_s.clone(),
                    Open {
                        start_ms: at,
                        attrs: vec![("modbit.turn.ordinal".into(), Attr::from(ordinal))],
                        parent: run_span_id,
                        id: id8("turn", &turn_s),
                    },
                );
            }
            "TurnCompleted" | "TurnFailed" | "TurnInterrupted" => {
                if let Some(mut o) = turns.remove(&turn_s) {
                    let ok = env.event_type == "TurnCompleted";
                    o.attrs.push((
                        "modbit.turn.outcome".into(),
                        Attr::from(match env.event_type.as_str() {
                            "TurnCompleted" => "COMPLETED",
                            "TurnFailed" => "FAILED",
                            _ => "INTERRUPTED",
                        }),
                    ));
                    o.attrs.extend(attempt_attrs(
                        turn_attempts.get(&turn_s).map_or(&[][..], Vec::as_slice),
                    ));
                    spans.push(Span {
                        trace_id: facts.trace,
                        span_id: o.id,
                        parent_span_id: Some(o.parent),
                        name: "modbit.turn".into(),
                        start_ns: ns(o.start_ms),
                        end_ns: ns(at),
                        attrs: o.attrs,
                        ok,
                    });
                }
            }
            "ModelInvocationStarted" => {
                let n = model_index.entry(turn_s.clone()).or_insert(0);
                *n += 1;
                if let Some((o, started)) = model_open.take() {
                    spans.push(model_span(
                        facts.trace,
                        o,
                        attempt_at(started),
                        &currency,
                        ns(at),
                    ));
                }
                model_open = Some((
                    Open {
                        start_ms: at,
                        attrs: vec![
                            (
                                "gen_ai.request.model".into(),
                                Attr::from(text(&p["model_route"]["model"]).to_owned()),
                            ),
                            (
                                "modbit.endpoint".into(),
                                Attr::from(text(&p["model_route"]["endpoint"]).to_owned()),
                            ),
                            ("modbit.model.request_ordinal".into(), Attr::from(*n as u64)),
                        ],
                        parent: turn_span,
                        id: id8("model", &format!("{turn_s}:{n}")),
                    },
                    e.offset,
                ));
            }
            // The attempt is recorded however the request ended — answered,
            // failed, cancelled or interrupted — so each has its span.
            "RoutingAttemptRecorded" => {
                if let Some((o, _)) = model_open.take() {
                    let a = attempt_at(e.offset);
                    if let Some(ms) = a.and_then(|a| a.latency_ms)
                        && let Ok(mut c) = core.tools.telemetry.counters.lock()
                    {
                        c.last_model_ms = ms;
                    }
                    spans.push(model_span(facts.trace, o, a, &currency, ns(at)));
                }
            }
            "ToolCallProposed" => {
                tool_open.insert(
                    env.aggregate_id,
                    Open {
                        start_ms: at,
                        attrs: vec![
                            // A name no registered tool answers to is the
                            // model's own text and does not leave.
                            (
                                "modbit.tool.name".into(),
                                Attr::from(if text(&p["tool_version"]).is_empty() {
                                    "unregistered".to_owned()
                                } else {
                                    text(&p["tool_name"]).to_owned()
                                }),
                            ),
                            (
                                "modbit.tool.effect_class".into(),
                                Attr::from(text(&p["effect_class"]).to_owned()),
                            ),
                        ],
                        parent: turn_span,
                        id: id8("tool", &hex::encode(env.aggregate_id)),
                    },
                );
            }
            "ToolCallPolicyDecision" => {
                if let Some(epoch) = p["authorization"]["epoch"].as_u64() {
                    tool_epoch.insert(env.aggregate_id, epoch);
                }
            }
            "ToolCallSucceeded"
            | "ToolCallFailed"
            | "ToolCallCancelled"
            | "ToolCallUnknownOutcome" => {
                if let Some(mut o) = tool_open.remove(&env.aggregate_id) {
                    o.attrs.push((
                        "modbit.tool.outcome".into(),
                        Attr::from(env.event_type.trim_start_matches("ToolCall").to_uppercase()),
                    ));
                    if env.event_type == "ToolCallFailed" {
                        o.attrs.push((
                            "modbit.tool.failure_code".into(),
                            Attr::from(text(&p["failure_code"]).to_owned()),
                        ));
                    }
                    if let Some(epoch) = tool_epoch.remove(&env.aggregate_id) {
                        o.attrs
                            .push(("modbit.authorization.epoch".into(), Attr::from(epoch)));
                    }
                    spans.push(Span {
                        trace_id: facts.trace,
                        span_id: o.id,
                        parent_span_id: Some(o.parent),
                        name: "modbit.tool_call".into(),
                        start_ns: ns(o.start_ms),
                        end_ns: ns(at),
                        attrs: o.attrs,
                        ok: env.event_type == "ToolCallSucceeded",
                    });
                }
            }
            "SubagentAdmitted" => {
                let child = text(&p["child_task_id"]).to_owned();
                subagent_open.insert(
                    child.clone(),
                    Open {
                        start_ms: at,
                        attrs: vec![
                            ("modbit.subagent.task".into(), Attr::from(child.clone())),
                            (
                                "modbit.subagent.mode".into(),
                                Attr::from(text(&p["mode"]).to_owned()),
                            ),
                        ],
                        parent: turn_span,
                        id: id8("subagent", &child),
                    },
                );
            }
            "SubagentResultRecorded" => {
                // Not the end yet: a child that stopped short can be brought
                // back or cancelled, and one that ended can be sent back.
                let child = text(&p["child_task_id"]).to_owned();
                subagent_result.insert(child, (e.offset, at, p));
            }
            "CompactionStarted" => {
                compactions.insert(
                    text(&p["compaction_id"]).to_owned(),
                    (
                        at,
                        p["tokens_before"].as_u64().unwrap_or(0),
                        text(&p["mode"]).to_owned(),
                    ),
                );
            }
            "CompactionCommitted" | "CompactionRejectedStale" => {
                let id = text(&p["compaction_id"]).to_owned();
                let (start, before, started_mode) =
                    compactions.remove(&id).unwrap_or((at, 0, String::new()));
                let committed = env.event_type == "CompactionCommitted";
                let mode = if committed {
                    text(&p["mode"]).to_owned()
                } else {
                    started_mode
                };
                let mut attrs = vec![
                    ("modbit.compaction.id".into(), Attr::from(id.clone())),
                    (
                        "modbit.compaction.epoch".into(),
                        Attr::from(p["epoch"].as_u64().unwrap_or(0)),
                    ),
                    ("modbit.compaction.mode".into(), Attr::from(mode)),
                    (
                        "modbit.compaction.outcome".into(),
                        Attr::from(if committed { "COMMITTED" } else { "REJECTED" }),
                    ),
                    ("modbit.compaction.tokens_before".into(), Attr::from(before)),
                    (
                        "modbit.compaction.duration_ms".into(),
                        Attr::from(u64::try_from(at - start).unwrap_or(0)),
                    ),
                ];
                if committed {
                    attrs.push((
                        "modbit.compaction.tokens_after".into(),
                        Attr::from(p["tokens_after"].as_u64().unwrap_or(0)),
                    ));
                    attrs.push((
                        "modbit.compaction.summary_source".into(),
                        Attr::from(text(&p["summary_source"]).to_owned()),
                    ));
                    if !text(&p["fallback_reason"]).is_empty() {
                        attrs.push((
                            "modbit.compaction.fallback_reason".into(),
                            Attr::from(text(&p["fallback_reason"]).to_owned()),
                        ));
                    }
                    // The summarizer's cost, priced as every request is; a
                    // call the registry cannot price is said to be unmetered.
                    let mut cost = 0u64;
                    let mut unmetered = false;
                    for u in p["summarizer_usage"].as_array().into_iter().flatten() {
                        match crate::usage::call_cost(
                            registry.as_ref(),
                            u,
                            &crate::usage::usage_of(u),
                            u["reported"].as_bool().unwrap_or(false),
                        ) {
                            crate::usage::CallCost::Priced(m) => cost = cost.saturating_add(m),
                            crate::usage::CallCost::Unmetered => unmetered = true,
                            crate::usage::CallCost::NoRequest => {}
                        }
                    }
                    attrs.push((
                        "modbit.compaction.summarizer_calls".into(),
                        Attr::from(p["summarizer_usage"].as_array().map_or(0, Vec::len) as u64),
                    ));
                    attrs.push((
                        "modbit.compaction.summarizer_cost_minor".into(),
                        Attr::from(cost),
                    ));
                    attrs.push((
                        "modbit.compaction.summarizer_unmetered".into(),
                        Attr::from(unmetered),
                    ));
                } else {
                    attrs.push((
                        "modbit.compaction.rejection".into(),
                        Attr::from(text(&p["reason"]).to_owned()),
                    ));
                }
                spans.push(Span {
                    trace_id: facts.trace,
                    span_id: id8("compaction", &format!("{run_s}:{id}")),
                    parent_span_id: Some(turn_span),
                    name: "modbit.compaction".into(),
                    start_ns: ns(start),
                    end_ns: ns(at),
                    attrs,
                    ok: committed,
                });
            }
            "ContextEpochOpened" => {
                spans.push(Span {
                    trace_id: facts.trace,
                    span_id: id8("epoch", &format!("{run_s}:{}", e.offset)),
                    parent_span_id: Some(turn_span),
                    name: "modbit.compaction_epoch".into(),
                    start_ns: ns(at),
                    end_ns: ns(at),
                    attrs: vec![
                        (
                            "modbit.compaction.epoch".into(),
                            Attr::from(p["epoch"].as_u64().unwrap_or(0)),
                        ),
                        (
                            "modbit.compaction.source_entries".into(),
                            Attr::from(p["source_entries"].as_u64().unwrap_or(0)),
                        ),
                        (
                            "modbit.compaction.projection_tokens".into(),
                            Attr::from(p["projection_tokens"].as_u64().unwrap_or(0)),
                        ),
                    ],
                    ok: true,
                });
            }
            "VerificationRunRecorded" => {
                let ms: u64 = p["checks"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|c| c["duration_ms"].as_u64().unwrap_or(0))
                            .sum()
                    })
                    .unwrap_or(0);
                let status = text(&p["status"]).to_owned();
                spans.push(Span {
                    trace_id: facts.trace,
                    span_id: id8("verification", &format!("{run_s}:{}", e.offset)),
                    parent_span_id: Some(turn_span),
                    name: "modbit.verification_run".into(),
                    start_ns: ns(at).saturating_sub(ms.saturating_mul(1_000_000)),
                    end_ns: ns(at),
                    attrs: vec![
                        (
                            "modbit.verification.stage".into(),
                            Attr::from(text(&p["stage"]).to_owned()),
                        ),
                        (
                            "modbit.verification.status".into(),
                            Attr::from(status.clone()),
                        ),
                        (
                            "modbit.verification.checks".into(),
                            Attr::from(p["checks"].as_array().map_or(0, Vec::len) as u64),
                        ),
                    ],
                    ok: status == "PASSED",
                });
            }
            _ => {}
        }
    }
    // A turn, tool call, model request or child still open when the run
    // ended (a kill, a cancel) is closed at the run's last event and marked:
    // what hangs off it — a child's run — keeps a parent that exists.
    if let Some((o, started)) = model_open {
        spans.push(model_span(
            facts.trace,
            o,
            attempt_at(started),
            &currency,
            ns(run_end),
        ));
    }
    for (turn, mut o) in turns {
        o.attrs
            .push(("modbit.turn.outcome".into(), Attr::from("OPEN")));
        o.attrs.extend(attempt_attrs(
            turn_attempts.get(&turn).map_or(&[][..], Vec::as_slice),
        ));
        spans.push(o.close(facts.trace, "modbit.turn", ns(run_end), false));
    }
    for (_, mut o) in tool_open {
        o.attrs
            .push(("modbit.tool.outcome".into(), Attr::from("OPEN")));
        spans.push(o.close(facts.trace, "modbit.tool_call", ns(run_end), false));
    }
    // A child ended with its last envelope, unless it ran again after that and
    // this run was over first: then it has no result yet.
    for (child, mut o) in subagent_open {
        let cid = TaskId::parse(&child).ok();
        let ran_after = |offset: u64| {
            all.iter().any(|e| {
                (offset..=last).contains(&e.offset)
                    && e.envelope.task_id == cid
                    && matches!(
                        e.envelope.event_type.as_str(),
                        "RunCreated" | "RunStarted" | "RunResumed"
                    )
            })
        };
        let result = subagent_result
            .remove(&child)
            .filter(|(offset, ..)| !ran_after(*offset));
        let (status, end) = result.map_or(("OPEN", run_end), |(_, at, p)| (text(&p["status"]), at));
        o.attrs.push((
            "modbit.subagent.status".into(),
            Attr::from(status.to_owned()),
        ));
        if let Some((_, _, p)) = result {
            // The child's rolled-up cost, from the accounting record its
            // parent's own record sums: the envelope carries it (REQ-PX-220);
            // a log written before it did is derived.
            let cost = p["outcome"]["subtree_minor"].as_u64().or_else(|| {
                crate::accounting::derive(store, core.tenant_id, cid?, None)
                    .map(|r| r.cost.subtree_minor)
            });
            if let Some(m) = cost {
                o.attrs.push(("modbit.cost.minor".into(), Attr::from(m)));
            }
        }
        let ok = status == "COMPLETED";
        spans.push(o.close(facts.trace, "modbit.subagent", ns(end), ok));
    }
    // The run span always leaves; what a runaway run has beyond the bound is
    // cut before it, and counted.
    let cut = cut_to(&mut spans, MAX_SPANS_PER_RUN - 1);
    // ---- the run span: the accounting record's cost, children rolled up
    if terminal && run_start != i64::MAX {
        let mut attrs: Vec<(String, Attr)> = vec![
            ("modbit.task.id".into(), Attr::from(facts.task.to_string())),
            ("modbit.run.id".into(), Attr::from(run_s.clone())),
            ("modbit.run.state".into(), Attr::from(run_state)),
            ("modbit.turns".into(), Attr::from(turn_order.len() as u64)),
            (
                "modbit.subagent".into(),
                Attr::from(facts.run_parent.is_some()),
            ),
            (
                "modbit.review".into(),
                Attr::from(crate::critique::is_review(&t)),
            ),
        ];
        // The request's record as it stood at this run's end: a request that
        // ran again carries its whole cost so far, not this run's alone (the
        // turns and model requests under the span are this run's).
        if let Some(rec) = &record {
            attrs.push(("modbit.cost.minor".into(), Attr::from(rec.cost.total_minor)));
            attrs.push((
                "modbit.cost.children_minor".into(),
                Attr::from(rec.cost.children_minor),
            ));
            attrs.push((
                "modbit.cost.subtree_minor".into(),
                Attr::from(rec.cost.subtree_minor),
            ));
            attrs.push((
                "modbit.cost.complete".into(),
                Attr::from(rec.cost.subtree_complete),
            ));
            attrs.push((
                "modbit.cost.currency".into(),
                Attr::from(rec.cost.currency.clone()),
            ));
            attrs.push((
                "gen_ai.usage.input_tokens".into(),
                Attr::from(rec.cost.input_tokens),
            ));
            attrs.push((
                "gen_ai.usage.output_tokens".into(),
                Attr::from(rec.cost.output_tokens),
            ));
            attrs.push((
                "modbit.tokens.cached".into(),
                Attr::from(rec.cost.cached_input_tokens),
            ));
            attrs.push((
                "modbit.tokens.cache_write".into(),
                Attr::from(rec.cost.cache_write_tokens),
            ));
            attrs.push((
                "modbit.verified".into(),
                Attr::from(rec.request.verified_success),
            ));
            if let Ok(mut c) = core.tools.telemetry.counters.lock() {
                c.runs_exported += 1;
            }
        }
        spans.push(Span {
            trace_id: facts.trace,
            span_id: run_span_id,
            parent_span_id: facts.run_parent,
            name: "modbit.run".into(),
            start_ns: ns(run_start),
            end_ns: ns(run_end),
            attrs,
            ok: run_ok,
        });
    }
    (spans, cut)
}

/// Keep at most `max` spans and say how many went. Other spans hang off a
/// turn, and a child's run off its subagent: those go last.
fn cut_to(spans: &mut Vec<Span>, max: usize) -> u64 {
    let over = spans.len().saturating_sub(max);
    if over > 0 {
        spans.sort_by_key(|s| match s.name.as_str() {
            "modbit.turn" => 0,
            "modbit.subagent" => 1,
            _ => 2,
        });
        spans.truncate(max);
    }
    over as u64
}

// -------------------------------------------------------------- the exporter

/// The file that keeps the exporter's [`Place`].
const PLACE_FILE: &str = "otlp-cursor.json";

/// Where the exporter is in the log, kept across restarts.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Place {
    /// Everything up to here is settled: sent, or counted lost.
    offset: u64,
    /// The boot of the Core that wrote this. Only an exporting Core writes
    /// it, so a boot missing between two of them ran with export off.
    #[serde(default)]
    boot_generation: u64,
    /// What was recorded while export was off, as `(after, until]` offsets:
    /// a request with anything in them is never exported.
    #[serde(default)]
    off: Vec<(u64, u64)>,
}

/// The place kept on disk: `None` when none was ever kept, an error when
/// there is one and it cannot be read.
fn read_place(data_dir: &Path) -> Result<Option<Place>, String> {
    let bytes = match std::fs::read(data_dir.join(PLACE_FILE)) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.kind().to_string()),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| "its content is damaged".into())
}

/// Keep `place`: whole on the disk before it replaces the one before it. A
/// failure leaves that one, which at worst sends a span twice.
fn write_place(data_dir: &Path, place: &Place) -> std::io::Result<()> {
    use std::io::Write;
    let path = data_dir.join(PLACE_FILE);
    let tmp = path.with_extension("json.tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(&serde_json::to_vec(place)?)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, &path)
}

/// Where an exporting Core of boot `generation` goes on from, when the log
/// ends at `tip`. After the boot that kept `kept` it is that place. Otherwise
/// export was off in between, or that is not known: what was recorded since
/// is an off period, and only what comes after `tip` leaves. A log that is
/// shorter than the place, or has not come as far as the boot that kept it,
/// is not the log it was kept for: all of it is one, and the periods of the
/// other are nothing here.
fn resume_from(kept: Option<Place>, generation: u64, tip: u64) -> Place {
    let exporting = kept
        .as_ref()
        .is_some_and(|p| p.boot_generation.checked_add(1) == Some(generation) && p.offset <= tip);
    let mut place = kept.unwrap_or_default();
    if !exporting {
        if place.offset > tip || place.boot_generation >= generation {
            place = Place::default();
        }
        let after = place.offset;
        if after < tip {
            match place.off.last_mut() {
                Some(last) if last.1 >= after => last.1 = last.1.max(tip),
                _ => place.off.push((after, tip)),
            }
        }
        place.offset = tip;
    }
    place.boot_generation = generation;
    place
}

/// What may not leave, however it is asked for: the requests with anything
/// recorded in an off period. The periods lie before this process began, so
/// an answer holds for its life.
struct Withheld {
    tenant: TenantId,
    off: Vec<(u64, u64)>,
    requests: HashMap<TaskId, bool>,
    tasks: HashMap<TaskId, bool>,
}

impl Withheld {
    fn new(tenant: TenantId, off: Vec<(u64, u64)>) -> Self {
        Self {
            tenant,
            off,
            requests: HashMap::new(),
            tasks: HashMap::new(),
        }
    }

    /// Whether this task itself has anything in an off period. A log that
    /// cannot be read is not a reason to send.
    fn task(&mut self, store: &EventStore, t: &modbit_domain::task::Task) -> bool {
        let (tenant, off) = (&self.tenant, &self.off);
        *self.tasks.entry(t.task_id).or_insert_with(|| {
            off.iter().any(|period| {
                store
                    .task_recorded_in(&t.session_id, &t.task_id, tenant, *period)
                    .unwrap_or(true)
            })
        })
    }

    /// Whether the request `task` is part of has: the request, its subagents
    /// and theirs, and its reviews. Their costs are in each other's records
    /// and their spans hang off each other.
    fn request(&mut self, store: &EventStore, task: TaskId) -> bool {
        if self.off.is_empty() {
            return false;
        }
        if let Some(known) = self.requests.get(&task) {
            return *known;
        }
        let members = || {
            let t = store.task(&task).ok()??;
            let parent_of = parents_of_session(store, &t, true).ok()?;
            let root = root_in(&parent_of, task);
            let mut all = store.session_tasks(&t.session_id).ok()?;
            all.retain(|m| root_in(&parent_of, m.task_id) == root);
            Some(all)
        };
        let withheld = members().is_none_or(|all| all.iter().any(|t| self.task(store, t)));
        self.requests.insert(task, withheld);
        withheld
    }
}

/// Which tasks this tenant recorded anything for. Asked for every open task
/// at every scan, with the store held, and the log has no index by task: each
/// event is walked at most once for a task.
struct Ours {
    tenant: TenantId,
    yes: HashSet<TaskId>,
    /// Nothing of it up to this offset.
    no_until: HashMap<TaskId, u64>,
}

impl Ours {
    fn new(tenant: TenantId) -> Self {
        Self {
            tenant,
            yes: HashSet::new(),
            no_until: HashMap::new(),
        }
    }

    /// Whether this tenant has anything of `t` in the log, which ends at `tip`.
    fn has(&mut self, store: &EventStore, t: &modbit_domain::task::Task, tip: u64) -> bool {
        if self.yes.contains(&t.task_id) {
            return true;
        }
        let after = self.no_until.get(&t.task_id).copied().unwrap_or(0);
        match store.task_recorded_in(&t.session_id, &t.task_id, &self.tenant, (after, tip)) {
            Ok(true) => {
                self.no_until.remove(&t.task_id);
                self.yes.insert(t.task_id)
            }
            Ok(false) => {
                self.no_until.insert(t.task_id, tip);
                false
            }
            Err(_) => false,
        }
    }
}

/// Start observability: the health monitor always, the exporter when the
/// Core is configured to export.
pub(crate) async fn spawn(core: Arc<Core>) {
    spawn_health(Arc::clone(&core));
    let disable = |why: &str| {
        core.tools
            .telemetry
            .observe("telemetry", HealthState::Disabled, why);
        *core
            .tools
            .telemetry
            .disabled_reason
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = why.to_owned();
    };
    // Read once, when the Core starts. A layer that is present and cannot be
    // read may have forbidden this: nothing is exported then.
    let policy = match crate::config::core_policy(&core.data_dir) {
        Ok(p) => p,
        Err(e) => return disable(&format!("the policy in force is not known: {e}")),
    };
    let Some(export) = policy.telemetry_export.as_ref().map(|t| t.value.clone()) else {
        return disable(
            "export is not configured (`telemetry_export` of the device or organization policy, or MODBIT_OTLP_ENDPOINT)",
        );
    };
    let (host, origin) = match origin_of(&export.endpoint) {
        Ok(o) => o,
        Err(why) => return disable(why),
    };
    if let Err(why) = policy_admits(&policy, &host, &origin) {
        return disable(&why);
    }
    if !export.headers.is_empty() && !may_carry_credentials(&host, &origin) {
        return disable(
            "a collector that is sent a credential header needs an https endpoint (or a loopback one)",
        );
    }
    let interval = export_interval();
    let mut cfg = OtlpConfig::new(export.endpoint.clone());
    cfg.interval = interval;
    if let Some(timeout) = request_timeout() {
        cfg.request_timeout = timeout;
    }
    cfg.resource = vec![(
        "modbit.core.boot_generation".into(),
        Attr::from(core.recovery().boot_generation),
    )];
    // The proxy the device requires of every outbound connection; a
    // collector on this machine is none.
    if !is_loopback(&host) {
        cfg.proxy = policy.device.as_ref().and_then(|d| d.value.proxy.clone());
    }
    let client = match modbit_observability::otlp::client(&cfg) {
        Ok(c) => c,
        Err(why) if cfg.proxy.is_some() => {
            return disable(&format!("the proxy the device policy requires {why}"));
        }
        Err(why) => return disable(&format!("the exporter's HTTP client {why}")),
    };
    let queue = ExportQueue::new(QUEUE_SPANS);
    *core
        .tools
        .telemetry
        .export
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(Active {
        queue: Arc::clone(&queue),
        origin: origin.clone(),
        withheld: String::new(),
    });
    let weak: Weak<Core> = Arc::downgrade(&core);
    let redact: Redact = {
        let weak = weak.clone();
        Arc::new(move |s: &str| match weak.upgrade() {
            Some(core) => core.tools.redactor().error_text(s),
            // The Core is going away: say nothing rather than say it
            // unredacted.
            None => modbit_observability::otlp::WITHHELD.to_owned(),
        })
    };
    // The exporter's headers are credentials like any other: registered with
    // the broker (their source is the environment variable the configuration
    // names, never a value of the configuration) and obtained from it at
    // each send, so a rotation or a revocation applies to the next request.
    let audience = format!("otlp:{host}");
    let mut header_ids: Vec<(String, modbit_secrets::CredentialId)> = Vec::new();
    for (name, var) in &export.headers {
        let id = modbit_secrets::CredentialId::new(
            modbit_secrets::Kind::Telemetry,
            &name.to_ascii_lowercase(),
        );
        core.tools.broker().register(modbit_secrets::Registration {
            id: id.clone(),
            kind: modbit_secrets::Kind::Telemetry,
            source: modbit_secrets::SecretHandle::Env(var.clone()),
            audience: "otlp:*".into(),
        });
        header_ids.push((name.clone(), id));
    }
    let header_broker = Arc::clone(core.tools.broker());
    let headers: Headers = Arc::new(move || {
        header_ids
            .iter()
            .map(|(name, id)| {
                let secret = header_broker
                    .acquire(
                        id,
                        &modbit_secrets::Use {
                            principal: "core".into(),
                            audience: audience.clone(),
                            purpose: "telemetry.export".into(),
                            nonce: None,
                        },
                    )
                    .map_err(|_| format!("the broker has no credential for header `{name}`"))?;
                Ok((name.clone(), secret.expose().to_owned()))
            })
            .collect()
    });
    tokio::spawn(modbit_observability::otlp::run_sender(
        Arc::clone(&queue),
        client,
        cfg,
        headers,
        redact,
    ));
    // Where to go on from, decided and kept before any client can add to the
    // log. `boot` is what it held when this process began: the metrics of an
    // earlier one covered it.
    let report = |what: String| {
        eprintln!("modbit-core: telemetry export: {what}");
        queue.note_error(&what);
    };
    let boot = core.recovery().clone();
    let tip = core
        .store
        .lock()
        .await
        .last_offset()
        .unwrap_or(boot.last_offset);
    let kept = read_place(&core.data_dir).unwrap_or_else(|why| {
        report(format!(
            "{PLACE_FILE} cannot be read ({why}); what was not delivered before this start is not exported"
        ));
        None
    });
    let known = kept.as_ref().map_or(0, |p| p.off.len());
    let last = kept.as_ref().and_then(|p| p.off.last().copied());
    let mut place = resume_from(kept, boot.boot_generation, tip);
    if let Some((after, until)) = place.off.last().copied()
        && (place.off.len() != known || last != Some((after, until)))
    {
        // On purpose, or because the Core before this one ended before its
        // exporter began: which of them is not known, so it is said.
        let what = format!(
            "what was recorded before this start is not exported (log offsets {} to {until}: export was off, or is not known to have been on)",
            after + 1
        );
        eprintln!("modbit-core: telemetry export: {what}");
        if let Some(a) = core
            .tools
            .telemetry
            .export
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            a.withheld = what;
        }
    }
    let cannot_keep = |e: &std::io::Error| format!("{PLACE_FILE} cannot be written ({})", e.kind());
    let mut on_disk = match write_place(&core.data_dir, &place) {
        Ok(()) => true,
        Err(e) => {
            let what = cannot_keep(&e);
            eprintln!("modbit-core: telemetry export: {what}");
            queue.set_place_error(&what);
            false
        }
    };
    // The scanner: when a run ends, its spans are built and queued.
    tokio::spawn(async move {
        let mut withheld = Withheld::new(core.tenant_id, place.off.clone());
        let mut ours = Ours::new(core.tenant_id);
        let mut cursor = place.offset;
        loop {
            tokio::time::sleep(Duration::from_millis(
                100.max(u64::try_from(interval.as_millis() / 4).unwrap_or(250)),
            ))
            .await;
            // Everything up to `cursor` has been queued; once none of it is
            // still held (it was sent, or its loss was counted) a restart may
            // go on from here.
            let settled = queue.stats().queue_depth == 0;
            if !on_disk || (settled && cursor != place.offset) {
                let next = Place {
                    offset: if settled { cursor } else { place.offset },
                    ..place.clone()
                };
                let dir = core.data_dir.clone();
                let written = {
                    let next = next.clone();
                    tokio::task::spawn_blocking(move || write_place(&dir, &next)).await
                };
                match written {
                    Ok(Ok(())) => {
                        place = next;
                        on_disk = true;
                        queue.set_place_error("");
                    }
                    // The one before it stands; tried again at the next scan.
                    Ok(Err(e)) => {
                        on_disk = false;
                        queue.set_place_error(&cannot_keep(&e));
                    }
                    Err(_) => {}
                }
            }
            let ended = {
                let store = core.store.lock().await;
                let batch = store.read_all_after(cursor, SCAN_LIMIT).unwrap_or_default();
                if let Some(last) = batch.last() {
                    cursor = last.offset;
                }
                let mut ended = Vec::new();
                for e in &batch {
                    let Some(task) = e.envelope.task_id else {
                        continue;
                    };
                    let (record, end) = match e.envelope.event_type.as_str() {
                        "RequestOutcomeRecorded" => (e.offset > boot.last_offset, false),
                        "RunCompleted" | "RunFailed" | "RunCancelled" => (false, true),
                        _ => continue,
                    };
                    if e.envelope.tenant_id != core.tenant_id || withheld.request(&store, task) {
                        continue;
                    }
                    if record {
                        count_record(&core, &store, e, boot.last_offset);
                    }
                    if end {
                        ended.extend(e.envelope.run_id.map(|run| (task, run)));
                    }
                }
                count_tasks(&core, &store, &mut withheld, &mut ours);
                ended
            };
            for (task, run) in ended {
                let (spans, cut) = {
                    let store = core.store.lock().await;
                    spans_of_run(&core, &store, task, run)
                };
                if cut > 0 {
                    queue.note_cut(cut);
                }
                if !spans.is_empty() {
                    queue.push(spans);
                }
            }
            queue.set_metrics(metrics(&core, &queue));
        }
    });
}

/// Take a request's newer record into the metrics: it supersedes the one
/// before it, and what the request had cost by `counted_before` is not
/// counted again.
fn count_record(core: &Core, store: &EventStore, e: &StoredEvent, counted_before: u64) {
    let (Some(task), Some(rec)) = (e.envelope.task_id, record_of(store, e)) else {
        return;
    };
    let mut c = core
        .tools
        .telemetry
        .counters
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    c.requests
        .entry(task)
        .or_insert_with(|| {
            let before = store
                .read_aggregate_of_types(task.as_bytes(), &["RequestOutcomeRecorded"], 0)
                .unwrap_or_default()
                .iter()
                .rfind(|p| p.offset <= counted_before && p.envelope.tenant_id == core.tenant_id)
                .and_then(|p| record_of(store, p))
                .map(|r| Totals::of(&r))
                .unwrap_or_default();
            (before, before)
        })
        .0 = Totals::of(&rec);
}

/// How many tasks run, wait to run, and wait for something else: this
/// tenant's, and none that was there while export was off.
fn count_tasks(core: &Core, store: &EventStore, withheld: &mut Withheld, ours: &mut Ours) {
    use modbit_domain::task::{TaskState, WaitReason};
    let mut tasks = [0u64; 3];
    let tip = store.last_offset().unwrap_or(0);
    for t in store.open_tasks().unwrap_or_default() {
        if withheld.task(store, &t) || !ours.has(store, &t, tip) {
            continue;
        }
        tasks[match t.state {
            TaskState::Running => 0,
            TaskState::Created | TaskState::Queued | TaskState::Waiting(WaitReason::Capacity) => 1,
            _ => 2,
        }] += 1;
    }
    if let Ok(mut c) = core.tools.telemetry.counters.lock() {
        c.tasks = tasks;
    }
}

fn metrics(core: &Core, queue: &ExportQueue) -> Vec<Metric> {
    let c = core
        .tools
        .telemetry
        .counters
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let st = queue.stats();
    let metric = |name: &str, unit: &str, kind: MetricKind, points: Vec<Point>| Metric {
        name: name.into(),
        unit: unit.into(),
        kind,
        points,
    };
    let int = |v: u64| Point {
        attrs: vec![],
        value: v as f64,
        integral: true,
    };
    let by = |key: &str, values: &[(&str, u64)]| {
        values
            .iter()
            .map(|(name, v)| Point {
                attrs: vec![(key.to_owned(), Attr::from(*name))],
                ..int(*v)
            })
            .collect::<Vec<_>>()
    };
    vec![
        metric(
            "modbit.tokens",
            "{token}",
            MetricKind::Sum,
            by(
                "modbit.token.type",
                &[
                    ("input", c.sum(|t| t.input_tokens)),
                    ("output", c.sum(|t| t.output_tokens)),
                    ("cached", c.sum(|t| t.cached_tokens)),
                ],
            ),
        ),
        metric(
            "modbit.cost",
            "{minor}",
            MetricKind::UpDownSum,
            vec![Point {
                value: c.cost() as f64,
                ..int(0)
            }],
        ),
        metric(
            "modbit.runs.exported",
            "{run}",
            MetricKind::Sum,
            vec![int(c.runs_exported)],
        ),
        metric(
            "modbit.model.latency",
            "ms",
            MetricKind::Gauge,
            vec![int(c.last_model_ms)],
        ),
        metric(
            "modbit.tasks",
            "{task}",
            MetricKind::Gauge,
            by(
                "modbit.task.state",
                &[
                    ("running", c.tasks[0]),
                    ("queued", c.tasks[1]),
                    ("waiting", c.tasks[2]),
                ],
            ),
        ),
        metric(
            "modbit.export.queue_depth",
            "{span}",
            MetricKind::Gauge,
            vec![int(st.queue_depth)],
        ),
        metric(
            "modbit.export.spans_lost",
            "{span}",
            MetricKind::Sum,
            vec![int(st.spans_lost + st.spans_dropped_overflow)],
        ),
    ]
}

// ------------------------------------------------------------ health monitor

fn health_interval() -> Duration {
    Duration::from_millis(
        std::env::var("MODBIT_HEALTH_INTERVAL_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v >= 50)
            .unwrap_or(2_000),
    )
}

fn spawn_health(core: Arc<Core>) {
    tokio::spawn(async move {
        loop {
            observe_components(&core).await;
            tokio::time::sleep(health_interval()).await;
        }
    });
}

async fn observe_components(core: &Arc<Core>) {
    let t = &core.tools.telemetry;
    // Providers: reachability from what the gateway has seen.
    for ep in core.gateway.endpoints() {
        let h = core.gateway.health(&ep.name);
        let name = format!("provider:{}", ep.name);
        let bad = h.failures + h.interruptions;
        // A request that has not ended says nothing yet, and a sample with no
        // newly ended request is the old observation: its age keeps growing.
        if h.successes + bad == 0 {
            t.observe(&name, HealthState::Unknown, "no request has completed");
            continue;
        }
        {
            let mut seen = t.providers.lock().unwrap_or_else(|e| e.into_inner());
            if seen.get(&ep.name).is_some_and(|p| {
                (p.successes, p.failures, p.interruptions)
                    == (h.successes, h.failures, h.interruptions)
            }) {
                continue;
            }
            seen.insert(ep.name.clone(), h.clone());
        }
        let (state, detail) = if bad == 0 {
            (
                HealthState::Ok,
                format!("{} request(s), none failed", h.successes),
            )
        } else if h.successes > 0 {
            (
                HealthState::Degraded,
                format!("{bad} of {} request(s) failed", h.successes + bad),
            )
        } else {
            (HealthState::Down, format!("{bad} request(s), all failed"))
        };
        t.observe(&name, state, &detail);
    }
    // The sandbox gateway, when this Core provisions from one.
    let gateway = core.tools.sandbox_gateway.lock().await.clone();
    match gateway {
        None => t.observe(
            "sandbox_gateway",
            HealthState::Disabled,
            "no sandbox gateway is configured",
        ),
        Some(g) => {
            let probe = tokio::time::timeout(Duration::from_secs(2), g.client.features()).await;
            match probe {
                Ok(Ok(_)) => t.observe(
                    "sandbox_gateway",
                    HealthState::Ok,
                    "answered a features request",
                ),
                Ok(Err(e)) => t.observe(
                    "sandbox_gateway",
                    HealthState::Down,
                    &core.tools.redactor().error_text(&e.to_string()),
                ),
                Err(_) => t.observe("sandbox_gateway", HealthState::Down, "no answer in 2s"),
            }
        }
    }
    // The exporter.
    let export = core
        .tools
        .telemetry
        .export
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|a| (a.queue.stats(), a.withheld.clone()));
    if let Some((st, withheld)) = export {
        let (state, mut detail) = if st.requests_failed > 0 && st.last_success_ms == 0 {
            (
                HealthState::Down,
                format!(
                    "{}: {} failed request(s)",
                    st.last_error, st.requests_failed
                ),
            )
        } else if !st.last_error.is_empty() {
            (HealthState::Degraded, st.last_error.clone())
        } else if st.last_success_ms > 0 {
            // A collector that takes the metrics has been observed, also
            // before a run has ended.
            (HealthState::Ok, format!("{} span(s) sent", st.spans_sent))
        } else {
            (HealthState::Unknown, "nothing exported yet".to_owned())
        };
        if !withheld.is_empty() {
            detail = format!("{detail}; {withheld}");
        }
        t.observe("telemetry", state, &detail);
    }
}

/// `GetComponentHealth`.
pub(crate) async fn component_health(core: &Core, env: wire::CommandEnvelope) -> wire::CommandAck {
    let cid = env.command_id.clone();
    if wire::GetComponentHealth::decode(env.payload.as_slice()).is_err() {
        return reject(cid, "BAD_PAYLOAD", "GetComponentHealth");
    }
    let now = now_ms();
    let components = core
        .tools
        .telemetry
        .health
        .view(now)
        .into_iter()
        .map(|c| wire::ComponentHealthView {
            name: c.observation.name,
            state: c.observation.state.name().to_owned(),
            detail: c.observation.detail,
            observed_at_ms: c.observation.observed_at_ms,
            age_ms: c.age_ms,
            observed_this_run: c.observed_this_run,
        })
        .collect();
    let guard = core
        .tools
        .telemetry
        .export
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let reason = core
        .tools
        .telemetry
        .disabled_reason
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let export = match guard.as_ref() {
        Some(a) => {
            let s = a.queue.stats();
            wire::TelemetryExportView {
                enabled: true,
                endpoint: a.origin.clone(),
                disabled_reason: String::new(),
                spans_queued: s.spans_queued,
                spans_sent: s.spans_sent,
                spans_dropped_overflow: s.spans_dropped_overflow,
                spans_lost: s.spans_lost,
                requests_ok: s.requests_ok,
                requests_failed: s.requests_failed,
                metric_exports_ok: s.metric_exports_ok,
                metric_exports_failed: s.metric_exports_failed,
                queue_depth: s.queue_depth,
                last_error: s.last_error,
                last_success_ms: s.last_success_ms,
                last_attempt_ms: s.last_attempt_ms,
            }
        }
        None => wire::TelemetryExportView {
            enabled: false,
            disabled_reason: if reason.is_empty() {
                "export is not configured".into()
            } else {
                reason
            },
            ..Default::default()
        },
    };
    accept(
        cid,
        false,
        wire::ComponentHealthList {
            components,
            now_ms: now,
            export: Some(export),
        }
        .encode_to_vec(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use modbit_domain::agent::{AgentBinding, AgentKind, AgentNode, AgentStatus};
    use modbit_domain::event::{Actor, AggregateType};
    use modbit_domain::run::{OwnerLocation, RunEvent};
    use modbit_domain::session::SessionEvent;
    use modbit_domain::task::TaskEvent;
    use modbit_domain::{AgentId, SessionId};
    use modbit_event_store::{AppendRequest, NewEvent};

    #[test]
    fn the_origin_of_an_endpoint_never_carries_a_credential() {
        let ok = |h: &str, o: &str| Ok((h.to_owned(), o.to_owned()));
        assert_eq!(
            origin_of("https://otel.example.com/x"),
            ok("otel.example.com", "https://otel.example.com")
        );
        assert_eq!(
            origin_of("http://[::1]:4318"),
            ok("::1", "http://[::1]:4318")
        );
        for carries in [
            "http://user:pw@127.0.0.1:4318/v1/traces",
            "http://127.0.0.1:4318/v1/traces?token=abc",
        ] {
            let why = origin_of(carries).unwrap_err();
            assert!(why.contains("credential"), "{why}");
            assert!(!why.contains("pw") && !why.contains("abc"), "{why}");
        }
        for no in ["ftp://x", "not a url", "http://", "http://:4318"] {
            assert!(origin_of(no).is_err(), "{no}");
        }
    }

    #[test]
    fn a_credential_goes_over_tls_or_stays_on_this_machine() {
        let may = |endpoint: &str| {
            let (host, origin) = origin_of(endpoint).unwrap();
            may_carry_credentials(&host, &origin)
        };
        for yes in [
            "https://otel.example.com",
            "http://127.0.0.1:4318",
            "http://127.8.0.1:4318",
            "http://[::1]:4318",
            "http://LocalHost:4318",
        ] {
            assert!(may(yes), "{yes}");
        }
        for no in [
            "http://otel.example.com:4318",
            "http://10.0.0.1:4318",
            "http://127.0.0.1.example.com",
            "http://localhost.example.com",
            "http://0.0.0.0:4318",
        ] {
            assert!(!may(no), "{no}");
        }
    }

    #[test]
    fn an_off_period_is_kept_whoever_comes_next() {
        let place = |offset, boot_generation, off: &[(u64, u64)]| Place {
            offset,
            boot_generation,
            off: off.to_vec(),
        };
        // The next boot goes on where the last one was.
        assert_eq!(
            resume_from(Some(place(10, 4, &[])), 5, 30),
            place(10, 5, &[])
        );
        // A boot in between did not export: what came since stays.
        let after = resume_from(Some(place(10, 4, &[])), 6, 30);
        assert_eq!(after, place(30, 6, &[(10, 30)]));
        // ... for every later boot, and a second period is added to it.
        let next = resume_from(Some(after), 7, 35);
        assert_eq!(next, place(30, 7, &[(10, 30)]));
        let again = resume_from(Some(place(50, 7, &next.off)), 9, 60);
        assert_eq!(again, place(60, 9, &[(10, 30), (50, 60)]));
        // Periods with nothing exported between them are one.
        assert_eq!(
            resume_from(Some(again), 12, 80),
            place(80, 12, &[(10, 30), (50, 80)])
        );
        // Never exported, or not known (a file of an older Core has no
        // boot): nothing from before leaves.
        assert_eq!(resume_from(None, 3, 30), place(30, 3, &[(0, 30)]));
        let older: Place = serde_json::from_str(r#"{"offset": 12}"#).unwrap();
        assert_eq!(resume_from(Some(older), 3, 30), place(30, 3, &[(12, 30)]));
        // A first boot has nothing before it but what the log came with.
        assert_eq!(resume_from(None, 1, 0), place(0, 1, &[]));
        assert_eq!(resume_from(None, 1, 30), place(30, 1, &[(0, 30)]));
        // A place beyond the log was kept for another log.
        assert_eq!(
            resume_from(Some(place(90, 4, &[])), 5, 30),
            place(30, 5, &[(0, 30)])
        );
        // Its periods are offsets of that log: they say nothing of this one,
        // neither to withhold what is still to come nor to leave out a part
        // of what is there.
        for off in [&[(0, 90)][..], &[(20, 40)], &[(5, 10), (50, 90)]] {
            assert_eq!(
                resume_from(Some(place(90, 4, off)), 5, 30),
                place(30, 5, &[(0, 30)]),
                "{off:?}"
            );
        }
        assert_eq!(
            resume_from(Some(place(90, 4, &[(0, 90)])), 1, 0),
            place(0, 1, &[])
        );
        // Nor is a log that has not come as far as the boot that kept the
        // place the one it was kept for, however long it is.
        for generation in [1, 3, 4] {
            assert_eq!(
                resume_from(Some(place(10, 4, &[(0, 10)])), generation, 30),
                place(30, generation, &[(0, 30)])
            );
            assert_eq!(
                resume_from(Some(place(10, 4, &[])), generation, 30),
                place(30, generation, &[(0, 30)]),
                "what the other log had exported is not known of this one"
            );
        }
    }

    #[test]
    fn the_place_in_the_log_is_read_back_or_said_to_be_damaged() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_place(dir.path()), Ok(None));
        let place = resume_from(None, 3, 30);
        write_place(dir.path(), &place).unwrap();
        assert_eq!(read_place(dir.path()), Ok(Some(place.clone())));
        // A write that fails leaves the one before it.
        std::fs::create_dir(dir.path().join("otlp-cursor.json.tmp")).unwrap();
        assert!(write_place(dir.path(), &Place::default()).is_err());
        assert_eq!(read_place(dir.path()), Ok(Some(place)));
        std::fs::write(dir.path().join(PLACE_FILE), "").unwrap();
        assert!(read_place(dir.path()).is_err());
    }

    /// A log on the real store, with one session.
    struct Log {
        _dir: tempfile::TempDir,
        store: EventStore,
        session: SessionId,
    }

    const US: TenantId = TenantId::from_bytes([1; 16]);
    const THEM: TenantId = TenantId::from_bytes([2; 16]);

    impl Log {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let store = EventStore::open(dir.path()).unwrap();
            let mut log = Self {
                _dir: dir,
                store,
                session: SessionId::new(),
            };
            let created = SessionEvent::SessionCreated {
                tenant_id: US,
                user_id: modbit_domain::UserId::new(),
                space_id: modbit_domain::SpaceId::new(),
            };
            let at = (AggregateType::Session, *log.session.as_bytes());
            log.add(US, None, at, ("SessionCreated", &created));
            log
        }

        /// Append one event and say at which offset it is.
        fn add(
            &mut self,
            tenant: TenantId,
            task: impl Into<Option<TaskId>>,
            (aggregate_type, aggregate_id): (AggregateType, [u8; 16]),
            (name, event): (&str, &impl serde::Serialize),
        ) -> u64 {
            let payload = serde_json::to_value(event).unwrap();
            let stored = self
                .store
                .append(AppendRequest {
                    tenant_id: tenant,
                    session_id: self.session,
                    task_id: task.into(),
                    run_id: None,
                    turn_id: None,
                    step_id: None,
                    aggregate_type,
                    aggregate_id,
                    expected_sequence: None,
                    events: vec![NewEvent::new(name, payload, Actor::Core("test".into()))],
                })
                .unwrap();
            stored.last().unwrap().offset
        }

        fn add_task(&mut self, tenant: TenantId) -> (TaskId, u64) {
            let id = TaskId::new();
            let created = TaskEvent::TaskCreated {
                session_id: self.session,
                goal_text: "a task".into(),
                workspace_id: modbit_domain::WorkspaceId::new(),
                workspace_root: None,
                base_revision: None,
                execution_profile: "local_trusted".into(),
                policy_profile_id: None,
                origin: modbit_domain::task::TaskOrigin::Desktop,
            };
            let at = (AggregateType::Task, *id.as_bytes());
            let offset = self.add(tenant, id, at, ("TaskCreated", &created));
            (id, offset)
        }

        fn task(&self, id: TaskId) -> modbit_domain::task::Task {
            self.store.task(&id).unwrap().unwrap()
        }
    }

    /// Only a subagent, or only a review, recorded anything while export was
    /// off: the request it belongs to is withheld, with every other part of
    /// it, and no other request is.
    #[test]
    fn a_request_is_withheld_when_only_its_subagent_or_its_review_ran_while_off() {
        let mut log = Log::new();
        let (request, _) = log.add_task(US);
        let (subagent, subagent_at) = log.add_task(US);
        let (review, review_at) = log.add_task(US);
        let (other, other_at) = log.add_task(US);
        let root = AgentId::new();
        let node = AgentNode {
            agent_id: AgentId::new(),
            task_id: request,
            parent_agent_id: Some(root),
            root_agent_id: root,
            depth: 1,
            kind: AgentKind::Subagent,
            status: AgentStatus::Running,
            run_id: None,
            capsule_ref: None,
            binding: AgentBinding::default(),
            idempotency_key: "k1".into(),
            owns: vec![],
            child_task_id: Some(subagent),
        };
        let at = (AggregateType::Task, *request.as_bytes());
        let admitted = TaskEvent::AgentNodeCreated { node };
        log.add(US, request, at, ("AgentNodeCreated", &admitted));
        let run = RunId::new();
        let at = (AggregateType::Run, *run.as_bytes());
        let created = RunEvent::RunCreated {
            task_id: request,
            attempt: 1,
            owner_location: OwnerLocation::Local,
            kernel_lease_generation: 1,
            harness_digest: String::new(),
        };
        log.add(US, request, at, ("RunCreated", &created));
        let leg = RunEvent::ReviewLegActivated {
            plan_id: "p".into(),
            slot_id: "review".into(),
            activation: 1,
            endpoint: "openai".into(),
            model: "gpt-5-mini".into(),
            candidate_revision: 1,
            gate_ref: String::new(),
            env_id: String::new(),
            review_task_id: review,
            brief_ref: String::new(),
            reserved_minor: 0,
        };
        log.add(US, request, at, ("ReviewLegActivated", &leg));

        for (what, offset) in [("subagent", subagent_at), ("review", review_at)] {
            for part in [request, subagent, review] {
                let mut w = Withheld::new(US, vec![(offset - 1, offset)]);
                assert!(w.request(&log.store, part), "only its {what} ran then");
                assert!(!w.request(&log.store, other), "another request ({what})");
            }
        }
        let mut w = Withheld::new(US, vec![(other_at - 1, other_at)]);
        assert!(w.request(&log.store, other));
        assert!(!w.request(&log.store, request));
    }

    /// Whose a task is, is asked of the log once: the answer is needed for
    /// every open task at every scan, with the store held, and finding it
    /// walks the session's events up to the task's first.
    #[test]
    fn whose_a_task_is_is_not_looked_for_again() {
        let mut log = Log::new();
        let (mine, _) = log.add_task(US);
        let (theirs, _) = log.add_task(THEM);
        let (mine, theirs) = (log.task(mine), log.task(theirs));
        // A store without these events answers no to whoever asks it.
        let empty = Log::new();
        let mut ours = Ours::new(US);
        assert!(!ours.has(&empty.store, &theirs, 0));
        let tip = log.store.last_offset().unwrap();
        assert!(ours.has(&log.store, &mine, tip));
        assert!(ours.has(&empty.store, &mine, tip), "asked again");
        // No is not for good, as a task handed over can be worked here; only
        // what was recorded since is looked at.
        assert!(!ours.has(&log.store, &theirs, tip));
        let transition = TaskEvent::TaskCancelled;
        let at = (AggregateType::Task, *theirs.task_id.as_bytes());
        let now = log.add(US, theirs.task_id, at, ("TaskCancelled", &transition));
        let mut asked_since = Ours::new(US);
        assert!(!asked_since.has(&empty.store, &theirs, now));
        assert!(!asked_since.has(&log.store, &theirs, now), "walked again");
        assert!(ours.has(&log.store, &theirs, now));
    }

    #[test]
    fn a_run_over_its_bound_loses_leaves_before_what_others_hang_off() {
        let mut spans: Vec<Span> = ["tool_call", "turn", "model_request", "subagent", "turn"]
            .iter()
            .enumerate()
            .map(|(i, name)| Span {
                trace_id: [1; 16],
                span_id: [i as u8; 8],
                parent_span_id: None,
                name: format!("modbit.{name}"),
                start_ns: 0,
                end_ns: 0,
                attrs: vec![],
                ok: true,
            })
            .collect();
        assert_eq!(cut_to(&mut spans, 5), 0);
        assert_eq!(spans[0].name, "modbit.tool_call", "left as they were");
        assert_eq!(cut_to(&mut spans, 3), 2);
        let kept: Vec<&str> = spans.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(kept, ["modbit.turn", "modbit.turn", "modbit.subagent"]);
        const { assert!(MAX_SPANS_PER_RUN < QUEUE_SPANS) };
    }

    #[test]
    fn ids_are_deterministic_and_kind_separated() {
        assert_eq!(id8("run", "a"), id8("run", "a"));
        assert_ne!(id8("run", "a"), id8("turn", "a"));
        assert_ne!(id16("trace", "a"), id16("trace", "b"));
    }
}
