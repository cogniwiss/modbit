//! QUAL-PX-057 (CLI and desktop client): the run mode and allow rule verbs give
//! the same results from the headless CLI as from the desktop's client.
//!
//! One Core and one script, done twice: by the real `modbit-cli` binary
//! (`run-mode get | set`, `allow add | list | revoke`) and by a Desktop-kind
//! protocol client sending the commands the desktop's main process sends
//! (`GetRunMode`, `SetRunMode`, `AddAllowRule`, `ListAllowRules`,
//! `RevokeAllowRule`). Each surface has its own session and repository, so a
//! repository rule of one never applies to the other. Compared: every mode and
//! rule as the surface reads it, every refusal's code, the Core's policy events,
//! whether the command asked, and the decision its receipts name.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use modbit_protocol::client::{Client, ClientError};
use modbit_protocol::local::{ReadyLine, decode_hex};
use modbit_protocol::v1::{
    AcquireSessionLease, AddAllowRule, AllowRuleList, AllowRuleRevoked, AllowRuleView,
    ApprovalList, ApprovalResolvedAck, ClientKind, CommandEnvelope, CreateSession, CreateTask,
    EffectReceiptList, GetEffectReceipts, GetRunMode, GetTaskStatus, Id, ListAllowRules,
    ListApprovals, RepositoryTrusted, ResolveApproval, RevokeAllowRule, RunModeView,
    SessionCreated, SessionLeaseAcquired, SetRunMode, StartTask, TaskCreated, TaskRunStarted,
    TaskStatus, TrustRepository,
};
use prost::Message;
use serde_json::{Value, json};

const GOAL: &str = "run the command";

/// A harmless program the classifier does not know, so it is a protected effect
/// that asks: it prints the person's groups, or the time zone on Windows.
fn unlisted_argv() -> Vec<&'static str> {
    if cfg!(windows) {
        vec!["tzutil", "/g"]
    } else {
        vec!["groups"]
    }
}

// ------------------------------------------------------------ the fixtures

struct Cli {
    data_dir: PathBuf,
    core: PathBuf,
    model: String,
}

impl Cli {
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_modbit-cli"))
            .env("MODBIT_CORE_BIN", &self.core)
            .env("MODBIT_OPENAI_BASE_URL", &self.model)
            .env("OPENAI_API_KEY", "")
            .env("ANTHROPIC_API_KEY", "")
            .arg("--data-dir")
            .arg(&self.data_dir)
            .args(args)
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    }

    fn ok(&self, args: &[&str]) -> String {
        let (code, out, err) = self.run(args);
        assert_eq!(code, 0, "{args:?}\n{out}{err}");
        out
    }

    /// The refusal the CLI prints for a command the Core rejects.
    fn refused(&self, args: &[&str]) -> String {
        let (code, out, err) = self.run(args);
        assert_ne!(code, 0, "{args:?} was accepted: {out}");
        err
    }
}

fn core_bin() -> PathBuf {
    let core = PathBuf::from(env!("CARGO_BIN_EXE_modbit-cli"))
        .with_file_name(format!("modbit-core{}", std::env::consts::EXE_SUFFIX));
    assert!(
        core.exists(),
        "{} (build modbit-core first)",
        core.display()
    );
    core
}

/// An OpenAI-compatible model: it runs the command once, then has no more to do.
fn scripted_model() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { break };
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let (head_end, len) = loop {
                    let n = s.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                        let len = head
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        break (pos + 4, len);
                    }
                };
                while buf.len() < head_end + len {
                    let n = s.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body: Value =
                    serde_json::from_slice(&buf[head_end..head_end + len]).unwrap_or_default();
                let ran = body["messages"]
                    .as_array()
                    .is_some_and(|m| m.iter().any(|x| x["role"] == "tool"));
                let (delta, finish) = if ran {
                    (json!({"content": "noted"}), "stop")
                } else {
                    (
                        json!({"tool_calls": [{"index": 0, "id": "call_0", "type": "function", "function": {"name": "shell.exec", "arguments": json!({"argv": unlisted_argv()}).to_string()}}]}),
                        "tool_calls",
                    )
                };
                let payload = format!(
                    "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                    json!({"id": "c", "model": "scripted", "choices": [{"index": 0, "delta": delta, "finish_reason": null}]}),
                    json!({"id": "c", "model": "scripted", "choices": [{"index": 0, "delta": {}, "finish_reason": finish}], "usage": {"prompt_tokens": 10, "completion_tokens": 5}}),
                );
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}", payload.len()).as_bytes());
                let _ = s.flush();
            });
        }
    });
    format!("http://127.0.0.1:{port}")
}

fn repo(parent: &Path, name: &str) -> String {
    let repo = parent.join(name);
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("a.txt"), "a\n").unwrap();
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["add", "-A"],
        vec![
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
                .arg(&repo)
                .args(&args)
                .status()
                .unwrap()
                .success()
        );
    }
    repo.canonicalize()
        .unwrap()
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_owned()
}

fn hex(id: &Id) -> String {
    id.value.iter().map(|b| format!("{b:02x}")).collect()
}

/// `key=value` of a printed line.
fn field<'a>(out: &'a str, key: &str) -> &'a str {
    out.split_whitespace()
        .find_map(|w| w.strip_prefix(&format!("{key}=")))
        .unwrap_or_else(|| panic!("no `{key}` in `{out}`"))
}

fn last_word(out: &str) -> String {
    out.split_whitespace().last().unwrap().to_owned()
}

/// The code a refusal names, out of those the script provokes.
fn code_in(text: &str) -> &'static str {
    for code in [
        "ACKNOWLEDGEMENT_REQUIRED",
        "UNKNOWN_RUN_MODE",
        "PATTERN_WRAPPER",
        "PATTERN_SHELL_SYNTAX",
        "RULE_NOT_ACTIVE",
        "UNKNOWN_RULE",
    ] {
        if text.contains(code) {
            return code;
        }
    }
    panic!("an unexpected refusal: {text}")
}

// ------------------------------------------------- what the script compares

/// A mode as a surface reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Mode {
    mode: String,
    acknowledged: bool,
    session_only: bool,
    rules_in_force: u32,
    always_ask: Vec<String>,
}

/// A rule as a surface reads it, without its id.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Rule {
    state: String,
    scope: String,
    pattern: String,
}

/// How one run of the command went.
#[derive(Debug, PartialEq, Eq)]
struct Ran {
    asked: bool,
    /// The decisions its receipts name, with the rule's id written `<rule>`.
    decisions: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    modes: Vec<Mode>,
    refusals: Vec<&'static str>,
    rules: Vec<Vec<Rule>>,
    runs: Vec<Ran>,
    events: Vec<String>,
}

/// What both surfaces can do. The script is written once, over this.
trait Surface {
    fn new_task(&mut self) -> String;
    fn mode(&mut self, task: &str) -> Mode;
    fn set_mode(&mut self, task: &str, mode: &str, ack: bool) -> Result<Mode, &'static str>;
    /// The new rule's id and what was printed of it.
    fn allow(&mut self, task: &str, pattern: &[&str]) -> Result<(String, Rule), &'static str>;
    fn rules(&mut self, task: &str, all: bool) -> Vec<Rule>;
    fn revoke(&mut self, task: &str, rule: &str) -> Result<(), &'static str>;
    fn start(&mut self, task: &str);
    fn alive(&mut self, task: &str) -> bool;
    /// The task's open approvals, denied.
    fn deny_open(&mut self, task: &str) -> usize;
    fn decisions(&mut self, task: &str) -> Vec<String>;
    fn session(&self) -> String;
}

/// Run the command to its end, denying it if it asks.
fn run_command(s: &mut dyn Surface, task: &str, rule: &str) -> Ran {
    s.start(task);
    let deadline = Instant::now() + Duration::from_secs(90);
    let mut asked = false;
    loop {
        asked |= s.deny_open(task) > 0;
        if !s.alive(task) {
            break;
        }
        assert!(Instant::now() < deadline, "the run never ended");
        std::thread::sleep(Duration::from_millis(100));
    }
    Ran {
        asked,
        decisions: s
            .decisions(task)
            .into_iter()
            .map(|d| d.replace(rule, "<rule>"))
            .collect(),
    }
}

fn script(s: &mut dyn Surface, cli: &Cli) -> Outcome {
    let (mut modes, mut refusals, mut rules, mut runs) = (vec![], vec![], vec![], vec![]);
    let argv = unlisted_argv();
    let t = s.new_task();
    modes.push(s.mode(&t));
    modes.push(s.set_mode(&t, "ASK", false).unwrap());
    refusals.push(s.set_mode(&t, "RUN_EVERYTHING", false).unwrap_err());
    refusals.push(s.set_mode(&t, "SOMETIMES", true).unwrap_err());
    modes.push(s.set_mode(&t, "RUN_EVERYTHING", true).unwrap());
    refusals.push(s.allow(&t, &["sh", "-c"]).unwrap_err());
    refusals.push(s.allow(&t, &["git", "status", "|"]).unwrap_err());
    let (id, rule) = s.allow(&t, &argv).unwrap();
    rules.push(vec![rule]);
    modes.push(s.set_mode(&t, "ALLOWLIST", true).unwrap());
    rules.push(s.rules(&t, false));
    // Covered by the rule: it runs, and the receipt names the rule.
    runs.push(run_command(s, &t, &id));
    // Revoked: the same command asks, and the person denies it.
    s.revoke(&t, &id).unwrap();
    refusals.push(s.revoke(&t, &id).unwrap_err());
    refusals.push(s.revoke(&t, "ghost").unwrap_err());
    let t2 = s.new_task();
    modes.push(s.mode(&t2));
    rules.push(s.rules(&t2, false));
    rules.push(s.rules(&t2, true));
    runs.push(run_command(s, &t2, &id));
    Outcome {
        modes,
        refusals,
        rules,
        runs,
        events: policy_events(cli, &s.session(), &id),
    }
}

/// The session's run mode and allow rule events, without the ids and times a
/// second run of the script changes.
fn policy_events(cli: &Cli, session: &str, rule: &str) -> Vec<String> {
    let out = cli.ok(&[
        "events",
        "tail",
        "--session",
        session,
        "--after",
        "0",
        "--count",
        "5000",
        "--json",
    ]);
    let types = ["RunModeSet", "AllowRuleAdded", "AllowRuleRevoked"];
    out.lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|e| types.contains(&e["event_type"].as_str().unwrap_or_default()))
        .map(|e| {
            let mut p = e["payload"].clone();
            scrub(&mut p);
            format!("{} {p}", e["event_type"].as_str().unwrap()).replace(rule, "<rule>")
        })
        .collect()
}

/// Drop what names one run of the script and not what it did.
fn scrub(v: &mut Value) {
    match v {
        Value::Object(m) => {
            for k in [
                "task_id",
                "origin_task",
                "scope_key",
                "created_at_ms",
                "revoked_at_ms",
                "at_ms",
            ] {
                m.remove(k);
            }
            m.values_mut().for_each(scrub);
        }
        Value::Array(a) => a.iter_mut().for_each(scrub),
        _ => {}
    }
}

// ------------------------------------------------------------- the surfaces

struct Headless<'a> {
    cli: &'a Cli,
    session: String,
    root: String,
}

impl Headless<'_> {
    fn verb(&self, verb: &[&str], task: &str, rest: &[&str]) -> Result<String, &'static str> {
        let mut args = verb.to_vec();
        args.extend(["--session", &self.session, "--task", task]);
        args.extend_from_slice(rest);
        let (code, out, err) = self.cli.run(&args);
        if code == 0 {
            Ok(out)
        } else {
            Err(code_in(&err))
        }
    }
}

/// `run-mode <mode> acknowledged=.. session_only=.. rules_in_force=..`, then
/// `  always asks: A, B`.
fn mode_of_cli(out: &str) -> Mode {
    Mode {
        mode: out.split_whitespace().nth(1).unwrap().to_owned(),
        acknowledged: field(out, "acknowledged") == "true",
        session_only: field(out, "session_only") == "true",
        rules_in_force: field(out, "rules_in_force").parse().unwrap(),
        always_ask: out
            .lines()
            .nth(1)
            .and_then(|l| l.split_once("always asks: "))
            .unwrap()
            .1
            .split(", ")
            .map(str::to_owned)
            .collect(),
    }
}

/// `  <id> [<state>] <scope> <pattern>`.
fn rule_of_cli(line: &str) -> (String, Rule) {
    let w: Vec<&str> = line.split_whitespace().collect();
    (
        w[0].to_owned(),
        Rule {
            state: w[1].trim_matches(['[', ']']).to_owned(),
            scope: w[2].to_owned(),
            pattern: w[3..].join(" "),
        },
    )
}

impl Surface for Headless<'_> {
    fn new_task(&mut self) -> String {
        let out = self.cli.ok(&[
            "task",
            "create",
            "--session",
            &self.session,
            "--workspace",
            &self.root,
            "--profile",
            "local_trusted",
            GOAL,
        ]);
        last_word(&out)
    }
    fn mode(&mut self, task: &str) -> Mode {
        mode_of_cli(&self.cli.ok(&["run-mode", "get", "--task", task]))
    }
    fn set_mode(&mut self, task: &str, mode: &str, ack: bool) -> Result<Mode, &'static str> {
        let rest: &[&str] = if ack { &["--ack", mode] } else { &[mode] };
        self.verb(&["run-mode", "set"], task, rest)
            .map(|o| mode_of_cli(&o))
    }
    fn allow(&mut self, task: &str, pattern: &[&str]) -> Result<(String, Rule), &'static str> {
        let mut rest = vec!["--scope", "REPO", "--"];
        rest.extend_from_slice(pattern);
        self.verb(&["allow", "add"], task, &rest)
            .map(|o| rule_of_cli(&o))
    }
    fn rules(&mut self, task: &str, all: bool) -> Vec<Rule> {
        let mut args = vec!["allow", "list", "--task", task];
        if all {
            args.push("--all");
        }
        let out = self.cli.ok(&args);
        let rules: Vec<Rule> = out.lines().skip(1).map(|l| rule_of_cli(l).1).collect();
        assert!(
            out.starts_with(&format!("{} rule(s)", rules.len())),
            "{out}"
        );
        rules
    }
    fn revoke(&mut self, task: &str, rule: &str) -> Result<(), &'static str> {
        self.verb(&["allow", "revoke"], task, &["--rule", rule])
            .map(|o| assert!(o.starts_with(&format!("revoked {rule} ")), "{o}"))
    }
    fn start(&mut self, task: &str) {
        self.cli.ok(&[
            "task",
            "run",
            "--session",
            &self.session,
            "--task",
            task,
            "--endpoint",
            "openai",
            "--model",
            "gpt-5-mini",
            "--max-no-progress-turns",
            "3",
        ]);
    }
    fn alive(&mut self, task: &str) -> bool {
        // Its exit code reports the task's state.
        let (_, out, _) = self.cli.run(&["task", "status", "--task", task]);
        field(&out, "loop_alive") == "true"
    }
    fn deny_open(&mut self, task: &str) -> usize {
        let out = self
            .cli
            .ok(&["approval", "list", "--session", &self.session]);
        let open: Vec<&str> = out
            .lines()
            .filter(|l| field(l, "status") == "REQUESTED" && field(l, "task") == task)
            .collect();
        for l in &open {
            let id = l.split_whitespace().nth(1).unwrap();
            self.cli.ok(&[
                "approval",
                "resolve",
                "--session",
                &self.session,
                "--approval",
                id,
                "--intent",
                field(l, "intent"),
                "deny",
            ]);
        }
        open.len()
    }
    fn decisions(&mut self, task: &str) -> Vec<String> {
        self.cli
            .ok(&["receipts", "--task", task])
            .lines()
            .skip(1)
            .map(|l| format!("{} {}", field(l, "status"), field(l, "decision")))
            .collect()
    }
    fn session(&self) -> String {
        self.session.clone()
    }
}

struct Desktop {
    rt: tokio::runtime::Runtime,
    c: Client,
    session: Id,
    g: u64,
    root: String,
}

fn id_of(task: &str) -> Option<Id> {
    Some(Id {
        value: decode_hex(task).unwrap(),
    })
}

impl Desktop {
    fn open(cli: &Cli, root: String) -> Self {
        // The Core the CLI started is still up.
        let ready = ReadyLine::parse(
            std::fs::read_to_string(cli.data_dir.join("core.ready"))
                .expect("the CLI's Core left a ready line")
                .trim(),
        )
        .expect("ready line");
        let secret = decode_hex(&ready.boot_secret_hex).expect("boot secret");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let c = rt
            .block_on(Client::connect(
                &ready.endpoint,
                &secret,
                ClientKind::Desktop,
                "test",
            ))
            .expect("connect");
        let mut d = Desktop {
            rt,
            c,
            session: Id::default(),
            g: 0,
            root,
        };
        let s: SessionCreated = d
            .send("CreateSession", CreateSession { space_id: None }, false)
            .unwrap();
        d.session = s.session_id.unwrap();
        let l: SessionLeaseAcquired = d
            .send(
                "AcquireSessionLease",
                AcquireSessionLease {
                    session_id: Some(d.session.clone()),
                    owner: "desktop test".into(),
                },
                false,
            )
            .unwrap();
        d.g = l.lease_generation;
        let _: RepositoryTrusted = d
            .send(
                "TrustRepository",
                TrustRepository {
                    session_id: Some(d.session.clone()),
                    workspace_root: d.root.clone(),
                    scope: "repository".into(),
                },
                true,
            )
            .unwrap();
        d
    }

    fn send<R: Message + Default>(
        &mut self,
        ty: &str,
        msg: impl Message,
        fenced: bool,
    ) -> Result<R, &'static str> {
        let env = CommandEnvelope {
            command_id: Some(Id {
                value: (0..16).map(|_| rand::random::<u8>()).collect(),
            }),
            expected_generation: fenced.then_some(self.g),
            command_type: ty.into(),
            schema_version: 1,
            payload: msg.encode_to_vec(),
            ..Default::default()
        };
        match self.rt.block_on(self.c.command(env)) {
            Ok(ack) => Ok(Client::result(&ack).unwrap()),
            Err(ClientError::Rejected { code, .. }) => Err(code_in(&code)),
            Err(e) => panic!("{ty}: {e}"),
        }
    }
}

fn mode_of(v: RunModeView) -> Mode {
    Mode {
        mode: v.mode,
        acknowledged: v.acknowledged,
        session_only: v.session_only,
        rules_in_force: v.rules_in_force,
        always_ask: v.always_ask,
    }
}

fn rule_of(r: &AllowRuleView) -> Rule {
    Rule {
        state: r.state.clone(),
        scope: r.scope.clone(),
        pattern: r.pattern.join(" "),
    }
}

impl Surface for Desktop {
    fn new_task(&mut self) -> String {
        let msg = CreateTask {
            session_id: Some(self.session.clone()),
            goal_text: GOAL.into(),
            execution_profile: "local_trusted".into(),
            origin: "desktop".into(),
            workspace_root: self.root.clone(),
            ..Default::default()
        };
        let t: TaskCreated = self.send("CreateTask", msg, true).unwrap();
        hex(&t.task_id.unwrap())
    }
    fn mode(&mut self, task: &str) -> Mode {
        let msg = GetRunMode {
            task_id: id_of(task),
        };
        mode_of(self.send("GetRunMode", msg, false).unwrap())
    }
    fn set_mode(&mut self, task: &str, mode: &str, ack: bool) -> Result<Mode, &'static str> {
        let msg = SetRunMode {
            task_id: id_of(task),
            mode: mode.into(),
            acknowledge_risk: ack,
        };
        self.send("SetRunMode", msg, true).map(mode_of)
    }
    fn allow(&mut self, task: &str, pattern: &[&str]) -> Result<(String, Rule), &'static str> {
        let msg = AddAllowRule {
            task_id: id_of(task),
            rule_id: String::new(),
            pattern: pattern.iter().map(|s| (*s).to_owned()).collect(),
            scope: "REPO".into(),
            expires_at_ms: 0,
            covers_always_ask: false,
        };
        self.send::<AllowRuleView>("AddAllowRule", msg, true)
            .map(|r| (r.rule_id.clone(), rule_of(&r)))
    }
    fn rules(&mut self, task: &str, all: bool) -> Vec<Rule> {
        let msg = ListAllowRules {
            task_id: id_of(task),
            include_inactive: all,
        };
        let l: AllowRuleList = self.send("ListAllowRules", msg, false).unwrap();
        l.rules.iter().map(rule_of).collect()
    }
    fn revoke(&mut self, task: &str, rule: &str) -> Result<(), &'static str> {
        let msg = RevokeAllowRule {
            task_id: id_of(task),
            rule_id: rule.into(),
            reason: String::new(),
        };
        self.send::<AllowRuleRevoked>("RevokeAllowRule", msg, true)
            .map(|r| assert_eq!(r.rule_id, rule))
    }
    fn start(&mut self, task: &str) {
        let msg = StartTask {
            task_id: id_of(task),
            endpoint: "openai".into(),
            model: "gpt-5-mini".into(),
            max_no_progress_turns: 3,
            ..Default::default()
        };
        let _: TaskRunStarted = self.send("StartTask", msg, true).unwrap();
    }
    fn alive(&mut self, task: &str) -> bool {
        let msg = GetTaskStatus {
            task_id: id_of(task),
        };
        let st: TaskStatus = self.send("GetTaskStatus", msg, false).unwrap();
        st.loop_alive
    }
    fn deny_open(&mut self, task: &str) -> usize {
        let msg = ListApprovals {
            session_id: Some(self.session.clone()),
        };
        let l: ApprovalList = self.send("ListApprovals", msg, false).unwrap();
        let open: Vec<_> = l
            .approvals
            .into_iter()
            .filter(|a| a.status == "REQUESTED" && a.task_id == id_of(task))
            .collect();
        for a in &open {
            let msg = ResolveApproval {
                approval_id: a.approval_id.clone(),
                approve: false,
                reason: String::new(),
                intent_hash: a.intent_hash.clone(),
            };
            let _: ApprovalResolvedAck = self.send("ResolveApproval", msg, true).unwrap();
        }
        open.len()
    }
    fn decisions(&mut self, task: &str) -> Vec<String> {
        let msg = GetEffectReceipts {
            task_id: id_of(task),
        };
        let l: EffectReceiptList = self.send("GetEffectReceipts", msg, false).unwrap();
        l.receipts
            .iter()
            .map(|r| format!("{} {}", r.status, r.policy_decision))
            .collect()
    }
    fn session(&self) -> String {
        hex(&self.session)
    }
}

// ----------------------------------------------------------------- the test

#[test]
fn qual_px_057_run_modes_and_allow_rules_are_the_same_from_the_cli_and_the_desktop_client() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("profile");
    std::fs::create_dir_all(&data_dir).unwrap();
    let cli = Cli {
        data_dir,
        core: core_bin(),
        model: scripted_model(),
    };

    let mut headless = Headless {
        session: last_word(&cli.ok(&["session", "create"])),
        root: repo(tmp.path(), "of-the-cli"),
        cli: &cli,
    };
    cli.ok(&[
        "workspace",
        "trust",
        "--session",
        &headless.session,
        &headless.root,
    ]);
    let by_cli = script(&mut headless, &cli);
    let mut desktop = Desktop::open(&cli, repo(tmp.path(), "of-the-desktop"));
    let by_desktop = script(&mut desktop, &cli);

    assert_eq!(
        by_cli, by_desktop,
        "the verbs give the same results from either surface"
    );

    // And they are the results the row names.
    let modes: Vec<(&str, bool, bool, u32)> = by_cli
        .modes
        .iter()
        .map(|m| {
            (
                m.mode.as_str(),
                m.acknowledged,
                m.session_only,
                m.rules_in_force,
            )
        })
        .collect();
    assert_eq!(
        modes,
        [
            ("ALLOWLIST", false, false, 0),
            ("ASK", false, false, 0),
            ("RUN_EVERYTHING", true, true, 0),
            // Down from Run everything: nothing to acknowledge.
            ("ALLOWLIST", false, false, 1),
            ("ALLOWLIST", false, false, 0),
        ],
        "{by_cli:#?}"
    );
    assert!(by_cli.modes.iter().all(|m| m.always_ask.len() == 7));
    assert_eq!(
        by_cli.refusals,
        [
            "ACKNOWLEDGEMENT_REQUIRED",
            "UNKNOWN_RUN_MODE",
            "PATTERN_WRAPPER",
            "PATTERN_SHELL_SYNTAX",
            "RULE_NOT_ACTIVE",
            "UNKNOWN_RULE",
        ]
    );
    let rule = |state: &str| Rule {
        state: state.into(),
        scope: "REPO".into(),
        pattern: unlisted_argv().join(" "),
    };
    assert_eq!(
        by_cli.rules,
        [
            vec![rule("ACTIVE")],
            vec![rule("ACTIVE")],
            vec![],
            vec![rule("REVOKED")],
        ]
    );
    let [covered, revoked] = &by_cli.runs[..] else {
        panic!("{by_cli:#?}")
    };
    assert!(!covered.asked, "{covered:?}");
    assert!(
        covered
            .decisions
            .contains(&"AUTHORIZED allowlist:<rule>".to_owned()),
        "the receipt names the rule: {covered:?}"
    );
    assert!(revoked.asked, "a revoked rule covers nothing: {revoked:?}");
    assert!(
        !revoked
            .decisions
            .iter()
            .any(|d| d.starts_with("AUTHORIZED")),
        "a denied command did not run: {revoked:?}"
    );
    let kinds: Vec<&str> = by_cli
        .events
        .iter()
        .map(|e| e.split_once(' ').unwrap().0)
        .collect();
    assert_eq!(
        kinds,
        [
            "RunModeSet",
            "RunModeSet",
            "AllowRuleAdded",
            "RunModeSet",
            "AllowRuleRevoked",
        ],
        "{by_cli:#?}"
    );
    // A word the CLI does not know is its own refusal, not a command sent.
    let usage = cli.refused(&["run-mode", "sideways", "--task", &"0".repeat(32)]);
    assert!(usage.contains("usage:"), "{usage}");
}
