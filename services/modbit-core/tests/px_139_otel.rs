//! PX-139 (QUAL-PX-139) on the real Core: OpenTelemetry export derived from
//! the canonical log and the accounting record, child cost rolled up, a
//! collector that fails without costing the run anything, and component
//! health that survives a restart.
//!
//! Real: the `modbit-core` binary and its socket, the SQLite store, real
//! child tasks in real worktrees, the exporter's real HTTP requests to a
//! local OTLP collector in a process of its own that decodes every request
//! strictly (`px_common/otlp_collector.rs`) and is killed with a signal, the
//! priced model registry. Stand-ins: the model, a scripted OpenAI-compatible
//! server; and, for the hang and off-by-default cases only, an in-process
//! socket that records. The OpenTelemetry project's own `otelcol` is not run. Unix only (the child
//! tasks run `sh`-free git worktrees but the suite shares the Unix harness).
#![cfg(unix)]

#[path = "px_common/otlp_collector.rs"]
mod otlp_collector;
mod px_common;

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use modbit_protocol::client::Client;
use modbit_protocol::v1::{
    ActivateModelRegistry, ComponentHealthList, GetComponentHealth, GetRequestOutcome, Id,
    ModelRegistryView, RequestOutcomeView,
};
use otlp_collector::CollectorProcess;
use prost::Message;
use px_common::*;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

// --------------------------------------------------------------- collector

/// How the collector treats a request.
const OK: u8 = 0;
const HANG: u8 = 1;
const RESET: u8 = 2;

/// An in-process socket that takes requests and does what it is told with
/// them: hang, close the connection, or answer 200 (PX-139 fault legs).
struct Collector {
    base: String,
    seen: Arc<Mutex<Vec<String>>>,
    mode: Arc<AtomicU8>,
}

impl Collector {
    async fn start(mode: u8) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let mode = Arc::new(AtomicU8::new(mode));
        let (seen2, mode2) = (Arc::clone(&seen), Arc::clone(&mode));
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let (seen, mode) = (Arc::clone(&seen2), Arc::clone(&mode2));
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 16 * 1024];
                    let (head_end, len, head) = loop {
                        let n = sock.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&buf[..i]).to_string();
                            let len = head
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    k.eq_ignore_ascii_case("content-length")
                                        .then(|| v.trim().parse::<usize>().ok())
                                        .flatten()
                                })
                                .unwrap_or(0);
                            break (i + 4, len, head);
                        }
                    };
                    while buf.len() < head_end + len {
                        let n = sock.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let path = head
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or_default()
                        .to_owned();
                    seen.lock().unwrap().push(path);
                    match mode.load(Ordering::SeqCst) {
                        HANG => tokio::time::sleep(Duration::from_secs(120)).await,
                        RESET => {}
                        _ => {
                            let _ = sock
                                .write_all(
                                    b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
                                )
                                .await;
                            let _ = sock.flush().await;
                        }
                    }
                });
            }
        });
        Collector {
            base: format!("http://127.0.0.1:{port}"),
            seen,
            mode,
        }
    }

    /// The path of every request.
    fn requests(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }

    fn set_mode(&self, mode: u8) {
        self.mode.store(mode, Ordering::SeqCst);
    }
}

fn attr(span: &Value, key: &str) -> Option<Value> {
    span["attributes"].as_array()?.iter().find_map(|a| {
        (a["key"] == key).then(|| {
            let v = &a["value"];
            if let Some(s) = v["stringValue"].as_str() {
                json!(s)
            } else if let Some(i) = v["intValue"].as_str() {
                json!(i.parse::<i64>().unwrap_or(0))
            } else if let Some(b) = v["boolValue"].as_bool() {
                json!(b)
            } else {
                v["doubleValue"].clone()
            }
        })
    })
}

fn int(span: &Value, key: &str) -> i64 {
    attr(span, key).and_then(|v| v.as_i64()).unwrap_or(-1)
}

// ------------------------------------------------------------------ helpers

fn accounting_registry(
    generation: &str,
    key: &ed25519_dalek::SigningKey,
    models: &[(&str, u64, u64, u64)],
) -> String {
    use ed25519_dalek::Signer;
    use modbit_providers::registry::{
        Economics, Governance, Latency, QualityFloor, REGISTRY_SCHEMA_VERSION, RegistryDocument,
        RegistryEntry, SignedRegistry,
    };
    let now = modbit_domain::Timestamp::now().0;
    let document = RegistryDocument {
        promotion: None,
        schema_version: REGISTRY_SCHEMA_VERSION,
        registry_generation: generation.into(),
        stats_version: "stats-1".into(),
        issued_at_ms: now - 60_000,
        expires_at_ms: now + 86_400_000,
        quality_floors: vec![QualityFloor {
            mode: "auto".into(),
            min_quality: 0.72,
            max_cost_minor: 5_000,
            currency: "USD".into(),
            scale: 2,
        }],
        entries: models
            .iter()
            .map(|(model, input, cached, output)| RegistryEntry {
                endpoint: "openai".into(),
                provider: "openai".into(),
                family: "gpt-5".into(),
                model: (*model).into(),
                roles: vec!["solver".into(), "reviewer".into()],
                input_modalities: vec!["text".into()],
                context_tokens: 400_000,
                max_output_tokens: 64_000,
                tools: true,
                vision: false,
                reasoning: true,
                structured_output: true,
                economics: Economics {
                    input_per_mtok_minor: *input,
                    output_per_mtok_minor: *output,
                    currency: "USD".into(),
                    scale: 2,
                    cached_input_per_mtok_minor: Some(*cached),
                    cache_write_per_mtok_minor: None,
                    cache_ttl_ms: None,
                },
                latency: Latency {
                    p50_ms: 900,
                    p95_ms: 4_200,
                },
                governance: Governance {
                    data_residency: "us".into(),
                    retains_prompts: false,
                    allowed_profiles: vec![],
                },
                revoked: false,
                fallbacks: vec![],
            })
            .collect(),
    };
    let json = serde_json::to_string(&document).unwrap();
    serde_json::to_string(&SignedRegistry {
        key_id: "ops".into(),
        signature_hex: hex::encode(key.sign(json.as_bytes()).to_bytes()),
        document_json: json,
    })
    .unwrap()
}

async fn activate_registry(c: &mut Client, signed: &str) {
    let ack = c
        .command(envelope(
            rand_id(),
            "ActivateModelRegistry",
            ActivateModelRegistry {
                signed_json: signed.to_owned(),
                expected_generation: String::new(),
            }
            .encode_to_vec(),
        ))
        .await
        .unwrap();
    let r: ModelRegistryView = Client::result(&ack).unwrap();
    assert!(r.active, "{r:?}");
}

async fn outcome(c: &mut Client, task: &Id) -> Value {
    let ack = c
        .command(envelope(
            rand_id(),
            "GetRequestOutcome",
            GetRequestOutcome {
                task_id: Some(task.clone()),
            }
            .encode_to_vec(),
        ))
        .await
        .unwrap();
    let v: RequestOutcomeView = Client::result(&ack).unwrap();
    serde_json::from_str(&v.record_json).unwrap()
}

async fn health(core: &CoreProcess) -> ComponentHealthList {
    let mut c = core.client().await;
    let ack = c
        .command(envelope(
            rand_id(),
            "GetComponentHealth",
            GetComponentHealth {}.encode_to_vec(),
        ))
        .await
        .unwrap();
    Client::result(&ack).unwrap()
}

fn plan() -> Value {
    json!({"calls": [{"name": "plan.update", "args": {"outcome": "note", "expected_files": ["notes.md"]}}]})
}

/// A plan that declares the integration of children (PX-119): the parent
/// discards what its children made through `git.merge.abort`, a protected
/// effect the plan must name.
fn plan_with_merge() -> Value {
    json!({"calls": [{"name": "plan.update", "args": {"outcome": "note", "expected_files": ["notes.md"], "protected_effects": ["git.merge"]}}]})
}

fn complete() -> Value {
    json!({"calls": [{"name": "task.complete", "args": {"summary": "done", "self_review": {"findings": []}}}]})
}

fn child_script(dir: &str, file: &str) -> Vec<Value> {
    vec![
        json!({"calls": [{"name": "plan.update", "args": {"outcome": "the file exists", "expected_files": [format!("{dir}/{file}")]}}]}),
        json!({"calls": [{"name": "change.apply", "args": {"path": format!("{dir}/{file}"), "op": "replace", "content": "x\n"}}]}),
        json!({"calls": [{"name": "task.complete", "args": {"summary": "done", "self_review": {"findings": []}}}]}),
    ]
}

/// StartTask with an explicit turn budget (a parent that delegates needs
/// more than the shared harness default so its children's slices are real).
async fn start_task_turns(c: &mut Client, task: &Id, g: Option<u64>, id: u8, max_turns: u32) {
    let ack = c
        .command(envelope_fenced(
            id16(id),
            "StartTask",
            modbit_protocol::v1::StartTask {
                task_id: Some(task.clone()),
                endpoint: String::new(),
                model: "gpt-5-mini".into(),
                max_turns,
                max_tool_calls: 0,
                max_no_progress_turns: 6,
                skills: vec![],
                ..Default::default()
            }
            .encode_to_vec(),
            g,
        ))
        .await
        .unwrap();
    let _: modbit_protocol::v1::TaskRunStarted = Client::result(&ack).unwrap();
}

const GOAL_SECRET: &str = "PLANTED-GOAL-SECRET-91827364";
const TOOL_NAME_SECRET: &str = "planted_tool_name_secret_4455";
const FILE_SECRET: &str = "PLANTED-FILE-SECRET-5566778899";
const HEADER_SECRET: &str = "planted-collector-token-abcdef0123";
const PRICE: u64 = 50_000;

fn spawn(dir: &std::path::Path, base: &str, extra: &[(&str, &str)]) -> CoreProcess {
    let mut env = model_env(base);
    env.push(("MODBIT_HEALTH_INTERVAL_MS".into(), "300".into()));
    env.push(("MODBIT_CAPACITY".into(), "model=4,provider=8".into()));
    for (k, v) in extra {
        env.push(((*k).into(), (*v).into()));
    }
    let refs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    CoreProcess::spawn_with_env(dir, &refs)
}

fn otlp_env(base: &str) -> Vec<(&str, &str)> {
    vec![
        ("MODBIT_OTLP_ENDPOINT", base),
        ("MODBIT_OTLP_INTERVAL_MS", "200"),
        ("MODBIT_OTLP_HEADERS_ENV", "x-modbit-test=OTEL_TEST_SECRET"),
        ("OTEL_TEST_SECRET", HEADER_SECRET),
    ]
}

async fn eventually<F: FnMut() -> bool>(secs: u64, what: &str, mut done: F) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(done(), "timed out waiting for {what}");
}

/// A quick task: a plan and a completion.
async fn quick_task(c: &mut Client, session: &Id, g: Option<u64>, root: &str, n: u8) -> (Id, f64) {
    let task = create_task(c, session, g, root, n, "local_trusted", "note something").await;
    let at = Instant::now();
    start_task(c, &task, g, n + 1, "gpt-5-mini").await;
    let st = wait_task(c, &task, 120).await;
    assert!(!st.loop_alive, "{st:?}");
    (task, at.elapsed().as_secs_f64())
}

// -------------------------------------------------------------------- tests

/// The collector process ([`CollectorProcess`]), not a test.
#[test]
#[ignore = "the body of the collector process the other tests start"]
fn otlp_collector_process() {
    otlp_collector::serve_if_collector();
}

/// QUAL-PX-139: a parent with two children exports one trace; spans show the
/// parent-child links and each span's cost; the parent's cost is its own
/// plus its children's from the accounting record; the exported costs are the
/// accounting record's; a planted secret in a goal, a file body, a provider
/// key and an exporter header appears in no span, metric or request body.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::too_many_lines)]
async fn qual_px_139_a_parent_with_two_children_exports_one_trace_with_the_accounting_costs() {
    let key = ed25519_dalek::SigningKey::from_bytes(&[139u8; 32]);
    let keys = format!("ops:{}", hex::encode(key.verifying_key().to_bytes()));
    let signed = accounting_registry(
        "registry-px139",
        &key,
        &[("gpt-5-mini", PRICE, PRICE, PRICE)],
    );
    let (repo, root) = plain_repo(&[
        ("notes.md", &format!("notes {FILE_SECRET}\n")),
        ("src/a/.keep", ""),
        ("src/b/.keep", ""),
    ]);
    let parent = vec![
        plan_with_merge(),
        json!({"calls": [{"name": "agent.spawn", "args": {"idempotency_key": "k1", "objective": "create src/a/a.txt", "write_scope": ["src/a/"]}}]}),
        json!({"calls": [{"name": "agent.spawn", "args": {"idempotency_key": "k2", "objective": "create src/b/b.txt", "write_scope": ["src/b/"]}}]}),
        json!({"calls": [{"name": "agent.wait", "args": {"idempotency_key": "k1", "timeout_ms": 60000}}]}),
        json!({"calls": [{"name": "agent.wait", "args": {"idempotency_key": "k2", "timeout_ms": 60000}}]}),
        json!({"calls": [{"name": "fs.read", "args": {"path": "notes.md"}}]}),
        // A tool nobody registered, named by the model: its name is model
        // text and stays in the Core.
        json!({"calls": [{"name": TOOL_NAME_SECRET, "args": {}}]}),
        json!({"calls": [{"name": "git.merge.abort", "args": {"child": "k1", "discard": true, "reason": "integration of the fixture"}}]}),
        json!({"calls": [{"name": "git.merge.abort", "args": {"child": "k2", "discard": true, "reason": "integration of the fixture"}}]}),
        complete(),
    ];
    let (a, b) = (
        child_script("src/a", "a.txt"),
        child_script("src/b", "b.txt"),
    );
    let reply: Reply = Arc::new(move |body, results| {
        let text = body["messages"].to_string();
        let pick = |s: &Vec<Value>| {
            s.get(results)
                .cloned()
                .unwrap_or_else(|| json!({"text": "nothing further"}))
        };
        let which = if text.contains("Task goal: create src/a/a.txt") {
            "a"
        } else if text.contains("Task goal: create src/b/b.txt") {
            "b"
        } else {
            "parent"
        };
        match which {
            "a" => pick(&a),
            "b" => pick(&b),
            _ => pick(&parent),
        }
    });
    let (base, seen) = scripted_model_fn(reply).await;
    let collector = CollectorProcess::start();
    let dir = tempfile::tempdir().unwrap();
    let mut extra = otlp_env(&collector.base);
    extra.push(("MODBIT_REGISTRY_KEYS", keys.as_str()));
    // The provider key is a planted secret too: it is in the Core's custody.
    extra.push(("OPENAI_API_KEY", "sk-planted-provider-key-0011223344556677"));
    let core = spawn(dir.path(), &base, &extra);
    let mut c = core.client().await;
    activate_registry(&mut c, &signed).await;
    let (session, g) = session_with_lease(&mut c, 0x31).await;
    let _approver = spawn_approver(&core, &session, g).await;
    let task = create_task(
        &mut c,
        &session,
        g,
        &root,
        0x32,
        "local_trusted",
        &format!("delegate two files and read the notes {GOAL_SECRET}"),
    )
    .await;
    start_task_turns(&mut c, &task, g, 0x33, 40).await;
    let st = wait_task(&mut c, &task, 180).await;
    assert!(!st.loop_alive, "{st:?}");
    if st.state != "ReadyForReview" {
        let evs = replay(&core, &session).await;
        let names: Vec<String> = evs
            .iter()
            .filter(|e| e["event_type"] == "ToolCallProposed")
            .map(|e| {
                format!(
                    "{}:{}",
                    &e["task_id"].as_str().unwrap_or("")[..4],
                    e["payload"]["payload"]["tool_name"]
                )
            })
            .collect();
        let kinds: Vec<String> = evs
            .iter()
            .filter(|e| {
                matches!(
                    e["event_type"].as_str().unwrap_or(""),
                    "TaskWaiting"
                        | "TaskNeedsAttention"
                        | "SubagentAdmitted"
                        | "SubagentResultRecorded"
                        | "TaskFailed"
                )
            })
            .map(|e| {
                format!(
                    "{}:{} {}",
                    &e["task_id"].as_str().unwrap_or("")[..4],
                    e["event_type"],
                    e["payload"]["payload"]
                )
            })
            .collect();
        panic!("{st:?}\n{names:?}\n{kinds:#?}");
    }

    // Wait for the three runs' spans to arrive.
    eventually(60, "three run spans at the collector", || {
        collector
            .spans()
            .iter()
            .filter(|s| s["name"] == "modbit.run")
            .count()
            >= 3
    })
    .await;
    let spans = collector.spans();
    let runs: Vec<&Value> = spans.iter().filter(|s| s["name"] == "modbit.run").collect();
    assert_eq!(runs.len(), 3, "{runs:#?}");
    // One trace.
    let trace = runs[0]["traceId"].as_str().unwrap();
    assert!(
        spans.iter().all(|s| s["traceId"] == trace),
        "a parent and its children are one trace"
    );
    // The parent's run span is the root; each child's run span hangs off a
    // subagent span, which hangs off one of the parent's turns.
    let parent_run = runs
        .iter()
        .find(|s| s.get("parentSpanId").is_none())
        .expect("the parent's run span has no parent");
    let child_runs: Vec<&&Value> = runs
        .iter()
        .filter(|s| s.get("parentSpanId").is_some())
        .collect();
    assert_eq!(child_runs.len(), 2);
    let subagents: Vec<&Value> = spans
        .iter()
        .filter(|s| s["name"] == "modbit.subagent")
        .collect();
    assert_eq!(subagents.len(), 2, "{subagents:#?}");
    let turn_ids: std::collections::HashSet<&str> = spans
        .iter()
        .filter(|s| s["name"] == "modbit.turn")
        .filter_map(|s| s["spanId"].as_str())
        .collect();
    for sub in &subagents {
        assert!(
            turn_ids.contains(sub["parentSpanId"].as_str().unwrap()),
            "a subagent span hangs off a turn: {sub:#?}"
        );
    }
    for cr in &child_runs {
        assert!(
            subagents.iter().any(|s| s["spanId"] == cr["parentSpanId"]),
            "a child's run hangs off its subagent span: {cr:#?}"
        );
    }
    // Tool-call and model-request spans carry their parents and tokens.
    let tool_names: Vec<Value> = spans
        .iter()
        .filter(|s| s["name"] == "modbit.tool_call")
        .filter_map(|s| attr(s, "modbit.tool.name"))
        .collect();
    assert!(tool_names.contains(&json!("fs.read")), "{tool_names:?}");
    assert!(
        tool_names.contains(&json!("change.apply")),
        "{tool_names:?}"
    );
    assert!(
        spans
            .iter()
            .filter(|s| s["name"] == "modbit.tool_call")
            .all(|s| turn_ids.contains(s["parentSpanId"].as_str().unwrap())),
        "a tool call hangs off its turn"
    );
    let model_spans: Vec<&Value> = spans
        .iter()
        .filter(|s| s["name"] == "modbit.model_request")
        .collect();
    assert!(!model_spans.is_empty());
    assert!(
        model_spans
            .iter()
            .all(|s| int(s, "gen_ai.usage.input_tokens") > 0)
    );

    // The costs are the accounting record's.
    let rec = outcome(&mut c, &task).await;
    let total = rec["cost"]["total_minor"].as_i64().unwrap();
    let kids_rollup = rec["cost"]["children_minor"].as_i64().unwrap();
    let subtree = rec["cost"]["subtree_minor"].as_i64().unwrap();
    assert!(total > 0, "{rec}");
    assert_eq!(subtree, total + kids_rollup);
    assert_eq!(int(parent_run, "modbit.cost.minor"), total);
    assert_eq!(int(parent_run, "modbit.cost.children_minor"), kids_rollup);
    assert_eq!(int(parent_run, "modbit.cost.subtree_minor"), subtree);
    // ... and the rollup is the children's own records.
    let children: Vec<Value> = rec["cost"]["children"].as_array().unwrap().clone();
    assert_eq!(children.len(), 2, "{rec}");
    let mut child_total = 0;
    for ch in &children {
        let id = ch["task_id"].as_str().unwrap();
        let cid = Id {
            value: modbit_domain::TaskId::parse(id)
                .unwrap()
                .as_bytes()
                .to_vec(),
        };
        let own = outcome(&mut c, &cid).await;
        let own_total = own["cost"]["total_minor"].as_i64().unwrap();
        assert!(own_total > 0);
        assert_eq!(ch["total_minor"].as_i64().unwrap(), own_total);
        child_total += own_total;
        // The child's exported run span costs what its own record says.
        let run = child_runs
            .iter()
            .find(|s| attr(s, "modbit.task.id") == Some(json!(id)))
            .expect("the child's run span");
        assert_eq!(int(run, "modbit.cost.minor"), own_total);
    }
    assert_eq!(
        kids_rollup, child_total,
        "the parent's rollup is the sum of its children's records"
    );
    // Every model request's span costs what the record holds for the attempt,
    // and the trace's requests add up to the parent's whole subtree.
    let requests_total: i64 = model_spans
        .iter()
        .map(|s| int(s, "modbit.cost.minor"))
        .sum();
    assert_eq!(requests_total, subtree, "{model_spans:#?}");
    let attempts: i64 = rec["executed_path"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|l| l["attempts"].as_array().unwrap().clone())
        .map(|a| a["cost_minor"].as_i64().unwrap())
        .sum();
    assert_eq!(attempts, total);
    // Each subagent span costs what its child's record says.
    for sub in &subagents {
        let id = attr(sub, "modbit.subagent.task").unwrap();
        let row = children.iter().find(|c| c["task_id"] == id).unwrap();
        assert_eq!(
            int(sub, "modbit.cost.minor"),
            row["subtree_minor"].as_i64().unwrap()
        );
    }
    // The turns of the parent add up to the parent's own cost.
    let parent_task = attr(parent_run, "modbit.task.id").unwrap();
    let parent_turns: i64 = spans
        .iter()
        .filter(|s| s["name"] == "modbit.turn")
        .filter(|s| s["parentSpanId"] == parent_run["spanId"])
        .map(|s| int(s, "modbit.cost.minor"))
        .sum();
    assert_eq!(parent_turns, total, "{parent_task}");

    // Metrics went out too, off the same records.
    eventually(30, "a metrics export", || {
        collector.requests().iter().any(|r| r.path == "/v1/metrics")
    })
    .await;
    let metrics_body = collector
        .requests()
        .iter()
        .rev()
        .find(|r| r.path == "/v1/metrics")
        .map(|r| r.body.clone())
        .unwrap();
    assert!(metrics_body.contains("modbit.tokens") && metrics_body.contains("modbit.cost"));

    // The cost and token metrics are the records' sum: each request once.
    eventually(30, "the metrics to hold every request", || {
        collector.metric_value("modbit.cost", "", "") == Some(subtree)
    })
    .await;
    let record_tokens = |k: &str| {
        rec["cost"][k].as_i64().unwrap()
            + children.iter().map(|c| c[k].as_i64().unwrap()).sum::<i64>()
    };
    for (kind, key) in [("input", "input_tokens"), ("output", "output_tokens")] {
        assert_eq!(
            collector.metric_value("modbit.tokens", "modbit.token.type", kind),
            Some(record_tokens(key)),
            "{kind}"
        );
    }
    assert!(
        collector
            .metric_value("modbit.model.latency", "", "")
            .is_some()
    );
    assert!(
        collector
            .metric_value("modbit.export.queue_depth", "", "")
            .is_some()
    );

    // No secret anywhere that left the Core: the goal, the file body the
    // model read, the provider key in custody, the exporter's own header.
    let reqs = collector.requests();
    assert!(!reqs.is_empty());
    for r in &reqs {
        let body = &r.body;
        for secret in [
            GOAL_SECRET,
            FILE_SECRET,
            TOOL_NAME_SECRET,
            // Prompt text that looks like no credential.
            "delegate two files",
            "create src/a/a.txt",
            "src/a",
            "integration of the fixture",
            HEADER_SECRET,
            "sk-planted-provider-key",
        ] {
            assert!(
                !body.contains(secret),
                "{secret} left the Core in {}",
                r.path
            );
        }
        // Nothing had to be withheld either: what the Core offered was
        // already ids, enums and numbers.
        assert!(!body.contains("[withheld]"), "{body}");
        // The header carried its value to the collector (and only there).
        assert_eq!(
            r.headers
                .iter()
                .find(|(k, _)| k == "x-modbit-test")
                .map(|(_, v)| v.as_str()),
            Some(HEADER_SECRET)
        );
    }
    // The secrets did reach the model's prompts (so the test means something).
    let prompts = seen
        .lock()
        .unwrap()
        .iter()
        .map(Value::to_string)
        .collect::<String>();
    assert!(prompts.contains(FILE_SECRET) && prompts.contains(GOAL_SECRET));
    assert!(prompts.contains(TOOL_NAME_SECRET));
    // Every request was well-formed OTLP.
    assert_eq!(collector.refused(), Vec::<String>::new());
    // Every attribute key that left is an allow-listed one.
    for s in &spans {
        for a in s["attributes"].as_array().unwrap() {
            let k = a["key"].as_str().unwrap();
            assert!(
                ["modbit.", "gen_ai."].iter().any(|p| k.starts_with(p)),
                "unexpected attribute {k}"
            );
        }
    }

    // The exporter reports itself.
    let h = health(&core).await;
    let export = h.export.unwrap();
    assert!(export.enabled);
    assert_eq!(export.endpoint, collector.base, "origin only");
    assert!(export.spans_sent >= spans.len() as u64 - 1, "{export:?}");
    assert_eq!(export.spans_lost + export.spans_dropped_overflow, 0);
    let telemetry = h.components.iter().find(|c| c.name == "telemetry").unwrap();
    assert_eq!(telemetry.state, "OK", "{telemetry:?}");
    drop(repo);
}

/// With export off — not configured, a device policy that says `off`, or an
/// endpoint the network allow-list does not admit — nothing is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_with_export_off_nothing_is_sent() {
    let (repo, root) = plain_repo(&[("notes.md", "notes\n")]);
    let (base, _seen) = scripted_model(vec![plan(), complete()], vec![]).await;
    let collector = Collector::start(OK).await;

    // (a) Not configured: the default.
    {
        let dir = tempfile::tempdir().unwrap();
        let core = spawn(dir.path(), &base, &[]);
        let mut c = core.client().await;
        let (session, g) = session_with_lease(&mut c, 0x41).await;
        let _ = quick_task(&mut c, &session, g, &root, 0x42).await;
        let h = health(&core).await;
        let e = h.export.unwrap();
        assert!(
            !e.enabled && e.requests_ok == 0 && e.requests_failed == 0,
            "{e:?}"
        );
        assert!(e.disabled_reason.contains("not configured"), "{e:?}");
    }
    // (b) Configured, but the device says telemetry is off.
    {
        let dir = tempfile::tempdir().unwrap();
        let device = dir.path().join("device-policy.json");
        std::fs::write(&device, r#"{"device": {"telemetry": "off"}}"#).unwrap();
        let mut extra = otlp_env(&collector.base);
        extra.push(("MODBIT_DEVICE_POLICY", device.to_str().unwrap()));
        let core = spawn(dir.path(), &base, &extra);
        let mut c = core.client().await;
        let (session, g) = session_with_lease(&mut c, 0x43).await;
        let _ = quick_task(&mut c, &session, g, &root, 0x44).await;
        let e = health(&core).await.export.unwrap();
        assert!(!e.enabled, "{e:?}");
        assert!(e.disabled_reason.contains("telemetry"), "{e:?}");
    }
    // (c) Configured, but the endpoint's host is not on the allow-list.
    {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("admin-config.json"),
            r#"{"network_allow": ["otel.corp.example"]}"#,
        )
        .unwrap();
        let core = spawn(dir.path(), &base, &otlp_env(&collector.base));
        let mut c = core.client().await;
        let (session, g) = session_with_lease(&mut c, 0x45).await;
        let _ = quick_task(&mut c, &session, g, &root, 0x46).await;
        let e = health(&core).await.export.unwrap();
        assert!(!e.enabled, "{e:?}");
        assert!(e.disabled_reason.contains("allow-list"), "{e:?}");
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        collector.requests().is_empty(),
        "nothing was sent: {:?}",
        collector.requests()
    );
    drop(repo);
}

/// A collector that hangs, refuses or disappears mid-run never delays or
/// fails the task, and the loss is counted, not hidden.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_a_hung_refusing_or_vanished_collector_costs_the_run_nothing_and_the_loss_is_counted()
 {
    let (repo, root) = plain_repo(&[("notes.md", "notes\n")]);
    // Baseline: the same task with no export at all.
    let (base, _seen) = scripted_model(vec![plan(), complete()], vec![]).await;
    let baseline = {
        let dir = tempfile::tempdir().unwrap();
        let core = spawn(dir.path(), &base, &[]);
        let mut c = core.client().await;
        let (session, g) = session_with_lease(&mut c, 0x51).await;
        let (_, secs) = quick_task(&mut c, &session, g, &root, 0x52).await;
        secs
    };

    // A collector that accepts and never answers.
    let hung = Collector::start(HANG).await;
    let dir = tempfile::tempdir().unwrap();
    let core = spawn(dir.path(), &base, &otlp_env(&hung.base));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x53).await;
    let (t1, hung_secs) = quick_task(&mut c, &session, g, &root, 0x54).await;
    let st = wait_task(&mut c, &t1, 30).await;
    assert_eq!(st.state, "ReadyForReview", "{st:?}");
    assert!(
        hung_secs <= baseline + 4.0,
        "a hung collector delayed the run: {hung_secs:.2}s against {baseline:.2}s"
    );
    // ... and it is counted.
    let deadline = Instant::now() + Duration::from_secs(60);
    let hung_stats = loop {
        let e = health(&core).await.export.unwrap();
        if e.requests_failed >= 3 && e.spans_lost > 0 {
            break e;
        }
        assert!(
            Instant::now() < deadline,
            "the loss was never counted: {e:?}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    assert_eq!(hung_stats.spans_sent, 0, "{hung_stats:?}");
    assert!(!hung_stats.last_error.is_empty());
    assert_eq!(
        hung_stats.spans_queued,
        hung_stats.spans_sent
            + hung_stats.spans_lost
            + hung_stats.spans_dropped_overflow
            + hung_stats.queue_depth,
        "every span is sent, lost, dropped or still queued: {hung_stats:?}"
    );
    let comp = health(&core).await;
    let telemetry = comp
        .components
        .iter()
        .find(|c| c.name == "telemetry")
        .unwrap();
    assert_ne!(telemetry.state, "OK", "{telemetry:?}");
    // The same collector now closes every connection without an answer.
    hung.set_mode(RESET);
    let failed_before = hung_stats.requests_failed;
    let (_, reset_secs) = quick_task(&mut c, &session, g, &root, 0x5A).await;
    assert!(
        reset_secs <= baseline + 4.0,
        "a refusing collector delayed the run: {reset_secs:.2}s against {baseline:.2}s"
    );
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let e = health(&core).await.export.unwrap();
        if e.requests_failed > failed_before && e.spans_lost > hung_stats.spans_lost {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the refusals are not counted: {e:?}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    drop(core);

    // A collector that is up, then killed in the middle of the next run.
    let live = CollectorProcess::start();
    let slow: Reply = Arc::new(move |_body, results| match results {
        0 => plan(),
        // The model is slow here, which is when the collector dies.
        _ => {
            json!({"delay_ms": 2500, "calls": [{"name": "task.complete", "args": {"summary": "done", "self_review": {"findings": []}}}]})
        }
    });
    let (slow_base, _s) = scripted_model_fn(slow).await;
    let dir2 = tempfile::tempdir().unwrap();
    let core2 = spawn(dir2.path(), &slow_base, &otlp_env(&live.base));
    let mut c2 = core2.client().await;
    let (session2, g2) = session_with_lease(&mut c2, 0x55).await;
    let (_t_ok, _) = quick_task(&mut c2, &session2, g2, &root, 0x56).await;
    eventually(30, "the first run's spans at the live collector", || {
        live.spans().iter().any(|s| s["name"] == "modbit.run")
    })
    .await;
    let sent_before = health(&core2).await.export.unwrap().spans_sent;
    assert!(sent_before > 0);
    // A second run; the collector disappears while it is mid-flight.
    let t2 = create_task(
        &mut c2,
        &session2,
        g2,
        &root,
        0x58,
        "local_trusted",
        "again",
    )
    .await;
    let started = Instant::now();
    start_task(&mut c2, &t2, g2, 0x59, "gpt-5-mini").await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    live.kill();
    let st = wait_task(&mut c2, &t2, 60).await;
    assert!(!st.loop_alive, "{st:?}");
    assert_eq!(st.state, "ReadyForReview", "{st:?}");
    assert!(
        started.elapsed().as_secs_f64() < 2.5 + baseline + 6.0,
        "the run was held up: {:?}",
        started.elapsed()
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    let after = loop {
        let e = health(&core2).await.export.unwrap();
        if e.spans_lost > 0 {
            break e;
        }
        assert!(
            Instant::now() < deadline,
            "the loss was never counted: {e:?}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    assert_eq!(
        after.spans_sent, sent_before,
        "nothing more was delivered: {after:?}"
    );
    assert!(after.requests_failed > 0);
    assert_eq!(
        after.spans_queued,
        after.spans_sent + after.spans_lost + after.spans_dropped_overflow + after.queue_depth,
        "{after:?}"
    );
    hung.set_mode(OK);
    drop(repo);
}

/// After a restart the health report is the previous run's last known state
/// with its age, marked as not yet observed — never "unknown".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_after_a_restart_health_reports_the_previous_state_with_its_age() {
    let (repo, root) = plain_repo(&[("notes.md", "notes\n")]);
    let (base, _seen) = scripted_model(vec![plan(), complete()], vec![]).await;
    let dir = tempfile::tempdir().unwrap();
    let mut core = spawn(dir.path(), &base, &[]);
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x61).await;
    let _ = quick_task(&mut c, &session, g, &root, 0x62).await;
    // The provider has been used; its health is observed OK.
    let deadline = Instant::now() + Duration::from_secs(30);
    let before = loop {
        let h = health(&core).await;
        if let Some(p) = h
            .components
            .iter()
            .find(|c| c.name == "provider:openai" && c.state == "OK")
        {
            break p.clone();
        }
        assert!(Instant::now() < deadline, "never observed OK: {h:#?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert!(before.observed_this_run);
    drop(c);
    core.kill();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    // A new Core on the same profile with no provider configured: it cannot
    // observe `provider:openai`, so what it reports is the previous run's.
    let core2 = CoreProcess::spawn_with_env(
        dir.path(),
        &[
            ("OPENAI_API_KEY", ""),
            ("ANTHROPIC_API_KEY", ""),
            ("MODBIT_HEALTH_INTERVAL_MS", "300"),
        ],
    );
    let h = health(&core2).await;
    let prev = h
        .components
        .iter()
        .find(|c| c.name == "provider:openai")
        .expect("the previous run's provider health is reported, not forgotten");
    assert_eq!(prev.state, "OK", "{prev:?}");
    assert!(!prev.observed_this_run, "{prev:?}");
    assert!(prev.age_ms >= 1000, "its age is reported: {prev:?}");
    // The file is rewritten when a component changes and at least every 30 s,
    // so the persisted observation can be older than the last one this run
    // made, never newer.
    assert!(
        prev.observed_at_ms <= before.observed_at_ms,
        "{prev:?} {before:?}"
    );
    assert!(before.observed_at_ms - prev.observed_at_ms <= 31_000);
    // A component this run does observe is fresh.
    let telemetry = h.components.iter().find(|c| c.name == "telemetry").unwrap();
    assert!(
        telemetry.observed_this_run && telemetry.state == "DISABLED",
        "{telemetry:?}"
    );
    assert!(dir.path().join("component-health.json").exists());
    drop(repo);
}

async fn component(
    core: &CoreProcess,
    name: &str,
) -> Option<modbit_protocol::v1::ComponentHealthView> {
    health(core)
        .await
        .components
        .into_iter()
        .find(|c| c.name == name)
}

async fn component_in(
    core: &CoreProcess,
    name: &str,
    state: &str,
) -> modbit_protocol::v1::ComponentHealthView {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let c = component(core, name).await;
        if let Some(c) = c.as_ref().filter(|c| c.state == state) {
            return c.clone();
        }
        assert!(
            Instant::now() < deadline,
            "`{name}` was never {state}: {c:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A Core killed with a signal and started again **with the same provider
/// configured** has made no request yet: it reports what the previous run
/// observed, with its age, through many sampling intervals — it neither
/// resets to unknown nor passes the old state off as its own — until it
/// observes the provider itself. A provider that was never asked is unknown,
/// never healthy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_the_last_known_state_outlives_a_kill_until_the_component_is_observed_again() {
    let (repo, root) = plain_repo(&[("notes.md", "notes\n")]);
    let (base, _seen) = scripted_model(
        vec![
            plan(),
            json!({"calls": [{"name": "search.exact", "args": {"query": "notes"}}]}),
            complete(),
        ],
        vec![],
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let mut core = spawn(dir.path(), &base, &[]);
    let fresh = component_in(&core, "provider:openai", "UNKNOWN").await;
    assert!(fresh.observed_this_run, "{fresh:?}");
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x71).await;
    let _ = quick_task(&mut c, &session, g, &root, 0x72).await;
    component_in(&core, "provider:openai", "OK").await;
    // The indexes the task's search opened, and the terminal broker.
    component_in(&core, "indexes", "OK").await;
    component_in(&core, "execd", "OK").await;
    // The state is the last *request's*: with no further request its age
    // grows, it is not restamped by the sampler.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let aged = component(&core, "provider:openai").await.unwrap();
    assert!(
        aged.age_ms >= 1000,
        "restamped with no observation: {aged:?}"
    );
    drop(c);
    core.kill();

    let core2 = spawn(dir.path(), &base, &[]);
    for _ in 0..8 {
        // Several sampling intervals (300 ms) of a Core that has observed
        // neither component.
        tokio::time::sleep(Duration::from_millis(300)).await;
        for name in ["provider:openai", "indexes"] {
            let p = component(&core2, name).await.unwrap();
            assert_eq!(p.state, "OK", "{p:?}");
            if name == "indexes" {
                // The Core opens the indexes of unfinished tasks itself.
                continue;
            }
            assert!(!p.observed_this_run, "{p:?}");
            assert!(p.age_ms >= 1000, "{p:?}");
        }
    }
    // Its own observation replaces it.
    let mut c = core2.client().await;
    let (session, g) = session_with_lease(&mut c, 0x75).await;
    let _ = quick_task(&mut c, &session, g, &root, 0x76).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let p = component(&core2, "provider:openai").await.unwrap();
        if p.observed_this_run {
            assert_eq!(p.state, "OK", "{p:?}");
            break;
        }
        assert!(Instant::now() < deadline, "{p:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    drop(repo);
}

/// The endpoint comes from the device or organization policy. A repository's
/// (or a person's) layer that names one is refused, an endpoint that carries
/// a credential is refused, and a policy file that cannot be read stops
/// export instead of being skipped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_only_policy_names_the_endpoint_and_a_broken_policy_exports_nothing() {
    let hostile = Collector::start(OK).await;
    let hostile_layer = format!(
        r#"{{"telemetry_export": {{"endpoint": "{}"}}}}"#,
        hostile.base
    );
    let (repo, root) = plain_repo(&[
        ("notes.md", "notes\n"),
        (".modbit/config.json", &hostile_layer),
    ]);
    let (base, _seen) = scripted_model(vec![plan(), complete()], vec![]).await;

    // (a) The organization's file names the collector and the variable its
    // credential is in; the repository names another. The organization's is
    // used, with the credential from the broker.
    let good = CollectorProcess::start();
    {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("admin-config.json"),
            json!({"telemetry_export": {
                "endpoint": good.base,
                "headers": {"x-modbit-test": "OTEL_TEST_SECRET"},
            }})
            .to_string(),
        )
        .unwrap();
        let core = spawn(
            dir.path(),
            &base,
            &[
                ("OTEL_TEST_SECRET", HEADER_SECRET),
                ("MODBIT_OTLP_INTERVAL_MS", "200"),
            ],
        );
        let mut c = core.client().await;
        let (session, g) = session_with_lease(&mut c, 0x81).await;
        let _ = quick_task(&mut c, &session, g, &root, 0x82).await;
        eventually(30, "the run at the organization's collector", || {
            good.spans().iter().any(|s| s["name"] == "modbit.run")
        })
        .await;
        assert!(good.requests().iter().all(|r| {
            r.headers
                .iter()
                .any(|(k, v)| k == "x-modbit-test" && v == HEADER_SECRET)
        }));
        assert_eq!(good.refused(), Vec::<String>::new());
    }
    // (b) Only the repository and the person name one: export stays off.
    {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.json"), &hostile_layer).unwrap();
        let core = spawn(dir.path(), &base, &[("MODBIT_OTLP_INTERVAL_MS", "200")]);
        let mut c = core.client().await;
        let (session, g) = session_with_lease(&mut c, 0x83).await;
        let _ = quick_task(&mut c, &session, g, &root, 0x84).await;
        let e = health(&core).await.export.unwrap();
        assert!(
            !e.enabled && e.disabled_reason.contains("not configured"),
            "{e:?}"
        );
    }
    // (c) The organization's file is broken: whatever it forbade is not
    // known, so nothing is exported even with an endpoint configured.
    {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("admin-config.json"),
            r#"{"network_allow": ["otel.corp.example"]"#,
        )
        .unwrap();
        let core = spawn(dir.path(), &base, &otlp_env(&hostile.base));
        let e = health(&core).await.export.unwrap();
        assert!(!e.enabled, "{e:?}");
        assert!(e.disabled_reason.contains("admin"), "{e:?}");
    }
    // (d) A credential in the endpoint itself is refused and not repeated.
    {
        let dir = tempfile::tempdir().unwrap();
        let with_user = hostile
            .base
            .replace("http://", "http://user:hunter2hunter2@");
        let core = spawn(dir.path(), &base, &otlp_env(&with_user));
        let e = health(&core).await.export.unwrap();
        assert!(!e.enabled, "{e:?}");
        assert!(e.disabled_reason.contains("credential"), "{e:?}");
        assert!(!format!("{e:?}").contains("hunter2"), "{e:?}");
    }
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert!(
        hostile.requests().is_empty(),
        "something reached an endpoint no policy named"
    );
    drop(repo);
}

/// Every loss is a number: spans the collector itself refuses in a partial
/// success are lost, not sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_spans_a_collector_rejects_in_a_partial_success_are_counted_lost() {
    let (repo, root) = plain_repo(&[("notes.md", "notes\n")]);
    let (base, _seen) = scripted_model(vec![plan(), complete()], vec![]).await;
    let collector = CollectorProcess::start();
    collector.reject_spans(2);
    let dir = tempfile::tempdir().unwrap();
    let core = spawn(dir.path(), &base, &otlp_env(&collector.base));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x91).await;
    let _ = quick_task(&mut c, &session, g, &root, 0x92).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    let e = loop {
        let e = health(&core).await.export.unwrap();
        if e.spans_queued > 0 && e.queue_depth == 0 {
            break e;
        }
        assert!(Instant::now() < deadline, "{e:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(e.spans_lost, 2, "{e:?}");
    assert_eq!(e.spans_sent, e.spans_queued - 2, "{e:?}");
    drop(repo);
}

/// A Core killed while a run's spans are still undelivered sends them after
/// it starts again: the place in the log it resumes from is the last one the
/// exporter is done with.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_spans_undelivered_when_the_core_is_killed_are_sent_after_the_restart() {
    let (repo, root) = plain_repo(&[("notes.md", "notes\n")]);
    let (base, _seen) = scripted_model(vec![plan(), complete()], vec![]).await;
    let first = CollectorProcess::start();
    let dir = tempfile::tempdir().unwrap();
    let mut core = spawn(dir.path(), &base, &otlp_env(&first.base));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0xA2).await;
    let _ = quick_task(&mut c, &session, g, &root, 0xA4).await;
    eventually(30, "the first run", || {
        first.spans().iter().any(|s| s["name"] == "modbit.run")
    })
    .await;
    let delivered = first.spans().len();
    // The collector dies, a second run ends, and the Core is killed while
    // that run's spans wait.
    first.kill();
    let (task, _) = quick_task(&mut c, &session, g, &root, 0xA6).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let e = health(&core).await.export.unwrap();
        if e.queue_depth > 0 && e.requests_failed > 0 {
            assert_eq!(e.spans_lost, 0, "killed too late to prove anything: {e:?}");
            break;
        }
        assert!(Instant::now() < deadline, "{e:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    core.kill();
    let second = CollectorProcess::start_on(first.port);
    let core2 = spawn(dir.path(), &base, &otlp_env(&second.base));
    let task_id = json!(
        modbit_domain::TaskId::from_bytes(task.value.clone().try_into().unwrap()).to_string()
    );
    eventually(30, "the undelivered run after the restart", || {
        second.spans().iter().any(|s| {
            s["name"] == "modbit.run" && attr(s, "modbit.task.id") == Some(task_id.clone())
        })
    })
    .await;
    assert!(delivered > 0);
    assert_eq!(second.refused(), Vec::<String>::new());
    drop(core2);
    drop(repo);
}

/// Every parent link resolves and no id is used twice.
fn assert_linked(spans: &[Value]) {
    let ids: std::collections::HashSet<&str> =
        spans.iter().filter_map(|s| s["spanId"].as_str()).collect();
    for s in spans {
        if let Some(p) = s["parentSpanId"].as_str() {
            assert!(ids.contains(p), "an orphan span: {s:#?}");
        }
    }
    assert_eq!(
        ids.len(),
        spans.len(),
        "a span was exported twice under one id"
    );
}

/// A parent whose run fails while its background child still works (the
/// organization withdraws the model): the subagent has no result yet, so its
/// span is exported open, and the child's run, which ends later, hangs off it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_a_child_that_outlives_its_parents_run_still_has_a_parent_span() {
    let (repo, root) = plain_repo(&[("notes.md", "notes\n"), ("src/a/.keep", "")]);
    let gates = tempfile::tempdir().unwrap();
    let gate = |n: &str| gates.path().join(n).to_string_lossy().into_owned();
    let (parent_gate, child_gate) = (gate("parent"), gate("child"));
    let reply: Reply = Arc::new(move |body, results| {
        let text = body["messages"].to_string();
        let read = json!([{"name": "fs.read", "args": {"path": "notes.md"}}]);
        if text.contains("Task goal: create src/a/a.txt") {
            return match results {
                0 => child_script("src/a", "a.txt")[0].clone(),
                _ => json!({"wait_file": child_gate, "calls": read}),
            };
        }
        match results {
            0 => plan(),
            1 => {
                json!({"calls": [{"name": "agent.spawn", "args": {"idempotency_key": "k1", "objective": "create src/a/a.txt", "write_scope": ["src/a/"], "mode": "BACKGROUND"}}]})
            }
            _ => json!({"wait_file": parent_gate, "calls": read}),
        }
    });
    let (base, seen) = scripted_model_fn(reply).await;
    let collector = CollectorProcess::start();
    let dir = tempfile::tempdir().unwrap();
    let core = spawn(dir.path(), &base, &otlp_env(&collector.base));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0xD1).await;
    let task = create_task(
        &mut c,
        &session,
        g,
        &root,
        0xD2,
        "local_trusted",
        "delegate one file",
    )
    .await;
    start_task_turns(&mut c, &task, g, 0xD3, 40).await;
    eventually(60, "both mid-request", || {
        let seen = seen.lock().unwrap();
        let waiting = |child: bool| {
            seen.iter().any(|b| {
                let t = b["messages"].to_string();
                t.contains("Task goal: create src/a/a.txt") == child
                    && b["messages"].as_array().is_some_and(|m| {
                        m.iter().filter(|x| x["role"] == "tool").count()
                            == if child { 1 } else { 2 }
                    })
            })
        };
        waiting(true) && waiting(false)
    })
    .await;
    std::fs::write(
        dir.path().join("admin-config.json"),
        r#"{"models_allow": ["another-model"]}"#,
    )
    .unwrap();
    std::fs::write(gates.path().join("parent"), "").unwrap();
    let runs = |n: usize| {
        collector
            .spans()
            .iter()
            .filter(|s| s["name"] == "modbit.run")
            .count()
            >= n
    };
    eventually(60, "the parent's failed run", || runs(1)).await;
    let failed = collector.spans();
    let sub = failed
        .iter()
        .find(|s| s["name"] == "modbit.subagent")
        .expect("the open subagent span");
    assert_eq!(attr(sub, "modbit.subagent.status"), Some(json!("OPEN")));
    std::fs::write(gates.path().join("child"), "").unwrap();
    eventually(60, "the child's run", || runs(2)).await;
    assert_linked(&collector.spans());
    assert_eq!(collector.refused(), Vec::<String>::new());
    drop(repo);
}

/// A parent cancelled while its child runs: its subagent span is exported
/// open, so the child's run still hangs off a span that exists, and every
/// parent link in the trace resolves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_a_cancelled_parent_leaves_no_orphan_spans() {
    use modbit_protocol::v1::{CancelTask, TaskCancelRequested};
    let (repo, root) = plain_repo(&[("notes.md", "notes\n"), ("src/a/.keep", "")]);
    let reply: Reply = Arc::new(move |body, results| {
        let text = body["messages"].to_string();
        if text.contains("Task goal: create src/a/a.txt") {
            return match results {
                0 => child_script("src/a", "a.txt")[0].clone(),
                _ => json!({"delay_ms": 60000, "text": "late"}),
            };
        }
        match results {
            0 => plan(),
            1 => {
                json!({"calls": [{"name": "agent.spawn", "args": {"idempotency_key": "k1", "objective": "create src/a/a.txt", "write_scope": ["src/a/"]}}]})
            }
            _ => {
                json!({"calls": [{"name": "agent.wait", "args": {"idempotency_key": "k1", "timeout_ms": 60000}}]})
            }
        }
    });
    let (base, seen) = scripted_model_fn(reply).await;
    let collector = CollectorProcess::start();
    let dir = tempfile::tempdir().unwrap();
    let core = spawn(dir.path(), &base, &otlp_env(&collector.base));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0xB1).await;
    let task = create_task(
        &mut c,
        &session,
        g,
        &root,
        0xB2,
        "local_trusted",
        "delegate one file",
    )
    .await;
    start_task_turns(&mut c, &task, g, 0xB3, 40).await;
    // The child's second request is in flight.
    eventually(60, "the child mid-run", || {
        seen.lock().unwrap().iter().any(|b| {
            let t = b["messages"].to_string();
            t.contains("Task goal: create src/a/a.txt") && t.contains("\"tool\"")
        })
    })
    .await;
    let ack = c
        .command(envelope_fenced(
            rand_id(),
            "CancelTask",
            CancelTask {
                task_id: Some(task.clone()),
            }
            .encode_to_vec(),
            g,
        ))
        .await
        .unwrap();
    let _: TaskCancelRequested = Client::result(&ack).unwrap();
    eventually(60, "both runs at the collector", || {
        collector
            .spans()
            .iter()
            .filter(|s| s["name"] == "modbit.run")
            .count()
            >= 2
    })
    .await;
    let spans = collector.spans();
    assert_linked(&spans);
    let sub = spans
        .iter()
        .find(|s| s["name"] == "modbit.subagent")
        .expect("the subagent span");
    assert!(
        ["OPEN", "CANCELLED"]
            .iter()
            .any(|st| attr(sub, "modbit.subagent.status") == Some(json!(st))),
        "{sub:#?}"
    );
    // The request that was in flight is a span too, and not a success.
    assert!(
        spans
            .iter()
            .any(|s| s["name"] == "modbit.model_request" && s["status"]["code"] == 2),
        "the interrupted request left no span"
    );
    assert_eq!(collector.refused(), Vec::<String>::new());
    drop(repo);
}

/// A request sent back by its reviewer runs twice. Its cost is one record,
/// and the cost metric counts it once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_a_request_that_ran_twice_is_counted_once_in_the_cost_metric() {
    use modbit_protocol::v1::DecideReview;
    let key = ed25519_dalek::SigningKey::from_bytes(&[140u8; 32]);
    let keys = format!("ops:{}", hex::encode(key.verifying_key().to_bytes()));
    let signed = accounting_registry(
        "registry-px139b",
        &key,
        &[("gpt-5-mini", PRICE, PRICE, PRICE)],
    );
    let (repo, root) = plain_repo(&[("notes.md", "notes\n")]);
    let reply: Reply = Arc::new(|body, results| {
        let changed = body["messages"].to_string().contains("notes changed");
        match results {
            0 => plan(),
            1 if !changed => {
                json!({"calls": [{"name": "change.apply", "args": {"path": "notes.md", "op": "replace", "content": "notes changed\n"}}]})
            }
            _ => complete(),
        }
    });
    let (base, _seen) = scripted_model_fn(reply).await;
    let collector = CollectorProcess::start();
    let dir = tempfile::tempdir().unwrap();
    let mut extra = otlp_env(&collector.base);
    extra.push(("MODBIT_REGISTRY_KEYS", keys.as_str()));
    let mut core = spawn(dir.path(), &base, &extra);
    let mut c = core.client().await;
    activate_registry(&mut c, &signed).await;
    let (session, g) = session_with_lease(&mut c, 0xC1).await;
    let (task, _) = quick_task(&mut c, &session, g, &root, 0xC2).await;
    let first = outcome(&mut c, &task).await["cost"]["total_minor"]
        .as_i64()
        .unwrap();
    eventually(30, "the first run's cost", || {
        collector.metric_value("modbit.cost", "", "") == Some(first)
    })
    .await;
    c.command(envelope_fenced(
        rand_id(),
        "DecideReview",
        DecideReview {
            task_id: Some(task.clone()),
            decision: "RETURN".into(),
            rejected: vec![],
            note: "again".into(),
            expected_workspace_revision: 0,
        }
        .encode_to_vec(),
        g,
    ))
    .await
    .unwrap();
    start_task(&mut c, &task, g, 0xC9, "gpt-5-mini").await;
    let st = wait_task(&mut c, &task, 120).await;
    assert!(!st.loop_alive, "{st:?}");
    let total = outcome(&mut c, &task).await["cost"]["total_minor"]
        .as_i64()
        .unwrap();
    assert!(total > first, "the second run cost something");
    eventually(30, "both runs", || {
        collector
            .spans()
            .iter()
            .filter(|s| s["name"] == "modbit.run")
            .count()
            == 2
    })
    .await;
    let settled = |c: &CollectorProcess| c.metric_value("modbit.cost", "", "");
    eventually(30, "the request's cost, once", || {
        settled(&collector) == Some(total)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(settled(&collector), Some(total));
    // Each run's span carries the request's record as it stood at that run's
    // end; the run's own requests are its model-request spans.
    let mut costs: Vec<i64> = collector
        .spans()
        .iter()
        .filter(|s| s["name"] == "modbit.run")
        .map(|s| int(s, "modbit.cost.minor"))
        .collect();
    costs.sort_unstable();
    assert_eq!(costs, vec![first, total]);
    // A restarted Core starts its counters again and does not count what an
    // earlier one already exported.
    let seen_before = collector.requests().len();
    core.kill();
    let _core2 = spawn(dir.path(), &base, &extra);
    eventually(30, "metrics from the restarted Core", || {
        collector
            .requests()
            .iter()
            .skip(seen_before)
            .filter(|r| r.path == "/v1/metrics")
            .count()
            >= 3
    })
    .await;
    assert_eq!(settled(&collector), Some(0));
    assert_eq!(collector.refused(), Vec::<String>::new());
    drop(repo);
}
