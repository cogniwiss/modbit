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
//! the same span ids).
//!
//! **Health.** The components a restart used to forget — provider
//! reachability, the terminal broker, the sandbox gateway, the indexes, the
//! exporter — are observed and persisted
//! (`modbit_observability::health`); `GetComponentHealth` reports the last
//! known state with its age and says whether this run has observed it yet.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use modbit_domain::{RunId, TaskId};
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
/// Spans one run may contribute (a runaway run cannot flood the queue). What
/// it has beyond them is counted as dropped.
const MAX_SPANS_PER_RUN: usize = QUEUE_SPANS;

/// How often the sender wakes.
fn export_interval() -> Duration {
    std::env::var("MODBIT_OTLP_INTERVAL_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| *v >= 50)
        .map_or(Duration::from_secs(5), Duration::from_millis)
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

/// A task's root: the task, or its parent request when it is a subagent.
fn root_of(store: &EventStore, task: TaskId) -> (TaskId, Option<TaskId>) {
    let Ok(Some(t)) = store.task(&task) else {
        return (task, None);
    };
    let mut parent_of: HashMap<TaskId, TaskId> = HashMap::new();
    for other in store.session_tasks(&t.session_id).unwrap_or_default() {
        for n in store.agent_nodes(&other.task_id).unwrap_or_default() {
            if n.kind != "SUBAGENT" {
                continue;
            }
            if let Some(child) = n.child_task_id
                && child != other.task_id
            {
                parent_of.insert(child, other.task_id);
            }
        }
    }
    let direct = parent_of.get(&task).copied();
    let mut root = task;
    let mut guard = 0;
    while let Some(p) = parent_of.get(&root) {
        root = *p;
        guard += 1;
        if guard > 8 {
            break;
        }
    }
    (root, direct)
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
    let Ok(all) = store.read_session(&t.session_id, 0, usize::MAX) else {
        return (vec![], 0);
    };
    // The record written with this run's end (the same append), so what is
    // exported is the durable record and not a later reading of the log. A
    // review task has none of its own (its cost is on the request it
    // reviews), nor has a run that recovery ended: those are derived.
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
        run_end = run_end.max(at);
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
                let child = text(&p["child_task_id"]).to_owned();
                if let Some(mut o) = subagent_open.remove(&child) {
                    let status = text(&p["status"]).to_owned();
                    o.attrs
                        .push(("modbit.subagent.status".into(), Attr::from(status.clone())));
                    // The child's rolled-up cost, from the accounting record
                    // its parent's own record sums: the envelope carries it
                    // (REQ-PX-220); a log written before it did is derived.
                    let cost = p["outcome"]["subtree_minor"].as_u64().or_else(|| {
                        let cid = TaskId::parse(&child).ok()?;
                        crate::accounting::derive(store, core.tenant_id, cid, None)
                            .map(|r| r.cost.subtree_minor)
                    });
                    if let Some(m) = cost {
                        o.attrs.push(("modbit.cost.minor".into(), Attr::from(m)));
                    }
                    spans.push(Span {
                        trace_id: facts.trace,
                        span_id: o.id,
                        parent_span_id: Some(o.parent),
                        name: "modbit.subagent".into(),
                        start_ns: ns(o.start_ms),
                        end_ns: ns(at),
                        attrs: o.attrs,
                        ok: status == "COMPLETED",
                    });
                }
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
    // A turn, tool call, model request or subagent still open when the run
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
    for (_, mut o) in subagent_open {
        o.attrs
            .push(("modbit.subagent.status".into(), Attr::from("OPEN")));
        spans.push(o.close(facts.trace, "modbit.subagent", ns(run_end), false));
    }
    // The run span always leaves; what a runaway run has beyond the bound is
    // cut before it, and counted.
    let cut = spans.len().saturating_sub(MAX_SPANS_PER_RUN - 1);
    spans.truncate(MAX_SPANS_PER_RUN - 1);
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
    (spans, cut as u64)
}

// -------------------------------------------------------------- the exporter

fn cursor_path(data_dir: &Path) -> PathBuf {
    data_dir.join("otlp-cursor.json")
}

fn read_cursor(data_dir: &Path) -> Option<u64> {
    let v: serde_json::Value =
        serde_json::from_slice(&std::fs::read(cursor_path(data_dir)).ok()?).ok()?;
    v["offset"].as_u64()
}

fn write_cursor(data_dir: &Path, offset: u64) {
    let tmp = cursor_path(data_dir).with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::json!({"offset": offset}).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, cursor_path(data_dir));
    }
}

/// Start observability: the health monitor always, the exporter when the
/// Core is configured to export.
pub(crate) fn spawn(core: Arc<Core>) {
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
    let interval = export_interval();
    let queue = ExportQueue::new(QUEUE_SPANS);
    *core
        .tools
        .telemetry
        .export
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(Active {
        queue: Arc::clone(&queue),
        origin: origin.clone(),
    });
    let mut cfg = OtlpConfig::new(export.endpoint.clone());
    cfg.interval = interval;
    cfg.resource = vec![(
        "modbit.core.boot_generation".into(),
        Attr::from(core.recovery().boot_generation),
    )];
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
        cfg,
        headers,
        redact,
    ));
    // The scanner: when a run ends, its spans are built and queued.
    let from_start = std::env::var("MODBIT_OTLP_FROM_START").is_ok_and(|v| v == "1");
    tokio::spawn(async move {
        // What the log held when this process began: the metrics of an
        // earlier process covered it.
        let booted_at = core.store.lock().await.last_offset().unwrap_or(0);
        let mut cursor = match read_cursor(&core.data_dir) {
            Some(c) => c,
            None if from_start => 0,
            None => booted_at,
        };
        let counted_before = if from_start { 0 } else { booted_at };
        let mut settled = cursor;
        write_cursor(&core.data_dir, settled);
        loop {
            tokio::time::sleep(Duration::from_millis(
                100.max(u64::try_from(interval.as_millis() / 4).unwrap_or(250)),
            ))
            .await;
            // Everything up to `cursor` has been queued; once none of it is
            // still held (it was sent, or its loss was counted) a restart may
            // go on from here.
            if cursor != settled && queue.stats().queue_depth == 0 {
                settled = cursor;
                write_cursor(&core.data_dir, settled);
            }
            let ended = {
                let store = core.store.lock().await;
                let batch = store.read_all_after(cursor, SCAN_LIMIT).unwrap_or_default();
                if let Some(last) = batch.last() {
                    cursor = last.offset;
                }
                for e in &batch {
                    if e.envelope.event_type == "RequestOutcomeRecorded"
                        && e.offset > counted_before
                    {
                        count_record(&core, &store, e, counted_before);
                    }
                }
                count_tasks(&core, &store);
                batch
                    .iter()
                    .filter(|e| {
                        matches!(
                            e.envelope.event_type.as_str(),
                            "RunCompleted" | "RunFailed" | "RunCancelled"
                        )
                    })
                    .filter_map(|e| Some((e.envelope.task_id?, e.envelope.run_id?)))
                    .collect::<Vec<_>>()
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
                .rfind(|p| p.offset <= counted_before)
                .and_then(|p| record_of(store, p))
                .map(|r| Totals::of(&r))
                .unwrap_or_default();
            (before, before)
        })
        .0 = Totals::of(&rec);
}

/// How many tasks run, wait to run, and wait for something else.
fn count_tasks(core: &Core, store: &EventStore) {
    use modbit_domain::task::{TaskState, WaitReason};
    let mut tasks = [0u64; 3];
    for t in store.open_tasks().unwrap_or_default() {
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
            vec![int(c.sum(|t| t.cost_minor))],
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
        .map(|a| a.queue.stats());
    if let Some(st) = export {
        let (state, detail) = if st.requests_failed > 0 && st.last_success_ms == 0 {
            (
                HealthState::Down,
                format!(
                    "{}: {} failed request(s)",
                    st.last_error, st.requests_failed
                ),
            )
        } else if !st.last_error.is_empty() {
            (HealthState::Degraded, st.last_error.clone())
        } else if st.requests_ok > 0 {
            (HealthState::Ok, format!("{} span(s) sent", st.spans_sent))
        } else {
            (HealthState::Unknown, "nothing exported yet".to_owned())
        };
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
    fn ids_are_deterministic_and_kind_separated() {
        assert_eq!(id8("run", "a"), id8("run", "a"));
        assert_ne!(id8("run", "a"), id8("turn", "a"));
        assert_ne!(id16("trace", "a"), id16("trace", "b"));
    }
}
