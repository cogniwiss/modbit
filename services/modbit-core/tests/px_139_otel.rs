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
//! socket that records. The OpenTelemetry project's own `otelcol` is run by
//! one ignored test, which needs it running. Unix only (the child tasks run
//! `sh`-free git worktrees but the suite shares the Unix harness).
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
/// Takes the metrics and never answers spans.
const HANG_TRACES: u8 = 3;

/// An in-process socket that takes requests and does what it is told with
/// them: never answer, close the connection, or answer 200 (PX-139 fault legs).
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
                    let traces = path == "/v1/traces";
                    seen.lock().unwrap().push(path);
                    match mode.load(Ordering::SeqCst) {
                        HANG => std::future::pending().await,
                        HANG_TRACES if traces => std::future::pending().await,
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

/// Less than the exporter's request timeout (2 s): what waited for one export
/// is over it.
const DELAY_SECS: f64 = 1.5;

/// Asks the Core for something that needs its store, over and over, and
/// keeps how long the slowest answer took: whoever holds the store's lock
/// holds up every task.
struct StoreProbe {
    seen: Arc<Mutex<Probed>>,
    task: tokio::task::JoinHandle<()>,
}

#[derive(Default)]
struct Probed {
    asked: u64,
    answered: u64,
    slowest: f64,
}

impl Drop for StoreProbe {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl StoreProbe {
    async fn start(core: &CoreProcess) -> Self {
        let seen: Arc<Mutex<Probed>> = Arc::default();
        let seen2 = Arc::clone(&seen);
        let mut c = core.client().await;
        let task = tokio::spawn(async move {
            loop {
                let at = Instant::now();
                seen2.lock().unwrap().asked += 1;
                let answer = c
                    .command(envelope(
                        rand_id(),
                        "GetTaskStatus",
                        modbit_protocol::v1::GetTaskStatus {
                            task_id: Some(rand_id()),
                        }
                        .encode_to_vec(),
                    ))
                    .await;
                // The store was asked: there is no such task.
                assert!(
                    matches!(
                        answer,
                        Err(modbit_protocol::client::ClientError::Rejected { .. })
                    ),
                    "{answer:?}"
                );
                {
                    let mut seen = seen2.lock().unwrap();
                    seen.answered += 1;
                    seen.slowest = seen.slowest.max(at.elapsed().as_secs_f64());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        Self { seen, task }
    }

    /// Once a question asked from now on has its answer: the slowest answer
    /// since the last time this was called.
    async fn slowest(&self, with: &str) -> f64 {
        let next = self.seen.lock().unwrap().asked + 1;
        eventually(120, &format!("an answer from the store {with}"), || {
            self.seen.lock().unwrap().answered >= next
        })
        .await;
        std::mem::take(&mut self.seen.lock().unwrap().slowest)
    }
}

/// A Core in the middle of a session.
struct Busy {
    /// Before the Core, so that it has stopped asking when that goes.
    probe: StoreProbe,
    core: CoreProcess,
    c: Client,
    session: Id,
    g: Option<u64>,
    root: String,
    _keep: (tempfile::TempDir, tempfile::TempDir),
}

impl Busy {
    async fn start(model: &str, extra: &[(&str, &str)], n: u8) -> Self {
        let (repo, root) = plain_repo(&[("notes.md", "notes\n")]);
        let dir = tempfile::tempdir().unwrap();
        let core = spawn(dir.path(), model, extra);
        let mut c = core.client().await;
        let (session, g) = session_with_lease(&mut c, n).await;
        Self {
            probe: StoreProbe::start(&core).await,
            core,
            c,
            session,
            g,
            root,
            _keep: (dir, repo),
        }
    }

    /// How long a quick task took. It ended as it should.
    async fn run(&mut self, n: u8) -> f64 {
        let (task, secs) = quick_task(&mut self.c, &self.session, self.g, &self.root, n).await;
        let st = wait_task(&mut self.c, &task, 1).await;
        assert_eq!(st.state, "ReadyForReview", "{st:?}");
        secs
    }

    async fn export(&self) -> modbit_protocol::v1::TelemetryExportView {
        health(&self.core).await.export.unwrap()
    }

    /// Wait until more spans were queued than `before`: the run that ended
    /// has reached the exporter.
    async fn queued_more_than(&self, before: u64) {
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            let e = self.export().await;
            if e.spans_queued > before {
                return;
            }
            assert!(Instant::now() < deadline, "no span was queued: {e:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

/// Runs the same tasks at the same time on `exporting` and on `control`,
/// which does not export, and compares how long the runs took and how long
/// the store kept its caller waiting. Whatever slows the machine slows both.
/// An exporter that holds things up does it to every run, so every run on
/// `exporting` is then slower than the slowest on `control`, by about a
/// request timeout; a busy machine does that to one side only by chance, at
/// most once in 252 times (five of ten, in one order out of 10!/(5! 5!)).
async fn assert_holds_nothing_up(exporting: &mut Busy, control: &mut Busy, n: u8, with: &str) {
    let mut runs = (Vec::new(), Vec::new());
    let mut store = (Vec::new(), Vec::new());
    exporting.probe.slowest(with).await;
    control.probe.slowest("of the control").await;
    for i in 0..5 {
        let queued = exporting.export().await.spans_queued;
        let (e, c) = tokio::join!(exporting.run(n + 2 * i), control.run(n + 2 * i));
        runs.0.push(e);
        runs.1.push(c);
        exporting.queued_more_than(queued).await;
        let (e, c) = tokio::join!(
            exporting.probe.slowest(with),
            control.probe.slowest("of the control")
        );
        store.0.push(e);
        store.1.push(c);
    }
    for (what, (with_export, without)) in [("delays every run", runs), ("holds the store", store)] {
        let fastest = with_export.iter().copied().fold(f64::MAX, f64::min);
        let slowest = without.iter().copied().fold(0.0, f64::max);
        assert!(
            fastest < slowest + DELAY_SECS,
            "{with} {what}: {with_export:.2?} against {without:.2?} without export (s)"
        );
    }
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
        for (n, planted) in [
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
        ]
        .into_iter()
        .enumerate()
        {
            assert!(
                !body.contains(planted),
                "planted value {n} left the Core in {}",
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

/// The result of `work`, which has far more time here than it needs and far
/// less than the send it must not wait for.
async fn within_the_send<T>(work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(600), work)
        .await
        .expect("a run or the store waits for the exporter")
}

/// With a request to the collector in flight from the first run's spans on,
/// and never answered, runs end and the store answers. The order says it, not
/// a clock: the request outlives the test, so a run or a store that waited for
/// the exporter, here or at any run, would never be done.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_runs_end_and_the_store_answers_while_a_send_never_does() {
    let (base, _seen) = scripted_model(vec![plan(), complete()], vec![]).await;
    let collector = Collector::start(HANG_TRACES).await;
    let traces = || {
        let seen = collector.requests();
        seen.iter().filter(|p| *p == "/v1/traces").count()
    };
    let mut extra = otlp_env(&collector.base);
    extra.push(("MODBIT_OTLP_TIMEOUT_MS", "3600000"));
    let mut busy = Busy::start(&base, &extra, 0x53).await;
    within_the_send(busy.run(0x54)).await;
    eventually(120, "the first run's spans at the collector", || {
        traces() == 1
    })
    .await;
    let more = async {
        for i in 0..3 {
            let queued = busy.export().await.spans_queued;
            busy.run(0x56 + 2 * i).await;
            busy.queued_more_than(queued).await;
            busy.probe.slowest("with a send in flight").await;
        }
    };
    within_the_send(more).await;
    // The same request is in flight still: not given up, not repeated.
    let e = busy.export().await;
    assert_eq!(
        (traces(), e.requests_failed, e.spans_sent, e.spans_lost),
        (1, 0, 0, 0),
        "{e:?}"
    );
    assert_eq!(e.queue_depth, e.spans_queued, "{e:?}");
}

/// A collector that hangs, refuses or disappears mid-run never delays or
/// fails the task, and the loss is counted, not hidden.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_a_hung_refusing_or_vanished_collector_costs_the_run_nothing_and_the_loss_is_counted()
 {
    // One model for all; the task that is told to wait is answered when
    // `gate` is there.
    let gates = tempfile::tempdir().unwrap();
    let gate = gates.path().join("gate");
    let gate2 = gate.clone();
    let reply: Reply = Arc::new(move |body, results| {
        if results == 0 {
            return plan();
        }
        let mut done = complete();
        if body["messages"].to_string().contains("Task goal: wait") {
            done["wait_file"] = json!(gate2);
        }
        done
    });
    let (base, seen) = scripted_model_fn(reply).await;
    let mut control = Busy::start(&base, &[], 0x51).await;

    // A collector that accepts and never answers.
    let hung = Collector::start(HANG).await;
    let mut busy = Busy::start(&base, &otlp_env(&hung.base), 0x53).await;
    assert_holds_nothing_up(&mut busy, &mut control, 0x10, "a hung collector").await;
    // ... and it is counted.
    let deadline = Instant::now() + Duration::from_secs(120);
    let hung_stats = loop {
        let e = busy.export().await;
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
    let comp = health(&busy.core).await;
    let telemetry = comp
        .components
        .iter()
        .find(|c| c.name == "telemetry")
        .unwrap();
    assert_ne!(telemetry.state, "OK", "{telemetry:?}");
    // The same collector now closes every connection without an answer.
    hung.set_mode(RESET);
    assert_holds_nothing_up(&mut busy, &mut control, 0x20, "a refusing collector").await;
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let e = busy.export().await;
        if e.requests_failed > hung_stats.requests_failed && e.spans_lost > hung_stats.spans_lost {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the refusals are not counted: {e:?}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    drop(busy);

    // A collector that is up, then killed in the middle of the next run.
    let live = CollectorProcess::start();
    let mut busy = Busy::start(&base, &otlp_env(&live.base), 0x55).await;
    busy.run(0x56).await;
    eventually(60, "the first run's spans at the live collector", || {
        live.spans().iter().any(|s| s["name"] == "modbit.run")
    })
    .await;
    let sent_before = busy.export().await.spans_sent;
    assert!(sent_before > 0);
    // A second run; the collector disappears while it waits for its model.
    let t2 = create_task(
        &mut busy.c,
        &busy.session,
        busy.g,
        &busy.root,
        0x58,
        "local_trusted",
        "wait",
    )
    .await;
    start_task(&mut busy.c, &t2, busy.g, 0x59, "gpt-5-mini").await;
    eventually(120, "the run mid-flight", || {
        seen.lock().unwrap().iter().any(|b| {
            let messages = b["messages"].to_string();
            messages.contains("Task goal: wait") && messages.contains("\"tool\"")
        })
    })
    .await;
    live.kill();
    std::fs::write(&gate, "").unwrap();
    let st = wait_task(&mut busy.c, &t2, 120).await;
    assert!(!st.loop_alive, "{st:?}");
    assert_eq!(st.state, "ReadyForReview", "{st:?}");
    assert_holds_nothing_up(&mut busy, &mut control, 0x30, "a dead collector").await;
    let deadline = Instant::now() + Duration::from_secs(120);
    let after = loop {
        let e = busy.export().await;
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

/// What the parent does with a child that does not simply end once: the tool
/// calls between its spawn and its completion, and what the child's last
/// envelope says.
struct Delegation {
    what: &'static str,
    steps: Vec<Value>,
    status: &'static str,
    /// The envelopes the parent is given, and the runs of the child.
    envelopes: &'static [&'static str],
    child_runs: usize,
}

fn nanos(span: &Value, key: &str) -> u64 {
    span[key].as_str().unwrap().parse().unwrap()
}

/// A child can stop short (parked) or end and be sent back, each time with an
/// envelope. Its one subagent span is the last of them: its status, its end
/// and its cost, so the child's runs lie within it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::too_many_lines)]
async fn qual_px_139_a_subagent_span_is_its_last_envelope_not_an_interim_one() {
    let step = |name: &str, args: Value| {
        let mut args = args;
        args["idempotency_key"] = json!("k1");
        json!({"calls": [{"name": name, "args": args}]})
    };
    let park = || step("agent.park", json!({}));
    let wait = || step("agent.wait", json!({"timeout_ms": 60000}));
    let cancel = || step("agent.cancel", json!({"reason": "no longer needed"}));
    let drop_work = || json!({"calls": [{"name": "git.merge.abort", "args": {"child": "k1", "discard": true, "reason": "integration of the fixture"}}]});
    for case in [
        Delegation {
            what: "parked, then cancelled",
            steps: vec![park(), wait(), cancel(), wait(), drop_work()],
            status: "CANCELLED",
            envelopes: &["PARKED", "CANCELLED"],
            child_runs: 1,
        },
        Delegation {
            what: "parked, resumed and completed",
            steps: vec![
                park(),
                wait(),
                step("agent.resume", json!({})),
                wait(),
                drop_work(),
            ],
            status: "COMPLETED",
            envelopes: &["PARKED", "COMPLETED"],
            child_runs: 1,
        },
        Delegation {
            what: "completed, sent back and completed again",
            steps: vec![
                wait(),
                step("agent.steer", json!({"message": "look at it once more"})),
                wait(),
                drop_work(),
            ],
            status: "COMPLETED",
            envelopes: &["COMPLETED", "COMPLETED"],
            child_runs: 2,
        },
    ] {
        let what = case.what;
        let (repo, root) = plain_repo(&[("notes.md", "notes\n"), ("src/a/.keep", "")]);
        let gates = tempfile::tempdir().unwrap();
        let (working, go_on) = (gates.path().join("working"), gates.path().join("go-on"));
        let parks = case.envelopes[0] == "PARKED";
        let mut parent = vec![
            plan_with_merge(),
            json!({"calls": [{"name": "agent.spawn", "args": {"idempotency_key": "k1", "objective": "create src/a/a.txt", "write_scope": ["src/a/"]}}]}),
        ];
        parent.extend(case.steps);
        parent.push(complete());
        // The child is in its second request when it is asked to park, and
        // parks at the end of that turn: the request is answered after that.
        parent[2]["wait_file"] = json!(working);
        let mut child = child_script("src/a", "a.txt");
        if parks {
            child[1]["wait_file"] = json!(go_on);
        }
        let reply: Reply = Arc::new(move |body, results| {
            if !body["messages"]
                .to_string()
                .contains("Task goal: create src/a/a.txt")
            {
                if results == 3 {
                    std::fs::write(&go_on, "").unwrap();
                }
                return parent.get(results).cloned().unwrap_or_else(complete);
            }
            if results == 1 {
                std::fs::write(&working, "").unwrap();
            }
            child.get(results).cloned().unwrap_or_else(complete)
        });
        let (base, _seen) = scripted_model_fn(reply).await;
        let collector = CollectorProcess::start();
        let dir = tempfile::tempdir().unwrap();
        let (keys, signed) = priced("registry-px139-envelopes");
        let mut extra = otlp_env(&collector.base);
        extra.push(("MODBIT_REGISTRY_KEYS", keys.as_str()));
        let core = spawn(dir.path(), &base, &extra);
        let mut c = core.client().await;
        activate_registry(&mut c, &signed).await;
        let (session, g) = session_with_lease(&mut c, 0xE1).await;
        let _approver = spawn_approver(&core, &session, g).await;
        let goal = "delegate one file";
        let task = create_task(&mut c, &session, g, &root, 0xE2, "local_trusted", goal).await;
        start_task_turns(&mut c, &task, g, 0xE3, 40).await;
        let st = wait_task(&mut c, &task, 180).await;
        let events = replay(&core, &session).await;
        let envelopes: Vec<Value> = events
            .iter()
            .filter(|e| e["event_type"] == "SubagentResultRecorded")
            .map(|e| e["payload"]["payload"].clone())
            .collect();
        let statuses: Vec<&str> = envelopes
            .iter()
            .map(|e| e["status"].as_str().unwrap())
            .collect();
        assert_eq!(st.state, "ReadyForReview", "{what}: {st:?} {statuses:?}");
        assert_eq!(statuses, case.envelopes, "{what}");

        let runs = || {
            let mut spans = collector.spans();
            spans.retain(|s| s["name"] == "modbit.run");
            spans
        };
        eventually(60, "every run at the collector", || {
            runs().len() > case.child_runs
        })
        .await;
        let spans = collector.spans();
        assert_linked(&spans);
        let subs: Vec<&Value> = spans
            .iter()
            .filter(|s| s["name"] == "modbit.subagent")
            .collect();
        assert_eq!(subs.len(), 1, "{what}: {subs:#?}");
        let sub = subs[0];
        assert_eq!(
            attr(sub, "modbit.subagent.status"),
            Some(json!(case.status)),
            "{what}: {sub:#?}"
        );
        let child_runs: Vec<Value> = runs()
            .into_iter()
            .filter(|r| r["parentSpanId"] == sub["spanId"])
            .collect();
        assert_eq!(child_runs.len(), case.child_runs, "{what}");
        for run in &child_runs {
            assert!(
                nanos(sub, "startTimeUnixNano") <= nanos(run, "startTimeUnixNano")
                    && nanos(run, "endTimeUnixNano") <= nanos(sub, "endTimeUnixNano"),
                "{what}: the child's run is not within its subagent span: {run:#?} {sub:#?}"
            );
        }
        // The cost is the child's record as it ended, which is more than it
        // had cost at the interim envelope when it went on working after it.
        let child = attr(sub, "modbit.subagent.task").unwrap();
        let child_id = Id {
            value: modbit_domain::TaskId::parse(child.as_str().unwrap())
                .unwrap()
                .as_bytes()
                .to_vec(),
        };
        let rec = outcome(&mut c, &child_id).await;
        let cost = rec["cost"]["subtree_minor"].as_i64().unwrap();
        assert!(cost > 0, "{what}: {rec:#}");
        assert_eq!(int(sub, "modbit.cost.minor"), cost, "{what}: {sub:#?}");
        let interim = envelopes[0]["outcome"]["subtree_minor"].as_i64().unwrap();
        if case.status == "COMPLETED" {
            assert!(interim < cost, "{what}: {interim} {cost}");
        }
        assert_eq!(collector.refused(), Vec::<String>::new());
        drop(repo);
    }
}

/// A child that was parked and works again when its parent's run ends (the
/// organization withdraws the model) has no result that stands: its span is
/// open to the end of that run, not parked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_a_child_brought_back_and_still_working_at_its_parents_end_is_open() {
    let (repo, root) = plain_repo(&[("notes.md", "notes\n"), ("src/a/.keep", "")]);
    let gates = tempfile::tempdir().unwrap();
    let gate = |n: &str| gates.path().join(n);
    let (working, go_on, again) = (gate("working"), gate("go-on"), gate("again"));
    let (parent_gate, child_gate) = (gate("parent"), gate("child"));
    let brought_back = again.clone();
    let (parent_waits, child_waits) = (parent_gate.clone(), child_gate.clone());
    let reply: Reply = Arc::new(move |body, results| {
        let step = |name: &str, args: Value| json!({"calls": [{"name": name, "args": args}]});
        let wait = || {
            step(
                "agent.wait",
                json!({"idempotency_key": "k1", "timeout_ms": 60000}),
            )
        };
        if body["messages"]
            .to_string()
            .contains("Task goal: create src/a/a.txt")
        {
            // It is asked to park in its second request, parks at the end of
            // that turn, and makes its third when it has been brought back.
            let reached = [None, Some(&working), Some(&brought_back)];
            if let Some(Some(gate)) = reached.get(results) {
                std::fs::write(gate, "").unwrap();
            }
            let mut script = child_script("src/a", "a.txt");
            script[1]["wait_file"] = json!(go_on);
            script[2]["wait_file"] = json!(child_waits);
            return script[results.min(2)].clone();
        }
        match results {
            0 => plan(),
            1 => {
                json!({"calls": [{"name": "agent.spawn", "args": {"idempotency_key": "k1", "objective": "create src/a/a.txt", "write_scope": ["src/a/"]}}]})
            }
            2 => {
                let mut park = step("agent.park", json!({"idempotency_key": "k1"}));
                park["wait_file"] = json!(working);
                park
            }
            3 => {
                std::fs::write(&go_on, "").unwrap();
                wait()
            }
            4 => step("agent.resume", json!({"idempotency_key": "k1"})),
            _ => {
                let mut late = step("fs.read", json!({"path": "notes.md"}));
                late["wait_file"] = json!(parent_waits);
                late
            }
        }
    });
    let (base, _seen) = scripted_model_fn(reply).await;
    let collector = CollectorProcess::start();
    let dir = tempfile::tempdir().unwrap();
    let core = spawn(dir.path(), &base, &otlp_env(&collector.base));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0xE5).await;
    let goal = "delegate one file";
    let task = create_task(&mut c, &session, g, &root, 0xE6, "local_trusted", goal).await;
    start_task_turns(&mut c, &task, g, 0xE7, 40).await;
    eventually(60, "the child at work again", || again.exists()).await;
    std::fs::write(
        dir.path().join("admin-config.json"),
        r#"{"models_allow": ["another-model"]}"#,
    )
    .unwrap();
    std::fs::write(&parent_gate, "").unwrap();
    let run = run_span(&collector, &task).await;
    let spans = collector.spans();
    let sub = spans
        .iter()
        .find(|s| s["name"] == "modbit.subagent")
        .expect("the subagent span");
    assert_eq!(
        attr(sub, "modbit.subagent.status"),
        Some(json!("OPEN")),
        "{sub:#?}"
    );
    assert_eq!(sub["endTimeUnixNano"], run["endTimeUnixNano"]);
    let parked = replay(&core, &session)
        .await
        .iter()
        .filter(|e| e["event_type"] == "SubagentResultRecorded")
        .map(|e| e["payload"]["payload"]["status"].clone())
        .next();
    assert_eq!(parked, Some(json!("PARKED")));
    std::fs::write(&child_gate, "").unwrap();
    eventually(60, "both runs at the collector", || {
        let spans = collector.spans();
        spans.iter().filter(|s| s["name"] == "modbit.run").count() >= 2
    })
    .await;
    assert_linked(&collector.spans());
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

/// A registry that prices the model, with the key that signed it.
fn priced(generation: &str) -> (String, String) {
    let key = ed25519_dalek::SigningKey::from_bytes(&[141u8; 32]);
    (
        format!("ops:{}", hex::encode(key.verifying_key().to_bytes())),
        accounting_registry(generation, &key, &[("gpt-5-mini", PRICE, PRICE, PRICE)]),
    )
}

fn task_text(task: &Id) -> String {
    modbit_domain::TaskId::from_bytes(task.value.clone().try_into().unwrap()).to_string()
}

async fn total_of(c: &mut Client, task: &Id) -> i64 {
    outcome(c, task).await["cost"]["total_minor"]
        .as_i64()
        .unwrap()
}

/// The run span of `task` at the collector, once it is there.
async fn run_span(collector: &CollectorProcess, task: &Id) -> Value {
    let id = json!(task_text(task));
    let find = || {
        collector
            .spans()
            .into_iter()
            .find(|s| s["name"] == "modbit.run" && attr(s, "modbit.task.id").as_ref() == Some(&id))
    };
    eventually(60, "the task's run span", || find().is_some()).await;
    find().unwrap()
}

async fn cancel(c: &mut Client, task: &Id, g: Option<u64>) {
    use modbit_protocol::v1::{CancelTask, TaskCancelRequested};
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
}

/// An invoice for the one attempt of `task` whose usage nobody knows.
async fn settle_unknown_usage(c: &mut Client, task: &Id) {
    use modbit_protocol::v1::{ReconcileUsage, UsageReconciliationView};
    let rec = outcome(c, task).await;
    let a = rec["executed_path"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|l| l["attempts"].as_array().unwrap().clone())
        .find(|a| a["usage"] == "UNKNOWN")
        .unwrap_or_else(|| panic!("no attempt of unknown usage: {rec:#}"));
    let run = modbit_domain::RunId::parse(a["run_id"].as_str().unwrap()).unwrap();
    let ack = c
        .command(envelope(
            rand_id(),
            "ReconcileUsage",
            ReconcileUsage {
                task_id: Some(task.clone()),
                run_id: Some(Id {
                    value: run.as_bytes().to_vec(),
                }),
                plan_id: a["plan_id"].as_str().unwrap().into(),
                slot_id: a["slot_id"].as_str().unwrap().into(),
                attempt: a["attempt"].as_u64().unwrap() as u32,
                provider_request_id: a["provider_request_id"].as_str().unwrap_or("").into(),
                input_tokens: 100,
                output_tokens: 10,
                source: "billing-import".into(),
                invoice_json: "{\"line\": 1}".into(),
                ..Default::default()
            }
            .encode_to_vec(),
        ))
        .await
        .unwrap();
    let v: UsageReconciliationView = Client::result(&ack).unwrap();
    assert!(v.reconciled && v.priced, "{v:?}");
}

/// A model for tasks whose goal says what becomes of them: one whose goal
/// has "suspend" meets a provider error until `gate` exists.
fn model_with_gate(gate: std::path::PathBuf) -> Reply {
    Arc::new(move |body, results| {
        let suspends = body["messages"].to_string().contains("Task goal: suspend");
        match results {
            0 => plan(),
            _ if suspends && !gate.exists() => {
                json!({"http_error": {"status": 400, "body": {"error": {"message": "no", "type": "invalid_request_error"}}}})
            }
            _ => complete(),
        }
    })
}

async fn task_with_goal(
    c: &mut Client,
    session: &Id,
    g: Option<u64>,
    root: &str,
    n: u8,
    goal: &str,
) -> Id {
    let task = create_task(c, session, g, root, n, "local_trusted", goal).await;
    start_task(c, &task, g, n + 1, "gpt-5-mini").await;
    let st = wait_task(c, &task, 120).await;
    assert!(!st.loop_alive, "{st:?}");
    task
}

async fn resume(c: &mut Client, task: &Id, g: Option<u64>, id: u8) {
    start_task(c, task, g, id, "gpt-5-mini").await;
    let st = wait_task(c, task, 120).await;
    assert!(
        !st.loop_alive && st.state == "ReadyForReview",
        "the resumed run did not end: {st:?}"
    );
}

/// The `telemetry` component as this process sees it from now on: not what the
/// one before it left, nor a sample taken before the exporter had begun.
async fn telemetry_observed(core: &CoreProcess) -> modbit_protocol::v1::ComponentHealthView {
    let asked = health(core).await.now_ms;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let t = component(core, "telemetry").await;
        if let Some(t) = t.as_ref().filter(|t| t.observed_at_ms > asked) {
            return t.clone();
        }
        assert!(Instant::now() < deadline, "never observed: {t:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// What the `telemetry` component says when a start opened an off period.
const WITHHELD_SAID: &str = "recorded before this start is not exported";

/// On, then off, then on again (and once more) on one profile. What was
/// recorded while export was off never leaves: not a run that ended then, not
/// one suspended then that ends after export is on, in no span and in no
/// metric, whichever process finishes it; nor what was still undelivered when
/// export went off.
async fn nothing_of_an_off_period_leaves(off: impl Fn(&std::path::Path, bool), why: &str) {
    let (keys, signed) = priced("registry-px139-off");
    let (repo, root) = plain_repo(&[("notes.md", "notes\n")]);
    let gates = tempfile::tempdir().unwrap();
    let gate = gates.path().join("open");
    let (base, _seen) = scripted_model_fn(model_with_gate(gate.clone())).await;
    let first = CollectorProcess::start();
    let second = CollectorProcess::start();
    let dir = tempfile::tempdir().unwrap();
    let device = dir.path().join("device-policy.json");
    let env = |base: &str| -> Vec<(String, String)> {
        otlp_env(base)
            .into_iter()
            .chain([
                ("MODBIT_REGISTRY_KEYS", keys.as_str()),
                ("MODBIT_DEVICE_POLICY", device.to_str().unwrap()),
            ])
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect()
    };
    let boot = |env: &[(String, String)]| {
        let refs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        spawn(dir.path(), &base, &refs)
    };

    // On: one run delivered, one that ends when its collector is gone.
    let mut core = boot(&env(&first.base));
    let mut c = core.client().await;
    activate_registry(&mut c, &signed).await;
    let (session, g) = session_with_lease(&mut c, 0x11).await;
    let delivered = task_with_goal(&mut c, &session, g, &root, 0x20, "note one").await;
    run_span(&first, &delivered).await;
    first.kill();
    let undelivered = task_with_goal(&mut c, &session, g, &root, 0x22, "note two").await;
    core.kill();

    // Off.
    off(dir.path(), true);
    let mut core = boot(&env(&second.base));
    let e = health(&core).await.export.unwrap();
    assert!(!e.enabled && e.disabled_reason.contains(why), "{e:?}");
    let mut c = core.client().await;
    let ended = task_with_goal(&mut c, &session, g, &root, 0x24, "note three").await;
    let resumed = task_with_goal(&mut c, &session, g, &root, 0x26, "suspend one").await;
    let resumed_later = task_with_goal(&mut c, &session, g, &root, 0x28, "suspend two").await;
    core.kill();
    off(dir.path(), false);
    std::fs::write(&gate, "").unwrap();

    // On again: only what is recorded from here on may leave.
    let mut core = boot(&env(&second.base));
    let mut c = core.client().await;
    let waiting = || second.metric_value("modbit.tasks", "modbit.task.state", "waiting");
    eventually(30, "metrics", || waiting().is_some()).await;
    // That something is withheld is said, by the process that found it.
    let t = telemetry_observed(&core).await;
    assert!(t.detail.contains(WITHHELD_SAID), "nobody is told: {t:?}");
    let waiting = waiting();
    resume(&mut c, &resumed, g, 0x31).await;
    let after = task_with_goal(&mut c, &session, g, &root, 0x32, "note four").await;
    run_span(&second, &after).await;
    let never = [
        ("a run that ended while export was off", &ended),
        ("a run suspended then, resumed now", &resumed),
        ("a run suspended then, resumed later", &resumed_later),
        ("an undelivered run from before", &undelivered),
    ];
    let check = || {
        let left: String = second.requests().iter().map(|r| r.body.clone()).collect();
        for (what, task) in never {
            assert!(!left.contains(&task_text(task)), "{what} left the Core");
        }
    };
    check();
    assert_eq!(waiting, Some(0), "the tasks of that period are not counted");
    let total = total_of(&mut c, &after).await;
    assert!(total > 0);
    eventually(30, "the cost of the new task alone", || {
        second.metric_value("modbit.cost", "", "") == Some(total)
    })
    .await;
    core.kill();

    // And the process after that remembers the period.
    let core = boot(&env(&second.base));
    let mut c = core.client().await;
    resume(&mut c, &resumed_later, g, 0x34).await;
    let t = telemetry_observed(&core).await;
    assert!(!t.detail.contains(WITHHELD_SAID), "said again: {t:?}");
    let last = task_with_goal(&mut c, &session, g, &root, 0x35, "note five").await;
    run_span(&second, &last).await;
    let total = total_of(&mut c, &last).await;
    eventually(30, "the cost of the newest task alone", || {
        second.metric_value("modbit.cost", "", "") == Some(total)
    })
    .await;

    check();
    // (A span may arrive twice, when the Core was killed right after it was
    // delivered.)
    let runs: std::collections::HashSet<String> = second
        .spans()
        .iter()
        .filter(|s| s["name"] == "modbit.run")
        .map(|s| s["spanId"].to_string())
        .collect();
    assert_eq!(runs.len(), 2, "the two runs recorded with export on");
    assert_eq!(second.refused(), Vec::<String>::new());
    drop(repo);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_what_was_recorded_while_the_device_said_off_never_leaves() {
    nothing_of_an_off_period_leaves(
        |dir, off| {
            let policy = if off {
                r#"{"device": {"telemetry": "off"}}"#
            } else {
                "{}"
            };
            std::fs::write(dir.join("device-policy.json"), policy).unwrap();
        },
        "telemetry",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_what_was_recorded_while_the_host_was_not_admitted_never_leaves() {
    nothing_of_an_off_period_leaves(
        |dir, off| {
            let policy = if off {
                r#"{"network_allow": ["otel.corp.example"]}"#
            } else {
                "{}"
            };
            std::fs::write(dir.join("admin-config.json"), policy).unwrap();
        },
        "allow-list",
    )
    .await;
}

/// Telemetry goes to the endpoint the policy admitted, or through the proxy
/// the device requires, and through no proxy the environment names.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_only_the_devices_proxy_carries_telemetry() {
    let (base, _seen) = scripted_model(vec![plan(), complete()], vec![]).await;
    let stray = Collector::start(OK).await;
    // (a) The environment names a proxy: it sees nothing.
    {
        let collector = CollectorProcess::start();
        let dir = tempfile::tempdir().unwrap();
        let mut env = otlp_env(&collector.base);
        for k in ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "ALL_PROXY"] {
            env.push((k, &stray.base));
        }
        env.extend([("NO_PROXY", ""), ("no_proxy", "")]);
        let _core = spawn(dir.path(), &base, &env);
        eventually(20, "metrics at the collector itself", || {
            collector.requests().len() >= 3
        })
        .await;
        assert_eq!(stray.requests(), Vec::<String>::new());
    }
    let device_policy = |dir: &std::path::Path, proxy: &str| {
        let device = dir.join("device-policy.json");
        std::fs::write(&device, json!({"device": {"proxy": proxy}}).to_string()).unwrap();
        device.to_str().unwrap().to_owned()
    };
    // (b) The device names one: everything goes through it, though the
    // environment names another.
    {
        let proxy = Collector::start(OK).await;
        let dir = tempfile::tempdir().unwrap();
        let device = device_policy(dir.path(), &proxy.base);
        let _core = spawn(
            dir.path(),
            &base,
            &[
                ("MODBIT_OTLP_ENDPOINT", "http://otel.corp.example:4318"),
                ("MODBIT_OTLP_INTERVAL_MS", "200"),
                ("MODBIT_DEVICE_POLICY", &device),
                ("HTTP_PROXY", &stray.base),
                ("http_proxy", &stray.base),
            ],
        );
        eventually(20, "metrics at the device's proxy", || {
            proxy
                .requests()
                .iter()
                .any(|r| r == "http://otel.corp.example:4318/v1/metrics")
        })
        .await;
        assert_eq!(stray.requests(), Vec::<String>::new());
    }
    // (c) It names one the exporter cannot use: nothing goes out around it,
    // and the reason does not repeat what may be a credential.
    for proxy in ["socks5://user:hunter2@127.0.0.1:1", "not a url hunter2"] {
        let dir = tempfile::tempdir().unwrap();
        let device = device_policy(dir.path(), proxy);
        let core = spawn(
            dir.path(),
            &base,
            &[
                ("MODBIT_OTLP_ENDPOINT", "http://otel.corp.example:4318"),
                ("MODBIT_DEVICE_POLICY", &device),
            ],
        );
        let e = health(&core).await.export.unwrap();
        assert!(!e.enabled && e.disabled_reason.contains("proxy"), "{e:?}");
        assert!(!e.disabled_reason.contains("hunter2"), "{e:?}");
    }
}

/// What another tenant's Core recorded, handed to this one, is not exported
/// by this one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_another_tenants_imported_run_is_not_exported() {
    use modbit_protocol::v1::{
        ClientKind, ImportMirroredEvents, MirrorEvents, MirroredEventsImported, ReadMirrorEvents,
    };
    let (repo, root) = plain_repo(&[("notes.md", "notes\n")]);
    let gates = tempfile::tempdir().unwrap();
    let gate = gates.path().join("open");
    let (base, _seen) = scripted_model_fn(model_with_gate(gate.clone())).await;
    let dir_a = tempfile::tempdir().unwrap();
    let device = dir_a.path().join("device-policy.json");
    std::fs::write(&device, r#"{"device": {"telemetry": "off"}}"#).unwrap();
    let env = model_env(&base);
    let mut refs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    refs.push(("MODBIT_DEVICE_POLICY", device.to_str().unwrap()));
    let a = CoreProcess::spawn_with_args(
        dir_a.path(),
        &refs,
        &["--tenant-id", "11111111-1111-4111-8111-111111111111"],
    );
    let mut ca = a.client().await;
    let (session, g) = session_with_lease(&mut ca, 0x11).await;
    let (foreign, _) = quick_task(&mut ca, &session, g, &root, 0x12).await;
    // And one the other Core leaves suspended, for this one to finish.
    let handed = task_with_goal(&mut ca, &session, g, &root, 0x14, "suspend one").await;
    let mirror: MirrorEvents = Client::result(
        &a.client_of_kind(ClientKind::CloudWorker)
            .await
            .command(envelope(
                rand_id(),
                "ReadMirrorEvents",
                ReadMirrorEvents {
                    session_id: Some(session.clone()),
                    after_offset: 0,
                    limit: 2000,
                }
                .encode_to_vec(),
            ))
            .await
            .unwrap(),
    )
    .unwrap();

    let collector = CollectorProcess::start();
    let dir_b = tempfile::tempdir().unwrap();
    let b = spawn(dir_b.path(), &base, &otlp_env(&collector.base));
    let imported: MirroredEventsImported = Client::result(
        &b.client_of_kind(ClientKind::CloudWorker)
            .await
            .command(envelope(
                rand_id(),
                "ImportMirroredEvents",
                ImportMirroredEvents {
                    events: mirror.events,
                    admitted_handoff: true,
                }
                .encode_to_vec(),
            ))
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(imported.imported > 20, "{imported:?}");
    let mut cb = b.client().await;
    let handed_session = session;
    let (session, g) = session_with_lease(&mut cb, 0x21).await;
    let (own, _) = quick_task(&mut cb, &session, g, &root, 0x22).await;
    run_span(&collector, &own).await;
    let input = outcome(&mut cb, &own).await["cost"]["input_tokens"]
        .as_i64()
        .unwrap();
    eventually(30, "this Core's own tokens alone", || {
        collector.metric_value("modbit.tokens", "modbit.token.type", "input") == Some(input)
    })
    .await;
    let left: String = collector
        .requests()
        .iter()
        .map(|r| r.body.clone())
        .collect();
    assert!(
        !left.contains(&task_text(&foreign)),
        "another tenant's run was exported"
    );
    assert_eq!(
        collector
            .spans()
            .iter()
            .filter(|s| s["name"] == "modbit.run")
            .count(),
        1
    );
    // Finished here, the handed-off run is exported with this Core's part of
    // it alone: the one model request made here, not the two made there.
    std::fs::write(&gate, "").unwrap();
    let lease = cb
        .command(envelope(
            rand_id(),
            "AcquireSessionLease",
            modbit_protocol::v1::AcquireSessionLease {
                session_id: Some(handed_session),
                owner: "test".into(),
            }
            .encode_to_vec(),
        ))
        .await
        .unwrap();
    let lease: modbit_protocol::v1::SessionLeaseAcquired = Client::result(&lease).unwrap();
    resume(&mut cb, &handed, Some(lease.lease_generation), 0x31).await;
    let run = run_span(&collector, &handed).await;
    let spans = collector.spans();
    let requests: Vec<&Value> = spans
        .iter()
        .filter(|s| s["name"] == "modbit.model_request" && s["traceId"] == run["traceId"])
        .collect();
    assert_eq!(requests.len(), 1, "{requests:#?}");
    drop(repo);
}

/// A credential never crosses a network in the clear, and one written into a
/// policy file by mistake is not repeated by the health file or its answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_a_collector_credential_is_neither_sent_in_the_clear_nor_repeated() {
    let (base, _seen) = scripted_model(vec![plan(), complete()], vec![]).await;
    {
        let dir = tempfile::tempdir().unwrap();
        let core = spawn(
            dir.path(),
            &base,
            &otlp_env("http://otel.corp.example:4318"),
        );
        let e = health(&core).await.export.unwrap();
        assert!(!e.enabled && e.disabled_reason.contains("https"), "{e:?}");
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("admin-config.json"),
        r#"{"telemetry_export": {"endpoint": "http://127.0.0.1:1", "headers": "authorization=Bearer hdr-literal-4411"}}"#,
    )
    .unwrap();
    let core = spawn(dir.path(), &base, &[]);
    let h = health(&core).await;
    let e = h.export.as_ref().unwrap();
    assert!(!e.enabled, "{e:?}");
    assert!(
        e.disabled_reason.contains("admin") && e.disabled_reason.contains("line 1"),
        "it still says which file and where: {e:?}"
    );
    assert!(!format!("{h:?}").contains("hdr-literal"), "{h:?}");
    let kept = dir.path().join("component-health.json");
    eventually(10, "the health file", || kept.exists()).await;
    let kept = std::fs::read_to_string(kept).unwrap();
    assert!(kept.contains("telemetry"), "{kept}");
    assert!(!kept.contains("hdr-literal"), "{kept}");
}

/// A request suspended with a held reservation, settled by its invoice and
/// only then cancelled: its run ends with no loop alive, and the span, the
/// metric and the record still say one cost.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_a_run_cancelled_while_suspended_exports_the_record_of_its_end() {
    let (keys, signed) = priced("registry-px139-cancel");
    let (repo, root) = plain_repo(&[("notes.md", "notes\n")]);
    let reply: Reply = Arc::new(|_, results| match results {
        0 => {
            let mut p = plan();
            p["no_usage"] = json!(true);
            p
        }
        _ => {
            json!({"http_error": {"status": 400, "body": {"error": {"message": "no", "type": "invalid_request_error"}}}})
        }
    });
    let (base, _seen) = scripted_model_fn(reply).await;
    let collector = CollectorProcess::start();
    let dir = tempfile::tempdir().unwrap();
    let mut extra = otlp_env(&collector.base);
    extra.push(("MODBIT_REGISTRY_KEYS", keys.as_str()));
    let core = spawn(dir.path(), &base, &extra);
    let mut c = core.client().await;
    activate_registry(&mut c, &signed).await;
    let (session, g) = session_with_lease(&mut c, 0x11).await;
    let (task, _) = quick_task(&mut c, &session, g, &root, 0x12).await;
    let held = total_of(&mut c, &task).await;
    settle_unknown_usage(&mut c, &task).await;
    let settled = total_of(&mut c, &task).await;
    assert!(0 < settled && settled < held, "{settled} of {held}");
    cancel(&mut c, &task, g).await;
    let run = run_span(&collector, &task).await;
    assert_eq!(attr(&run, "modbit.run.state"), Some(json!("CANCELLED")));
    assert_eq!(total_of(&mut c, &task).await, settled);
    assert_eq!(int(&run, "modbit.cost.minor"), settled);
    eventually(30, "the metric to equal the record", || {
        collector.metric_value("modbit.cost", "", "") == Some(settled)
    })
    .await;
    drop(repo);
}

/// A run the Core's death cut off and a person then cancelled has cost what
/// it cost: the metrics hold it too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_a_run_cut_off_by_a_kill_and_then_cancelled_is_in_the_metrics() {
    let (keys, signed) = priced("registry-px139-kill");
    let (repo, root) = plain_repo(&[("notes.md", "notes\n")]);
    let reply: Reply = Arc::new(|_, results| match results {
        0 => plan(),
        _ => json!({"delay_ms": 120_000, "text": "late"}),
    });
    let (base, seen) = scripted_model_fn(reply).await;
    let collector = CollectorProcess::start();
    let dir = tempfile::tempdir().unwrap();
    let mut extra = otlp_env(&collector.base);
    extra.push(("MODBIT_REGISTRY_KEYS", keys.as_str()));
    let mut core = spawn(dir.path(), &base, &extra);
    let mut c = core.client().await;
    activate_registry(&mut c, &signed).await;
    let (session, g) = session_with_lease(&mut c, 0x11).await;
    let task = create_task(&mut c, &session, g, &root, 0x12, "local_trusted", "note").await;
    start_task(&mut c, &task, g, 0x13, "gpt-5-mini").await;
    eventually(60, "the second request in flight", || {
        seen.lock().unwrap().len() >= 2
    })
    .await;
    core.kill();
    let core = spawn(dir.path(), &base, &extra);
    let mut c = core.client().await;
    cancel(&mut c, &task, g).await;
    let run = run_span(&collector, &task).await;
    let rec = outcome(&mut c, &task).await;
    let total = rec["cost"]["total_minor"].as_i64().unwrap();
    assert!(total > 0, "{rec}");
    assert_eq!(int(&run, "modbit.cost.minor"), total);
    eventually(30, "the metric to equal the record", || {
        collector.metric_value("modbit.cost", "", "") == Some(total)
    })
    .await;
    assert_eq!(
        collector.metric_value("modbit.tokens", "modbit.token.type", "input"),
        rec["cost"]["input_tokens"].as_i64()
    );
    drop(repo);
}

/// An invoice lowers a request's record after the metric was exported: the
/// metric follows it down, and after a restart by the difference, so what
/// the two processes exported adds up to the records.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_an_invoice_lowers_the_cost_metric_also_across_a_restart() {
    let (keys, signed) = priced("registry-px139-invoice");
    let (repo, root) = plain_repo(&[("notes.md", "notes\n")]);
    let reply: Reply = Arc::new(|_, results| match results {
        0 => {
            let mut p = plan();
            p["no_usage"] = json!(true);
            p
        }
        _ => complete(),
    });
    let (base, _seen) = scripted_model_fn(reply).await;
    let collector = CollectorProcess::start();
    let dir = tempfile::tempdir().unwrap();
    let mut extra = otlp_env(&collector.base);
    extra.push(("MODBIT_REGISTRY_KEYS", keys.as_str()));
    let mut core = spawn(dir.path(), &base, &extra);
    let mut c = core.client().await;
    activate_registry(&mut c, &signed).await;
    let (session, g) = session_with_lease(&mut c, 0x11).await;
    let metric = || collector.metric_value("modbit.cost", "", "");
    // Within one process.
    let (one, _) = quick_task(&mut c, &session, g, &root, 0x12).await;
    let held = total_of(&mut c, &one).await;
    eventually(30, "the held cost", || metric() == Some(held)).await;
    settle_unknown_usage(&mut c, &one).await;
    let one = total_of(&mut c, &one).await;
    assert!(0 < one && one < held);
    eventually(30, "the settled cost", || metric() == Some(one)).await;
    // Across a restart.
    let (two, _) = quick_task(&mut c, &session, g, &root, 0x14).await;
    let held = total_of(&mut c, &two).await;
    eventually(30, "both requests", || metric() == Some(one + held)).await;
    core.kill();
    let core = spawn(dir.path(), &base, &extra);
    let mut c = core.client().await;
    settle_unknown_usage(&mut c, &two).await;
    let two = total_of(&mut c, &two).await;
    assert!(0 < two && two < held);
    eventually(30, "the correction, below zero", || {
        metric() == Some(two - held)
    })
    .await;
    assert_eq!((one + held) + metric().unwrap(), one + two);
    assert_eq!(collector.refused(), Vec::<String>::new());
    drop(repo);
}

/// Every loss is a number, or said to be unknown: a long partial success is
/// read whole, and an answer that breaks off is not taken for a success.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_a_long_or_broken_answer_hides_no_refused_span() {
    let (repo, root) = plain_repo(&[("notes.md", "notes\n")]);
    let (base, _seen) = scripted_model(vec![plan(), complete()], vec![]).await;
    for (cut, message) in [
        (false, "x".repeat(20_000)),
        (true, "quota".into()),
        (false, "x".repeat(2 << 20)),
    ] {
        let collector = CollectorProcess::start();
        collector.reject_spans(2);
        collector.reject_message(&message);
        if cut {
            collector.cut_answers();
        }
        let dir = tempfile::tempdir().unwrap();
        let core = spawn(dir.path(), &base, &otlp_env(&collector.base));
        let mut c = core.client().await;
        let (session, g) = session_with_lease(&mut c, 0x11).await;
        let _ = quick_task(&mut c, &session, g, &root, 0x12).await;
        let deadline = Instant::now() + Duration::from_secs(30);
        let e = loop {
            let e = health(&core).await.export.unwrap();
            if e.spans_queued > 0 && e.queue_depth == 0 {
                break e;
            }
            assert!(Instant::now() < deadline, "{e:?}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        if !cut && message.len() < 1 << 20 {
            assert_eq!(e.spans_lost, 2, "{e:?}");
            assert_eq!(e.spans_sent, e.spans_queued - 2, "{e:?}");
        } else {
            assert!(e.last_error.contains("unknown"), "{e:?}");
            component_in(&core, "telemetry", "DEGRADED").await;
        }
    }
    drop(repo);
}

/// A metrics export that failed once is forgotten once one succeeds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_a_recovered_metrics_export_is_not_reported_as_a_fault() {
    let (base, _seen) = scripted_model(vec![plan(), complete()], vec![]).await;
    let collector = CollectorProcess::start();
    collector.fail_metrics(true);
    let dir = tempfile::tempdir().unwrap();
    let core = spawn(dir.path(), &base, &otlp_env(&collector.base));
    component_in(&core, "telemetry", "DEGRADED").await;
    collector.fail_metrics(false);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let e = health(&core).await.export.unwrap();
        if e.metric_exports_ok >= 2 {
            assert_eq!(e.last_error, "", "{e:?}");
            break;
        }
        assert!(Instant::now() < deadline, "{e:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while let Some(t) = component(&core, "telemetry").await
        && t.state == "DEGRADED"
    {
        assert!(Instant::now() < deadline, "{t:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The exporter's place in the log, lost: what it had not delivered is not
/// guessed at, and the next runs are exported.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_a_place_in_the_log_that_cannot_be_read_is_said_and_the_export_goes_on() {
    let (repo, root) = plain_repo(&[("notes.md", "notes\n")]);
    let (base, _seen) = scripted_model(vec![plan(), complete()], vec![]).await;
    let collector = CollectorProcess::start();
    let dir = tempfile::tempdir().unwrap();
    let mut core = spawn(dir.path(), &base, &otlp_env(&collector.base));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x11).await;
    let (first, _) = quick_task(&mut c, &session, g, &root, 0x12).await;
    run_span(&collector, &first).await;
    core.kill();
    std::fs::write(dir.path().join("otlp-cursor.json"), "").unwrap();
    let core = spawn(dir.path(), &base, &otlp_env(&collector.base));
    let t = component_in(&core, "telemetry", "DEGRADED").await;
    assert!(t.detail.contains("otlp-cursor.json"), "{t:?}");
    let mut c = core.client().await;
    let (next, _) = quick_task(&mut c, &session, g, &root, 0x14).await;
    run_span(&collector, &next).await;
    drop(repo);
}

/// A place in the log that could not be kept is a fault until it is kept, not
/// until some later run happens to be exported.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_a_place_that_is_kept_again_is_no_longer_a_fault() {
    let (repo, root) = plain_repo(&[("notes.md", "notes\n")]);
    let (base, _seen) = scripted_model(vec![plan(), complete()], vec![]).await;
    let collector = CollectorProcess::start();
    let dir = tempfile::tempdir().unwrap();
    // The file is written beside its place first: a directory there makes
    // every write fail.
    let blocked = dir.path().join("otlp-cursor.json.tmp");
    // (The Core may be writing there now, or have been killed while it was.)
    let block = || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while let Err(e) = std::fs::create_dir(&blocked) {
            assert!(Instant::now() < deadline, "{e}");
            let _ = std::fs::remove_file(&blocked);
        }
    };
    let recovered = async |core: &CoreProcess, what: &str| {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let e = health(core).await.export.unwrap();
            let t = component(core, "telemetry").await;
            if e.last_error.is_empty() && t.as_ref().is_some_and(|t| t.state != "DEGRADED") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "{what}: kept again and still a fault: {t:?} {e:?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let mut core = spawn(dir.path(), &base, &otlp_env(&collector.base));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x11).await;
    block();
    let (task, _) = quick_task(&mut c, &session, g, &root, 0x12).await;
    run_span(&collector, &task).await;
    let t = component_in(&core, "telemetry", "DEGRADED").await;
    assert!(t.detail.contains("cannot be written"), "{t:?}");
    std::fs::remove_dir(&blocked).unwrap();
    recovered(&core, "in a running Core").await;
    core.kill();

    // The same when the first write of a start fails.
    block();
    let core = spawn(dir.path(), &base, &otlp_env(&collector.base));
    let t = component_in(&core, "telemetry", "DEGRADED").await;
    assert!(t.detail.contains("cannot be written"), "{t:?}");
    std::fs::remove_dir(&blocked).unwrap();
    recovered(&core, "at a start").await;
    drop(repo);
}

/// The store was replaced and the exporter's place was not: the off periods
/// in it are offsets of a log that is gone, and withhold nothing of this one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_an_off_period_of_a_log_that_is_gone_withholds_nothing() {
    let (repo, root) = plain_repo(&[("notes.md", "notes\n")]);
    let (base, _seen) = scripted_model(vec![plan(), complete()], vec![]).await;
    let collector = CollectorProcess::start();
    let dir = tempfile::tempdir().unwrap();
    let mut core = spawn(dir.path(), &base, &[]);
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x11).await;
    for n in 0..3 {
        quick_task(&mut c, &session, g, &root, 0x20 + 2 * n).await;
    }
    core.kill();
    let mut core = spawn(dir.path(), &base, &otlp_env(&collector.base));
    health(&core).await;
    core.kill();
    let kept = std::fs::read_to_string(dir.path().join("otlp-cursor.json")).unwrap();
    let kept: Value = serde_json::from_str(&kept).unwrap();
    assert!(kept["off"][0][1].as_u64().unwrap() > 100, "{kept}");

    std::fs::remove_dir_all(dir.path().join("core")).unwrap();
    let core = spawn(dir.path(), &base, &otlp_env(&collector.base));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x12).await;
    let (task, _) = quick_task(&mut c, &session, g, &root, 0x30).await;
    run_span(&collector, &task).await;
    drop(repo);
}

/// A Core that died after it took its boot from the store and before it kept
/// a place looks to the next one as a Core that did not export. What is then
/// withheld is said at once, also when the last thing known of the exporter
/// is that it was well, and the next runs are exported.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_139_a_start_that_died_before_its_exporter_began_is_said() {
    let (repo, root) = plain_repo(&[("notes.md", "notes\n")]);
    let (base, _seen) = scripted_model(vec![plan(), complete()], vec![]).await;
    let collector = CollectorProcess::start();
    let dir = tempfile::tempdir().unwrap();
    let mut core = spawn(dir.path(), &base, &otlp_env(&collector.base));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x11).await;
    let (first, _) = quick_task(&mut c, &session, g, &root, 0x12).await;
    run_span(&collector, &first).await;
    component_in(&core, "telemetry", "OK").await;
    core.kill();
    // What the Core had recorded since it last kept its place, ...
    let file = dir.path().join("otlp-cursor.json");
    let mut kept: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    kept["offset"] = json!(kept["offset"].as_u64().unwrap() - 5);
    std::fs::write(&file, kept.to_string()).unwrap();
    // ... and the dead start, as far as it came.
    modbit_event_store::EventStore::open(&dir.path().join("core"))
        .unwrap()
        .recover_on_start()
        .unwrap();
    let core = spawn(dir.path(), &base, &otlp_env(&collector.base));
    let t = telemetry_observed(&core).await;
    assert!(t.detail.contains(WITHHELD_SAID), "nobody is told: {t:?}");
    let mut c = core.client().await;
    let (next, _) = quick_task(&mut c, &session, g, &root, 0x14).await;
    run_span(&collector, &next).await;
    drop(repo);
}

/// The same against the OpenTelemetry project's own collector, which is not
/// part of this repository: what it decoded and wrote out again is one trace
/// with the parent-child links and the costs of the accounting record, the
/// metrics too, and none of the planted text.
///
/// `MODBIT_TEST_OTELCOL` is the base URL of an `otelcol` with an OTLP/HTTP
/// receiver, `MODBIT_TEST_OTELCOL_OUT` the file its `file` exporter writes
/// traces and metrics to (empty before the test).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a running otelcol: MODBIT_TEST_OTELCOL and MODBIT_TEST_OTELCOL_OUT"]
async fn qual_px_139_the_opentelemetry_projects_collector_reads_the_same_trace_and_costs() {
    let endpoint = std::env::var("MODBIT_TEST_OTELCOL").expect("MODBIT_TEST_OTELCOL");
    let out = std::env::var("MODBIT_TEST_OTELCOL_OUT").expect("MODBIT_TEST_OTELCOL_OUT");
    let written = || std::fs::read_to_string(&out).unwrap_or_default();
    assert_eq!(written(), "", "the collector's file holds another run");
    // Every `key` object under `outer`/`scope` of the lines written so far (the
    // last line may be half written).
    let read = |outer: &str, scope: &str, key: &str| -> Vec<Value> {
        let list = |v: &Value, k: &str| v[k].as_array().cloned().unwrap_or_default();
        written()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .flat_map(|v| list(&v, outer))
            .flat_map(|r| list(&r, scope))
            .flat_map(|s| list(&s, key))
            .map(|mut s| {
                // Its way to write "no parent".
                if s["parentSpanId"] == "" {
                    s.as_object_mut().unwrap().remove("parentSpanId");
                }
                s
            })
            .collect()
    };
    let spans = || read("resourceSpans", "scopeSpans", "spans");
    let runs = || -> Vec<Value> {
        let mut all = spans();
        all.retain(|s| s["name"] == "modbit.run");
        all
    };

    let (keys, signed) = priced("registry-px139-otelcol");
    let (repo, root) = plain_repo(&[
        ("notes.md", &format!("notes {FILE_SECRET}\n")),
        ("src/a/.keep", ""),
        ("src/b/.keep", ""),
    ]);
    let spawn_child = |key: &str, dir: &str| json!({"calls": [{"name": "agent.spawn", "args": {"idempotency_key": key, "objective": format!("create src/{dir}/{dir}.txt"), "write_scope": [format!("src/{dir}/")]}}]});
    let wait_child = |key: &str| json!({"calls": [{"name": "agent.wait", "args": {"idempotency_key": key, "timeout_ms": 60000}}]});
    let drop_child = |key: &str| json!({"calls": [{"name": "git.merge.abort", "args": {"child": key, "discard": true, "reason": "integration of the fixture"}}]});
    let parent = vec![
        plan_with_merge(),
        spawn_child("k1", "a"),
        spawn_child("k2", "b"),
        wait_child("k1"),
        wait_child("k2"),
        json!({"calls": [{"name": "fs.read", "args": {"path": "notes.md"}}]}),
        drop_child("k1"),
        drop_child("k2"),
        complete(),
    ];
    let (a, b) = (
        child_script("src/a", "a.txt"),
        child_script("src/b", "b.txt"),
    );
    let reply: Reply = Arc::new(move |body, results| {
        let text = body["messages"].to_string();
        let script = if text.contains("Task goal: create src/a/a.txt") {
            &a
        } else if text.contains("Task goal: create src/b/b.txt") {
            &b
        } else {
            &parent
        };
        let done = || json!({"text": "nothing further"});
        script.get(results).cloned().unwrap_or_else(done)
    });
    let (base, _seen) = scripted_model_fn(reply).await;
    let dir = tempfile::tempdir().unwrap();
    let mut extra = otlp_env(&endpoint);
    extra.push(("MODBIT_REGISTRY_KEYS", keys.as_str()));
    let core = spawn(dir.path(), &base, &extra);
    let mut c = core.client().await;
    activate_registry(&mut c, &signed).await;
    let (session, g) = session_with_lease(&mut c, 0x31).await;
    let _approver = spawn_approver(&core, &session, g).await;
    let goal = format!("delegate two files and read the notes {GOAL_SECRET}");
    let task = create_task(&mut c, &session, g, &root, 0x32, "local_trusted", &goal).await;
    start_task_turns(&mut c, &task, g, 0x33, 40).await;
    let st = wait_task(&mut c, &task, 180).await;
    assert!(!st.loop_alive && st.state == "ReadyForReview", "{st:?}");

    eventually(60, "three run spans in otelcol's file", || {
        runs().len() >= 3
    })
    .await;
    let (spans, runs) = (spans(), runs());
    assert_eq!(runs.len(), 3, "{runs:#?}");
    assert_linked(&spans);
    assert!(spans.iter().all(|s| s["traceId"] == runs[0]["traceId"]));
    let (kids, own): (Vec<&Value>, Vec<&Value>) = runs
        .iter()
        .partition(|s| s["parentSpanId"].as_str().is_some());
    assert_eq!((own.len(), kids.len()), (1, 2), "{runs:#?}");
    for kid in &kids {
        let parent = spans.iter().find(|s| s["spanId"] == kid["parentSpanId"]);
        assert_eq!(parent.unwrap()["name"], "modbit.subagent");
    }
    let rec = outcome(&mut c, &task).await;
    let cost = |key: &str| rec["cost"][key].as_i64().unwrap();
    assert!(cost("total_minor") > 0 && cost("children_minor") > 0);
    let exported = |s: &Value| int(s, "modbit.cost.minor");
    assert_eq!(exported(own[0]), cost("total_minor"));
    assert_eq!(
        kids.iter().map(|s| exported(s)).sum::<i64>(),
        cost("children_minor")
    );
    assert_eq!(
        int(own[0], "modbit.cost.subtree_minor"),
        cost("total_minor") + cost("children_minor")
    );

    // The metrics it read: the whole subtree, each request once.
    let metric_cost = || -> Option<i64> {
        let all = read("resourceMetrics", "scopeMetrics", "metrics");
        let last = all.iter().rfind(|m| m["name"] == "modbit.cost")?;
        let v = &last["sum"]["dataPoints"][0];
        let int = v["asInt"].as_str().and_then(|s| s.parse().ok());
        int.or_else(|| v["asDouble"].as_f64().map(|f| f as i64))
    };
    eventually(30, "the cost in otelcol's file", || {
        metric_cost() == Some(cost("subtree_minor"))
    })
    .await;
    let all = written();
    for planted in [GOAL_SECRET, FILE_SECRET, HEADER_SECRET, "create src/a"] {
        assert!(!all.contains(planted), "{planted} reached otelcol");
    }
    let e = health(&core).await.export.unwrap();
    assert_eq!((e.spans_lost, e.requests_failed), (0, 0), "{e:?}");
    assert_eq!(e.last_error, "", "{e:?}");
    drop(repo);
}
