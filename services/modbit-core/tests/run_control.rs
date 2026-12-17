//! QUAL-PX-050 / QUAL-PX-057 / QUAL-PX-059 on the real Core: the actual
//! `modbit-core` binary over its real socket, its real SQLite log, the real
//! Capability Kernel, tool pipeline and execution broker, a real Git
//! repository, and the repository's standard model stand-in — a scripted
//! OpenAI-compatible streaming server that records every request body.
//!
//! * PX-050: queued inputs are listed, edited, removed, reordered and sent
//!   now; they drain in order as separate turns, survive a SIGKILL of the
//!   Core, and a send-now cuts a live model stream (an aborted stream with
//!   source USER_INTERRUPT, the partial text kept) or a shell command the
//!   broker is running, then starts the next turn once.
//! * PX-057: run modes and durable allowlist rules over the kernel, with the
//!   real approval flow; the always-ask classes ask under the widest mode.
//! * PX-059: the nine categories sum to the provider-reported total.
#![cfg(unix)]

mod px_common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use modbit_protocol::client::{Client, ClientError};
use modbit_protocol::v1::{
    AddAllowRule, AllowRuleList, AllowRuleRevoked, AllowRuleView, ApprovalList,
    ContextAccountingView, EditQueuedInput, EffectReceiptList, GetContextAccounting,
    GetReviewBundle, GetRunMode, Id, InputQueued, InterruptAccepted, InterruptTask, ListAllowRules,
    ListApprovals, ListQueuedInputs, QueueInput, QueuedInputChanged, QueuedInputList,
    ReconcileToolCall, RemoveQueuedInput, ReorderQueuedInput, ResolveApproval, ResumeTask,
    ReviewBundle, RevokeAllowRule, RunModeView, SendQueuedInputNow, SetRunMode, StartTask,
    TaskResumeResult, TaskRunStarted, ToolCallReconciledAck,
};
use prost::Message;
use px_common::contained::Contained;
use px_common::*;
use serde_json::{Value, json};

// ---- commands ----

/// A command's decoded result, or its typed refusal as `(code, message)`.
async fn cmd<R: Message + Default>(
    c: &mut Client,
    command_type: &str,
    msg: impl Message,
    generation: Option<u64>,
) -> Result<R, (String, String)> {
    match c
        .command(envelope_fenced(
            rand_id(),
            command_type,
            msg.encode_to_vec(),
            generation,
        ))
        .await
    {
        Ok(ack) => Ok(Client::result(&ack).unwrap()),
        Err(ClientError::Rejected { code, message }) => Err((code, message)),
        Err(e) => panic!("{command_type}: {e}"),
    }
}

/// The same command under a fixed command id, with the raw ack's status.
async fn cmd_with_id<R: Message + Default>(
    c: &mut Client,
    command_id: Id,
    command_type: &str,
    msg: impl Message,
    generation: Option<u64>,
) -> Result<(R, i32), (String, String)> {
    match c
        .command(envelope_fenced(
            command_id,
            command_type,
            msg.encode_to_vec(),
            generation,
        ))
        .await
    {
        Ok(ack) => Ok((Client::result(&ack).unwrap(), ack.status)),
        Err(ClientError::Rejected { code, message }) => Err((code, message)),
        Err(e) => panic!("{command_type}: {e}"),
    }
}

fn code_of<T>(r: Result<T, (String, String)>) -> String {
    match r {
        Ok(_) => "OK".into(),
        Err((c, _)) => c,
    }
}

async fn queue(c: &mut Client, task: &Id, g: Option<u64>, id: &str, mode: &str, text: &str) {
    let r: Result<InputQueued, _> = cmd(
        c,
        "QueueInput",
        QueueInput {
            task_id: Some(task.clone()),
            input_id: id.into(),
            mode: mode.into(),
            text: text.into(),
        },
        g,
    )
    .await;
    r.unwrap();
}

async fn list_queue(c: &mut Client, task: &Id, settled: bool) -> QueuedInputList {
    cmd(
        c,
        "ListQueuedInputs",
        ListQueuedInputs {
            task_id: Some(task.clone()),
            include_settled: settled,
        },
        None,
    )
    .await
    .unwrap()
}

fn queued_ids(l: &QueuedInputList) -> Vec<String> {
    l.items
        .iter()
        .filter(|i| i.state == "QUEUED")
        .map(|i| i.input_id.clone())
        .collect()
}

async fn start(
    c: &mut Client,
    task: &Id,
    g: Option<u64>,
    model: &str,
    max_no_progress: u32,
) -> TaskRunStarted {
    cmd(
        c,
        "StartTask",
        StartTask {
            task_id: Some(task.clone()),
            endpoint: String::new(),
            model: model.into(),
            max_turns: 30,
            max_tool_calls: 0,
            max_no_progress_turns: max_no_progress,
            skills: vec![],
            ..Default::default()
        },
        g,
    )
    .await
    .unwrap()
}

// ---- the scripted streaming model ----

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum End {
    #[default]
    Finish,
    /// The connection stays open and silent after the chunks.
    Hang,
}

/// One scripted response.
#[derive(Clone, Debug, Default)]
struct Step {
    chunks: Vec<String>,
    gap_ms: u64,
    calls: Vec<(String, Value)>,
    end: End,
    /// What the provider reports counting (prompt, completion); default is a
    /// count derived from the request size.
    usage: Option<(u64, u64)>,
}

impl Step {
    fn text(t: &str) -> Self {
        Step {
            chunks: vec![t.into()],
            ..Step::default()
        }
    }
    fn slow(chunks: usize, gap_ms: u64) -> Self {
        Step {
            chunks: (0..chunks).map(|i| format!("word{i} ")).collect(),
            gap_ms,
            ..Step::default()
        }
    }
    fn hang_after(chunks: usize) -> Self {
        Step {
            chunks: (0..chunks).map(|i| format!("partial{i} ")).collect(),
            gap_ms: 20,
            end: End::Hang,
            ..Step::default()
        }
    }
    fn call(name: &str, args: Value) -> Self {
        Step {
            calls: vec![(name.into(), args)],
            ..Step::default()
        }
    }
}

type Script = Arc<dyn Fn(&Value, usize) -> Step + Send + Sync>;

const HEAD: &str = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nx-request-id: req_ctl\r\nconnection: close\r\ntransfer-encoding: chunked\r\n\r\n";

/// A scripted OpenAI-compatible streaming server: request `n` is answered by
/// `script(body, n)`. Every request body is recorded.
async fn model(script: Script) -> (String, Seen) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let served = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = Arc::clone(&seen);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let script = Arc::clone(&script);
            let seen = Arc::clone(&seen2);
            let n = served.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 8192];
                let (head_end, len) = loop {
                    let r = sock.read(&mut tmp).await.unwrap_or(0);
                    if r == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..r]);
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
                        break (i + 4, len);
                    }
                };
                while buf.len() < head_end + len {
                    let r = sock.read(&mut tmp).await.unwrap_or(0);
                    if r == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..r]);
                }
                let body: Value =
                    serde_json::from_slice(&buf[head_end..head_end + len]).unwrap_or_default();
                let step = script(&body, n);
                let prompt_tokens = serde_json::to_string(&body["messages"])
                    .map(|m| m.len().div_ceil(4))
                    .unwrap_or(0) as u64;
                seen.lock().unwrap().push(body);
                let write = |frame: String| {
                    let data = format!("data: {frame}\n\n");
                    format!("{:x}\r\n{}\r\n", data.len(), data).into_bytes()
                };
                let delta = |d: Value| {
                    json!({"id":"c","model":"scripted-1","choices":[{"index":0,"delta":d,"finish_reason":null}]}).to_string()
                };
                if sock.write_all(HEAD.as_bytes()).await.is_err() {
                    return;
                }
                for c in &step.chunks {
                    if sock
                        .write_all(&write(delta(json!({"content": c}))))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    let _ = sock.flush().await;
                    if step.gap_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(step.gap_ms)).await;
                    }
                }
                if step.end == End::Hang {
                    tokio::time::sleep(Duration::from_secs(600)).await;
                    return;
                }
                for (i, (name, args)) in step.calls.iter().enumerate() {
                    let _ = sock
                        .write_all(&write(delta(json!({"tool_calls":[{"index":i,"id":format!("call_{n}_{i}"),"type":"function","function":{"name":name,"arguments":args.to_string()}}]}))))
                        .await;
                }
                let finish = if step.calls.is_empty() {
                    "stop"
                } else {
                    "tool_calls"
                };
                let (prompt, completion) = step.usage.unwrap_or((prompt_tokens, 10));
                let _ = sock
                    .write_all(&write(json!({"id":"c","model":"scripted-1","choices":[{"index":0,"delta":{},"finish_reason":finish}],"usage":{"prompt_tokens":prompt,"completion_tokens":completion,"prompt_tokens_details":{"cached_tokens":0}}}).to_string()))
                    .await;
                let _ = sock.write_all(&write("[DONE]".into())).await;
                let _ = sock.write_all(b"0\r\n\r\n").await;
                let _ = sock.flush().await;
                let _ = sock.shutdown().await;
            });
        }
    });
    (format!("http://127.0.0.1:{port}"), seen)
}

/// The user-role message texts of one recorded request, in order.
fn user_texts(body: &Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .map(|m| {
            m.iter()
                .filter(|x| x["role"] == "user")
                .filter_map(|x| x["content"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// The labelled inputs (`[FOLLOW_UP] text`, `[SEND_NOW] text`, ...) the
/// request carries, in order.
fn labelled(body: &Value) -> Vec<String> {
    user_texts(body)
        .into_iter()
        .filter(|t| {
            ["[FOLLOW_UP] ", "[STEER] ", "[COLLECT] ", "[SEND_NOW] "]
                .iter()
                .any(|p| t.starts_with(p))
        })
        .collect()
}

fn env_of(base: &str, extra: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut env = model_env(base);
    for (k, v) in extra {
        env.push(((*k).into(), (*v).into()));
    }
    env
}

fn spawn(dir: &std::path::Path, env: &[(String, String)]) -> CoreProcess {
    let refs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    CoreProcess::spawn_with_env(dir, &refs)
}

/// An event's own payload (the replay shapes it as `{kind, payload}`).
fn pl(e: &Value) -> &Value {
    &e["payload"]["payload"]
}

fn kinds(events: &[Value], kind: &str) -> Vec<Value> {
    events
        .iter()
        .filter(|e| e["event_type"] == kind)
        .cloned()
        .collect()
}

/// A live subscriber on the session: every event from the start, as the
/// replay helper shapes them, collected as it arrives.
#[derive(Clone)]
struct Live(Arc<Mutex<Vec<Value>>>);

async fn live(core: &CoreProcess, session: &Id) -> Live {
    let out = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&out);
    let mut c = core.client().await;
    let session = session.clone();
    tokio::spawn(async move {
        if c.subscribe(session, 0).await.is_err() {
            return;
        }
        while let Ok(Some(e)) = c.next_event().await {
            let ev = e.event.unwrap();
            sink.lock().unwrap().push(json!({
                "offset": e.offset,
                "aggregate_type": ev.aggregate_type,
                "aggregate_id": hex::encode(&ev.aggregate_id.unwrap().value),
                "event_type": ev.event_type,
                "task_id": ev.task_id.map(|t| hex::encode(&t.value)),
                "payload": serde_json::from_slice::<Value>(&ev.payload).unwrap_or_default(),
            }));
        }
    });
    Live(out)
}

impl Live {
    fn all(&self) -> Vec<Value> {
        self.0.lock().unwrap().clone()
    }

    /// Wait until `pred` holds over what has arrived, or panic.
    async fn until(&self, secs: u64, what: &str, pred: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            let ev = self.all();
            if pred(&ev) {
                return ev;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

// =====================================================================
// PX-050
// =====================================================================

/// Queue three messages during a streaming turn: edit one, delete one,
/// reorder; they drain in the order the person left them, each as its own
/// turn, and the deleted one is never dispatched.
#[tokio::test]
async fn qual_px_050_queue_edit_delete_and_reorder_take_effect_and_drain_in_order_as_separate_turns()
 {
    let (_repo, root) = plain_repo(&[("a.txt", "alpha\n")]);
    // Turn 1 streams slowly (about 3 s) so the person queues during it; every
    // later turn answers at once.
    let (base, seen) = model(Arc::new(|_, n| {
        if n == 0 {
            Step::slow(30, 100)
        } else {
            Step::text("noted")
        }
    }))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let core = spawn(dir.path(), &env_of(&base, &[]));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    let feed = live(&core, &session).await;
    let task = create_task(&mut c, &session, g, &root, 0x11, "local_trusted", "talk").await;
    start(&mut c, &task, g, "gpt-5-mini", 8).await;
    feed.until(30, "the first delta", |e| {
        !kinds(e, "AssistantTextDelta").is_empty()
    })
    .await;
    for (id, text) in [
        ("a", "message A"),
        ("b", "message B"),
        ("c", "message C"),
        ("d", "message D"),
    ] {
        queue(&mut c, &task, g, id, "FOLLOW_UP", text).await;
    }
    // The tray lists them in the order they were queued, with position and mode.
    let l = list_queue(&mut c, &task, false).await;
    assert_eq!(queued_ids(&l), ["a", "b", "c", "d"]);
    assert_eq!(l.queued, 4);
    assert!(l.run_alive);
    assert_eq!(l.items[2].position, 3);
    assert_eq!(l.items[0].mode, "FOLLOW_UP");
    // Edit B, delete D, move C before A.
    let ch: QueuedInputChanged = cmd(
        &mut c,
        "EditQueuedInput",
        EditQueuedInput {
            task_id: Some(task.clone()),
            input_id: "b".into(),
            text: "message B edited".into(),
            mode: String::new(),
            model: String::new(),
        },
        g,
    )
    .await
    .unwrap();
    assert_eq!(ch.state, "QUEUED");
    let _: QueuedInputChanged = cmd(
        &mut c,
        "RemoveQueuedInput",
        RemoveQueuedInput {
            task_id: Some(task.clone()),
            input_id: "d".into(),
            reason: String::new(),
        },
        g,
    )
    .await
    .unwrap();
    let ch: QueuedInputChanged = cmd(
        &mut c,
        "ReorderQueuedInput",
        ReorderQueuedInput {
            task_id: Some(task.clone()),
            input_id: "c".into(),
            before_input_id: "a".into(),
        },
        g,
    )
    .await
    .unwrap();
    assert_eq!(ch.position, 1);
    let l = list_queue(&mut c, &task, true).await;
    assert_eq!(queued_ids(&l), ["c", "a", "b"]);
    assert_eq!(
        l.items.iter().find(|i| i.input_id == "b").unwrap().text,
        "message B edited"
    );
    assert!(l.items.iter().find(|i| i.input_id == "b").unwrap().edited);
    assert_eq!(
        l.items.iter().find(|i| i.input_id == "d").unwrap().state,
        "REMOVED"
    );
    // Let the run drain the queue.
    wait_task(&mut c, &task, 90).await;
    let bodies = seen.lock().unwrap().clone();
    // Each later request carries one more of the inputs, in the order left.
    let want = [
        "[FOLLOW_UP] message C",
        "[FOLLOW_UP] message A",
        "[FOLLOW_UP] message B edited",
    ];
    let mut per_request: Vec<Vec<String>> = bodies.iter().map(labelled).collect();
    per_request.retain(|l| !l.is_empty());
    assert_eq!(
        per_request.iter().map(Vec::len).collect::<Vec<_>>()[..3],
        [1, 2, 3],
        "three separate turns, one more input each: {per_request:?}"
    );
    assert_eq!(per_request[2], want, "in the order the person left them");
    for b in &bodies {
        assert!(
            !user_texts(b).iter().any(|t| t.contains("message D")),
            "a deleted input is never dispatched"
        );
        assert!(
            !user_texts(b).iter().any(|t| t == "[FOLLOW_UP] message B"),
            "the edit replaced the text"
        );
    }
    // The queue now shows them settled; the log names what each dispatch took.
    let l = list_queue(&mut c, &task, true).await;
    assert!(queued_ids(&l).is_empty());
    assert_eq!(
        l.items.iter().filter(|i| i.state == "DISPATCHED").count(),
        3
    );
    let ev = replay(&core, &session).await;
    let steered = kinds(&ev, "TaskSteered");
    let dispatched: Vec<String> = steered
        .iter()
        .flat_map(|e| pl(e)["input_ids"].as_array().cloned().unwrap_or_default())
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    assert_eq!(dispatched, ["c", "a", "b"]);
    // The conversation shows what the model was given: the edit, not what was
    // typed first, and nothing of the deleted input.
    let page: modbit_protocol::v1::TranscriptPage = cmd(
        &mut c,
        "GetTranscript",
        modbit_protocol::v1::GetTranscript {
            task_id: Some(task.clone()),
            density: modbit_protocol::v1::TranscriptDensity::Detailed as i32,
            after_row: 0,
            limit: 500,
            as_of_offset: 0,
        },
        None,
    )
    .await
    .unwrap();
    let rows: Vec<(String, String)> = page
        .rows
        .iter()
        .map(|r| (r.row_id.clone(), r.text.clone()))
        .collect();
    assert!(
        rows.contains(&("user:in:b".into(), "message B edited".into())),
        "{rows:?}"
    );
    assert!(rows.iter().any(|(id, _)| id == "user:in:a"));
    assert!(
        !rows
            .iter()
            .any(|(id, t)| id == "user:in:d" || t.contains("message D")),
        "a deleted input is not in the conversation: {rows:?}"
    );
}

async fn lease_again(c: &mut Client, session: &Id) -> Option<u64> {
    use modbit_protocol::v1::{AcquireSessionLease, SessionLeaseAcquired};
    let r: SessionLeaseAcquired = cmd(
        c,
        "AcquireSessionLease",
        AcquireSessionLease {
            session_id: Some(session.clone()),
            owner: "test".into(),
        },
        None,
    )
    .await
    .unwrap();
    Some(r.lease_generation)
}

/// `SIGKILL` of the Core with inputs queued: the edits and the order are the
/// log's, the queue is the same after recovery, and it drains in order. A
/// steering input that had been applied before a second kill is still in the
/// model's transcript when the run comes back.
#[tokio::test]
async fn qual_px_050_the_queue_survives_sigkill_and_drains_in_order_after_recovery() {
    let (_repo, root) = plain_repo(&[("a.txt", "alpha\n")]);
    let dir = tempfile::tempdir().unwrap();
    // Phase A: the model streams a little and hangs; the person queues three
    // inputs and manages them; the Core is killed with the stream open.
    let (base_a, _) = model(Arc::new(|_, _| Step::hang_after(3))).await;
    let mut core = spawn(dir.path(), &env_of(&base_a, &[]));
    let mut c = core.client().await;
    let (session, mut g) = session_with_lease(&mut c, 0x10).await;
    let feed = live(&core, &session).await;
    let task = create_task(&mut c, &session, g, &root, 0x11, "local_trusted", "talk").await;
    start(&mut c, &task, g, "gpt-5-mini", 8).await;
    feed.until(30, "the first delta", |e| {
        !kinds(e, "AssistantTextDelta").is_empty()
    })
    .await;
    for (id, text) in [("a", "message A"), ("b", "message B"), ("c", "message C")] {
        queue(&mut c, &task, g, id, "FOLLOW_UP", text).await;
    }
    let _: QueuedInputChanged = cmd(
        &mut c,
        "EditQueuedInput",
        EditQueuedInput {
            task_id: Some(task.clone()),
            input_id: "b".into(),
            text: "message B edited".into(),
            ..Default::default()
        },
        g,
    )
    .await
    .unwrap();
    let _: QueuedInputChanged = cmd(
        &mut c,
        "ReorderQueuedInput",
        ReorderQueuedInput {
            task_id: Some(task.clone()),
            input_id: "c".into(),
            before_input_id: "a".into(),
        },
        g,
    )
    .await
    .unwrap();
    let before = list_queue(&mut c, &task, false).await;
    assert_eq!(queued_ids(&before), ["c", "a", "b"]);
    drop(c);
    drop(feed);
    core.kill();
    drop(core);

    // Phase B: a new Core on the same profile. The queue is what it was.
    let (base_b, seen_b) = model(Arc::new(|_, n| {
        if n == 0 {
            Step::text("ok")
        } else {
            Step::hang_after(2)
        }
    }))
    .await;
    let mut core = spawn(dir.path(), &env_of(&base_b, &[]));
    let mut c = core.client().await;
    g = lease_again(&mut c, &session).await;
    let after = list_queue(&mut c, &task, false).await;
    assert_eq!(
        queued_ids(&after),
        ["c", "a", "b"],
        "same inputs, same order"
    );
    let b = after.items.iter().find(|i| i.input_id == "b").unwrap();
    assert_eq!(b.text, "message B edited", "the edit survived");
    assert!(!after.run_alive, "nothing runs until the person resumes");
    // Resume: the first boundary dispatches C; the second request hangs, and
    // the Core is killed with C applied and A and B still queued.
    start(&mut c, &task, g, "gpt-5-mini", 8).await;
    let deadline = Instant::now() + Duration::from_secs(60);
    while seen_b.lock().unwrap().len() < 2 {
        assert!(Instant::now() < deadline, "the second request never came");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    {
        let bodies = seen_b.lock().unwrap();
        assert_eq!(labelled(&bodies[0]), ["[FOLLOW_UP] message C"]);
    }
    {
        let bodies = seen_b.lock().unwrap();
        assert_eq!(
            labelled(&bodies[1]),
            ["[FOLLOW_UP] message C", "[FOLLOW_UP] message A"],
            "the second turn is A's"
        );
    }
    let mid = list_queue(&mut c, &task, true).await;
    assert_eq!(queued_ids(&mid), ["b"]);
    drop(c);
    core.kill();
    drop(core);

    // Phase C: the third Core. C and A were applied before the kill: the
    // model sees them again in the rebuilt transcript, and B drains after.
    let (base_c, seen_c) = model(Arc::new(|_, _| Step::text("ok"))).await;
    let core = spawn(dir.path(), &env_of(&base_c, &[]));
    let mut c = core.client().await;
    g = lease_again(&mut c, &session).await;
    let still = list_queue(&mut c, &task, false).await;
    assert_eq!(queued_ids(&still), ["b"]);
    start(&mut c, &task, g, "gpt-5-mini", 3).await;
    wait_task(&mut c, &task, 90).await;
    let bodies = seen_c.lock().unwrap().clone();
    let per: Vec<Vec<String>> = bodies.iter().map(labelled).collect();
    assert_eq!(
        per[0],
        [
            "[FOLLOW_UP] message C",
            "[FOLLOW_UP] message A",
            "[FOLLOW_UP] message B edited"
        ],
        "C and A survived in the transcript and B followed them: {per:?}"
    );
    let done = list_queue(&mut c, &task, true).await;
    assert!(queued_ids(&done).is_empty());
    assert_eq!(
        done.items
            .iter()
            .filter(|i| i.state == "DISPATCHED")
            .count(),
        3
    );
}

/// Send now on a live stream: the stream ends aborted with source
/// USER_INTERRUPT and its partial text kept, the model never sees the partial
/// text as a message, the sent input starts the next turn once, a replay of
/// the command interrupts once, and the next input is processed after it.
#[tokio::test]
async fn qual_px_050_send_now_cuts_a_live_stream_as_a_user_interrupt_and_starts_the_new_turn_once()
{
    let (_repo, root) = plain_repo(&[("a.txt", "alpha\n")]);
    let (base, seen) = model(Arc::new(|_, n| {
        if n == 0 {
            Step::hang_after(5)
        } else {
            Step::text("after the interrupt")
        }
    }))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let core = spawn(dir.path(), &env_of(&base, &[]));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    let feed = live(&core, &session).await;
    let task = create_task(&mut c, &session, g, &root, 0x11, "local_trusted", "talk").await;
    start(&mut c, &task, g, "gpt-5-mini", 3).await;
    feed.until(30, "partial text", |e| {
        !kinds(e, "AssistantTextDelta").is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    queue(&mut c, &task, g, "x", "FOLLOW_UP", "urgent please").await;
    let asked = Instant::now();
    let cmd_id = rand_id();
    let (acc, status): (InterruptAccepted, i32) = cmd_with_id(
        &mut c,
        cmd_id.clone(),
        "SendQueuedInputNow",
        SendQueuedInputNow {
            task_id: Some(task.clone()),
            input_id: "x".into(),
            interrupt_id: "int-1".into(),
            reason: String::new(),
        },
        g,
    )
    .await
    .unwrap();
    assert_eq!((acc.kind.as_str(), acc.run_alive), ("SEND_NOW", true));
    assert_eq!(status, 1, "accepted, not replayed");
    // The next input is queued behind it and is processed after it.
    queue(&mut c, &task, g, "y", "FOLLOW_UP", "and then this").await;
    let ev = feed
        .until(30, "the interrupt applied", |e| {
            !kinds(e, "TaskInterruptApplied").is_empty()
        })
        .await;
    assert!(
        asked.elapsed() < Duration::from_secs(10),
        "the stream is cut at the next safe point, not at the end of the response"
    );
    // A replay of the same command, and of the same interrupt under another
    // command id, interrupt nothing more.
    let (_, replay_status): (InterruptAccepted, i32) = cmd_with_id(
        &mut c,
        cmd_id,
        "SendQueuedInputNow",
        SendQueuedInputNow {
            task_id: Some(task.clone()),
            input_id: "x".into(),
            interrupt_id: "int-1".into(),
            reason: String::new(),
        },
        g,
    )
    .await
    .unwrap();
    assert_eq!(replay_status, 2, "a replay");
    let again: (InterruptAccepted, i32) = cmd_with_id(
        &mut c,
        rand_id(),
        "SendQueuedInputNow",
        SendQueuedInputNow {
            task_id: Some(task.clone()),
            input_id: "x".into(),
            interrupt_id: "int-1".into(),
            reason: String::new(),
        },
        g,
    )
    .await
    .unwrap();
    assert_eq!(again.1, 2, "the same interrupt id is the same interrupt");
    wait_task(&mut c, &task, 60).await;
    let ev2 = replay(&core, &session).await;
    assert!(ev2.len() >= ev.len());
    // The stream ended as an aborted stream: a typed user interrupt, its
    // partial text kept, never completed.
    let aborted = kinds(&ev2, "AssistantMessageAborted");
    assert_eq!(aborted.len(), 1, "{aborted:?}");
    assert_eq!(pl(&aborted[0])["source"], "USER_INTERRUPT");
    assert_eq!(pl(&aborted[0])["code"], "USER_SEND_NOW");
    assert!(
        kinds(&ev2, "AssistantMessageCompleted")
            .iter()
            .all(|e| e["aggregate_id"] != aborted[0]["aggregate_id"]),
        "the cut stream never completes"
    );
    let deltas: Vec<Value> = kinds(&ev2, "AssistantTextDelta")
        .into_iter()
        .filter(|d| d["aggregate_id"] == aborted[0]["aggregate_id"])
        .collect();
    assert!(!deltas.is_empty(), "the partial text stays on the log");
    assert_eq!(pl(&aborted[0])["delta_count"], deltas.len() as u64);
    // The interrupt is on the log once, and so is what it did.
    assert_eq!(kinds(&ev2, "TaskInterruptRequested").len(), 1);
    let applied = kinds(&ev2, "TaskInterruptApplied");
    assert_eq!(applied.len(), 1);
    assert_eq!(pl(&applied[0])["outcome"], "STREAM_ABORTED");
    assert_eq!(pl(&applied[0])["stream_aborted"], true);
    assert_eq!(pl(&applied[0])["next"], "DISPATCH");
    // The new turn started once, from the sent input; the partial text was
    // never put in front of the model as a message.
    let bodies = seen.lock().unwrap().clone();
    assert_eq!(labelled(&bodies[1]), ["[SEND_NOW] urgent please"]);
    for b in &bodies[1..] {
        assert!(
            !serde_json::to_string(&b["messages"])
                .unwrap()
                .contains("partial0"),
            "a cut response is not a message"
        );
    }
    assert!(
        bodies
            .iter()
            .any(|b| labelled(b) == ["[SEND_NOW] urgent please", "[FOLLOW_UP] and then this"]),
        "the next input was processed after it: {:?}",
        bodies.iter().map(labelled).collect::<Vec<_>>()
    );
    let sent_now = bodies
        .iter()
        .filter(|b| labelled(b).iter().any(|l| l.starts_with("[SEND_NOW]")))
        .count();
    assert!(sent_now >= 2, "it stays in the conversation");
    let first_with: Vec<usize> = bodies
        .iter()
        .enumerate()
        .filter(|(_, b)| labelled(b).iter().any(|l| l == "[SEND_NOW] urgent please"))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        first_with.first(),
        Some(&1),
        "it started the very next request"
    );
}

/// Send now while the model is running a long shell command: the broker
/// cancels the process, the call ends cancelled, the interrupt is recorded
/// with what it cancelled, and the next turn starts from the sent input.
#[tokio::test]
async fn qual_px_050_send_now_cancels_a_long_shell_command_through_the_broker() {
    let (_repo, root) = plain_repo(&[("a.txt", "alpha\n")]);
    let (base, seen) = model(Arc::new(|_, n| {
        if n == 0 {
            Step::call("shell.exec", json!({"argv": ["sleep", "997"]}))
        } else {
            Step::text("after the interrupt")
        }
    }))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let core = spawn(dir.path(), &env_of(&base, &[]));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    let feed = live(&core, &session).await;
    let task = create_task(&mut c, &session, g, &root, 0x11, "local_trusted", "wait").await;
    start(&mut c, &task, g, "gpt-5-mini", 3).await;
    // The command is really running.
    let deadline = Instant::now() + Duration::from_secs(60);
    while !process_running("sleep 997") {
        assert!(Instant::now() < deadline, "the command never started");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    queue(&mut c, &task, g, "x", "FOLLOW_UP", "never mind, do this").await;
    let asked = Instant::now();
    let _: InterruptAccepted = cmd(
        &mut c,
        "SendQueuedInputNow",
        SendQueuedInputNow {
            task_id: Some(task.clone()),
            input_id: "x".into(),
            interrupt_id: String::new(),
            reason: String::new(),
        },
        g,
    )
    .await
    .unwrap();
    let ev = feed
        .until(30, "the interrupt applied", |e| {
            !kinds(e, "TaskInterruptApplied").is_empty()
        })
        .await;
    assert!(
        asked.elapsed() < Duration::from_secs(15),
        "the command was cancelled, not waited out"
    );
    let applied = kinds(&ev, "TaskInterruptApplied");
    assert_eq!(pl(&applied[0])["outcome"], "TOOL_CANCELLED", "{applied:?}");
    assert_eq!(
        pl(&applied[0])["cancelled_calls"].as_array().unwrap().len(),
        1
    );
    assert_eq!(pl(&applied[0])["next"], "DISPATCH");
    // The process is gone: the broker killed it.
    let gone = Instant::now() + Duration::from_secs(15);
    while process_running("sleep 997") {
        assert!(Instant::now() < gone, "the process outlived the interrupt");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    wait_task(&mut c, &task, 60).await;
    let bodies = seen.lock().unwrap().clone();
    assert_eq!(
        labelled(&bodies[1]),
        ["[SEND_NOW] never mind, do this"],
        "the new turn started from the sent input"
    );
    // The model was told the call was cancelled, not that it failed.
    let results = serde_json::to_string(&bodies[1]["messages"]).unwrap();
    assert!(results.contains("CANCELLED"), "{results}");
    // One shell call, and it is not recorded as having succeeded.
    let ev = replay(&core, &session).await;
    assert!(kinds(&ev, "ToolCallSucceeded").is_empty());
    assert_eq!(kinds(&ev, "TaskInterruptApplied").len(), 1);
}

fn process_running(needle: &str) -> bool {
    std::process::Command::new("pgrep")
        .args(["-f", needle])
        .output()
        .map(|o| !o.stdout.is_empty())
        .unwrap_or(false)
}

/// The one process whose command line contains `needle`.
fn pid_of_command(needle: &str) -> Option<u32> {
    let out = std::process::Command::new("pgrep")
        .args(["-f", needle])
        .output()
        .ok()?;
    let pids: Vec<u32> = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .filter_map(|p| p.parse().ok())
        .collect();
    assert!(pids.len() <= 1, "one `{needle}`: {pids:?}");
    pids.first().copied()
}

fn ps_field(pid: u32, field: &str) -> String {
    let out = std::process::Command::new("ps")
        .args(["-o", &format!("{field}="), "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// The terminal broker running a command: the `modbit-execd` among the
/// command's ancestors, which must be the one this Core started for
/// `data_dir`.
fn broker_of(command_pid: u32, data_dir: &std::path::Path) -> u32 {
    let name = data_dir.file_name().unwrap().to_string_lossy().into_owned();
    let mut pid = command_pid;
    for _ in 0..8 {
        let parent: u32 = ps_field(pid, "ppid").parse().unwrap_or(0);
        if parent <= 1 {
            break;
        }
        let command = ps_field(parent, "command");
        if command.contains("modbit-execd") {
            assert!(
                command.contains(&format!("{name}/execd")),
                "the broker of this Core's data directory: {command}"
            );
            return parent;
        }
        pid = parent;
    }
    panic!("no modbit-execd among the ancestors of {command_pid}");
}

fn signal(pid: u32, sig: &str) {
    let ok = std::process::Command::new("kill")
        .args([sig, &pid.to_string()])
        .status()
        .unwrap()
        .success();
    assert!(ok, "kill {sig} {pid}");
}

/// QUAL-PX-050 negative: an interrupt during an effect whose outcome is
/// unknown does not start the new turn early. The broker running the command
/// is frozen, so it cannot report the exit; Send now is asked; the broker is
/// then killed, and the call ends with an unknown outcome inside the
/// interrupted round. The interrupt is applied as `UNKNOWN_OUTCOME` with
/// `HOLD`, the task waits for the person (`INTERRUPT_UNRECONCILED`), no model
/// request is made and the sent input stays queued, also after the call is
/// reconciled. Resumed, the run starts the new turn from that input, once.
#[tokio::test]
async fn qual_px_050_an_interrupt_during_an_unknown_outcome_effect_holds_the_new_turn_until_it_is_reconciled()
 {
    /// The command outlives its killed broker; it is reaped however the test ends.
    struct Reap(String);
    impl Drop for Reap {
        fn drop(&mut self) {
            let _ = std::process::Command::new("pkill")
                .args(["-f", &self.0])
                .status();
        }
    }
    // A duration no other run uses, so the command found is this run's own.
    let secs = (9000 + rand::random::<u16>() % 1000).to_string();
    let needle = format!("sleep {secs}");
    let _reap = Reap(needle.clone());
    let (_repo, root) = plain_repo(&[("a.txt", "alpha\n")]);
    let (base, seen) = model(Arc::new(move |_, n| {
        if n == 0 {
            Step::call("shell.exec", json!({"argv": ["sleep", secs.as_str()]}))
        } else {
            Step::text("after the reconcile")
        }
    }))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let core = spawn(dir.path(), &env_of(&base, &[]));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    let feed = live(&core, &session).await;
    let task = create_task(&mut c, &session, g, &root, 0x11, "local_trusted", "wait").await;
    start(&mut c, &task, g, "gpt-5-mini", 3).await;
    let deadline = Instant::now() + Duration::from_secs(60);
    let command = loop {
        if let Some(pid) = pid_of_command(&needle) {
            break pid;
        }
        assert!(Instant::now() < deadline, "the command never started");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    // The broker running this run's command, frozen: it cannot report the
    // exit, or anything else.
    let broker = broker_of(command, dir.path());
    signal(broker, "-STOP");
    queue(&mut c, &task, g, "x", "FOLLOW_UP", "do this instead").await;
    let acc: InterruptAccepted = cmd(
        &mut c,
        "SendQueuedInputNow",
        SendQueuedInputNow {
            task_id: Some(task.clone()),
            input_id: "x".into(),
            interrupt_id: String::new(),
            reason: String::new(),
        },
        g,
    )
    .await
    .unwrap();
    assert!(acc.run_alive, "{acc:?}");
    // The round is cut and the cancel is sent; the frozen broker never
    // answers it. Killed, it closes the connection with the exit unreported.
    tokio::time::sleep(Duration::from_millis(500)).await;
    signal(broker, "-KILL");
    let ev = feed
        .until(60, "the interrupt applied", |e| {
            !kinds(e, "TaskInterruptApplied").is_empty()
        })
        .await;
    let applied = kinds(&ev, "TaskInterruptApplied");
    assert_eq!(applied.len(), 1, "{applied:?}");
    let a = pl(&applied[0]);
    assert_eq!(a["outcome"], "UNKNOWN_OUTCOME", "{a}");
    assert_eq!(a["next"], "HOLD", "{a}");
    assert_eq!(
        a["unknown_outcome_calls"].as_array().unwrap().len(),
        1,
        "{a}"
    );
    assert!(a["cancelled_calls"].as_array().unwrap().is_empty(), "{a}");
    let st = wait_task(&mut c, &task, 30).await;
    assert!(!st.loop_alive, "{st:?}");
    assert_eq!(st.failure_code, "INTERRUPT_UNRECONCILED", "{st:?}");
    // Held: no request for a new turn, and the sent input is still queued.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "no turn started before the reconcile"
    );
    assert_eq!(queued_ids(&list_queue(&mut c, &task, false).await), ["x"]);
    // The person checks the target and reconciles the call.
    let ev = feed.all();
    let unknown = kinds(&ev, "ToolCallUnknownOutcome");
    assert_eq!(unknown.len(), 1, "{unknown:?}");
    let call = Id {
        value: hex::decode(unknown[0]["aggregate_id"].as_str().unwrap()).unwrap(),
    };
    let r: ToolCallReconciledAck = cmd(
        &mut c,
        "ReconcileToolCall",
        ReconcileToolCall {
            task_id: Some(task.clone()),
            tool_call_id: Some(call),
            resolution: "EFFECT_ABSENT".into(),
            note: "checked: the command only slept".into(),
        },
        g,
    )
    .await
    .unwrap();
    assert_eq!(r.resolution, "USER_ABSENT");
    // Reconciling alone starts nothing.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "the reconcile alone ran no turn"
    );
    assert_eq!(queued_ids(&list_queue(&mut c, &task, false).await), ["x"]);
    // Resumed, the new turn starts from the input the person sent.
    let started = start(&mut c, &task, g, "gpt-5-mini", 3).await;
    assert!(started.resumed, "{started:?}");
    wait_task(&mut c, &task, 60).await;
    let bodies = seen.lock().unwrap().clone();
    let first_with: Vec<usize> = bodies
        .iter()
        .enumerate()
        .filter(|(_, b)| {
            labelled(b)
                .iter()
                .any(|l| l == "[SEND_NOW] do this instead")
        })
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        first_with.first(),
        Some(&1),
        "the first request after the resume starts from the sent input"
    );
    let ev = replay(&core, &session).await;
    assert_eq!(kinds(&ev, "TaskInterruptApplied").len(), 1, "applied once");
    assert_eq!(kinds(&ev, "ToolCallReconciled").len(), 1);
    assert!(kinds(&ev, "ToolCallSucceeded").is_empty());
    assert!(queued_ids(&list_queue(&mut c, &task, false).await).is_empty());
}

/// Stop: the turn ends at a safe point with a user-interrupt abort that is
/// not a runtime or transport abort, the run pauses, and the person resumes it.
#[tokio::test]
async fn qual_px_050_stop_ends_the_turn_as_a_user_interrupt_pauses_the_run_and_resume_continues() {
    let (_repo, root) = plain_repo(&[("a.txt", "alpha\n")]);
    let (base, seen) = model(Arc::new(|_, n| {
        if n == 0 {
            Step::hang_after(4)
        } else {
            Step::text("back again")
        }
    }))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let core = spawn(dir.path(), &env_of(&base, &[]));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    let feed = live(&core, &session).await;
    let task = create_task(&mut c, &session, g, &root, 0x11, "local_trusted", "talk").await;
    // Nothing is running yet: there is nothing to stop.
    assert_eq!(
        code_of(
            cmd::<InterruptAccepted>(
                &mut c,
                "InterruptTask",
                InterruptTask {
                    task_id: Some(task.clone()),
                    ..Default::default()
                },
                g
            )
            .await
        ),
        "NOT_RUNNING"
    );
    start(&mut c, &task, g, "gpt-5-mini", 3).await;
    feed.until(30, "partial text", |e| {
        !kinds(e, "AssistantTextDelta").is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let asked = Instant::now();
    let acc: InterruptAccepted = cmd(
        &mut c,
        "InterruptTask",
        InterruptTask {
            task_id: Some(task.clone()),
            interrupt_id: "stop-1".into(),
            reason: String::new(),
        },
        g,
    )
    .await
    .unwrap();
    assert_eq!(acc.kind, "STOP");
    let ev = feed
        .until(30, "the run paused", |e| !kinds(e, "TaskPaused").is_empty())
        .await;
    assert!(
        asked.elapsed() < Duration::from_secs(10),
        "stop lands within seconds"
    );
    let aborted = kinds(&ev, "AssistantMessageAborted");
    assert_eq!(aborted.len(), 1);
    assert_eq!(pl(&aborted[0])["source"], "USER_INTERRUPT");
    assert_eq!(pl(&aborted[0])["code"], "USER_STOP");
    let applied = kinds(&ev, "TaskInterruptApplied");
    assert_eq!(pl(&applied[0])["next"], "PAUSE");
    assert_eq!(pl(&applied[0])["outcome"], "STREAM_ABORTED");
    // Nothing was dispatched, and only the one request was made.
    assert!(kinds(&ev, "TaskSteered").is_empty());
    assert_eq!(seen.lock().unwrap().len(), 1);
    // The person continues: a message queued while stopped is processed.
    queue(&mut c, &task, g, "after", "FOLLOW_UP", "carry on").await;
    let _: TaskResumeResult = cmd(
        &mut c,
        "ResumeTask",
        ResumeTask {
            task_id: Some(task.clone()),
            ..Default::default()
        },
        g,
    )
    .await
    .unwrap();
    wait_task(&mut c, &task, 60).await;
    let bodies = seen.lock().unwrap().clone();
    assert!(bodies.len() >= 2);
    assert_eq!(labelled(&bodies[1]), ["[FOLLOW_UP] carry on"]);
}

/// Refusals: queue commands need the session lease; a dispatched, deleted or
/// unknown input is refused; an untrusted input is not rewritten; nothing is
/// written by a refused command.
#[tokio::test]
async fn qual_px_050_queue_commands_are_fenced_and_refuse_what_cannot_change() {
    let (_repo, root) = plain_repo(&[("a.txt", "alpha\n")]);
    let (base, _seen) = model(Arc::new(|_, n| {
        if n == 0 {
            Step::slow(25, 100)
        } else {
            Step::text("ok")
        }
    }))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let core = spawn(dir.path(), &env_of(&base, &[]));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    let feed = live(&core, &session).await;
    let task = create_task(&mut c, &session, g, &root, 0x11, "local_trusted", "talk").await;
    start(&mut c, &task, g, "gpt-5-mini", 3).await;
    feed.until(30, "the first delta", |e| {
        !kinds(e, "AssistantTextDelta").is_empty()
    })
    .await;
    queue(&mut c, &task, g, "a", "FOLLOW_UP", "message A").await;
    queue(&mut c, &task, g, "b", "FOLLOW_UP", "message B").await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let before = feed.all().len();
    // No lease, or a stale one: refused, nothing written.
    for (ty, msg) in [
        (
            "EditQueuedInput",
            EditQueuedInput {
                task_id: Some(task.clone()),
                input_id: "a".into(),
                text: "sneaky".into(),
                ..Default::default()
            }
            .encode_to_vec(),
        ),
        (
            "RemoveQueuedInput",
            RemoveQueuedInput {
                task_id: Some(task.clone()),
                input_id: "a".into(),
                reason: String::new(),
            }
            .encode_to_vec(),
        ),
        (
            "ReorderQueuedInput",
            ReorderQueuedInput {
                task_id: Some(task.clone()),
                input_id: "b".into(),
                before_input_id: "a".into(),
            }
            .encode_to_vec(),
        ),
        (
            "SendQueuedInputNow",
            SendQueuedInputNow {
                task_id: Some(task.clone()),
                input_id: "a".into(),
                ..Default::default()
            }
            .encode_to_vec(),
        ),
        (
            "InterruptTask",
            InterruptTask {
                task_id: Some(task.clone()),
                ..Default::default()
            }
            .encode_to_vec(),
        ),
    ] {
        for generation in [None, g.map(|x| x + 7)] {
            let r = c
                .command(envelope_fenced(rand_id(), ty, msg.clone(), generation))
                .await;
            let code = match r {
                Err(ClientError::Rejected { code, .. }) => code,
                other => panic!("{ty} without the lease: {other:?}"),
            };
            assert!(
                code == "LEASE_REQUIRED" || code == "STALE_LEASE",
                "{ty}: {code}"
            );
        }
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let l = list_queue(&mut c, &task, false).await;
    assert_eq!(queued_ids(&l), ["a", "b"]);
    assert_eq!(l.items[0].text, "message A");
    assert!(
        !feed
            .all()
            .iter()
            .skip(before)
            .any(|e| e["event_type"].as_str().is_some_and(|t| matches!(
                t,
                "TaskInputEdited"
                    | "TaskInputRemoved"
                    | "TaskInputReordered"
                    | "TaskInterruptRequested"
            )))
    );
    // Unknown input, a blank edit, a bad mode, a missing target.
    let edit = |id: &str, text: &str, mode: &str| EditQueuedInput {
        task_id: Some(task.clone()),
        input_id: id.into(),
        text: text.into(),
        mode: mode.into(),
        model: String::new(),
    };
    assert_eq!(
        code_of(
            cmd::<QueuedInputChanged>(&mut c, "EditQueuedInput", edit("nope", "x", ""), g).await
        ),
        "UNKNOWN_INPUT"
    );
    assert_eq!(
        code_of(cmd::<QueuedInputChanged>(&mut c, "EditQueuedInput", edit("a", "", ""), g).await),
        "EMPTY_EDIT"
    );
    assert_eq!(
        code_of(
            cmd::<QueuedInputChanged>(&mut c, "EditQueuedInput", edit("a", "", "LOUD"), g).await
        ),
        "BAD_PAYLOAD"
    );
    assert_eq!(
        code_of(
            cmd::<QueuedInputChanged>(
                &mut c,
                "ReorderQueuedInput",
                ReorderQueuedInput {
                    task_id: Some(task.clone()),
                    input_id: "a".into(),
                    before_input_id: "ghost".into(),
                },
                g
            )
            .await
        ),
        "UNKNOWN_INPUT"
    );
    // A deleted input cannot be edited, reordered or sent.
    let _: QueuedInputChanged = cmd(
        &mut c,
        "RemoveQueuedInput",
        RemoveQueuedInput {
            task_id: Some(task.clone()),
            input_id: "a".into(),
            reason: String::new(),
        },
        g,
    )
    .await
    .unwrap();
    for (ty, bytes) in [
        ("EditQueuedInput", edit("a", "again", "").encode_to_vec()),
        (
            "ReorderQueuedInput",
            ReorderQueuedInput {
                task_id: Some(task.clone()),
                input_id: "a".into(),
                before_input_id: "b".into(),
            }
            .encode_to_vec(),
        ),
        (
            "SendQueuedInputNow",
            SendQueuedInputNow {
                task_id: Some(task.clone()),
                input_id: "a".into(),
                ..Default::default()
            }
            .encode_to_vec(),
        ),
        (
            "RemoveQueuedInput",
            RemoveQueuedInput {
                task_id: Some(task.clone()),
                input_id: "a".into(),
                reason: String::new(),
            }
            .encode_to_vec(),
        ),
    ] {
        let r = c.command(envelope_fenced(rand_id(), ty, bytes, g)).await;
        match r {
            Err(ClientError::Rejected { code, .. }) => {
                assert_eq!(code, "INPUT_NOT_QUEUED", "{ty}")
            }
            other => panic!("{ty} on a deleted input: {other:?}"),
        }
    }
    // Once the run has dispatched an input it is history: it cannot move.
    wait_task(&mut c, &task, 90).await;
    let l = list_queue(&mut c, &task, true).await;
    assert!(
        l.items
            .iter()
            .any(|i| i.input_id == "b" && i.state == "DISPATCHED")
    );
    let r = c
        .command(envelope_fenced(
            rand_id(),
            "ReorderQueuedInput",
            ReorderQueuedInput {
                task_id: Some(task.clone()),
                input_id: "b".into(),
                before_input_id: String::new(),
            }
            .encode_to_vec(),
            g,
        ))
        .await;
    match r {
        Err(ClientError::Rejected { code, .. }) => {
            // The run has ended, so the task may be over; either way the
            // dispatched input is refused or the whole task is closed.
            assert!(
                code == "INPUT_NOT_QUEUED" || code == "TASK_TERMINAL",
                "{code}"
            );
        }
        other => panic!("reordering a dispatched input: {other:?}"),
    }
}

// =====================================================================
// PX-057
// =====================================================================

/// The goal of the task a request belongs to (`Task goal: ...`).
fn goal_of(body: &Value) -> String {
    user_texts(body)
        .iter()
        .find_map(|t| {
            t.strip_prefix("Task goal: ")
                .map(|g| g.lines().next().unwrap_or_default().to_owned())
        })
        .unwrap_or_default()
}

fn has_tool_result(body: &Value) -> bool {
    body["messages"]
        .as_array()
        .is_some_and(|m| m.iter().any(|x| x["role"] == "tool"))
}

/// A model that runs the command its task's goal names, once, and then says it
/// is done. The commands are the ones the tests ask about.
fn command_model() -> Script {
    Arc::new(|body, _| {
        if has_tool_result(body) {
            return Step::text("done");
        }
        let argv: Vec<&str> = match goal_of(body).as_str() {
            "g-build" => vec!["mytool", "build"],
            "g-build-fast" => vec!["mytool", "build", "--fast"],
            "g-chain" => vec!["sh", "-c", "mytool build && mytool build --fast"],
            "g-redirect" => vec!["sh", "-c", "mytool build > out2.txt"],
            "g-pipe" => vec!["sh", "-c", "mytool build | cat"],
            "g-gitconfig" => vec!["git", "config", "user.name", "someone"],
            "g-outside" => vec!["touch", "../escaped.txt"],
            "g-curl" => vec!["curl", "http://127.0.0.1:9/"],
            // DR-PX-2026-10-25-017: installs of the project's own dependencies
            // and what stays gated beside them.
            "g-install" => vec!["npm", "ci"],
            "g-install-pkg" => vec!["npm", "install", "left-pad"],
            "g-install-chain" => vec!["sh", "-c", "npm ci && mytool build"],
            "g-install-curl" => vec!["sh", "-c", "npm ci && curl http://127.0.0.1:9/"],
            "g-rmrf" => vec!["rm", "-rf", "dist"],
            // A person's npm credentials by name. The shell is not asked to
            // expand the path, so the file does not exist.
            "g-secret" => vec!["cat", "~/.npmrc"],
            // A call that declares it needs more than it has (AFW-F11).
            "g-escalate" => vec!["mytool", "build"],
            _ => return Step::text("nothing to do"),
        };
        let mut args = json!({"argv": argv, "inherit_env": true});
        if goal_of(body) == "g-escalate" {
            args["escalation"] = json!("network");
        }
        Step::call("shell.exec", args)
    })
}

async fn pending_approvals(c: &mut Client, session: &Id) -> Vec<modbit_protocol::v1::ApprovalView> {
    let l: ApprovalList = cmd(
        c,
        "ListApprovals",
        ListApprovals {
            session_id: Some(session.clone()),
        },
        None,
    )
    .await
    .unwrap();
    l.approvals
        .into_iter()
        .filter(|a| a.status == "REQUESTED")
        .collect()
}

async fn receipts(c: &mut Client, task: &Id) -> Vec<modbit_protocol::v1::EffectReceiptView> {
    let l: EffectReceiptList = cmd(
        c,
        "GetEffectReceipts",
        modbit_protocol::v1::GetEffectReceipts {
            task_id: Some(task.clone()),
        },
        None,
    )
    .await
    .unwrap();
    assert!(l.chain_valid);
    l.receipts
}

async fn set_mode(
    c: &mut Client,
    task: &Id,
    g: Option<u64>,
    mode: &str,
    ack: bool,
) -> Result<RunModeView, (String, String)> {
    cmd(
        c,
        "SetRunMode",
        SetRunMode {
            task_id: Some(task.clone()),
            mode: mode.into(),
            acknowledge_risk: ack,
        },
        g,
    )
    .await
}

async fn add_rule(
    c: &mut Client,
    task: &Id,
    g: Option<u64>,
    pattern: &[&str],
    scope: &str,
    expires_at_ms: i64,
) -> Result<AllowRuleView, (String, String)> {
    cmd(
        c,
        "AddAllowRule",
        AddAllowRule {
            task_id: Some(task.clone()),
            rule_id: String::new(),
            pattern: pattern.iter().map(|s| (*s).to_owned()).collect(),
            scope: scope.into(),
            expires_at_ms,
            covers_always_ask: false,
        },
        g,
    )
    .await
}

/// A task for `goal` in the session; not yet started.
async fn task_for(
    c: &mut Client,
    session: &Id,
    g: Option<u64>,
    root: &str,
    n: u8,
    goal: &str,
) -> Id {
    create_task(c, session, g, root, n, "local_trusted", goal).await
}

/// Start `task` and wait for either an approval to appear or the run to end.
/// Returns the approvals pending for it.
async fn run_until_asked_or_done(
    c: &mut Client,
    session: &Id,
    task: &Id,
    g: Option<u64>,
) -> Vec<modbit_protocol::v1::ApprovalView> {
    start(c, task, g, "gpt-5-mini", 1).await;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let asked: Vec<_> = pending_approvals(c, session)
            .await
            .into_iter()
            .filter(|a| a.task_id.as_ref() == Some(task))
            .collect();
        if !asked.is_empty() {
            return asked;
        }
        let ack = c
            .command(envelope(
                rand_id(),
                "GetTaskStatus",
                modbit_protocol::v1::GetTaskStatus {
                    task_id: Some(task.clone()),
                }
                .encode_to_vec(),
            ))
            .await
            .unwrap();
        let st: modbit_protocol::v1::TaskStatus = Client::result(&ack).unwrap();
        if !st.loop_alive {
            return vec![];
        }
        assert!(Instant::now() < deadline, "neither asked nor finished");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn decide(
    c: &mut Client,
    a: &modbit_protocol::v1::ApprovalView,
    approve: bool,
    g: Option<u64>,
) {
    let _: modbit_protocol::v1::ApprovalResolvedAck = cmd(
        c,
        "ResolveApproval",
        ResolveApproval {
            approval_id: a.approval_id.clone(),
            approve,
            reason: String::new(),
            intent_hash: a.intent_hash.clone(),
        },
        g,
    )
    .await
    .unwrap();
}

fn scope_of(a: &modbit_protocol::v1::ApprovalView) -> Value {
    serde_json::from_str(&a.scope_json).unwrap()
}

/// In Ask a shell write asks with its exact intent; with a rule and
/// ALLOWLIST the same command runs without asking and the receipt names the
/// rule; what adds a redirection or a pipeline to the prefix asks again; a
/// compound command is covered by its sub-commands; revoking, expiry and
/// scope each make the next run ask.
#[tokio::test]
async fn qual_px_057_ask_allowlist_rules_scope_expiry_and_revocation_against_the_real_approval_flow()
 {
    let bin = Contained::new();
    let (_repo, root) = bin.repo(&[("a.txt", "alpha\n")]);
    let (base, _seen) = model(command_model()).await;
    let dir = tempfile::tempdir().unwrap();
    let core = bin.spawn(dir.path(), &env_of(&base, &[]));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    let out = std::path::Path::new(&root).join("out.txt");

    // ---- The default (DR-PX-2026-10-25-017): an attended task starts in
    // ALLOWLIST, which with no rule asks exactly as ASK does: the command asks
    // with its exact intent.
    let t1 = task_for(&mut c, &session, g, &root, 0x11, "g-build").await;
    assert_eq!(
        cmd::<RunModeView>(
            &mut c,
            "GetRunMode",
            GetRunMode {
                task_id: Some(t1.clone())
            },
            None
        )
        .await
        .unwrap()
        .mode,
        "ALLOWLIST"
    );
    let asked = run_until_asked_or_done(&mut c, &session, &t1, g).await;
    assert_eq!(asked.len(), 1, "a protected effect asks with no rule");
    assert_eq!(asked[0].tool_name, "shell.exec");
    assert_eq!(asked[0].effect_class, "ProtectedWrite");
    let scope = scope_of(&asked[0]);
    assert_eq!(scope["run_mode"], "ALLOWLIST");
    assert_eq!(scope["ask_reason"], "NOT_IN_ALLOWLIST");
    assert!(!out.exists(), "nothing ran before the person decided");
    decide(&mut c, &asked[0], true, g).await;
    wait_task(&mut c, &t1, 60).await;
    assert!(out.exists(), "the approved command really ran");
    let r1 = receipts(&mut c, &t1).await;
    assert!(
        r1.iter()
            .any(|r| r.status == "AUTHORIZED" && r.policy_decision.starts_with("approval:"))
    );
    std::fs::remove_file(&out).unwrap();

    // ---- A rule alone changes nothing in ASK, which a person can still
    // choose; moving up from it needs the person's acknowledgement; a rule is
    // refused without the lease and when its pattern is not a literal prefix.
    let t2 = task_for(&mut c, &session, g, &root, 0x12, "g-build").await;
    let v = set_mode(&mut c, &t2, g, "ASK", false).await.unwrap();
    assert_eq!(
        (v.mode.as_str(), v.acknowledged),
        ("ASK", false),
        "a move down needs no acknowledgement"
    );
    assert_eq!(
        code_of(add_rule(&mut c, &t2, None, &["mytool", "build"], "REPO", 0).await),
        "LEASE_REQUIRED"
    );
    assert_eq!(
        code_of(
            add_rule(
                &mut c,
                &t2,
                g.map(|x| x + 9),
                &["mytool", "build"],
                "REPO",
                0
            )
            .await
        ),
        "STALE_LEASE"
    );
    for (pattern, code) in [
        (vec!["mytool", "build", "|", "tee"], "PATTERN_SHELL_SYNTAX"),
        (vec!["mytool", "$(id)"], "PATTERN_SHELL_SYNTAX"),
        (vec!["sh", "-c"], "PATTERN_WRAPPER"),
        (vec!["git"], "PATTERN_TOO_BROAD"),
        (vec![], "EMPTY_PATTERN"),
    ] {
        assert_eq!(
            code_of(add_rule(&mut c, &t2, g, &pattern, "REPO", 0).await),
            code,
            "{pattern:?}"
        );
    }
    assert_eq!(
        code_of(add_rule(&mut c, &t2, g, &["mytool", "build"], "GALAXY", 0).await),
        "BAD_PAYLOAD"
    );
    assert_eq!(
        code_of(add_rule(&mut c, &t2, g, &["mytool", "build"], "USER", 1).await),
        "EXPIRY_IN_PAST"
    );
    let rule = add_rule(&mut c, &t2, g, &["mytool", "build"], "REPO", 0)
        .await
        .unwrap();
    assert_eq!(
        (rule.scope.as_str(), rule.state.as_str()),
        ("REPO", "ACTIVE")
    );
    assert_eq!(rule.scope_key, root);
    assert!(rule.created_by.starts_with("user:"));
    assert_eq!(
        code_of(set_mode(&mut c, &t2, g, "ALLOWLIST", false).await),
        "ACKNOWLEDGEMENT_REQUIRED"
    );
    assert_eq!(
        code_of(set_mode(&mut c, &t2, g, "SOMETIMES", true).await),
        "UNKNOWN_RUN_MODE"
    );
    let v = set_mode(&mut c, &t2, g, "ALLOWLIST", true).await.unwrap();
    assert_eq!(
        (v.mode.as_str(), v.acknowledged, v.session_only),
        ("ALLOWLIST", true, false)
    );
    assert_eq!(v.always_ask.len(), 7);
    assert_eq!(v.rules_in_force, 1);

    // ---- ALLOWLIST: the covered command runs without asking, and the
    // receipt names the rule.
    start(&mut c, &t2, g, "gpt-5-mini", 10).await;
    wait_task(&mut c, &t2, 60).await;
    assert!(out.exists());
    let r2 = receipts(&mut c, &t2).await;
    assert!(
        r2.iter().any(|r| r.status == "AUTHORIZED"
            && r.policy_decision == format!("allowlist:{}", rule.rule_id)),
        "the receipt names the rule: {r2:?}"
    );
    std::fs::remove_file(&out).unwrap();

    // A longer command with the prefix, and a compound whose every
    // sub-command is covered, run silently.
    for (n, goal) in [(0x13, "g-build-fast"), (0x14, "g-chain")] {
        let t = task_for(&mut c, &session, g, &root, n, goal).await;
        set_mode(&mut c, &t, g, "ALLOWLIST", true).await.unwrap();
        let asked = run_until_asked_or_done(&mut c, &session, &t, g).await;
        assert!(asked.is_empty(), "{goal}: {asked:?}");
        wait_task(&mut c, &t, 60).await;
        assert!(
            receipts(&mut c, &t)
                .await
                .iter()
                .any(|r| r.policy_decision == format!("allowlist:{}", rule.rule_id))
        );
    }

    // A redirection and a pipeline added to the matching prefix ask again.
    for (n, goal) in [(0x15, "g-redirect"), (0x16, "g-pipe")] {
        let t = task_for(&mut c, &session, g, &root, n, goal).await;
        set_mode(&mut c, &t, g, "ALLOWLIST", true).await.unwrap();
        let asked = run_until_asked_or_done(&mut c, &session, &t, g).await;
        assert_eq!(asked.len(), 1, "{goal} must ask");
        assert_eq!(
            scope_of(&asked[0])["ask_reason"],
            "NOT_IN_ALLOWLIST",
            "{goal}"
        );
        decide(&mut c, &asked[0], false, g).await;
        wait_task(&mut c, &t, 60).await;
    }
    assert!(!std::path::Path::new(&root).join("out2.txt").exists());

    // Scope: a rule for one task never matches another's command.
    let t_scoped = task_for(&mut c, &session, g, &root, 0x17, "g-build").await;
    let t_other = task_for(&mut c, &session, g, &root, 0x18, "g-build").await;
    // Revoke the repository rule first (from a live task it applies to).
    let _: AllowRuleRevoked = cmd(
        &mut c,
        "RevokeAllowRule",
        RevokeAllowRule {
            task_id: Some(t_scoped.clone()),
            rule_id: rule.rule_id.clone(),
            reason: "no longer wanted".into(),
        },
        g,
    )
    .await
    .unwrap();
    assert_eq!(
        code_of(
            cmd::<AllowRuleRevoked>(
                &mut c,
                "RevokeAllowRule",
                RevokeAllowRule {
                    task_id: Some(t_scoped.clone()),
                    rule_id: rule.rule_id.clone(),
                    reason: String::new(),
                },
                g
            )
            .await
        ),
        "RULE_NOT_ACTIVE"
    );
    assert_eq!(
        code_of(
            cmd::<AllowRuleRevoked>(
                &mut c,
                "RevokeAllowRule",
                RevokeAllowRule {
                    task_id: Some(t_scoped.clone()),
                    rule_id: "ghost".into(),
                    reason: String::new(),
                },
                g
            )
            .await
        ),
        "UNKNOWN_RULE"
    );
    // Revoked: the next run asks.
    set_mode(&mut c, &t_other, g, "ALLOWLIST", true)
        .await
        .unwrap();
    let asked = run_until_asked_or_done(&mut c, &session, &t_other, g).await;
    assert_eq!(asked.len(), 1, "a revoked rule no longer covers it");
    assert_eq!(scope_of(&asked[0])["ask_reason"], "NOT_IN_ALLOWLIST");
    decide(&mut c, &asked[0], false, g).await;
    wait_task(&mut c, &t_other, 60).await;
    let listed: AllowRuleList = cmd(
        &mut c,
        "ListAllowRules",
        ListAllowRules {
            task_id: None,
            include_inactive: true,
        },
        None,
    )
    .await
    .unwrap();
    let row = listed
        .rules
        .iter()
        .find(|r| r.rule_id == rule.rule_id)
        .unwrap();
    assert_eq!(row.state, "REVOKED");
    assert!(row.revoked_by.starts_with("user:"));
    let active: AllowRuleList = cmd(
        &mut c,
        "ListAllowRules",
        ListAllowRules {
            task_id: None,
            include_inactive: false,
        },
        None,
    )
    .await
    .unwrap();
    assert!(active.rules.is_empty());

    // Scope: a task-scoped rule applies to its own task only.
    let t_a = task_for(&mut c, &session, g, &root, 0x19, "g-build").await;
    let t_b = task_for(&mut c, &session, g, &root, 0x1a, "g-build").await;
    let task_rule = add_rule(&mut c, &t_a, g, &["mytool", "build"], "TASK", 0)
        .await
        .unwrap();
    assert_eq!(task_rule.scope_key, hex_uuid(&t_a));
    set_mode(&mut c, &t_a, g, "ALLOWLIST", true).await.unwrap();
    set_mode(&mut c, &t_b, g, "ALLOWLIST", true).await.unwrap();
    let asked = run_until_asked_or_done(&mut c, &session, &t_b, g).await;
    assert_eq!(asked.len(), 1, "a rule outside its scope never matches");
    decide(&mut c, &asked[0], false, g).await;
    wait_task(&mut c, &t_b, 60).await;
    let asked = run_until_asked_or_done(&mut c, &session, &t_a, g).await;
    assert!(asked.is_empty(), "its own task is covered");
    wait_task(&mut c, &t_a, 60).await;
    // And b cannot revoke what does not apply to it.
    let t_c = task_for(&mut c, &session, g, &root, 0x1b, "g-build").await;
    assert_eq!(
        code_of(
            cmd::<AllowRuleRevoked>(
                &mut c,
                "RevokeAllowRule",
                RevokeAllowRule {
                    task_id: Some(t_c.clone()),
                    rule_id: task_rule.rule_id.clone(),
                    reason: String::new(),
                },
                g
            )
            .await
        ),
        "RULE_OUT_OF_SCOPE"
    );

    // Expiry: a rule with a short life covers until it ends, then asks again.
    let now = now_ms();
    let expiring = add_rule(&mut c, &t_c, g, &["mytool", "build"], "USER", now + 4_000)
        .await
        .unwrap();
    assert_eq!(expiring.expires_at_ms, now + 4_000);
    let t_e1 = task_for(&mut c, &session, g, &root, 0x1c, "g-build").await;
    set_mode(&mut c, &t_e1, g, "ALLOWLIST", true).await.unwrap();
    let asked = run_until_asked_or_done(&mut c, &session, &t_e1, g).await;
    assert!(asked.is_empty(), "before expiry");
    wait_task(&mut c, &t_e1, 60).await;
    while now_ms() < now + 4_500 {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let t_e2 = task_for(&mut c, &session, g, &root, 0x1d, "g-build").await;
    set_mode(&mut c, &t_e2, g, "ALLOWLIST", true).await.unwrap();
    let asked = run_until_asked_or_done(&mut c, &session, &t_e2, g).await;
    assert_eq!(asked.len(), 1, "an expired rule asks again");
    decide(&mut c, &asked[0], false, g).await;
    wait_task(&mut c, &t_e2, 60).await;
    let listed: AllowRuleList = cmd(
        &mut c,
        "ListAllowRules",
        ListAllowRules {
            task_id: None,
            include_inactive: true,
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        listed
            .rules
            .iter()
            .find(|r| r.rule_id == expiring.rule_id)
            .unwrap()
            .state,
        "EXPIRED"
    );
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn hex_uuid(id: &Id) -> String {
    let h = hex::encode(&id.value);
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

/// The widest preset never lifts the always-ask classes; it approves the
/// in-envelope effects that are not in one; it dies with the Core process
/// while the durable modes and rules do not.
#[tokio::test]
async fn qual_px_057_always_ask_classes_ask_under_run_everything_and_run_everything_dies_with_the_process()
 {
    let bin = Contained::new();
    let (repo, root) = bin.repo(&[("a.txt", "alpha\n")]);
    let (base, _seen) = model(command_model()).await;
    let dir = tempfile::tempdir().unwrap();
    let env = env_of(&base, &[]);
    let mut core = bin.spawn(dir.path(), &env);
    let mut c = core.client().await;
    let (session, mut g) = session_with_lease(&mut c, 0x10).await;
    let out = std::path::Path::new(&root).join("out.txt");

    // A durable mode and a durable rule, to outlive the restart.
    let t_keep = task_for(&mut c, &session, g, &root, 0x11, "g-build").await;
    let keep_rule = add_rule(&mut c, &t_keep, g, &["mytool", "keep"], "REPO", 0)
        .await
        .unwrap();
    set_mode(&mut c, &t_keep, g, "ALLOWLIST_SANDBOX", true)
        .await
        .unwrap();

    // Run everything: the acknowledgement is required every time.
    let t = task_for(&mut c, &session, g, &root, 0x12, "g-build").await;
    assert_eq!(
        code_of(set_mode(&mut c, &t, g, "RUN_EVERYTHING", false).await),
        "ACKNOWLEDGEMENT_REQUIRED"
    );
    let v = set_mode(&mut c, &t, g, "RUN_EVERYTHING", true)
        .await
        .unwrap();
    assert_eq!(
        (v.mode.as_str(), v.session_only, v.acknowledged),
        ("RUN_EVERYTHING", true, true)
    );
    assert!(v.warning.contains("prompt injection"));
    assert_eq!(
        code_of(set_mode(&mut c, &t, g, "RUN_EVERYTHING", false).await),
        "ACKNOWLEDGEMENT_REQUIRED",
        "again, even in the mode it is already in"
    );
    // An in-envelope effect outside the always-ask classes runs without asking.
    let asked = run_until_asked_or_done(&mut c, &session, &t, g).await;
    assert!(asked.is_empty());
    wait_task(&mut c, &t, 60).await;
    assert!(out.exists());
    let rr = receipts(&mut c, &t).await;
    assert!(
        rr.iter()
            .any(|r| r.status == "AUTHORIZED" && r.policy_decision == "run_mode:RUN_EVERYTHING"),
        "{:?}",
        rr.iter()
            .map(|r| (r.status.clone(), r.policy_decision.clone()))
            .collect::<Vec<_>>()
    );

    // The always-ask classes ask, each with its typed reason, and nothing
    // runs until the person decides (here: denies).
    for (n, goal, class) in [
        (0x13u8, "g-gitconfig", "PROTECTED_PATH"),
        (0x14, "g-outside", "OUTSIDE_WORKSPACE_WRITE"),
        (0x15, "g-curl", "NETWORK"),
        (0x17, "g-escalate", "ESCALATION"),
    ] {
        let t = task_for(&mut c, &session, g, &root, n, goal).await;
        set_mode(&mut c, &t, g, "RUN_EVERYTHING", true)
            .await
            .unwrap();
        let asked = run_until_asked_or_done(&mut c, &session, &t, g).await;
        assert_eq!(asked.len(), 1, "{goal} must ask under Run everything");
        let scope = scope_of(&asked[0]);
        assert_eq!(scope["run_mode"], "RUN_EVERYTHING", "{goal}");
        assert_eq!(scope["ask_reason"], format!("ALWAYS_ASK:{class}"), "{goal}");
        assert_eq!(scope["ask_classes"][0], class, "{goal}");
        decide(&mut c, &asked[0], false, g).await;
        wait_task(&mut c, &t, 60).await;
    }
    assert!(
        !repo.path().parent().unwrap().join("escaped.txt").exists(),
        "the outside write never happened"
    );
    let cfg = std::process::Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["config", "--get", "user.name"])
        .output()
        .unwrap();
    assert_ne!(String::from_utf8_lossy(&cfg.stdout).trim(), "someone");

    // A person who approves one of them gets exactly one run of it, and it
    // asks again the next time: Run everything never became the approval.
    let t = task_for(&mut c, &session, g, &root, 0x16, "g-gitconfig").await;
    set_mode(&mut c, &t, g, "RUN_EVERYTHING", true)
        .await
        .unwrap();
    let asked = run_until_asked_or_done(&mut c, &session, &t, g).await;
    assert_eq!(asked.len(), 1);
    decide(&mut c, &asked[0], true, g).await;
    wait_task(&mut c, &t, 60).await;
    let cfg = std::process::Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["config", "--get", "user.name"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&cfg.stdout).trim(), "someone");

    // SIGKILL the Core. Run everything is gone with the process; the durable
    // mode and the durable rule are not.
    let t_run = t;
    drop(c);
    core.kill();
    drop(core);
    let core = bin.spawn(dir.path(), &env);
    let mut c = core.client().await;
    g = lease_again(&mut c, &session).await;
    let after = cmd::<RunModeView>(
        &mut c,
        "GetRunMode",
        GetRunMode {
            task_id: Some(t_run.clone()),
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        after.mode, "ALLOWLIST",
        "Run everything does not survive a restart; the task falls back to its default"
    );
    let kept = cmd::<RunModeView>(
        &mut c,
        "GetRunMode",
        GetRunMode {
            task_id: Some(t_keep.clone()),
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(kept.mode, "ALLOWLIST_SANDBOX", "a durable mode does");
    assert_eq!(kept.rules_in_force, 1);
    let rules: AllowRuleList = cmd(
        &mut c,
        "ListAllowRules",
        ListAllowRules {
            task_id: None,
            include_inactive: false,
        },
        None,
    )
    .await
    .unwrap();
    assert!(
        rules
            .rules
            .iter()
            .any(|r| r.rule_id == keep_rule.rule_id && r.state == "ACTIVE")
    );
    // And moving back down needs no acknowledgement.
    let v = set_mode(&mut c, &t_keep, g, "ASK", false).await.unwrap();
    assert_eq!(v.mode, "ASK");
}

/// The two other always-ask classes a command reaches: a credential store and a
/// deletion ask under Run everything, with the class as the reason. Both
/// commands are harmless if they ran (the named file and directory do not
/// exist); neither does, because the person denies them. The push class belongs
/// to the one tool that has the capability, which the model is never offered:
/// `px_048_changes.rs` proves it.
#[tokio::test]
async fn qual_px_057_a_secret_and_a_deletion_ask_under_run_everything() {
    let bin = Contained::new();
    let (_repo, root) = bin.repo(&[("a.txt", "alpha\n")]);
    let (base, _seen) = model(command_model()).await;
    let dir = tempfile::tempdir().unwrap();
    let core = bin.spawn(dir.path(), &env_of(&base, &[]));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    for (n, goal, class, effect) in [
        (0x11u8, "g-secret", "SECRET", "SecretAccess"),
        (0x12, "g-rmrf", "DELETION", "Destructive"),
    ] {
        let t = task_for(&mut c, &session, g, &root, n, goal).await;
        set_mode(&mut c, &t, g, "RUN_EVERYTHING", true)
            .await
            .unwrap();
        let asked = run_until_asked_or_done(&mut c, &session, &t, g).await;
        assert_eq!(asked.len(), 1, "{goal} must ask under Run everything");
        assert_eq!(asked[0].effect_class, effect, "{goal}");
        let scope = scope_of(&asked[0]);
        assert_eq!(scope["run_mode"], "RUN_EVERYTHING", "{goal}");
        assert_eq!(scope["ask_reason"], format!("ALWAYS_ASK:{class}"), "{goal}");
        assert_eq!(scope["ask_classes"], json!([class]), "{goal}");
        decide(&mut c, &asked[0], false, g).await;
        wait_task(&mut c, &t, 60).await;
        assert!(
            !receipts(&mut c, &t)
                .await
                .iter()
                .any(|r| r.status == "AUTHORIZED"),
            "{goal}: nothing was authorized"
        );
    }
}

// =====================================================================
// DR-PX-2026-10-25-017: autonomy presets
// =====================================================================

/// A rule made while the task is in its default mode takes effect (the
/// "Always" button on an approval card makes exactly this rule), with no
/// `SetRunMode` in between; a person who chooses ASK still gets a mode that
/// ignores every rule.
#[tokio::test]
async fn qual_px_144_a_rule_made_in_the_default_mode_takes_effect_and_ask_still_ignores_rules() {
    let bin = Contained::new();
    let (_repo, root) = bin.repo(&[("a.txt", "alpha\n")]);
    let (base, _seen) = model(command_model()).await;
    let dir = tempfile::tempdir().unwrap();
    let core = bin.spawn(dir.path(), &env_of(&base, &[]));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    let out = std::path::Path::new(&root).join("out.txt");

    // The first run asks; the person answers Always: a rule for the repository.
    let t1 = task_for(&mut c, &session, g, &root, 0x11, "g-build").await;
    let asked = run_until_asked_or_done(&mut c, &session, &t1, g).await;
    assert_eq!(asked.len(), 1);
    assert_eq!(scope_of(&asked[0])["run_mode"], "ALLOWLIST");
    let rule = add_rule(&mut c, &t1, g, &["mytool", "build"], "REPO", 0)
        .await
        .unwrap();
    decide(&mut c, &asked[0], true, g).await;
    wait_task(&mut c, &t1, 60).await;
    assert!(out.exists());
    std::fs::remove_file(&out).unwrap();

    // The next task, never given a mode, is not asked again, and the receipt
    // names the rule.
    let t2 = task_for(&mut c, &session, g, &root, 0x12, "g-build-fast").await;
    let asked = run_until_asked_or_done(&mut c, &session, &t2, g).await;
    assert!(
        asked.is_empty(),
        "the rule applies in the default mode: {asked:?}"
    );
    wait_task(&mut c, &t2, 60).await;
    assert!(out.exists());
    let r = receipts(&mut c, &t2).await;
    assert!(
        r.iter().any(|r| r.status == "AUTHORIZED"
            && r.policy_decision == format!("allowlist:{}", rule.rule_id)),
        "{r:?}"
    );
    std::fs::remove_file(&out).unwrap();

    // ASK is still a mode a person can choose, and it ignores the rule.
    let t3 = task_for(&mut c, &session, g, &root, 0x13, "g-build").await;
    set_mode(&mut c, &t3, g, "ASK", false).await.unwrap();
    let asked = run_until_asked_or_done(&mut c, &session, &t3, g).await;
    assert_eq!(
        asked.len(),
        1,
        "ASK asks although a rule covers the command"
    );
    assert_eq!(scope_of(&asked[0])["ask_reason"], "MODE_ASK");
    decide(&mut c, &asked[0], false, g).await;
    wait_task(&mut c, &t3, 60).await;
    assert!(!out.exists());
    // Going back up from ASK is a move to a mode that approves more.
    assert_eq!(
        code_of(set_mode(&mut c, &t3, g, "ALLOWLIST", false).await),
        "ACKNOWLEDGEMENT_REQUIRED"
    );
}

/// AUTONOMOUS runs the routine work of a coding task without asking (an
/// install of the project's declared dependencies, an unknown project tool),
/// keeps every other always-ask class asking, and unlike RUN_EVERYTHING it
/// survives a Core restart with the acknowledgement that set it.
#[tokio::test]
async fn qual_px_144_autonomous_installs_dependencies_without_asking_and_keeps_the_rest_gated() {
    let bin = Contained::new();
    let (_repo, root) = bin.repo(&[("a.txt", "alpha\n")]);
    std::fs::create_dir_all(std::path::Path::new(&root).join("dist")).unwrap();
    std::fs::write(std::path::Path::new(&root).join("dist/x.js"), "x").unwrap();
    let (base, _seen) = model(command_model()).await;
    let dir = tempfile::tempdir().unwrap();
    let env = env_of(&base, &[]);
    let mut core = bin.spawn(dir.path(), &env);
    let mut c = core.client().await;
    let (session, mut g) = session_with_lease(&mut c, 0x10).await;
    let npm_log = std::path::Path::new(&root).join("npm.log");
    let out = std::path::Path::new(&root).join("out.txt");

    // The preset needs the person's acknowledgement, and is durable.
    let t = task_for(&mut c, &session, g, &root, 0x11, "g-install").await;
    assert_eq!(
        code_of(set_mode(&mut c, &t, g, "AUTONOMOUS", false).await),
        "ACKNOWLEDGEMENT_REQUIRED"
    );
    let v = set_mode(&mut c, &t, g, "AUTONOMOUS", true).await.unwrap();
    assert_eq!(
        (v.mode.as_str(), v.acknowledged, v.session_only),
        ("AUTONOMOUS", true, false)
    );
    assert!(v.modes.iter().any(|m| m == "AUTONOMOUS"));
    assert!(v.warning.contains("dependencies"));

    // `npm ci` runs without a prompt and the receipt says why.
    let asked = run_until_asked_or_done(&mut c, &session, &t, g).await;
    assert!(
        asked.is_empty(),
        "a manifest install does not ask: {asked:?}"
    );
    wait_task(&mut c, &t, 60).await;
    assert_eq!(std::fs::read_to_string(&npm_log).unwrap().trim(), "ci");
    let r = receipts(&mut c, &t).await;
    assert!(
        r.iter().any(|r| r.status == "AUTHORIZED"
            && r.policy_decision == "run_mode:AUTONOMOUS:dependency_install"),
        "{:?}",
        r.iter()
            .map(|r| r.policy_decision.clone())
            .collect::<Vec<_>>()
    );
    std::fs::remove_file(&npm_log).unwrap();

    // An install followed by a project tool the classifier does not know is
    // still routine work.
    let t = task_for(&mut c, &session, g, &root, 0x12, "g-install-chain").await;
    set_mode(&mut c, &t, g, "AUTONOMOUS", true).await.unwrap();
    let asked = run_until_asked_or_done(&mut c, &session, &t, g).await;
    assert!(asked.is_empty(), "{asked:?}");
    wait_task(&mut c, &t, 60).await;
    assert!(npm_log.exists() && out.exists());
    std::fs::remove_file(&npm_log).unwrap();
    std::fs::remove_file(&out).unwrap();

    // What is not a manifest install still asks, with its typed reason, and
    // nothing ran before the person decided (here: denied).
    for (n, goal, class) in [
        (0x13u8, "g-install-pkg", "NETWORK"),
        (0x14, "g-install-curl", "NETWORK"),
        (0x15, "g-curl", "NETWORK"),
        (0x16, "g-rmrf", "DELETION"),
        (0x17, "g-gitconfig", "PROTECTED_PATH"),
        (0x18, "g-outside", "OUTSIDE_WORKSPACE_WRITE"),
    ] {
        let t = task_for(&mut c, &session, g, &root, n, goal).await;
        set_mode(&mut c, &t, g, "AUTONOMOUS", true).await.unwrap();
        let asked = run_until_asked_or_done(&mut c, &session, &t, g).await;
        assert_eq!(asked.len(), 1, "{goal} must ask under AUTONOMOUS");
        let scope = scope_of(&asked[0]);
        assert_eq!(scope["run_mode"], "AUTONOMOUS", "{goal}");
        assert_eq!(scope["ask_reason"], format!("ALWAYS_ASK:{class}"), "{goal}");
        decide(&mut c, &asked[0], false, g).await;
        wait_task(&mut c, &t, 60).await;
    }
    assert!(
        !npm_log.exists(),
        "no install ran that was not a manifest install"
    );
    assert!(
        std::path::Path::new(&root).join("dist/x.js").exists(),
        "the deletion never happened"
    );
    assert!(
        !std::path::Path::new(&root)
            .parent()
            .unwrap()
            .join("escaped.txt")
            .exists()
    );

    // RUN_EVERYTHING does not carry the install: the same command asks.
    let t = task_for(&mut c, &session, g, &root, 0x19, "g-install").await;
    set_mode(&mut c, &t, g, "RUN_EVERYTHING", true)
        .await
        .unwrap();
    let asked = run_until_asked_or_done(&mut c, &session, &t, g).await;
    assert_eq!(asked.len(), 1);
    assert_eq!(scope_of(&asked[0])["ask_reason"], "ALWAYS_ASK:NETWORK");
    decide(&mut c, &asked[0], false, g).await;
    wait_task(&mut c, &t, 60).await;

    // SIGKILL the Core before a task that was set to AUTONOMOUS runs: the mode
    // and its acknowledgement are on the log, and the run that follows is
    // judged afresh (a new lease, the envelope, the classifier) and is routine.
    let t_dur = task_for(&mut c, &session, g, &root, 0x1a, "g-install").await;
    set_mode(&mut c, &t_dur, g, "AUTONOMOUS", true)
        .await
        .unwrap();
    drop(c);
    core.kill();
    drop(core);
    core = bin.spawn(dir.path(), &env);
    let mut c = core.client().await;
    g = lease_again(&mut c, &session).await;
    let after = cmd::<RunModeView>(
        &mut c,
        "GetRunMode",
        GetRunMode {
            task_id: Some(t_dur.clone()),
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        (after.mode.as_str(), after.acknowledged, after.session_only),
        ("AUTONOMOUS", true, false),
        "a durable mode survives a restart with its acknowledgement"
    );
    let asked = run_until_asked_or_done(&mut c, &session, &t_dur, g).await;
    assert!(asked.is_empty(), "{asked:?}");
    wait_task(&mut c, &t_dur, 60).await;
    assert_eq!(std::fs::read_to_string(&npm_log).unwrap().trim(), "ci");
    drop(core);
}

// ---------------------------------------------------------------------
// PX-145: the Core verifies the model's edits itself
// ---------------------------------------------------------------------

/// The repository's own `tsc`, reached through the `node_modules/.bin/tsc` a
/// project would have. `None` (the test then says it did not run) when this
/// checkout has not installed TypeScript; in CI, which installs it first,
/// that is a failure and never a pass.
fn repo_tsc() -> Option<std::path::PathBuf> {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../node_modules/.bin/tsc");
    let found = p.canonicalize().ok().filter(|p| p.exists());
    assert!(
        found.is_some() || std::env::var_os("CI").is_none(),
        "CI must run `pnpm install` before the tests: no {}",
        p.display()
    );
    found
}

/// A committed TypeScript project whose build is broken: `files` are its
/// sources; `npm run build` is `tsc -p .` through a `node_modules/.bin/tsc`
/// that runs the checkout's TypeScript. There is no `.modbit/verification.json`
/// check: the plan the engine derives from `package.json` is all there is.
fn broken_ts_project(
    tools: &Contained,
    tsc: &std::path::Path,
    files: &[(&str, &str)],
) -> (tempfile::TempDir, String) {
    use std::os::unix::fs::PermissionsExt;
    let mut all: Vec<(&str, &str)> = vec![
        (
            "package.json",
            r#"{"name":"app","version":"1.0.0","scripts":{"build":"tsc -p ."}}"#,
        ),
        ("package-lock.json", "{}"),
        (
            "tsconfig.json",
            r#"{"compilerOptions":{"strict":true,"noEmit":true,"target":"es2020","module":"commonjs","types":[]},"include":["src"]}"#,
        ),
        (".gitignore", "node_modules/\n"),
        (".modbit/verification.json", r#"{"commands":[]}"#),
    ];
    all.extend_from_slice(files);
    let (repo, root) = tools.repo(&all);
    let bin = repo.path().join("node_modules/.bin");
    std::fs::create_dir_all(&bin).unwrap();
    let wrapper = bin.join("tsc");
    std::fs::write(
        &wrapper,
        format!("#!/bin/sh\nexec \"{}\" \"$@\"\n", tsc.display()),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    (repo, root)
}

/// The real `node` and `npm` of a project's build and what the checkout's
/// `tsc` starts, without the settings, cache and network of the person here.
fn build_tools() -> Contained {
    Contained::with_real(&["node", "npm", "basename", "dirname", "sed", "uname"])
}

/// Run the project's build the way a person would; whether it passes.
fn build_passes(tools: &Contained, root: &str) -> bool {
    tools
        .command("npm")
        .args(["run", "build", "--silent"])
        .current_dir(root)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn tool_result_count(body: &Value) -> usize {
    body["messages"]
        .as_array()
        .map(|m| m.iter().filter(|x| x["role"] == "tool").count())
        .unwrap_or(0)
}

/// The Core's automatic verification notices the request carries, in order.
fn auto_notices(body: &Value) -> Vec<String> {
    user_texts(body)
        .into_iter()
        .filter(|t| t.starts_with("[modbit: automatic verification]"))
        .collect()
}

/// The first open failure a notice names.
fn first_open_failure(notice: &str) -> String {
    let line = notice
        .lines()
        .find(|l| l.contains("open failure(s): "))
        .expect("the notice names the open failures");
    line.split("open failure(s): ")
        .nth(1)
        .unwrap()
        .split(", ")
        .next()
        .unwrap()
        .trim()
        .to_owned()
}

fn plan_call(files: &[&str]) -> Step {
    Step::call(
        "plan.update",
        json!({"outcome": "the build passes", "expected_files": files, "verification": ["npm run build"]}),
    )
}

fn replace_call(path: &str, content: &str) -> Step {
    Step::call(
        "change.apply",
        json!({"path": path, "op": "replace", "content": content}),
    )
}

fn complete_call() -> Step {
    Step::call(
        "task.complete",
        json!({"summary": "the build passes", "self_review": {"findings": []}}),
    )
}

async fn approvals_in(c: &mut Client, session: &Id) -> usize {
    let l: ApprovalList = cmd(
        c,
        "ListApprovals",
        ListApprovals {
            session_id: Some(session.clone()),
        },
        None,
    )
    .await
    .unwrap();
    l.approvals.len()
}

async fn task_state(c: &mut Client, task: &Id) -> String {
    let ack = c
        .command(envelope(
            rand_id(),
            "GetTaskStatus",
            modbit_protocol::v1::GetTaskStatus {
                task_id: Some(task.clone()),
            }
            .encode_to_vec(),
        ))
        .await
        .unwrap();
    Client::result::<modbit_protocol::v1::TaskStatus>(&ack)
        .unwrap()
        .state
}

/// "Fix my broken build." The model reads, edits and stops editing; it never
/// calls `verify.run` or `repair.attempt`. The Core runs the plan's build
/// check after the edit by itself (derived from `package.json`: `npm run
/// build` through the project's own `tsc`), tells the model the build now
/// passes, and the task completes on a COMPLETION run that repeats it. No
/// approval is asked anywhere.
#[tokio::test]
async fn qual_px_145_a_broken_typescript_build_is_verified_by_the_core_after_the_edit_and_completes()
 {
    let Some(tsc) = repo_tsc() else {
        eprintln!("SKIPPED: this checkout has no node_modules/.bin/tsc");
        return;
    };
    let tools = build_tools();
    let (_repo, root) = broken_ts_project(
        &tools,
        &tsc,
        &[("src/index.ts", "export const total: number = \"oops\";\n")],
    );
    assert!(!build_passes(&tools, &root), "the fixture really is broken");
    let script: Script = Arc::new(|body, _| {
        if let Some(n) = auto_notices(body).last() {
            return if n.contains("every mandatory check passed") {
                complete_call()
            } else {
                Step::text("the build still fails")
            };
        }
        match tool_result_count(body) {
            0 => plan_call(&["src/index.ts"]),
            1 => Step::call("fs.read", json!({"path": "src/index.ts"})),
            2 => replace_call("src/index.ts", "export const total: number = 42;\n"),
            _ => Step::text("waiting for the Core"),
        }
    });
    let (base, seen) = model(script).await;
    let dir = tempfile::tempdir().unwrap();
    let core = tools.spawn(dir.path(), &env_of(&base, &[]));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    let t = create_task(
        &mut c,
        &session,
        g,
        &root,
        0x11,
        "local_trusted",
        "The build is broken: fix the TypeScript compile error",
    )
    .await;
    start(&mut c, &t, g, "gpt-5-mini", 4).await;
    wait_task(&mut c, &t, 180).await;
    assert_eq!(task_state(&mut c, &t).await, "ReadyForReview");
    assert!(
        build_passes(&tools, &root),
        "the build passes after the run"
    );
    let events = replay(&core, &session).await;
    let delivered = kinds(&events, "AutoVerificationDelivered");
    assert_eq!(
        delivered.len(),
        1,
        "one automatic verification: {delivered:#?}"
    );
    assert_eq!(pl(&delivered[0])["ok"], true);
    // The model never asked for any of it.
    let bodies = seen.lock().unwrap().clone();
    let mentions = |name: &str| {
        bodies.iter().any(|b| {
            b["messages"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|m| m["tool_calls"].as_array().into_iter().flatten())
                .any(|c| c["function"]["name"] == name)
        })
    };
    assert!(!mentions("verify.run") && !mentions("repair.attempt"));
    // BASELINE saw the build fail before the first write.
    let base_ev = kinds(&events, "VerificationBaselineRecorded");
    assert_eq!(base_ev.len(), 1);
    assert!(
        pl(&base_ev[0])["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["status"] == "FAIL"),
        "{:#?}",
        base_ev[0]
    );
    assert_eq!(approvals_in(&mut c, &session).await, 0, "nothing asked");
}

/// Two broken files, a wrong first fix, a right second one. The Core reports
/// each failure after the edit that left it; the second notice tells the model
/// what its first attempt did and that a repeat is refused; the attempts and
/// their outcomes are on the log; the build passes at the end; nothing asked.
#[tokio::test]
async fn qual_px_145_sequential_build_failures_are_repaired_through_the_cores_own_verifications() {
    let Some(tsc) = repo_tsc() else {
        eprintln!("SKIPPED: this checkout has no node_modules/.bin/tsc");
        return;
    };
    let tools = build_tools();
    let (_repo, root) = broken_ts_project(
        &tools,
        &tsc,
        &[
            ("src/a.ts", "export const a: number = \"one\";\n"),
            ("src/b.ts", "export const b: number = \"two\";\n"),
            (
                "src/index.ts",
                "import { a } from \"./a\";\nimport { b } from \"./b\";\nexport const sum: number = a + b;\n",
            ),
        ],
    );
    assert!(!build_passes(&tools, &root));
    let script: Script = Arc::new(|body, _| {
        let notices = auto_notices(body);
        let results = tool_result_count(body);
        match (notices.len(), results) {
            (0, 0) => plan_call(&["src/a.ts", "src/b.ts"]),
            (0, 1) => Step::call("fs.read", json!({"path": "src/a.ts"})),
            (0, 2) => Step::call("fs.read", json!({"path": "src/b.ts"})),
            // Fix a.ts only: b.ts still breaks the build. The plan names b.ts
            // too, so the Core does not look at a half-made change; it looks
            // when the model stops asking for tools.
            (0, 3) => replace_call("src/a.ts", "export const a: number = 1;\n"),
            (0, 4) => Step::text("a.ts is fixed; let me see where the build stands."),
            // The Core reports b.ts; record an attempt, make a fix that does not work.
            (1, 4) => Step::call(
                "repair.attempt",
                json!({
                    "failure_signature": first_open_failure(&notices[0]),
                    "hypothesis": "b is assigned a string literal where a number is declared; quote it as a numeric string",
                    "intended_fix": "change the literal to \"2\""
                }),
            ),
            (1, 5) => replace_call("src/b.ts", "export const b: number = \"2\";\n"),
            // The Core says that did nothing; a different cause, a real fix.
            (2, 6) => Step::call(
                "repair.attempt",
                json!({
                    "failure_signature": first_open_failure(&notices[1]),
                    "hypothesis": "the declared type is number so the value must be a number literal, not any string",
                    "intended_fix": "use the number 2"
                }),
            ),
            (2, 7) => replace_call("src/b.ts", "export const b: number = 2;\n"),
            (3, _) if notices[2].contains("every mandatory check passed") => complete_call(),
            _ => Step::text("stuck"),
        }
    });
    let (base, seen) = model(script).await;
    let dir = tempfile::tempdir().unwrap();
    let core = tools.spawn(dir.path(), &env_of(&base, &[]));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    let t = create_task(
        &mut c,
        &session,
        g,
        &root,
        0x11,
        "local_trusted",
        "The build is broken in two files: fix the TypeScript compile errors",
    )
    .await;
    start(&mut c, &t, g, "gpt-5-mini", 4).await;
    wait_task(&mut c, &t, 240).await;
    assert_eq!(task_state(&mut c, &t).await, "ReadyForReview");
    assert!(build_passes(&tools, &root));
    let events = replay(&core, &session).await;
    let delivered = kinds(&events, "AutoVerificationDelivered");
    let oks: Vec<bool> = delivered
        .iter()
        .map(|e| pl(e)["ok"].as_bool().unwrap())
        .collect();
    assert_eq!(oks, vec![false, false, true], "{delivered:#?}");
    // The second notice carries the first attempt's outcome and the source the
    // diagnostics name.
    let last = seen.lock().unwrap().last().cloned().unwrap();
    let notices = auto_notices(&last);
    assert_eq!(notices.len(), 3);
    assert!(notices[0].contains("src/b.ts"), "{}", notices[0]);
    assert!(
        notices[0].contains("source the diagnostics point at:")
            && notices[0].contains(">    1  export const b: number = \"two\";"),
        "{}",
        notices[0]
    );
    assert!(
        notices[1].contains("attempt 1") && notices[1].contains("UNCHANGED"),
        "{}",
        notices[1]
    );
    assert!(
        notices[1].contains("source the diagnostics point at:")
            && notices[1].contains(">    1  export const b: number = \"2\";"),
        "the second notice quotes the source as the first attempt left it: {}",
        notices[1]
    );
    let attempts = kinds(&events, "RepairAttemptRecorded");
    let concluded = kinds(&events, "RepairAttemptConcluded");
    assert_eq!(attempts.len(), 2);
    assert_eq!(
        concluded
            .iter()
            .map(|e| pl(e)["outcome"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>(),
        vec!["UNCHANGED", "RESOLVED"]
    );
    // The desktop reads the same attempts from the review bundle, with the
    // outcome the Core recorded for each.
    let bundle: ReviewBundle = cmd(
        &mut c,
        "GetReviewBundle",
        GetReviewBundle {
            task_id: Some(t.clone()),
        },
        None,
    )
    .await
    .unwrap();
    let shown: Vec<(u32, &str)> = bundle
        .repair_attempts
        .iter()
        .map(|a| (a.ordinal, a.outcome.as_str()))
        .collect();
    assert_eq!(shown, vec![(1, "UNCHANGED"), (2, "RESOLVED")]);
    assert!(
        bundle
            .repair_attempts
            .iter()
            .all(|a| !a.hypothesis.is_empty() && !a.failure_signature.is_empty())
    );
    assert_eq!(approvals_in(&mut c, &session).await, 0, "nothing asked");
}

/// The Core is killed while the model is being asked what to do about a
/// failing build. After the restart the run resumes in the mode it was in
/// (AUTONOMOUS is durable), the model reads the same notice from the rebuilt
/// transcript, nothing the dead process did is run twice, and the task
/// completes without an approval.
#[tokio::test]
async fn qual_px_145_a_killed_core_resumes_with_the_notice_the_model_had_and_the_same_permissions()
{
    let Some(tsc) = repo_tsc() else {
        eprintln!("SKIPPED: this checkout has no node_modules/.bin/tsc");
        return;
    };
    let tools = build_tools();
    let (_repo, root) = broken_ts_project(
        &tools,
        &tsc,
        &[("src/index.ts", "export const total: number = \"oops\";\n")],
    );
    let hung = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hung2 = Arc::clone(&hung);
    let script: Script = Arc::new(move |body, _| {
        let notices = auto_notices(body);
        if let Some(n) = notices.last() {
            if n.contains("every mandatory check passed") {
                return complete_call();
            }
            // The first time the model is asked about the failure, the Core
            // dies before it answers.
            if !hung2.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return Step::hang_after(1);
            }
            return match tool_result_count(body) {
                3 => Step::call(
                    "repair.attempt",
                    json!({
                        "failure_signature": first_open_failure(n),
                        "hypothesis": "the string literal is not a number",
                        "intended_fix": "use a number"
                    }),
                ),
                4 => replace_call("src/index.ts", "export const total: number = 42;\n"),
                _ => Step::text("waiting"),
            };
        }
        match tool_result_count(body) {
            0 => plan_call(&["src/index.ts"]),
            1 => Step::call("fs.read", json!({"path": "src/index.ts"})),
            // A wrong edit that leaves the build failing differently.
            2 => replace_call(
                "src/index.ts",
                "export const total: number = \"still wrong\";\n",
            ),
            _ => Step::text("waiting"),
        }
    });
    let (base, seen) = model(script).await;
    let dir = tempfile::tempdir().unwrap();
    let env = env_of(&base, &[]);
    let mut core = tools.spawn(dir.path(), &env);
    let mut c = core.client().await;
    let (session, mut g) = session_with_lease(&mut c, 0x10).await;
    let t = create_task(
        &mut c,
        &session,
        g,
        &root,
        0x11,
        "local_trusted",
        "The build is broken: fix the TypeScript compile error",
    )
    .await;
    set_mode(&mut c, &t, g, "AUTONOMOUS", true).await.unwrap();
    start(&mut c, &t, g, "gpt-5-mini", 4).await;
    let deadline = Instant::now() + Duration::from_secs(180);
    while !hung.load(std::sync::atomic::Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "the failing notice never came");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    drop(c);
    core.kill();
    drop(core);

    let core = tools.spawn(dir.path(), &env);
    let mut c = core.client().await;
    g = lease_again(&mut c, &session).await;
    let mode = cmd::<RunModeView>(
        &mut c,
        "GetRunMode",
        GetRunMode {
            task_id: Some(t.clone()),
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        (mode.mode.as_str(), mode.acknowledged),
        ("AUTONOMOUS", true),
        "the permission survives the kill with its acknowledgement"
    );
    let resumed = start(&mut c, &t, g, "gpt-5-mini", 4).await;
    assert!(
        resumed.resumed,
        "a StartTask on an interrupted task resumes it"
    );
    let st = wait_task(&mut c, &t, 240).await;
    if st.state != "ReadyForReview" {
        let ev = replay(&core, &session).await;
        let tail: Vec<String> = ev
            .iter()
            .rev()
            .take(25)
            .map(|e| {
                format!(
                    "{} {}",
                    e["event_type"],
                    e["payload"]
                        .to_string()
                        .chars()
                        .take(200)
                        .collect::<String>()
                )
            })
            .collect();
        let sb = seen.lock().unwrap().clone();
        let counts: Vec<(usize, usize)> = sb
            .iter()
            .map(|b| (tool_result_count(b), auto_notices(b).len()))
            .collect();
        panic!(
            "state {} wait {} attention {} code {} requests(results,notices)={counts:?}\n{}",
            st.state,
            st.wait_reason,
            st.attention_reason,
            st.failure_code,
            tail.join("\n")
        );
    }
    assert!(build_passes(&tools, &root));
    // The request after the restart carried the notice the dead process
    // delivered, from the rebuilt transcript, once.
    let bodies = seen.lock().unwrap().clone();
    let after: Vec<&Value> = bodies
        .iter()
        .filter(|b| !auto_notices(b).is_empty())
        .collect();
    assert!(after.len() >= 2, "asked before and after the kill");
    assert_eq!(auto_notices(after[0]).len(), 1);
    assert_eq!(auto_notices(after[1]).len(), 1, "once, not twice");
    let events = replay(&core, &session).await;
    assert_eq!(
        auto_notices(after[0]),
        auto_notices(after[1]),
        "the same notice, word for word"
    );
    let recorded = kinds(&events, "AutoVerificationDelivered");
    assert_eq!(
        pl(&recorded[0])["notice"].as_str().map(str::trim),
        Some(auto_notices(after[1])[0].trim()),
        "and it is the one on the log"
    );
    assert_eq!(
        kinds(&events, "RunModeSet")
            .iter()
            .filter(|e| pl(e)["mode"] == "AUTONOMOUS")
            .count(),
        1
    );
    assert_eq!(approvals_in(&mut c, &session).await, 0, "nothing asked");
}

// ---------------------------------------------------------------------
// PX-146: budget windows
// ---------------------------------------------------------------------

/// A model that reads `a.txt` on its first `reads` requests and then
/// completes the task.
fn reads_then_completes(reads: usize) -> Script {
    Arc::new(move |body, _| {
        let r = tool_result_count(body);
        if r == 0 {
            plan_call(&[])
        } else if r <= reads {
            Step::call("fs.read", json!({"path": "a.txt"}))
        } else {
            complete_call()
        }
    })
}

async fn start_with(
    c: &mut Client,
    task: &Id,
    g: Option<u64>,
    max_turns: u32,
    max_tool_calls: u32,
) -> TaskRunStarted {
    cmd(
        c,
        "StartTask",
        StartTask {
            task_id: Some(task.clone()),
            endpoint: String::new(),
            model: "gpt-5-mini".into(),
            max_turns,
            max_tool_calls,
            max_no_progress_turns: 5,
            skills: vec![],
            ..Default::default()
        },
        g,
    )
    .await
    .unwrap()
}

async fn status_of(c: &mut Client, task: &Id) -> modbit_protocol::v1::TaskStatus {
    let ack = c
        .command(envelope(
            rand_id(),
            "GetTaskStatus",
            modbit_protocol::v1::GetTaskStatus {
                task_id: Some(task.clone()),
            }
            .encode_to_vec(),
        ))
        .await
        .unwrap();
    Client::result(&ack).unwrap()
}

/// The turn budget is a window: a task that used it up stops waiting for its
/// person, and resuming it with the same limits goes on from where it was
/// (it used to meet the same exhausted count at once and stop again). An
/// AUTONOMOUS task that is still making progress is given the next window
/// itself; the window count and the ceiling bound both.
#[tokio::test]
async fn qual_px_146_an_exhausted_budget_is_a_window_a_person_or_an_autonomous_run_can_continue() {
    let (_repo, root) = plain_repo(&[("a.txt", "alpha\n")]);
    let (base, seen) = model(reads_then_completes(6)).await;
    let dir = tempfile::tempdir().unwrap();
    let core = spawn(dir.path(), &env_of(&base, &[]));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;

    // Supervised: the first window ends on max_turns and the task waits.
    let t = create_task(
        &mut c,
        &session,
        g,
        &root,
        0x11,
        "local_trusted",
        "read a lot",
    )
    .await;
    start_with(&mut c, &t, g, 4, 0).await;
    let st = wait_task(&mut c, &t, 60).await;
    assert_eq!(st.state, "Waiting", "{st:?}");
    assert_eq!(st.wait_reason, "UserInput");
    assert!(
        st.attention_reason.contains("max_turns"),
        "{}",
        st.attention_reason
    );
    // The person resumes it with the same limit: it continues, it does not
    // meet the used-up count again.
    start_with(&mut c, &t, g, 4, 0).await;
    let st = wait_task(&mut c, &t, 60).await;
    assert_eq!(st.state, "ReadyForReview", "{st:?}");
    let events = replay(&core, &session).await;
    assert_eq!(kinds(&events, "HarnessBudgetExhausted").len(), 1);

    // Autonomous: the same task, no person in between.
    let t2 = create_task(
        &mut c,
        &session,
        g,
        &root,
        0x12,
        "local_trusted",
        "read a lot",
    )
    .await;
    set_mode(&mut c, &t2, g, "AUTONOMOUS", true).await.unwrap();
    start_with(&mut c, &t2, g, 4, 0).await;
    let st = wait_task(&mut c, &t2, 60).await;
    assert_eq!(st.state, "ReadyForReview", "{st:?}");
    let events = replay(&core, &session).await;
    let ext = kinds(&events, "BudgetWindowExtended");
    assert!(!ext.is_empty(), "the Core opened a window");
    assert_eq!(pl(&ext[0])["reason"], "AUTONOMOUS_PROGRESS");
    assert_eq!(pl(&ext[0])["budget"], "max_turns");
    assert_eq!(approvals_in(&mut c, &session).await, 0);

    // The tool-call budget is judged at the turn boundary and ends the run
    // as BUDGET_EXHAUSTED, not as a refusal on every call.
    let t3 = create_task(
        &mut c,
        &session,
        g,
        &root,
        0x13,
        "local_trusted",
        "read a lot",
    )
    .await;
    start_with(&mut c, &t3, g, 0, 3).await;
    let st = wait_task(&mut c, &t3, 60).await;
    assert_eq!(st.state, "Waiting", "{st:?}");
    assert!(
        st.attention_reason.contains("max_tool_calls"),
        "{}",
        st.attention_reason
    );

    // No request can lift a window above the ceiling.
    let t4 = create_task(
        &mut c,
        &session,
        g,
        &root,
        0x14,
        "local_trusted",
        "read a lot",
    )
    .await;
    start_with(&mut c, &t4, g, 1_000_000, 1_000_000).await;
    wait_task(&mut c, &t4, 60).await;
    let last = seen.lock().unwrap().last().cloned().unwrap();
    let text = last["messages"].to_string();
    assert!(
        text.contains("\\\"max_turns\\\":1000"),
        "{}",
        &text[text.len().saturating_sub(600)..]
    );
    assert!(text.contains("\\\"max_tool_calls\\\":5000"));
}

/// An AUTONOMOUS run that stops making progress is not extended: the
/// no-progress bound wins over the window.
#[tokio::test]
async fn qual_px_146_an_autonomous_run_that_makes_no_progress_is_not_extended() {
    let (_repo, root) = plain_repo(&[("a.txt", "alpha\n")]);
    let (base, _seen) = model(Arc::new(|body, _| {
        if tool_result_count(body) == 0 {
            plan_call(&[])
        } else {
            Step::text("I am thinking about it")
        }
    }))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let core = spawn(dir.path(), &env_of(&base, &[]));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    let t = create_task(&mut c, &session, g, &root, 0x11, "local_trusted", "think").await;
    set_mode(&mut c, &t, g, "AUTONOMOUS", true).await.unwrap();
    start_with(&mut c, &t, g, 40, 0).await;
    let st = wait_task(&mut c, &t, 60).await;
    assert_eq!(st.state, "Waiting", "{st:?}");
    assert_eq!(st.failure_code, "NO_PROGRESS", "{st:?}");
    let events = replay(&core, &session).await;
    assert!(kinds(&events, "BudgetWindowExtended").is_empty());

    // The window runs out while the run is already stalled, before the
    // no-progress bound is reached: the Core stops on the budget and opens no
    // window, so the stall is a person's to judge.
    let t2 = create_task(&mut c, &session, g, &root, 0x12, "local_trusted", "think").await;
    set_mode(&mut c, &t2, g, "AUTONOMOUS", true).await.unwrap();
    start_with(&mut c, &t2, g, 2, 0).await;
    let st = wait_task(&mut c, &t2, 60).await;
    assert_eq!(st.state, "Waiting", "{st:?}");
    assert!(
        st.attention_reason.contains("max_turns"),
        "a stalled run ends on its budget: {st:?}"
    );
    let events = replay(&core, &session).await;
    assert!(
        kinds(&events, "BudgetWindowExtended").is_empty(),
        "a stalled run was given another window"
    );
}

/// A subagent keeps the capsule it was admitted under: a parent a person put
/// in AUTONOMOUS does not hand the child that mode, the child cannot be put in
/// it, and a window of budget is never opened for it (its turns are a slice
/// of the parent's, reserved against the parent).
#[tokio::test(flavor = "multi_thread")]
async fn qual_px_146_a_subagent_does_not_inherit_autonomous_or_a_budget_window() {
    let reply: Script = Arc::new(|body, _| {
        let text = body["messages"].to_string();
        let r = tool_result_count(body);
        if text.contains("Task goal: write the child file") {
            return match r {
                0 => Step::call(
                    "plan.update",
                    json!({"outcome": "the file exists", "expected_files": ["child/c.txt"]}),
                ),
                1 => Step::call(
                    "change.apply",
                    json!({"path": "child/c.txt", "op": "create", "content": "from the child\n"}),
                ),
                _ => complete_call(),
            };
        }
        match r {
            0 => Step::call(
                "plan.update",
                json!({"outcome": "keep notes", "expected_files": ["notes.md"], "protected_effects": ["git.merge"]}),
            ),
            1 => Step::call(
                "agent.spawn",
                json!({"idempotency_key": "kid", "objective": "write the child file", "write_scope": ["child/"]}),
            ),
            2 => Step::call(
                "agent.wait",
                json!({"idempotency_key": "kid", "timeout_ms": 60000}),
            ),
            3 => Step::call(
                "git.merge.abort",
                json!({"child": "kid", "discard": true, "reason": "integration of the fixture"}),
            ),
            _ => complete_call(),
        }
    });
    let (_repo, root) = plain_repo(&[("notes.md", "notes\n"), ("child/.keep", "")]);
    let (base, _seen) = model(reply).await;
    let dir = tempfile::tempdir().unwrap();
    let core = spawn(dir.path(), &env_of(&base, &[]));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    let _approver = spawn_approver(&core, &session, g).await;
    let t = create_task(
        &mut c,
        &session,
        g,
        &root,
        0x11,
        "local_trusted",
        "keep notes",
    )
    .await;
    set_mode(&mut c, &t, g, "AUTONOMOUS", true).await.unwrap();
    start_with(&mut c, &t, g, 40, 0).await;
    let st = wait_task(&mut c, &t, 180).await;
    assert_eq!(st.state, "ReadyForReview", "{st:?}");

    let events = replay(&core, &session).await;
    let admitted = kinds(&events, "SubagentAdmitted");
    assert_eq!(admitted.len(), 1, "one real child was admitted");
    let child_uuid = pl(&admitted[0])["child_task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let child = Id {
        value: hex::decode(child_uuid.replace('-', "")).unwrap(),
    };
    let mode: RunModeView = cmd(
        &mut c,
        "GetRunMode",
        GetRunMode {
            task_id: Some(child.clone()),
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(mode.mode, "ASK", "the child did not inherit AUTONOMOUS");
    let refused = set_mode(&mut c, &child, g, "AUTONOMOUS", true)
        .await
        .unwrap_err();
    assert_eq!(refused.0, "UNATTENDED_SUBAGENT", "{refused:?}");
    // PX-057: nor is an allow rule made for a background agent, at any scope;
    // the same rule for the person's own task is.
    for scope in ["TASK", "REPO", "USER"] {
        let refused = add_rule(&mut c, &child, g, &["git", "status"], scope, 0)
            .await
            .unwrap_err();
        assert_eq!(refused.0, "RULE_NOT_ALLOWED", "{scope}: {refused:?}");
    }
    let rules: AllowRuleList = cmd(
        &mut c,
        "ListAllowRules",
        ListAllowRules {
            task_id: None,
            include_inactive: true,
        },
        None,
    )
    .await
    .unwrap();
    assert!(rules.rules.is_empty(), "{rules:?}");
    assert_eq!(
        child_free_rule(&mut c, &session, g, &root).await,
        "ACTIVE",
        "the refusal is about the child, not the rule"
    );
    assert!(kinds(&events, "BudgetWindowExtended").is_empty());
}

/// The state of the same rule made for a task the person attends.
async fn child_free_rule(c: &mut Client, session: &Id, g: Option<u64>, root: &str) -> String {
    let mine = task_for(c, session, g, root, 0x12, "g-build").await;
    add_rule(c, &mine, g, &["git", "status"], "TASK", 0)
        .await
        .unwrap()
        .state
}

/// A Core that dies under an AUTONOMOUS task offers it for resumption; one it
/// dies under in any other mode, and one whose session the person ended on
/// purpose, are left for the person. The resumption is the ordinary
/// `StartTask`, which finishes the task with nothing asked.
#[tokio::test]
async fn qual_px_146_an_autonomous_task_a_crash_cut_short_is_offered_for_resumption_and_nothing_else_is()
 {
    use modbit_protocol::v1::{EndSession, GetRecoveryReport, RecoveryReport, SessionEndedView};
    let (_repo, root) = plain_repo(&[("a.txt", "alpha\n")]);
    let hangs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hangs2 = Arc::clone(&hangs);
    let (base, _seen) = model(Arc::new(move |body, _| {
        if tool_result_count(body) == 0
            && hangs2.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 3
        {
            return Step::hang_after(1);
        }
        match tool_result_count(body) {
            0 => plan_call(&[]),
            _ => complete_call(),
        }
    }))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let env = env_of(&base, &[]);
    let mut core = spawn(dir.path(), &env);
    let mut c = core.client().await;
    let (s1, g1) = session_with_lease(&mut c, 0x10).await;
    let (s2, g2) = session_with_lease(&mut c, 0x30).await;
    let auto = create_task(
        &mut c,
        &s1,
        g1,
        &root,
        0x11,
        "local_trusted",
        "autonomous work",
    )
    .await;
    let plain = create_task(
        &mut c,
        &s1,
        g1,
        &root,
        0x12,
        "local_trusted",
        "supervised work",
    )
    .await;
    let ended = create_task(
        &mut c,
        &s2,
        g2,
        &root,
        0x13,
        "local_trusted",
        "autonomous but ended",
    )
    .await;
    set_mode(&mut c, &auto, g1, "AUTONOMOUS", true)
        .await
        .unwrap();
    set_mode(&mut c, &ended, g2, "AUTONOMOUS", true)
        .await
        .unwrap();
    for (t, g) in [(&auto, g1), (&plain, g1), (&ended, g2)] {
        start_with(&mut c, t, g, 20, 0).await;
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    while hangs.load(std::sync::atomic::Ordering::SeqCst) < 3 {
        assert!(
            Instant::now() < deadline,
            "the three runs never reached the model"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    // The second session is ended on purpose, without a resume.
    let _: SessionEndedView = cmd(
        &mut c,
        "EndSession",
        EndSession {
            session_id: Some(s2.clone()),
            resume_on_reopen: false,
        },
        g2,
    )
    .await
    .unwrap();
    drop(c);
    core.kill();
    drop(core);

    let core = spawn(dir.path(), &env);
    let mut c = core.client().await;
    let report: RecoveryReport = cmd(&mut c, "GetRecoveryReport", GetRecoveryReport {}, None)
        .await
        .unwrap();
    let offered: Vec<Id> = report.resume_requested_tasks.clone();
    assert_eq!(
        offered,
        vec![auto.clone()],
        "only the autonomous task the crash cut short"
    );
    // Offered is not resumed: with no client and no lease the Core runs
    // nothing of its own accord, however long it is left.
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let st = status_of(&mut c, &auto).await;
    assert!(
        !st.loop_alive && st.state != "ReadyForReview",
        "the restarted Core resumed the task by itself: {st:?}"
    );
    // Resumption is the ordinary StartTask under a fresh lease.
    let g1 = lease_again(&mut c, &s1).await;
    let r = start_with(&mut c, &auto, g1, 20, 0).await;
    assert!(r.resumed);
    let st = wait_task(&mut c, &auto, 60).await;
    assert_eq!(st.state, "ReadyForReview", "{st:?}");
    assert_eq!(approvals_in(&mut c, &s1).await, 0);
    // The others are still suspended, waiting for a person.
    for t in [&plain, &ended] {
        let st = status_of(&mut c, t).await;
        assert_ne!(st.state, "ReadyForReview", "{st:?}");
        assert!(!st.loop_alive);
    }
}

// =====================================================================
// PX-059
// =====================================================================

async fn accounting(c: &mut Client, task: &Id) -> ContextAccountingView {
    cmd(
        c,
        "GetContextAccounting",
        GetContextAccounting {
            task_id: Some(task.clone()),
        },
        None,
    )
    .await
    .unwrap()
}

fn category<'a>(
    v: &'a ContextAccountingView,
    name: &str,
) -> &'a modbit_protocol::v1::ContextCategoryView {
    v.categories.iter().find(|c| c.category == name).unwrap()
}

/// A model that reads a file on its first `reads` requests and then answers,
/// reporting a prompt size of its own for each request (so the provider's
/// count is never the estimator's).
fn reading_model(reads: usize) -> Script {
    Arc::new(move |_, n| {
        let usage = Some((2_000 + 777 * n as u64, 40));
        let mut step = if n < reads {
            Step::call("fs.read", json!({"path": "a.txt"}))
        } else {
            Step::text("that is all")
        };
        step.usage = usage;
        step
    })
}

/// A real multi-turn run: the nine categories sum to what the provider
/// reported for the last request, apportioned by the stated rule; the window
/// is the model's own and the percent follows from it; the inspector carries
/// the same breakdown; a client-supplied breakdown has no field to arrive in.
#[tokio::test]
async fn qual_px_059_the_categories_sum_to_the_provider_reported_total_and_the_window_is_the_models()
 {
    let (_repo, root) = plain_repo(&[("a.txt", "alpha\nbeta\ngamma\n")]);
    let (base, seen) = model(reading_model(3)).await;
    let dir = tempfile::tempdir().unwrap();
    let spec = "px-wide=0.1/0.2;ctx=64000;out=2048,px-narrow=0.1/0.2;ctx=16000;out=2048";
    let core = spawn(
        dir.path(),
        &env_of(&base, &[("MODBIT_OPENAI_MODELS", spec)]),
    );
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;

    // Before anything is compiled there is nothing to account for.
    let t0 = create_task(&mut c, &session, g, &root, 0x11, "local_trusted", "look").await;
    let none = accounting(&mut c, &t0).await;
    assert!(!none.available);
    assert_eq!(none.rounding_rule, "LARGEST_REMAINDER");
    assert!(none.categories.is_empty());

    start(&mut c, &t0, g, "px-wide", 3).await;
    wait_task(&mut c, &t0, 90).await;
    let bodies = seen.lock().unwrap().clone();
    let turns = bodies.len();
    assert!(turns >= 4, "a multi-turn run: {turns}");
    // The provider reported 2000 + 777 n for request n; the last one is what
    // the breakdown accounts for.
    let reported = 2_000 + 777 * (turns as u64 - 1);
    let v = accounting(&mut c, &t0).await;
    assert!(v.available);
    assert_eq!(v.total_source, "PROVIDER_REPORTED");
    assert_eq!(v.provider_reported_input, reported);
    assert_eq!(v.total_tokens, reported);
    assert_eq!(v.categories.len(), 9);
    assert_eq!(
        v.categories
            .iter()
            .map(|x| x.category.as_str())
            .collect::<Vec<_>>(),
        [
            "SYSTEM",
            "TOOLS",
            "RULES",
            "SKILLS",
            "MCP",
            "MEMORY",
            "SUMMARY",
            "SUBAGENTS",
            "CONVERSATION"
        ]
    );
    // The invariant: the categories sum exactly to the total.
    assert_eq!(
        v.categories.iter().map(|x| x.tokens).sum::<u64>(),
        v.total_tokens
    );
    // Each part is within one token of its exact share of the total.
    let est_sum: u64 = v.categories.iter().map(|x| x.estimated_tokens).sum();
    assert_eq!(est_sum, v.estimated_total);
    for cat in &v.categories {
        let exact = cat.estimated_tokens as f64 * v.total_tokens as f64 / est_sum as f64;
        assert!(
            (cat.tokens as f64 - exact).abs() < 1.0,
            "{}: {} vs {exact}",
            cat.category,
            cat.tokens
        );
    }
    // The estimator's own count is reported beside the provider's, with the
    // error it observed and the bound it declares.
    assert_eq!(
        v.estimator_error_bp as u64,
        v.estimated_total.abs_diff(reported) * 10_000 / reported
    );
    assert_eq!(v.declared_error_bp, 2500);
    // What the request is made of is non-zero where the request has it.
    assert!(category(&v, "SYSTEM").tokens > 0);
    assert!(category(&v, "TOOLS").tokens > 0);
    assert!(category(&v, "CONVERSATION").tokens > 0);
    assert!(!category(&v, "TOOLS").sources.is_empty(), "the tool names");
    assert!(category(&v, "TOOLS").sources.iter().any(|n| n == "fs.read"));
    assert!(
        category(&v, "SUBAGENTS").tokens > 0,
        "agent.* definitions and the delegation rule"
    );
    assert!(
        category(&v, "SUBAGENTS")
            .sources
            .iter()
            .any(|n| n == "agent.spawn")
    );
    assert_eq!(category(&v, "MEMORY").tokens, 0, "no memory was injected");
    assert!(category(&v, "SYSTEM").share_bp > 0);
    assert!(
        v.categories
            .iter()
            .map(|x| u64::from(x.share_bp))
            .sum::<u64>()
            .abs_diff(10_000)
            < 10,
        "the shares add up to the whole"
    );
    // The model-aware window and the percent.
    assert_eq!(
        (v.window_tokens, v.window_source.as_str()),
        (64_000, "ENDPOINT")
    );
    assert_eq!(v.used_bp as u64, reported * 10_000 / 64_000);
    assert_eq!(
        (v.endpoint.as_str(), v.model.as_str()),
        ("openai", "px-wide")
    );
    assert_eq!(v.turn_ordinal as usize, turns);
    // The same figures are in the inspector.
    let ack = c
        .command(envelope(
            rand_id(),
            "GetContextInspector",
            modbit_protocol::v1::GetContextInspector {
                task_id: Some(t0.clone()),
            }
            .encode_to_vec(),
        ))
        .await
        .unwrap();
    let ins: modbit_protocol::v1::ContextInspectorView = Client::result(&ack).unwrap();
    let a = ins.accounting.expect("the inspector carries the breakdown");
    assert_eq!(a.total_tokens, v.total_tokens);
    assert_eq!(
        a.categories.iter().map(|x| x.tokens).collect::<Vec<_>>(),
        v.categories.iter().map(|x| x.tokens).collect::<Vec<_>>()
    );
    // The model is told how much of its window it has used, from the provider's
    // own count of the request before: the last request carries it.
    let last = bodies.last().unwrap();
    let state = user_texts(last).into_iter().last().unwrap();
    assert!(state.contains("\"window_tokens\":64000"), "{state}");
    assert!(
        state.contains(&format!("\"last_request_tokens\":{}", reported - 777)),
        "{state}"
    );
    // The budgets of PX-116 are reported beside it, from the same log.
    let b = v.budgets.unwrap();
    assert_eq!(
        (b.max_children, b.live_children, b.forbid_spawn),
        (3, 0, false)
    );

    // Another model, another window: the same run shape on the narrow one
    // changes the window and the percent for a similar count.
    let t1 = create_task(&mut c, &session, g, &root, 0x12, "local_trusted", "look").await;
    start(&mut c, &t1, g, "px-narrow", 3).await;
    wait_task(&mut c, &t1, 90).await;
    let n = accounting(&mut c, &t1).await;
    assert_eq!((n.window_tokens, n.model.as_str()), (16_000, "px-narrow"));
    assert_eq!(
        n.used_bp as u64,
        n.total_tokens * 10_000 / 16_000,
        "the percent follows the model's window, not a constant"
    );
    assert!(n.used_bp > v.used_bp / 2, "{} vs {}", n.used_bp, v.used_bp);
    assert_eq!(
        n.categories.iter().map(|x| x.tokens).sum::<u64>(),
        n.total_tokens
    );
}

/// QUAL-PX-059 (live finding, run 45221342126): a provider whose tokenizer is
/// coarser than the heuristic (Gemini counted 9760 where tokens-v2 said 12245,
/// 2546 bp off a declared 2500). Once the provider has counted an earlier
/// request, the accounting estimate is the calibrated one and lands well
/// inside the declared bound; the provider's count stays the total.
#[tokio::test]
async fn qual_px_059_after_the_first_count_the_estimate_follows_the_providers_tokenizer() {
    let (_repo, root) = plain_repo(&[("a.txt", "alpha\nbeta\ngamma\n")]);
    // A tokenizer of about 6.5 bytes a token over what the request carries.
    let (base, seen) = model(Arc::new(|body: &Value, n| {
        let bytes = body["messages"].to_string().len() + body["tools"].to_string().len();
        let mut step = if n < 4 {
            Step::call("fs.read", json!({"path": "a.txt"}))
        } else {
            Step::text("that is all")
        };
        step.usage = Some(((bytes as u64 * 10) / 65, 40));
        step
    }))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let core = spawn(dir.path(), &env_of(&base, &[]));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    let t = create_task(&mut c, &session, g, &root, 0x11, "local_trusted", "look").await;
    start(&mut c, &t, g, "gpt-5-mini", 5).await;
    wait_task(&mut c, &t, 90).await;
    assert!(seen.lock().unwrap().len() >= 5, "a multi-turn run");
    let v = accounting(&mut c, &t).await;
    assert_eq!(v.total_source, "PROVIDER_REPORTED");
    assert_eq!(v.total_tokens, v.provider_reported_input);
    assert_eq!(
        v.categories.iter().map(|x| x.tokens).sum::<u64>(),
        v.total_tokens
    );
    assert!(
        v.estimator_error_bp < 1_000,
        "the calibrated estimate is {} bp off the provider's count ({} vs {})",
        v.estimator_error_bp,
        v.estimated_total,
        v.provider_reported_input
    );
    assert!(v.estimator_error_bp < v.declared_error_bp);
}

/// A provider that reports no count leaves the estimator's: the total says it
/// is an estimate, and the categories still sum to it.
#[tokio::test]
async fn qual_px_059_without_a_provider_count_the_total_is_the_estimate_and_says_so() {
    let (_repo, root) = plain_repo(&[("a.txt", "alpha\n")]);
    let (base, _seen) = model(Arc::new(|_, _| {
        let mut s = Step::text("hello");
        s.usage = Some((0, 5));
        s
    }))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let core = spawn(dir.path(), &env_of(&base, &[]));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    let t = create_task(
        &mut c,
        &session,
        g,
        &root,
        0x11,
        "local_trusted",
        "say hello",
    )
    .await;
    start(&mut c, &t, g, "gpt-5-mini", 1).await;
    wait_task(&mut c, &t, 60).await;
    let v = accounting(&mut c, &t).await;
    assert!(v.available);
    assert_eq!(v.total_source, "ESTIMATED");
    assert_eq!(v.provider_reported_input, 0);
    assert_eq!(v.total_tokens, v.estimated_total);
    assert_eq!(
        v.categories.iter().map(|x| x.tokens).sum::<u64>(),
        v.total_tokens
    );
    for cat in &v.categories {
        assert_eq!(cat.tokens, cat.estimated_tokens, "{}", cat.category);
    }
    assert_eq!(v.estimator_error_bp, 0, "no count to compare with");
    // The window is the model's own, from its endpoint's catalog.
    assert_eq!(v.window_source, "ENDPOINT");
    assert!(v.window_tokens > 0);
    assert_eq!(
        u64::from(v.used_bp),
        v.total_tokens * 10_000 / v.window_tokens
    );
}

/// Rules and memory the request carries are counted in their own categories,
/// with what they are made of named.
#[tokio::test]
async fn qual_px_059_rules_and_memory_the_request_carries_are_counted_in_their_own_categories() {
    use modbit_protocol::v1::{MemoryPromoted, MemoryProposed, PromoteMemory, ProposeMemory};
    let agents = "# Rules for this repository\n\nAlways run the formatter before you finish. Never edit generated files. Prefer small functions and explain each public item in one sentence. Keep commit messages short.\n";
    let (_plain, plain_root) = plain_repo(&[("a.txt", "alpha\n")]);
    let (_ruled, ruled_root) = plain_repo(&[("a.txt", "alpha\n"), ("AGENTS.md", agents)]);
    let (base, _seen) = model(Arc::new(|_, _| Step::text("noted"))).await;
    let dir = tempfile::tempdir().unwrap();
    let core = spawn(dir.path(), &env_of(&base, &[]));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    // The ruled repository is trusted, so its rules load.
    let _: modbit_protocol::v1::RepositoryTrusted = cmd(
        &mut c,
        "TrustRepository",
        modbit_protocol::v1::TrustRepository {
            session_id: Some(session.clone()),
            workspace_root: ruled_root.clone(),
            scope: "repository".into(),
        },
        g,
    )
    .await
    .unwrap();
    let plain_task = create_task(
        &mut c,
        &session,
        g,
        &plain_root,
        0x11,
        "local_trusted",
        "hi",
    )
    .await;
    let ruled_task = create_task(
        &mut c,
        &session,
        g,
        &ruled_root,
        0x12,
        "local_trusted",
        "hi",
    )
    .await;
    // A curated memory for the user.
    let p: MemoryProposed = cmd(
        &mut c,
        "ProposeMemory",
        ProposeMemory {
            task_id: Some(ruled_task.clone()),
            scope: "repository".into(),
            record_type: "convention".into(),
            topic: "indentation".into(),
            content: "Use four spaces for indentation in every language in this project.".into(),
            ..Default::default()
        },
        g,
    )
    .await
    .unwrap();
    let r: MemoryPromoted = cmd(
        &mut c,
        "PromoteMemory",
        PromoteMemory {
            task_id: Some(ruled_task.clone()),
            memory_id: p.memory_id.clone(),
        },
        g,
    )
    .await
    .unwrap();
    assert_eq!(r.outcome, "curated", "{r:?}");
    for t in [&plain_task, &ruled_task] {
        start(&mut c, t, g, "gpt-5-mini", 1).await;
        wait_task(&mut c, t, 60).await;
    }
    let plain = accounting(&mut c, &plain_task).await;
    let ruled = accounting(&mut c, &ruled_task).await;
    assert!(
        category(&ruled, "RULES").estimated_tokens > category(&plain, "RULES").estimated_tokens,
        "AGENTS.md is in the rules category: {} vs {}",
        category(&ruled, "RULES").estimated_tokens,
        category(&plain, "RULES").estimated_tokens
    );
    assert!(
        !category(&ruled, "RULES").sources.is_empty(),
        "the layers that are in force are named"
    );
    assert_eq!(
        ruled.instruction_layers_in_force as usize,
        category(&ruled, "RULES").sources.len()
    );
    assert_eq!(category(&plain, "MEMORY").tokens, 0);
    assert!(
        category(&ruled, "MEMORY").tokens > 0,
        "the promoted memory is injected and counted"
    );
    assert!(category(&ruled, "MEMORY").sources.contains(&p.memory_id));
    assert_eq!(ruled.memory_items_injected, 1);
    for v in [&plain, &ruled] {
        assert_eq!(
            v.categories.iter().map(|x| x.tokens).sum::<u64>(),
            v.total_tokens
        );
    }
}

// ---- the send behavior (AFW-E05) ----

use modbit_protocol::v1::{GetSendBehavior, SendBehaviorView, SetSendBehavior};

async fn set_behavior(
    c: &mut Client,
    task: &Id,
    g: Option<u64>,
    while_running: &str,
    send_now: &str,
) -> Result<SendBehaviorView, (String, String)> {
    cmd(
        c,
        "SetSendBehavior",
        SetSendBehavior {
            task_id: Some(task.clone()),
            while_running: while_running.into(),
            send_now: send_now.into(),
        },
        g,
    )
    .await
}

/// The Core applies the setting: plain Enter (`DEFAULT`) while a turn runs
/// queues, collects, steers or stops-and-sends as the task's setting says,
/// and Send now interrupts or steers as the second setting says. A client
/// only chooses; the labels state the real consequence.
#[tokio::test]
async fn qual_px_050_the_core_applies_the_send_behavior_a_client_only_chooses() {
    let (_repo, root) = plain_repo(&[("a.txt", "alpha\n")]);
    let (base, seen) = model(Arc::new(|_, n| {
        if n == 0 {
            Step::hang_after(3)
        } else {
            Step::text("ok")
        }
    }))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let core = spawn(dir.path(), &env_of(&base, &[]));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    let feed = live(&core, &session).await;
    let task = create_task(&mut c, &session, g, &root, 0x11, "local_trusted", "talk").await;
    // Defaults: queue, and Send now interrupts. The consequence is the Core's.
    let v: SendBehaviorView = cmd(
        &mut c,
        "GetSendBehavior",
        GetSendBehavior {
            task_id: Some(task.clone()),
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        (v.while_running.as_str(), v.send_now.as_str()),
        ("QUEUE", "INTERRUPT")
    );
    assert!(v.while_running_consequence.contains("not stopped"));
    assert_eq!(v.while_running_values.len(), 4);
    // A bad value, an empty command and a missing lease change nothing.
    assert_eq!(
        code_of(set_behavior(&mut c, &task, g, "LOUDLY", "").await),
        "BAD_PAYLOAD"
    );
    assert_eq!(
        code_of(set_behavior(&mut c, &task, g, "", "").await),
        "EMPTY_EDIT"
    );
    assert_eq!(
        code_of(set_behavior(&mut c, &task, None, "STEER", "").await),
        "LEASE_REQUIRED"
    );
    start(&mut c, &task, g, "gpt-5-mini", 3).await;
    feed.until(30, "partial text", |e| {
        !kinds(e, "AssistantTextDelta").is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    // QUEUE: a DEFAULT input waits as a follow-up.
    queue(&mut c, &task, g, "q1", "DEFAULT", "default one").await;
    let l = list_queue(&mut c, &task, false).await;
    assert_eq!(l.items[0].mode, "FOLLOW_UP");
    assert!(l.run_alive);
    // COLLECT.
    set_behavior(&mut c, &task, g, "COLLECT", "").await.unwrap();
    queue(&mut c, &task, g, "q2", "DEFAULT", "default two").await;
    let l = list_queue(&mut c, &task, false).await;
    assert_eq!(l.items[1].mode, "COLLECT");
    // The explicit modes are unchanged by the setting.
    queue(&mut c, &task, g, "q3", "FOLLOW_UP", "explicit").await;
    assert_eq!(
        list_queue(&mut c, &task, false).await.items[2].mode,
        "FOLLOW_UP"
    );
    for id in ["q1", "q2", "q3"] {
        let _: QueuedInputChanged = cmd(
            &mut c,
            "RemoveQueuedInput",
            RemoveQueuedInput {
                task_id: Some(task.clone()),
                input_id: id.into(),
                reason: String::new(),
            },
            g,
        )
        .await
        .unwrap();
    }
    // STOP_AND_SEND: the very same plain Enter cuts the stream as a typed
    // user interrupt and the input starts the next turn.
    let v = set_behavior(&mut c, &task, g, "STOP_AND_SEND", "STEER")
        .await
        .unwrap();
    assert_eq!(
        (v.while_running.as_str(), v.send_now.as_str()),
        ("STOP_AND_SEND", "STEER")
    );
    assert!(v.while_running_consequence.contains("stopped at once"));
    assert!(v.send_now_consequence.contains("safe point"));
    queue(&mut c, &task, g, "go", "DEFAULT", "stop and send this").await;
    let ev = feed
        .until(30, "the interrupt applied", |e| {
            !kinds(e, "TaskInterruptApplied").is_empty()
        })
        .await;
    let aborted = kinds(&ev, "AssistantMessageAborted");
    assert_eq!(aborted.len(), 1);
    assert_eq!(pl(&aborted[0])["source"], "USER_INTERRUPT");
    assert_eq!(pl(&aborted[0])["code"], "USER_SEND_NOW");
    wait_task(&mut c, &task, 60).await;
    let bodies = seen.lock().unwrap().clone();
    assert_eq!(labelled(&bodies[1]), ["[SEND_NOW] stop and send this"]);
}

/// Send now with the setting `STEER` does not interrupt: the input becomes a
/// STEER, which replaces the response at the next safe boundary.
#[tokio::test]
async fn qual_px_050_send_now_set_to_steer_records_a_steer_and_no_interrupt() {
    let (_repo, root) = plain_repo(&[("a.txt", "alpha\n")]);
    let (base, seen) = model(Arc::new(|_, n| {
        if n == 0 {
            Step::hang_after(3)
        } else {
            Step::text("ok")
        }
    }))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let core = spawn(dir.path(), &env_of(&base, &[]));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    let feed = live(&core, &session).await;
    let task = create_task(&mut c, &session, g, &root, 0x11, "local_trusted", "talk").await;
    set_behavior(&mut c, &task, g, "", "STEER").await.unwrap();
    start(&mut c, &task, g, "gpt-5-mini", 3).await;
    feed.until(30, "partial text", |e| {
        !kinds(e, "AssistantTextDelta").is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    queue(&mut c, &task, g, "x", "FOLLOW_UP", "redirect to this").await;
    let acc: InterruptAccepted = cmd(
        &mut c,
        "SendQueuedInputNow",
        SendQueuedInputNow {
            task_id: Some(task.clone()),
            input_id: "x".into(),
            ..Default::default()
        },
        g,
    )
    .await
    .unwrap();
    assert_eq!(acc.kind, "STEER");
    wait_task(&mut c, &task, 60).await;
    let ev = replay(&core, &session).await;
    assert!(
        kinds(&ev, "TaskInterruptRequested").is_empty(),
        "no interrupt was recorded"
    );
    let aborted = kinds(&ev, "AssistantMessageAborted");
    assert_eq!(aborted.len(), 1);
    assert_eq!(pl(&aborted[0])["code"], "STEER_INTERRUPT");
    let bodies = seen.lock().unwrap().clone();
    assert_eq!(labelled(&bodies[1]), ["[STEER] redirect to this"]);
}

/// Every ContextCompile record of a task, in order: the estimator's count of
/// each category for each compiled request (read back from the stored step
/// outputs, which is where the Core keeps them).
async fn compile_records(c: &mut Client, events: &[Value]) -> Vec<Value> {
    use modbit_protocol::v1::{ObjectRangeChunk, ReadObjectRange};
    let mut out = Vec::new();
    for e in events.iter().filter(|e| e["event_type"] == "StepSucceeded") {
        let Some(hash) = pl(e)["output_ref"].as_str() else {
            continue;
        };
        let chunk: ObjectRangeChunk = cmd(
            c,
            "ReadObjectRange",
            ReadObjectRange {
                object_hash: hash.to_owned(),
                offset: 0,
                length: 1024 * 1024,
            },
            None,
        )
        .await
        .unwrap();
        if let Ok(v) = serde_json::from_slice::<Value>(&chunk.data)
            && v.get("accounting").is_some()
        {
            out.push(v["accounting"].clone());
        }
    }
    out
}

/// After a compaction epoch the summary category grows beyond the placeholder
/// and the conversation category falls: the breakdown follows what was
/// actually compiled, turn by turn.
#[tokio::test]
async fn qual_px_059_after_a_compaction_epoch_the_summary_grows_and_the_conversation_falls() {
    let big: String = (0..400)
        .map(|i| format!("line {i}: the quick brown fox jumps over the lazy dog {i}\n"))
        .collect();
    let (_repo, root) = plain_repo(&[("a.txt", big.as_str())]);
    let (base, _seen) = model(Arc::new(|_, n| {
        if n < 9 {
            Step::call("fs.read", json!({"path": "a.txt"}))
        } else {
            Step::text("done reading")
        }
    }))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let core = spawn(
        dir.path(),
        &env_of(&base, &[("MODBIT_COMPACTION_TOKEN_BUDGET", "3000")]),
    );
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    let task = create_task(&mut c, &session, g, &root, 0x11, "local_trusted", "read").await;
    start(&mut c, &task, g, "gpt-5-mini", 3).await;
    wait_task(&mut c, &task, 180).await;
    let ev = replay(&core, &session).await;
    assert!(
        !kinds(&ev, "ContextEpochOpened").is_empty(),
        "the run compacted"
    );
    let records = compile_records(&mut c, &ev).await;
    assert!(records.len() >= 6, "{}", records.len());
    let est = |r: &Value, k: &str| r["estimates"][k].as_u64().unwrap();
    let first = &records[0];
    let last = records.last().unwrap();
    // The conversation grew while the transcript did; the epoch cut it.
    let peak = records
        .iter()
        .map(|r| est(r, "CONVERSATION"))
        .max()
        .unwrap();
    assert!(
        est(last, "CONVERSATION") < peak,
        "the conversation falls after the epoch: peak {peak}, last {}",
        est(last, "CONVERSATION")
    );
    assert!(
        est(last, "SUMMARY") > est(first, "SUMMARY"),
        "the summarised conversation is counted: {} vs {}",
        est(last, "SUMMARY"),
        est(first, "SUMMARY")
    );
    // And the view the Core serves says so too.
    let v = accounting(&mut c, &task).await;
    assert!(v.compaction_epoch >= 1);
    assert_eq!(
        v.categories.iter().map(|x| x.tokens).sum::<u64>(),
        v.total_tokens
    );
    assert!(category(&v, "SUMMARY").estimated_tokens > 0);
    assert!(
        !category(&v, "SUMMARY").sources.is_empty(),
        "the epochs are named"
    );
}

// =====================================================================
// PX-153
// =====================================================================

/// A model that is refused again and again, or that changes approach.
///
/// `g-refused`: three different commands in turn, each of which asks in the
/// default mode, then it says it is done. `g-adapts`: a refused command, then a
/// read, over and over: never three refusals in a row.
fn refused_model() -> Script {
    Arc::new(|body, _| {
        let n = tool_result_count(body);
        let goal = goal_of(body);
        let command =
            |argv: &[&str]| Step::call("shell.exec", json!({"argv": argv, "inherit_env": true}));
        match (goal.as_str(), n) {
            ("g-refused", 0) => command(&["mytool", "build"]),
            ("g-refused", 1) => command(&["mytool", "build", "--fast"]),
            ("g-refused", 2) => command(&["mytool", "check"]),
            ("g-adapts", n) if n < 8 => {
                if n % 2 == 0 {
                    command(&["mytool", "build"])
                } else {
                    Step::call("fs.read", json!({"path": "a.txt"}))
                }
            }
            _ => Step::text("done"),
        }
    })
}

fn attention_notices(events: &[Value], task: &Id) -> Vec<Value> {
    kinds(events, "TaskNeedsAttention")
        .into_iter()
        .filter(|e| e["task_id"] == hex_id(task))
        .filter(|e| pl(e)["diagnostic"]["code"] == "DENIAL_STREAK")
        .collect()
}

/// The tool results of the fullest request the model was sent: everything it
/// had been shown by then, in order.
fn shown_tool_results(seen: &Seen) -> Vec<String> {
    let bodies = seen.lock().unwrap().clone();
    bodies
        .iter()
        .map(|b| {
            b["messages"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|m| m["role"] == "tool")
                .filter_map(|m| m["content"].as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        })
        .max_by_key(Vec::len)
        .unwrap_or_default()
}

/// A scripted model that is refused three times in a row: the Core parks the
/// task after the third with the typed reason, puts one notice on the log, and
/// every refusal reached the model with the instruction not to go round it. A
/// restart keeps exactly that one notice, and the resumed task is not parked
/// again by what it was parked for.
#[tokio::test]
async fn qual_px_153_three_refusals_in_a_row_park_the_task_once_and_the_notice_survives_a_restart()
{
    let bin = Contained::new();
    let (_repo, root) = bin.repo(&[("a.txt", "alpha\n")]);
    let (base, seen) = model(refused_model()).await;
    let dir = tempfile::tempdir().unwrap();
    let env = env_of(&base, &[]);
    let mut core = bin.spawn(dir.path(), &env);
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    let t = task_for(&mut c, &session, g, &root, 0x11, "g-refused").await;
    let out = std::path::Path::new(&root).join("out.txt");

    start(&mut c, &t, g, "gpt-5-mini", 10).await;
    // Each refusal is of a call not refused yet (a denied approval can still be
    // listed as pending for a moment).
    let mut decided: Vec<Vec<u8>> = Vec::new();
    for n in 1..=3 {
        let deadline = Instant::now() + Duration::from_secs(60);
        let asked = loop {
            let asked: Vec<_> = pending_approvals(&mut c, &session)
                .await
                .into_iter()
                .filter(|a| a.task_id.as_ref() == Some(&t))
                .filter(|a| {
                    !decided.contains(
                        &a.approval_id
                            .as_ref()
                            .map(|i| i.value.clone())
                            .unwrap_or_default(),
                    )
                })
                .collect();
            if !asked.is_empty() {
                break asked;
            }
            assert!(Instant::now() < deadline, "refusal {n} was never asked");
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        decided.push(
            asked[0]
                .approval_id
                .as_ref()
                .map(|i| i.value.clone())
                .unwrap_or_default(),
        );
        decide(&mut c, &asked[0], false, g).await;
    }
    let st = wait_task(&mut c, &t, 60).await;
    assert!(!st.loop_alive, "the run stopped");
    assert!(!out.exists(), "nothing the person refused ever ran");
    let events = replay(&core, &session).await;
    let notices = attention_notices(&events, &t);
    assert_eq!(notices.len(), 1, "one durable notice for one park");
    assert!(
        pl(&notices[0])["reason"]
            .as_str()
            .unwrap()
            .contains("3 tool calls in a row were refused"),
        "{:?}",
        pl(&notices[0])
    );
    assert_eq!(
        kinds(&events, "TaskCompleted").len() + kinds(&events, "TaskCancelled").len(),
        0,
        "parked, not ended"
    );

    // Restart: the notice replays, once, and the resumed task is not parked
    // again by what it was parked for.
    drop(c);
    core.kill();
    drop(core);
    let core = bin.spawn(dir.path(), &env);
    let mut c = core.client().await;
    let g = lease_again(&mut c, &session).await;
    let events = replay(&core, &session).await;
    assert_eq!(
        attention_notices(&events, &t).len(),
        1,
        "the notice is on the log, and replays once after a restart"
    );
    start(&mut c, &t, g, "gpt-5-mini", 10).await;
    wait_task(&mut c, &t, 60).await;
    let events = replay(&core, &session).await;
    assert_eq!(
        attention_notices(&events, &t).len(),
        1,
        "the count started again with the park: no second notice"
    );

    // The model was told, for each of the three refusals, not to go round it.
    let results = shown_tool_results(&seen);
    let refusals: Vec<&String> = results
        .iter()
        .filter(|r| r.contains("APPROVAL_DENIED"))
        .collect();
    assert_eq!(refusals.len(), 3, "{results:#?}");
    for r in refusals {
        assert!(
            r.contains("Do not reach the same effect by another route")
                && r.contains("materially safer alternative")
                && r.contains("stop and ask the user"),
            "{r}"
        );
    }
}

/// A model that changes approach after a refusal is never parked.
#[tokio::test]
async fn qual_px_153_a_model_that_changes_approach_after_a_refusal_is_never_parked() {
    let bin = Contained::new();
    let (_repo, root) = bin.repo(&[("a.txt", "alpha\n")]);
    let (base, _seen) = model(refused_model()).await;
    let dir = tempfile::tempdir().unwrap();
    let core = bin.spawn(dir.path(), &env_of(&base, &[]));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    let t = task_for(&mut c, &session, g, &root, 0x11, "g-adapts").await;

    start(&mut c, &t, g, "gpt-5-mini", 10).await;
    let mut refused = 0;
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let asked: Vec<_> = pending_approvals(&mut c, &session)
            .await
            .into_iter()
            .filter(|a| a.task_id.as_ref() == Some(&t))
            .collect();
        if let Some(a) = asked.first() {
            decide(&mut c, a, false, g).await;
            refused += 1;
        } else {
            let ack = c
                .command(envelope(
                    rand_id(),
                    "GetTaskStatus",
                    modbit_protocol::v1::GetTaskStatus {
                        task_id: Some(t.clone()),
                    }
                    .encode_to_vec(),
                ))
                .await
                .unwrap();
            let st: modbit_protocol::v1::TaskStatus = Client::result(&ack).unwrap();
            if !st.loop_alive {
                break;
            }
        }
        assert!(Instant::now() < deadline, "the run did not finish");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(refused, 4, "four refusals, each followed by a read");
    let events = replay(&core, &session).await;
    assert!(
        attention_notices(&events, &t).is_empty(),
        "never three in a row: never parked"
    );
}

/// The count is the log's: two refusals, a restart with the third call waiting
/// on its approval, and the third refusal still parks the task.
#[tokio::test]
async fn qual_px_153_the_count_survives_a_restart_because_it_is_folded_from_the_log() {
    let bin = Contained::new();
    let (_repo, root) = bin.repo(&[("a.txt", "alpha\n")]);
    let (base, _seen) = model(refused_model()).await;
    let dir = tempfile::tempdir().unwrap();
    let env = env_of(&base, &[]);
    let mut core = bin.spawn(dir.path(), &env);
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    let t = task_for(&mut c, &session, g, &root, 0x11, "g-refused").await;

    start(&mut c, &t, g, "gpt-5-mini", 10).await;
    // An approval just denied can still be listed as pending for a moment: the
    // next call is one this test has not decided yet, never the last one again
    // (taking it for the third call killed the Core before the second refusal
    // was on the log, and the run never parked).
    let mut decided: Vec<Vec<u8>> = Vec::new();
    for n in 1..=3 {
        let deadline = Instant::now() + Duration::from_secs(60);
        let asked = loop {
            let asked: Vec<_> = pending_approvals(&mut c, &session)
                .await
                .into_iter()
                .filter(|a| a.task_id.as_ref() == Some(&t))
                .filter(|a| {
                    !decided.contains(
                        &a.approval_id
                            .as_ref()
                            .map(|i| i.value.clone())
                            .unwrap_or_default(),
                    )
                })
                .collect();
            if !asked.is_empty() {
                break asked;
            }
            assert!(Instant::now() < deadline, "call {n} was never asked");
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        if n < 3 {
            decided.push(
                asked[0]
                    .approval_id
                    .as_ref()
                    .map(|i| i.value.clone())
                    .unwrap_or_default(),
            );
            decide(&mut c, &asked[0], false, g).await;
            continue;
        }
        // Two refusals are on the log and the third call waits for its answer:
        // the Core dies here.
        drop(c);
        core.kill();
        break;
    }
    drop(core);
    let core = bin.spawn(dir.path(), &env);
    let mut c = core.client().await;
    let g = lease_again(&mut c, &session).await;
    // The suspended task resumes at the same call, which is still asking. The
    // two refused before the restart are skipped here too: one listed a moment
    // after its denial, then denied again, left the third call waiting and the
    // run never parked (PR 96, run 45152031967, ubuntu).
    start(&mut c, &t, g, "gpt-5-mini", 10).await;
    let deadline = Instant::now() + Duration::from_secs(60);
    let asked = loop {
        let asked: Vec<_> = pending_approvals(&mut c, &session)
            .await
            .into_iter()
            .filter(|a| a.task_id.as_ref() == Some(&t))
            .filter(|a| {
                !decided.contains(
                    &a.approval_id
                        .as_ref()
                        .map(|i| i.value.clone())
                        .unwrap_or_default(),
                )
            })
            .collect();
        if !asked.is_empty() {
            break asked;
        }
        assert!(
            Instant::now() < deadline,
            "the third call never asked again"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    decide(&mut c, &asked[0], false, g).await;
    wait_task(&mut c, &t, 60).await;
    // `wait_task` returns when the loop reports itself not alive, which can be
    // true while the run is still parked on the approval just resolved; the
    // notice lands in one batch with the suspension a moment later. Read the log
    // until it is there. A run that never parks still fails here, after the
    // deadline, with the same message.
    let deadline = Instant::now() + Duration::from_secs(60);
    let events = loop {
        let events = replay(&core, &session).await;
        if !attention_notices(&events, &t).is_empty() || Instant::now() >= deadline {
            break events;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    if attention_notices(&events, &t).len() != 1 {
        // A rare CI failure (twice in about 35 runs, Linux) that a decided-approval
        // filter did not cure: say what the log and the approvals held.
        let pending: Vec<String> = pending_approvals(&mut c, &session)
            .await
            .into_iter()
            .map(|a| format!("{:?}", a.approval_id))
            .collect();
        let kinds: Vec<String> = events
            .iter()
            .filter_map(|e| e["event_type"].as_str().map(str::to_owned))
            .filter(|k| {
                k.contains("Approval")
                    || k.contains("Run")
                    || k.contains("Task")
                    || k.contains("Denied")
                    || k.contains("Refus")
                    || k.contains("ToolCall")
            })
            .collect();
        panic!(
            "two refusals before the restart and one after make three: parked\n\
             decided before the restart: {}\nasked after the restart: {:?}\n\
             still pending: {pending:?}\nevents: {kinds:?}",
            decided.len(),
            asked.iter().map(|a| &a.approval_id).collect::<Vec<_>>(),
        );
    }
}

/// The approvals of `t` that are pending and not among `decided`, once there
/// is at least one (60 s at most).
async fn undecided_of(
    c: &mut Client,
    session: &Id,
    t: &Id,
    decided: &[Vec<u8>],
    what: &str,
) -> Vec<modbit_protocol::v1::ApprovalView> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let asked: Vec<_> = pending_approvals(c, session)
            .await
            .into_iter()
            .filter(|a| a.task_id.as_ref() == Some(t))
            .filter(|a| {
                !decided.contains(
                    &a.approval_id
                        .as_ref()
                        .map(|i| i.value.clone())
                        .unwrap_or_default(),
                )
            })
            .collect();
        if !asked.is_empty() {
            return asked;
        }
        assert!(Instant::now() < deadline, "{what} was never asked");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The ordering the restart test above meets by chance, made certain: the
/// person refuses the third call after the Core restarted and before the run
/// resumes. The refusal is on the log before the resumed run reads it, so the
/// run re-enters the call it refused and replays that refusal: it does not
/// propose the call again under a new id and ask a second time, and the third
/// refusal in a row parks the task (CI runs 46304283688, 46377831164 and
/// 46378187552 asked a fourth time and never parked).
#[tokio::test]
async fn qual_px_153_a_refusal_given_while_the_run_is_down_is_replayed_and_parks() {
    let bin = Contained::new();
    let (_repo, root) = bin.repo(&[("a.txt", "alpha\n")]);
    let (base, _seen) = model(refused_model()).await;
    let dir = tempfile::tempdir().unwrap();
    let env = env_of(&base, &[]);
    let mut core = bin.spawn(dir.path(), &env);
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;
    let t = task_for(&mut c, &session, g, &root, 0x11, "g-refused").await;

    start(&mut c, &t, g, "gpt-5-mini", 10).await;
    let mut decided: Vec<Vec<u8>> = Vec::new();
    for n in 1..=2 {
        let asked = undecided_of(&mut c, &session, &t, &decided, &format!("call {n}")).await;
        decided.push(
            asked[0]
                .approval_id
                .as_ref()
                .map(|i| i.value.clone())
                .unwrap_or_default(),
        );
        decide(&mut c, &asked[0], false, g).await;
    }
    // The third call waits on its approval; the Core dies.
    undecided_of(&mut c, &session, &t, &decided, "call 3").await;
    drop(c);
    core.kill();
    drop(core);

    let core = bin.spawn(dir.path(), &env);
    let mut c = core.client().await;
    let g = lease_again(&mut c, &session).await;
    // The run is suspended; its third call still asks. The person refuses it
    // now, before the run resumes.
    let third = undecided_of(&mut c, &session, &t, &decided, "call 3 after the restart").await;
    assert_eq!(third.len(), 1, "one call waits across the restart");
    decide(&mut c, &third[0], false, g).await;
    let before_resume = replay(&core, &session).await.len();
    start(&mut c, &t, g, "gpt-5-mini", 10).await;
    wait_task(&mut c, &t, 60).await;
    let deadline = Instant::now() + Duration::from_secs(60);
    let events = loop {
        let events = replay(&core, &session).await;
        if !attention_notices(&events, &t).is_empty() || Instant::now() >= deadline {
            break events;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    let after_resume: Vec<String> = events[before_resume..]
        .iter()
        .filter(|e| e["task_id"] == hex_id(&t))
        .filter_map(|e| e["event_type"].as_str().map(str::to_owned))
        .collect();
    assert!(
        !after_resume
            .iter()
            .any(|k| k == "ToolCallProposed" || k == "ApprovalRequested"),
        "the refused call is replayed from the log, not proposed and asked again: {after_resume:?}"
    );
    assert_eq!(
        attention_notices(&events, &t).len(),
        1,
        "two refusals before the restart and one while it was down make three: parked once; after the resume: {after_resume:?}"
    );
    assert!(
        pending_approvals(&mut c, &session)
            .await
            .iter()
            .all(|a| a.task_id.as_ref() != Some(&t)),
        "nothing of the task is left asking"
    );
}

// =====================================================================
// PX-152
// =====================================================================

fn confined_model() -> Script {
    Arc::new(|body, _| {
        if has_tool_result(body) {
            return Step::text("done");
        }
        match goal_of(body).as_str() {
            // A network attempt: refused by the sandbox, in every review sandbox.
            "g-confined-network" => Step::call(
                "shell.exec",
                json!({"argv": ["python3", "-c", "import socket; socket.create_connection(('127.0.0.1', 9), timeout=2)"]}),
            ),
            // A write outside the worktree that the shell classifier cannot
            // see (a redirect to /etc is a protected write the policy refuses
            // before anything runs), so it reaches the file confinement of
            // the macOS review sandbox (Linux's seccomp sandbox confines the
            // network only, PX-150).
            "g-confined-write" => Step::call(
                "shell.exec",
                json!({"argv": ["python3", "-c", "import os; open(os.path.join('/', 'etc', 'modbit-px152-probe'), 'w')"]}),
            ),
            // A command that fails for its own reasons.
            "g-confined-failing" => Step::call(
                "shell.exec",
                json!({"argv": ["sh", "-c", "echo '2 tests failed'; exit 1"]}),
            ),
            _ => Step::text("nothing to do"),
        }
    })
}

fn failed_codes(events: &[Value], task: &Id) -> Vec<String> {
    kinds(events, "ToolCallFailed")
        .into_iter()
        .filter(|e| e["task_id"] == hex_id(task))
        .filter_map(|e| pl(&e)["failure_code"].as_str().map(str::to_owned))
        .collect()
}

/// A command the sandbox refuses comes back to the model as `SANDBOX_DENIED`,
/// told as outside its confinement and not as a failing command; the log
/// carries the failure once; a command that merely fails is never labelled so.
#[tokio::test]
async fn qual_px_152_a_refusal_by_the_sandbox_reaches_the_model_typed_and_a_failing_command_does_not()
 {
    let (_repo, root) = plain_repo(&[("a.txt", "alpha\n")]);
    let (base, seen) = model(confined_model()).await;
    let dir = tempfile::tempdir().unwrap();
    let core = spawn(dir.path(), &env_of(&base, &[]));
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x10).await;

    // The review profile is confined by the host's sandbox, or refused.
    if !cfg!(any(target_os = "macos", target_os = "linux")) {
        eprintln!("skipped: no review sandbox on this host");
        return;
    }

    // ---- the refusal
    let t = create_task(
        &mut c,
        &session,
        g,
        &root,
        0x11,
        "review_isolated",
        "g-confined-network",
    )
    .await;
    set_mode(&mut c, &t, g, "ALLOWLIST_SANDBOX", true)
        .await
        .unwrap();
    // Contained and in no always-ask class, the call runs without asking, and
    // the sandbox refuses what it attempts.
    start(&mut c, &t, g, "gpt-5-mini", 10).await;
    wait_task(&mut c, &t, 60).await;
    let events = replay(&core, &session).await;
    assert_eq!(
        failed_codes(&events, &t),
        vec!["SANDBOX_DENIED".to_owned()],
        "the log carries the failure once, with the typed code"
    );
    let shown = shown_tool_results(&seen);
    let result = shown
        .iter()
        .find(|r| r.contains("SANDBOX_DENIED"))
        .unwrap_or_else(|| panic!("the model never saw SANDBOX_DENIED: {shown:#?}"));
    assert!(result.contains("Operation not permitted"), "{result}");
    assert!(
        result.contains("do not retry the same command unchanged"),
        "told it is outside its confinement: {result}"
    );
    assert!(!result.contains("NON_ZERO_EXIT"), "{result}");
    assert!(result.contains("\"sandbox_denied\""), "{result}");

    // ---- a write outside the worktree (PX-E2E-152), where the sandbox
    // confines files
    if cfg!(target_os = "macos") {
        let tw = create_task(
            &mut c,
            &session,
            g,
            &root,
            0x13,
            "review_isolated",
            "g-confined-write",
        )
        .await;
        set_mode(&mut c, &tw, g, "ALLOWLIST_SANDBOX", true)
            .await
            .unwrap();
        start(&mut c, &tw, g, "gpt-5-mini", 10).await;
        wait_task(&mut c, &tw, 60).await;
        let events = replay(&core, &session).await;
        assert_eq!(
            failed_codes(&events, &tw),
            vec!["SANDBOX_DENIED".to_owned()],
            "the refused write is logged once, typed"
        );
        let shown = shown_tool_results(&seen);
        let result = shown
            .iter()
            .find(|r| r.contains("SANDBOX_DENIED") && r.contains("modbit-px152-probe"))
            .unwrap_or_else(|| panic!("the model never saw the refused write: {shown:#?}"));
        assert!(
            result.contains("do not retry the same command unchanged"),
            "{result}"
        );
        assert!(!result.contains("NON_ZERO_EXIT"), "{result}");
        assert!(
            !std::path::Path::new("/etc/modbit-px152-probe").exists(),
            "nothing was written"
        );
    }

    // ---- the ordinary failure
    let t2 = create_task(
        &mut c,
        &session,
        g,
        &root,
        0x12,
        "review_isolated",
        "g-confined-failing",
    )
    .await;
    set_mode(&mut c, &t2, g, "ALLOWLIST_SANDBOX", true)
        .await
        .unwrap();
    // Contained, so it runs without asking, and fails for its own reasons.
    start(&mut c, &t2, g, "gpt-5-mini", 10).await;
    wait_task(&mut c, &t2, 60).await;
    let events = replay(&core, &session).await;
    assert_eq!(
        failed_codes(&events, &t2),
        vec!["NON_ZERO_EXIT".to_owned()],
        "a failing test is a failing test"
    );
}
