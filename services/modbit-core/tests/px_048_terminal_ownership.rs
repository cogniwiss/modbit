//! PX-048 terminal ownership (QUAL-PX-048, docs/65 AFW-I03,
//! DR-PX-2026-10-03-007: "Terminal input is refused for agent-owned
//! terminals"), on the real boundary: the actual `modbit-core` binary, the
//! actual `modbit-execd` it spawns, real PTYs (ConPTY on Windows) and a real
//! SurfaceProtocol client. The agent's side goes through the Core's tool
//! pipeline (`InvokeTool`), as a model's call does.
//!
//! Runs on every platform: the agent's program and the person's shell are the
//! platform's own (`sh`, `cmd.exe`).

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use modbit_protocol::client::{Client, ClientError};
use modbit_protocol::local::{ReadyLine, decode_hex};
use modbit_protocol::v1::terminal_frame::Body as TBody;
use modbit_protocol::v1::{
    AckTerminal, AcquireSessionLease, AttachTerminal, CancelTask, ClientKind, CommandAck,
    CommandEnvelope, CommandStatus, CreateSession, CreateTask, EmergencyStop, GetSessionSnapshot,
    Id, InvokeTool, KillTerminal, ListTerminals, OpenTerminal, SessionCreated,
    SessionLeaseAcquired, SessionSnapshot, SetTaskMode, SetTerminalInput, TaskCreated, TaskMode,
    TerminalAttached, TerminalKilled, TerminalList, TerminalOpened, TerminalView, TerminalWritten,
    ToolInvoked, WriteTerminal,
};
use prost::Message;
use serde_json::{Value, json};

struct CoreProcess {
    child: Child,
    ready: ReadyLine,
}

impl CoreProcess {
    fn spawn(data_dir: &std::path::Path) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_modbit-core"));
        cmd.arg("--data-dir")
            .arg(data_dir)
            .env("MODBIT_EXECD_ORPHAN_GRACE_SECS", "10")
            .env("MODBIT_BACKGROUND_WATCH_MS", "100")
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        // The person's shell, without this machine's own profile files.
        #[cfg(unix)]
        cmd.env("SHELL", "/bin/sh").env("HOME", data_dir);
        let mut child = cmd.spawn().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let ready = loop {
            let line = lines
                .next()
                .expect("core exited before ready line")
                .unwrap();
            if let Some(r) = ReadyLine::parse(&line) {
                break r;
            }
        };
        std::thread::spawn(move || for _ in lines {});
        CoreProcess { child, ready }
    }

    async fn client(&self) -> Client {
        Client::connect(
            &self.ready.endpoint,
            &decode_hex(&self.ready.boot_secret_hex).unwrap(),
            ClientKind::Cli,
            "test",
        )
        .await
        .unwrap()
    }
}

impl Drop for CoreProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn fresh() -> Id {
    static N: AtomicU64 = AtomicU64::new(1);
    let mut v = vec![0x48; 8];
    v.extend_from_slice(&N.fetch_add(1, Ordering::SeqCst).to_be_bytes());
    Id { value: v }
}

/// A client with the session lease it speaks under.
struct Person {
    c: Client,
    session: Id,
    lease: u64,
}

impl Person {
    async fn new(core: &CoreProcess) -> Self {
        let mut c = core.client().await;
        let ack = send(
            &mut c,
            fresh(),
            None,
            "CreateSession",
            &CreateSession { space_id: None },
        )
        .await
        .unwrap();
        let session = Client::result::<SessionCreated>(&ack)
            .unwrap()
            .session_id
            .unwrap();
        Self::on(c, session).await
    }

    async fn on(mut c: Client, session: Id) -> Self {
        let ack = send(
            &mut c,
            fresh(),
            None,
            "AcquireSessionLease",
            &AcquireSessionLease {
                session_id: Some(session.clone()),
                owner: "test".into(),
            },
        )
        .await
        .unwrap();
        let lease = Client::result::<SessionLeaseAcquired>(&ack)
            .unwrap()
            .lease_generation;
        Self { c, session, lease }
    }

    async fn run<R: Message + Default>(
        &mut self,
        kind: &str,
        payload: &impl Message,
    ) -> Result<R, ClientError> {
        let lease = self.lease;
        let ack = send(&mut self.c, fresh(), Some(lease), kind, payload).await?;
        Ok(Client::result(&ack).unwrap())
    }

    async fn task(&mut self, root: &str, profile: &str) -> Id {
        self.run::<TaskCreated>(
            "CreateTask",
            &CreateTask {
                session_id: Some(self.session.clone()),
                goal_text: "x".into(),
                execution_profile: profile.into(),
                origin: "cli".into(),
                workspace_root: root.into(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .task_id
        .unwrap()
    }

    async fn tool(&mut self, task: &Id, tool: &str, args: Value) -> ToolInvoked {
        self.run(
            "InvokeTool",
            &InvokeTool {
                task_id: Some(task.clone()),
                tool_name: tool.into(),
                arguments_json: args.to_string(),
                tool_call_id: Some(fresh()),
                output_budget_bytes: 65536,
            },
        )
        .await
        .unwrap()
    }

    async fn open(&mut self, task: &Id) -> Result<TerminalOpened, ClientError> {
        self.run(
            "OpenTerminal",
            &OpenTerminal {
                task_id: Some(task.clone()),
                rows: 30,
                cols: 100,
            },
        )
        .await
    }

    async fn list(&mut self, task: &Id) -> Vec<TerminalView> {
        self.run::<TerminalList>(
            "ListTerminals",
            &ListTerminals {
                task_id: Some(task.clone()),
            },
        )
        .await
        .unwrap()
        .terminals
    }

    async fn attach(
        &mut self,
        task: &Id,
        terminal: &str,
        lease: bool,
    ) -> Result<TerminalAttached, ClientError> {
        self.run(
            "AttachTerminal",
            &AttachTerminal {
                task_id: Some(task.clone()),
                session_id: terminal.into(),
                take_input_lease: lease,
                ..Default::default()
            },
        )
        .await
    }

    async fn write(&mut self, attach_id: &str, data: &str) -> Result<TerminalWritten, ClientError> {
        self.run(
            "WriteTerminal",
            &WriteTerminal {
                attach_id: attach_id.into(),
                data: data.as_bytes().to_vec(),
            },
        )
        .await
    }

    async fn kill(&mut self, task: &Id, terminal: &str) -> Result<TerminalKilled, ClientError> {
        self.run(
            "KillTerminal",
            &KillTerminal {
                task_id: Some(task.clone()),
                session_id: terminal.into(),
                reason: "done with it".into(),
            },
        )
        .await
    }

    async fn mode(&mut self, task: &Id, mode: TaskMode) {
        let lease = self.lease;
        send(
            &mut self.c,
            fresh(),
            Some(lease),
            "SetTaskMode",
            &SetTaskMode {
                task_id: Some(task.clone()),
                mode: mode as i32,
                reason: "test".into(),
            },
        )
        .await
        .unwrap();
    }
}

async fn send(
    c: &mut Client,
    command_id: Id,
    lease: Option<u64>,
    kind: &str,
    payload: &impl Message,
) -> Result<CommandAck, ClientError> {
    c.command(CommandEnvelope {
        command_id: Some(command_id),
        tenant_id: Some(Id {
            value: vec![0xA1; 16],
        }),
        user_id: Some(Id {
            value: vec![0xB1; 16],
        }),
        session_id: None,
        aggregate_id: None,
        expected_generation: lease,
        command_type: kind.into(),
        schema_version: 1,
        payload: payload.encode_to_vec(),
        issued_at: None,
    })
    .await
}

fn refused(r: Result<impl std::fmt::Debug, ClientError>) -> String {
    match r {
        Err(ClientError::Rejected { code, .. }) => code,
        other => panic!("expected a typed rejection, got {other:?}"),
    }
}

fn workspace() -> (tempfile::TempDir, String) {
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(repo.path().join("a.txt"), "a\n").unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["add", "-A"],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@e",
            "commit",
            "-q",
            "-m",
            "base",
        ],
    ] {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(repo.path())
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    let root = repo.path().canonicalize().unwrap();
    let root = root
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_owned();
    (repo, root)
}

/// A command line for the platform's shell and what only its execution, never
/// the echo of the typed characters, can print.
fn sum_line(a: u32, b: u32) -> (String, String) {
    if cfg!(windows) {
        (format!("set /a {a}+{b}\r"), (a + b).to_string())
    } else {
        (format!("echo $(({a}+{b}))\n"), (a + b).to_string())
    }
}

fn agent_shell() -> Value {
    if cfg!(windows) {
        json!({"argv": ["cmd.exe"], "inherit_env": true, "pty": true, "timeout_ms": 600_000})
    } else {
        json!({"argv": ["sh"], "inherit_env": true, "pty": true, "timeout_ms": 600_000})
    }
}

async fn agent_terminal(p: &mut Person, task: &Id) -> String {
    let r = p.tool(task, "shell.start", agent_shell()).await;
    assert_eq!(r.status, "SUCCESS", "{r:?}");
    structured(&r)["session_id"].as_str().unwrap().to_owned()
}

fn structured(r: &ToolInvoked) -> Value {
    serde_json::from_str(&r.structured_output_json).unwrap_or(Value::Null)
}

/// Read an attachment until its output holds `needle`.
async fn until(p: &mut Person, attach_id: &str, seen: &mut Vec<u8>, needle: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while !String::from_utf8_lossy(seen).contains(needle) {
        let f = tokio::time::timeout_at(deadline, p.c.next_terminal_frame())
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "`{needle}` never came; the output is {:?}",
                    String::from_utf8_lossy(seen)
                )
            })
            .unwrap()
            .expect("the Core closed the connection");
        if f.attach_id != attach_id {
            continue;
        }
        match f.body.expect("a frame has a body") {
            TBody::Output(o) => {
                assert_eq!(o.cursor, seen.len() as u64, "no gap and no duplicate");
                seen.extend_from_slice(&o.data);
                let cursor = seen.len() as u64;
                send(
                    &mut p.c,
                    fresh(),
                    None,
                    "AckTerminal",
                    &AckTerminal {
                        attach_id: attach_id.into(),
                        cursor,
                    },
                )
                .await
                .unwrap();
            }
            TBody::Lease(_) => {}
            other => panic!("the attachment ended before `{needle}`: {other:?}"),
        }
    }
}

/// Every event of a task, as (type, payload).
async fn events(core: &CoreProcess, session: &Id, task: &Id) -> Vec<(String, Value)> {
    let mut c = core.client().await;
    let ack = send(
        &mut c,
        fresh(),
        None,
        "GetSessionSnapshot",
        &GetSessionSnapshot {
            session_id: Some(session.clone()),
        },
    )
    .await
    .unwrap();
    let floor = Client::result::<SessionSnapshot>(&ack).unwrap().last_offset;
    c.subscribe(session.clone(), 0).await.unwrap();
    let (mut out, mut seen) = (Vec::new(), 0);
    loop {
        let wait = Duration::from_millis(if seen < floor { 30_000 } else { 400 });
        let Ok(Ok(Some(e))) = tokio::time::timeout(wait, c.next_event()).await else {
            return out;
        };
        seen = e.offset;
        let ev = e.event.unwrap();
        if ev.task_id.as_ref() == Some(task) {
            let p: Value = serde_json::from_slice(&ev.payload).unwrap_or_default();
            out.push((ev.event_type, p["payload"].clone()));
        }
    }
}

fn of<'a>(events: &'a [(String, Value)], kind: &str) -> Vec<&'a Value> {
    events
        .iter()
        .filter(|(t, _)| t == kind)
        .map(|(_, p)| p)
        .collect()
}

/// QUAL-PX-048 negative: "Typing into an agent terminal is refused by the
/// Core". Refused without the lease and refused with it, nothing reaches the
/// PTY and nothing is journaled as written; what PX-099 gives the person on
/// that terminal stays: the held lease keeps the agent's `shell.input` out,
/// and giving it back lets the agent type again.
#[tokio::test]
async fn px_048_an_agent_terminal_refuses_the_persons_input_whoever_holds_its_lease() {
    let (_repo, root) = workspace();
    let dir = tempfile::tempdir().unwrap();
    let core = CoreProcess::spawn(dir.path());
    let mut p = Person::new(&core).await;
    // A bare shell is a program the classifier cannot judge: this profile does
    // not stop to ask about it, so the agent's side runs unattended here.
    let task = p.task(&root, "local_autonomous").await;
    let sid = agent_terminal(&mut p, &task).await;
    assert_eq!(p.list(&task).await[0].owner, "agent");

    let a = p.attach(&task, &sid, false).await.unwrap();
    assert_eq!(
        refused(p.write(&a.attach_id, "person-unleased\r").await),
        "AGENT_TERMINAL_READ_ONLY"
    );
    let held = p
        .run::<modbit_protocol::v1::TerminalInputSet>(
            "SetTerminalInput",
            &SetTerminalInput {
                attach_id: a.attach_id.clone(),
                hold: true,
                steal: false,
            },
        )
        .await
        .unwrap();
    assert!(held.held);
    assert_eq!(
        refused(p.write(&a.attach_id, "person-leased\r").await),
        "AGENT_TERMINAL_READ_ONLY",
        "the lease is not a licence to type"
    );
    // PX-099: the hold keeps the agent out, as before.
    let (line, answer) = sum_line(40_000, 811);
    let text = line.trim_end().to_owned();
    let r = p
        .tool(
            &task,
            "shell.input",
            json!({"session_id": sid, "text": text}),
        )
        .await;
    assert_eq!(r.error_code, "INPUT_LEASED", "{r:?}");
    p.run::<modbit_protocol::v1::TerminalInputSet>(
        "SetTerminalInput",
        &SetTerminalInput {
            attach_id: a.attach_id.clone(),
            hold: false,
            steal: false,
        },
    )
    .await
    .unwrap();
    let r = p
        .tool(
            &task,
            "shell.input",
            json!({"session_id": sid, "text": text}),
        )
        .await;
    assert_eq!(r.status, "SUCCESS", "{r:?}");
    // The agent's line ran after both refusals: had a byte of the person's
    // reached the PTY it would stand before it.
    let mut seen = Vec::new();
    until(&mut p, &a.attach_id, &mut seen, &answer).await;
    let text = String::from_utf8_lossy(&seen).into_owned();
    assert!(!text.contains("person-"), "{text}");
    let evs = events(&core, &p.session, &task).await;
    assert!(
        of(&evs, "TerminalControlRecorded")
            .iter()
            .all(|e| e["kind"] != "INPUT_WRITTEN" && e["owner"] == "agent"),
        "{evs:?}"
    );
}

/// QUAL-PX-043/048: the person's own terminal. A real shell in the task's
/// workspace, owned by the person; typing reaches it and is journaled with
/// its owner, by length; the agent can neither see, read, type into nor stop
/// it and is not woken by its end; one command id opens one shell, across a
/// killed Core too.
#[tokio::test]
async fn px_048_a_user_terminal_takes_the_persons_input_and_is_not_the_agents() {
    let (_repo, root) = workspace();
    let dir = tempfile::tempdir().unwrap();
    let core = CoreProcess::spawn(dir.path());
    let mut p = Person::new(&core).await;
    let task = p.task(&root, "local_trusted").await;
    let other = p.task(&root, "local_trusted").await;
    let payload = OpenTerminal {
        task_id: Some(task.clone()),
        rows: 30,
        cols: 100,
    };
    let command = fresh();
    let lease = p.lease;
    let ack = send(
        &mut p.c,
        command.clone(),
        Some(lease),
        "OpenTerminal",
        &payload,
    )
    .await
    .unwrap();
    let t = Client::result::<TerminalOpened>(&ack)
        .unwrap()
        .terminal
        .unwrap();
    let sid = t.session_id.clone();
    assert_eq!((t.owner.as_str(), t.state.as_str()), ("user", "RUNNING"));
    assert_eq!(t.task_id.as_ref(), Some(&task));
    assert_eq!((t.pty, t.rows, t.cols), (true, 30, 100));
    assert_eq!(t.cwd, root);
    // The same command opens nothing more.
    let again = send(
        &mut p.c,
        command.clone(),
        Some(lease),
        "OpenTerminal",
        &payload,
    )
    .await
    .unwrap();
    assert_eq!(again.status(), CommandStatus::Replayed);
    assert_eq!(
        Client::result::<TerminalOpened>(&again)
            .unwrap()
            .terminal
            .unwrap()
            .session_id,
        sid
    );
    assert_eq!(p.list(&task).await.len(), 1);
    assert!(p.list(&other).await.is_empty());

    // It is this task's terminal and no other's.
    assert_eq!(
        refused(p.attach(&other, &sid, false).await),
        "SESSION_NOT_OWNED"
    );
    assert_eq!(refused(p.kill(&other, &sid).await), "SESSION_NOT_OWNED");
    // Typing needs the input lease of the attachment.
    let watch = p.attach(&task, &sid, false).await.unwrap();
    assert_eq!(
        refused(p.write(&watch.attach_id, "unleased\r").await),
        "LEASE_REQUIRED"
    );
    // A client under another session's lease types nothing.
    let mut person = Person::on(core.client().await, p.session.clone()).await;
    let a = person.attach(&task, &sid, true).await.unwrap();
    let good = person.lease;
    person.lease = good + 100;
    assert_eq!(
        refused(person.write(&a.attach_id, "stale\r").await),
        "STALE_LEASE"
    );
    person.lease = good;
    let (line, answer) = sum_line(40_000, 921);
    let w = person.write(&a.attach_id, &line).await.unwrap();
    assert_eq!(w.bytes, line.len() as u64);
    let mut seen = Vec::new();
    until(&mut person, &a.attach_id, &mut seen, &answer).await;
    assert!(!String::from_utf8_lossy(&seen).contains("unleased"));
    p.lease = good;

    // The agent has no way to it.
    for (tool, args) in [
        ("shell.read", json!({"session_id": sid})),
        ("shell.attach", json!({"session_id": sid})),
        ("shell.input", json!({"session_id": sid, "text": "agent"})),
        ("shell.cancel", json!({"session_id": sid})),
    ] {
        let r = p.tool(&task, tool, args).await;
        assert_eq!(r.error_code, "SESSION_NOT_OWNED", "{tool}: {r:?}");
    }
    let r = p.tool(&task, "shell.list", json!({})).await;
    assert_eq!(structured(&r)["sessions"], json!([]), "{r:?}");

    // A killed Core: the shell runs on, is still the person's, and the same
    // command still answers with it.
    let session = p.session.clone();
    drop((p, person));
    drop(core);
    let core = CoreProcess::spawn(dir.path());
    let mut p = Person::on(core.client().await, session.clone()).await;
    let lease = p.lease;
    let ack = send(&mut p.c, command, Some(lease), "OpenTerminal", &payload)
        .await
        .unwrap();
    assert_eq!(ack.status(), CommandStatus::Replayed);
    let l = p.list(&task).await;
    assert_eq!(
        (l.len(), l[0].session_id.as_str(), l[0].owner.as_str()),
        (1, sid.as_str(), "user")
    );
    let a = p.attach(&task, &sid, true).await.unwrap();
    let mut seen = Vec::new();
    until(&mut p, &a.attach_id, &mut seen, &answer).await;
    p.write(
        &a.attach_id,
        if cfg!(windows) {
            "exit 7\r"
        } else {
            "exit 7\n"
        },
    )
    .await
    .unwrap();
    let evs = loop {
        let evs = events(&core, &session, &task).await;
        if !of(&evs, "UserTerminalEnded").is_empty() {
            break evs;
        }
    };
    let opened = of(&evs, "UserTerminalOpened");
    assert_eq!(opened.len(), 1, "{opened:?}");
    assert_eq!(opened[0]["handle_id"], sid.as_str());
    assert!(
        opened[0]["decision"]
            .as_str()
            .unwrap()
            .starts_with("allow: "),
        "{opened:?}"
    );
    let ended = of(&evs, "UserTerminalEnded");
    assert_eq!(
        (ended.len(), &ended[0]["how"], &ended[0]["exit_code"]),
        (1, &json!("EXITED"), &json!(7))
    );
    let written: Vec<_> = of(&evs, "TerminalControlRecorded")
        .into_iter()
        .filter(|e| e["kind"] == "INPUT_WRITTEN")
        .collect();
    assert_eq!(written.len(), 2, "{written:?}");
    assert_eq!(written[0]["owner"], "user");
    assert_eq!(written[0]["bytes"], line.len());
    assert!(
        evs.iter()
            .all(|(_, p)| !p.to_string().contains(line.trim_end())),
        "the keystrokes are on no record"
    );
    for agents in ["TerminalCreated", "BackgroundProcessEnded", "ProcessExited"] {
        assert!(of(&evs, agents).is_empty(), "{agents} is the agent's");
    }
}

/// QUAL-PX-048: "a user terminal accepts it only with policy". The Capability
/// Kernel decides the open and every write: a read-only mode, a configuration
/// that denies `shell.exec` and an emergency stop each refuse with the
/// kernel's own code, and the process sees nothing. Stopping one's own
/// terminal is never refused.
#[tokio::test]
async fn px_048_a_user_terminal_opens_and_types_only_where_policy_allows() {
    let (_repo, root) = workspace();
    let dir = tempfile::tempdir().unwrap();
    let core = CoreProcess::spawn(dir.path());
    let mut p = Person::new(&core).await;
    let task = p.task(&root, "local_trusted").await;

    p.mode(&task, TaskMode::Ask).await;
    assert_eq!(refused(p.open(&task).await), "MODE_POSTURE");
    assert!(p.list(&task).await.is_empty(), "nothing was started");
    let plan = p.task(&root, "plan").await;
    assert_eq!(refused(p.open(&plan).await), "PROFILE_UNSUPPORTED");

    // The repository's own configuration denies execution for this one.
    let (denied_repo, denied_root) = workspace();
    std::fs::create_dir_all(denied_repo.path().join(".modbit")).unwrap();
    std::fs::write(
        denied_repo.path().join(".modbit").join("config.json"),
        r#"{"permissions":{"shell.exec":"DENY"}}"#,
    )
    .unwrap();
    let denied = p.task(&denied_root, "local_trusted").await;
    assert_eq!(
        refused(p.open(&denied).await),
        "CAPABILITY_DENIED_BY_CONFIG"
    );

    p.mode(&task, TaskMode::Agent).await;
    let sid = p.open(&task).await.unwrap().terminal.unwrap().session_id;
    let a = p.attach(&task, &sid, true).await.unwrap();
    let (line, answer) = sum_line(30_000, 1);
    p.write(&a.attach_id, &line).await.unwrap();
    let mut seen = Vec::new();
    until(&mut p, &a.attach_id, &mut seen, &answer).await;
    // The mode moved to read-only while the terminal is open and leased.
    p.mode(&task, TaskMode::Ask).await;
    let (no, never) = sum_line(30_000, 2);
    assert_eq!(refused(p.write(&a.attach_id, &no).await), "MODE_POSTURE");
    p.mode(&task, TaskMode::Agent).await;
    let (line, answer) = sum_line(30_000, 3);
    p.write(&a.attach_id, &line).await.unwrap();
    until(&mut p, &a.attach_id, &mut seen, &answer).await;
    assert!(!String::from_utf8_lossy(&seen).contains(&never));

    let session = p.session.clone();
    let lease = p.lease;
    send(
        &mut p.c,
        fresh(),
        Some(lease),
        "EmergencyStop",
        &EmergencyStop {
            session_id: Some(session.clone()),
            reason: "stop".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(refused(p.write(&a.attach_id, &no).await), "EMERGENCY_STOP");
    assert_eq!(refused(p.open(&task).await), "EMERGENCY_STOP");
    let k = p.kill(&task, &sid).await.unwrap();
    assert_eq!(k.outcome, "KILLED");
    let evs = events(&core, &session, &task).await;
    let ended = of(&evs, "UserTerminalEnded");
    assert_eq!((ended.len(), &ended[0]["how"]), (1, &json!("KILLED")));
    assert!(ended[0]["ended_by"].as_str().unwrap().starts_with("user:"));
    assert!(of(&evs, "BackgroundProcessEnded").is_empty());
    let typed = of(&evs, "TerminalControlRecorded")
        .iter()
        .filter(|e| e["kind"] == "INPUT_WRITTEN")
        .count();
    assert_eq!(typed, 2, "a refused write is not journaled as written");
}

/// A terminal outlives its task: what the person types into their own after
/// the task ended still lands on the log, and no more than eight run at once.
#[tokio::test]
async fn px_048_a_finished_tasks_user_terminal_is_still_journaled_and_they_are_bounded() {
    let (_repo, root) = workspace();
    let dir = tempfile::tempdir().unwrap();
    let core = CoreProcess::spawn(dir.path());
    let mut p = Person::new(&core).await;
    let task = p.task(&root, "local_trusted").await;
    let sid = p.open(&task).await.unwrap().terminal.unwrap().session_id;
    let lease = p.lease;
    send(
        &mut p.c,
        fresh(),
        Some(lease),
        "CancelTask",
        &CancelTask {
            task_id: Some(task.clone()),
        },
    )
    .await
    .unwrap();
    let a = p.attach(&task, &sid, true).await.unwrap();
    let (line, answer) = sum_line(20_000, 5);
    p.write(&a.attach_id, &line).await.unwrap();
    let mut seen = Vec::new();
    until(&mut p, &a.attach_id, &mut seen, &answer).await;
    let evs = events(&core, &p.session, &task).await;
    assert!(
        of(&evs, "TerminalControlRecorded")
            .iter()
            .any(|e| e["kind"] == "INPUT_WRITTEN"),
        "{evs:?}"
    );
    for _ in 1..8 {
        p.open(&task).await.unwrap();
    }
    assert_eq!(refused(p.open(&task).await), "TOO_MANY_TERMINALS");
    assert_eq!(p.list(&task).await.len(), 8);
    for t in p.list(&task).await {
        p.kill(&task, &t.session_id).await.unwrap();
    }
}
