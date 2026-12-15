//! What becomes of a session's process when its broker ends (docs/54 fault
//! 12, PX-132): on the real `modbit-execd` binary, with a real listening
//! server behind a shell. Unix only: on Windows the session's job object
//! ends the tree with the broker.
#![cfg(any(target_os = "macos", target_os = "linux"))]
// PX-168 lint policy: this file spawns processes.
#![allow(clippy::disallowed_methods)]

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use modbit_protocol::local::{ReadyLine, decode_hex};
use modbit_protocol::v1::ExecRequest;
use modbit_terminal::{Event, ExecClient};

struct Execd {
    child: Child,
    ready: ReadyLine,
}

impl Execd {
    fn spawn(dir: &Path, args: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_modbit-execd"))
            .arg("--data-dir")
            .arg(dir)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let ready = loop {
            let l = lines.next().expect("ready line").unwrap();
            if let Some(r) = ReadyLine::parse(&l) {
                break r;
            }
        };
        std::thread::spawn(move || for _ in lines {});
        Execd { child, ready }
    }

    async fn client(&self) -> ExecClient {
        ExecClient::connect(
            &self.ready.endpoint,
            &decode_hex(&self.ready.boot_secret_hex).unwrap(),
        )
        .await
        .unwrap()
    }

    fn kill_9(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    fn exits(&mut self) -> bool {
        eventually(|| matches!(self.child.try_wait(), Ok(Some(_))))
    }
}

impl Drop for Execd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A session's server, ended with its group however the test goes.
struct Server {
    session: String,
    /// The session's own process, which leads the group.
    leader: u32,
    port: u16,
}

impl Server {
    fn is_up(&self) -> bool {
        std::net::TcpStream::connect(("127.0.0.1", self.port)).is_ok()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if self.is_up() {
            let _ = Command::new("kill")
                .args(["-9", "--", &format!("-{}", self.leader)])
                .status();
        }
    }
}

fn eventually(mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    done()
}

/// Start `execd_child` listening behind a shell.
async fn start_server(c: &mut ExecClient, pty: bool) -> Server {
    let exe = std::env::current_exe().unwrap();
    let debug = exe.parent().unwrap().parent().unwrap();
    let bin = debug.join("examples").join("execd_child");
    assert!(bin.exists(), "cargo build -p modbit-execd --examples");
    c.exec(ExecRequest {
        request_id: "server".into(),
        argv: vec![
            "sh".into(),
            "-c".into(),
            format!("echo leader $$; '{}' & wait", bin.display()),
        ],
        env: [("MODBIT_EXECD_TEST_ROLE".to_owned(), "listen".to_owned())].into(),
        pty,
        stdin_mode: "closed".into(),
        output_budget_bytes: 4096,
        execution_profile: "local_trusted".into(),
        ..Default::default()
    })
    .await
    .unwrap();
    let (mut session, mut seen) = (String::new(), String::new());
    loop {
        match tokio::time::timeout(Duration::from_secs(20), c.next()).await {
            Ok(Ok(Some(Event::Started(s)))) => {
                session = s.session_id;
                c.attach(&session, 0).await.unwrap();
            }
            Ok(Ok(Some(Event::Output(o)))) => {
                seen.push_str(&String::from_utf8_lossy(&o.data));
                // Whole lines only: a chunk may end inside one.
                let said = |prefix: &str| {
                    seen.split_inclusive('\n')
                        .filter(|l| l.ends_with('\n'))
                        .find_map(|l| l.strip_prefix(prefix)?.trim().parse::<u32>().ok())
                };
                if let (Some(leader), Some(port)) = (said("leader "), said("listening ")) {
                    return Server {
                        session,
                        leader,
                        port: u16::try_from(port).unwrap(),
                    };
                }
            }
            Ok(Ok(Some(_))) => {}
            other => panic!("{other:?}: {seen:?}"),
        }
    }
}

async fn status_of(c: &mut ExecClient, session: &str) -> String {
    c.list().await.unwrap();
    loop {
        if let Event::Sessions(l) = c.next().await.unwrap().unwrap() {
            return l
                .iter()
                .find(|s| s.session_id == session)
                .expect("listed")
                .status
                .clone();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_terminated_broker_ends_its_sessions_and_records_them() {
    let dir = tempfile::tempdir().unwrap();
    let mut execd = Execd::spawn(dir.path(), &[]);
    let server = start_server(&mut execd.client().await, false).await;
    assert!(server.is_up());
    Command::new("kill")
        .arg(execd.child.id().to_string())
        .status()
        .unwrap();
    assert!(execd.exits(), "the broker ignored the signal");
    assert!(eventually(|| !server.is_up()), "its server outlived it");
    let next = Execd::spawn(dir.path(), &[]);
    let status = status_of(&mut next.client().await, &server.session).await;
    assert_eq!(status, "EXITED", "ended on purpose, not lost");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tethered_broker_ends_its_sessions_when_its_core_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let mut execd = Execd::spawn(dir.path(), &["--tether-stdin"]);
    let server = start_server(&mut execd.client().await, false).await;
    drop(execd.child.stdin.take());
    assert!(execd.exits(), "the broker outlived its tether");
    assert!(eventually(|| !server.is_up()), "its server outlived it");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_next_broker_ends_what_a_killed_one_left_running() {
    let dir = tempfile::tempdir().unwrap();
    let mut execd = Execd::spawn(dir.path(), &[]);
    let server = start_server(&mut execd.client().await, false).await;
    execd.kill_9();
    std::thread::sleep(Duration::from_millis(300));
    assert!(server.is_up(), "the case under test: it outlives a kill");
    let next = Execd::spawn(dir.path(), &[]);
    assert!(eventually(|| !server.is_up()), "nothing ended the leftover");
    let status = status_of(&mut next.client().await, &server.session).await;
    assert_eq!(status, "LOST");
}

/// A terminal's process is recorded like a piped one (the kernel may hang it
/// up with the broker, so the record is what is checked).
#[tokio::test(flavor = "multi_thread")]
async fn a_terminals_process_is_recorded_and_gone_after_the_next_broker() {
    let dir = tempfile::tempdir().unwrap();
    let mut execd = Execd::spawn(dir.path(), &[]);
    let server = start_server(&mut execd.client().await, true).await;
    let meta = meta_of(dir.path(), &server.session);
    assert_eq!(meta["process"]["pid"], server.leader, "{meta}");
    execd.kill_9();
    let _next = Execd::spawn(dir.path(), &[]);
    assert!(eventually(|| !server.is_up()), "nothing ended the leftover");
}

fn meta_path(dir: &Path, session: &str) -> std::path::PathBuf {
    dir.join("sessions").join(format!("{session}.json"))
}

fn meta_of(dir: &Path, session: &str) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(meta_path(dir, session)).unwrap()).unwrap()
}

/// The pid is in use, by a process that did not start when the session's did.
#[tokio::test(flavor = "multi_thread")]
async fn a_reused_pid_is_never_killed() {
    let dir = tempfile::tempdir().unwrap();
    let mut execd = Execd::spawn(dir.path(), &[]);
    let server = start_server(&mut execd.client().await, false).await;
    execd.kill_9();
    let mut meta = meta_of(dir.path(), &server.session);
    meta["process"]["started"] = "a different start".into();
    std::fs::write(
        meta_path(dir.path(), &server.session),
        serde_json::to_vec(&meta).unwrap(),
    )
    .unwrap();
    let _next = Execd::spawn(dir.path(), &[]);
    std::thread::sleep(Duration::from_secs(1));
    assert!(server.is_up(), "killed a process it could not identify");
}

/// A second broker on a live one's directory ends nothing of the first's.
#[tokio::test(flavor = "multi_thread")]
async fn a_live_brokers_processes_are_not_leftovers() {
    let dir = tempfile::tempdir().unwrap();
    let execd = Execd::spawn(dir.path(), &[]);
    let server = start_server(&mut execd.client().await, false).await;
    let _second = Execd::spawn(dir.path(), &[]);
    std::thread::sleep(Duration::from_secs(1));
    assert!(server.is_up(), "a live broker's process was killed");
}
