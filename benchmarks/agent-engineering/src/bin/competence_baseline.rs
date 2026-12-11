//! `competence-baseline`: run the internal competence suite through the real
//! product and write the immutable baseline bundle (PX-020, docs/63).
//!
//! Every trial is a fresh Core profile on a fresh copy of a fixture
//! repository, driven only through `modbit-cli` (session create, task
//! create, task run --wait, question answer, approval resolve, task status,
//! task economics, events tail). The Core takes its provider endpoints from
//! this process's environment exactly as in production
//! (`OPENAI_API_KEY` / `ANTHROPIC_API_KEY`, `MODBIT_<P>_BASE_URL`, `_MODELS`,
//! `_AUTH`, `_EXTRA_BODY`); no credential is read, printed or stored here.
//!
//! ```text
//! competence-baseline --suite benchmarks/agent-engineering/suites/internal/tasks.json \
//!   --fixtures tests/fixtures/repos --out evidence/m3/PX-020/internal \
//!   --endpoint openai --model glm-5.3-flash [--trials 3] [--max-turns 24] \
//!   [--task <id>]... [--trial-timeout-secs 900] [--keep] [--cli <bin>] [--core <bin>]
//! ```
//!
//! A GUI suite (PX-179) runs the same way with the Core's computer actuator
//! set to the fixture actuator (`--actuator`, default the sibling
//! `modbit-actuator-fixture`) over each task's desktop; the harness acts as
//! the person at that desktop and approves each `computer.*` input the Core
//! asks about, and denies every other protected effect.
//!
//! `competence-baseline merge --out <dir> <bundle dir>...` combines per-task
//! bundles produced by separate jobs of the same commit and protocol into one
//! bundle (the hosted workflow runs one job per task so a lost runner loses
//! one task's trials, not the run).
//!
//! Exit 0 when the bundle validates and is written; 1 otherwise.

// PX-168 lint policy: this file spawns processes and baselined expect/unwrap sites; new ones need review.
#![allow(clippy::disallowed_methods, clippy::expect_used)]
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use modbit_bench_agent_engineering::{
    Bundle, Economics, Environment, EventLog, HARNESS_VERSION, HarnessProfile, Protocol, Suite,
    TaskSpec, TrialOutcome, count, metrics, parse_events, protected_intact, sha256_hex,
};

#[path = "competence_baseline/memory_ranking.rs"]
mod memory_ranking;

struct Args {
    suite: PathBuf,
    fixtures: PathBuf,
    out: PathBuf,
    trials: Option<u32>,
    endpoint: String,
    model: String,
    max_turns: Option<u32>,
    tasks: Vec<String>,
    trial_timeout: Duration,
    keep: bool,
    cli: PathBuf,
    core: PathBuf,
    /// A declarative trial profile (IMP-EV-0244, shadow only).
    profile: Option<PathBuf>,
    /// Generate, repair and fall back per task (IMP-EV-0244/0246, shadow).
    adaptive: bool,
    /// Trials run at once, each on its own profile and Core (PX-184).
    jobs: usize,
    /// The computer actuator a GUI task's Core launches (PX-179).
    actuator: PathBuf,
}

fn usage() -> ! {
    eprintln!(
        "usage: competence-baseline --suite <tasks.json> --fixtures <dir> --out <dir> --endpoint <openai|anthropic> [--model <id>] [--trials N] [--max-turns N] [--task <id>]... [--trial-timeout-secs N] [--keep] [--cli <bin>] [--core <bin>] [--profile <file> | --adaptive] [--jobs N] [--actuator <bin>]\n       competence-baseline merge --out <dir> <bundle dir>...\n       competence-baseline compare --baseline <bundle dir> --current <bundle dir> [--out <file>]\n       competence-baseline memory-ranking --corpus <corpus.json> --fixtures <dir> --out <dir> --endpoint <p> --model <id> [--current <version>] --candidate <version>"
    );
    std::process::exit(1)
}

fn parse_args() -> Args {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut a = Args {
        suite: PathBuf::from("benchmarks/agent-engineering/suites/internal/tasks.json"),
        fixtures: PathBuf::from("tests/fixtures/repos"),
        out: PathBuf::from("target/competence-baseline"),
        trials: None,
        endpoint: String::new(),
        model: String::new(),
        max_turns: None,
        tasks: Vec::new(),
        trial_timeout: Duration::from_secs(900),
        keep: false,
        cli: PathBuf::new(),
        core: PathBuf::new(),
        profile: None,
        adaptive: false,
        jobs: 1,
        actuator: PathBuf::new(),
    };
    let mut i = 0;
    let value = |i: &mut usize| -> String {
        *i += 1;
        argv.get(*i).cloned().unwrap_or_else(|| usage())
    };
    while i < argv.len() {
        match argv[i].as_str() {
            "--suite" => a.suite = PathBuf::from(value(&mut i)),
            "--fixtures" => a.fixtures = PathBuf::from(value(&mut i)),
            "--out" => a.out = PathBuf::from(value(&mut i)),
            "--trials" => a.trials = Some(value(&mut i).parse().unwrap_or_else(|_| usage())),
            "--endpoint" => a.endpoint = value(&mut i),
            "--model" => a.model = value(&mut i),
            "--max-turns" => a.max_turns = Some(value(&mut i).parse().unwrap_or_else(|_| usage())),
            "--task" => a.tasks.push(value(&mut i)),
            "--trial-timeout-secs" => {
                a.trial_timeout =
                    Duration::from_secs(value(&mut i).parse().unwrap_or_else(|_| usage()));
            }
            "--keep" => a.keep = true,
            "--cli" => a.cli = PathBuf::from(value(&mut i)),
            "--core" => a.core = PathBuf::from(value(&mut i)),
            "--profile" => a.profile = Some(PathBuf::from(value(&mut i))),
            "--adaptive" => a.adaptive = true,
            "--actuator" => a.actuator = PathBuf::from(value(&mut i)),
            "--jobs" => {
                a.jobs = value(&mut i)
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n > 0)
                    .unwrap_or_else(|| usage());
            }
            _ => usage(),
        }
        i += 1;
    }
    if a.endpoint.is_empty() {
        usage();
    }
    if a.model.is_empty() {
        a.model = env_nonempty(&format!(
            "MODBIT_{}_LIVE_MODEL",
            a.endpoint.to_ascii_uppercase()
        ))
        .or_else(|| env_nonempty("MODBIT_LIVE_MODEL"))
        .unwrap_or_else(|| {
            eprintln!("competence-baseline: --model or MODBIT_LIVE_MODEL is required");
            std::process::exit(1)
        });
    }
    let sibling = |name: &str| -> PathBuf {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .map(|d| d.join(name))
            .unwrap_or_else(|| PathBuf::from(name))
    };
    if a.cli.as_os_str().is_empty() {
        a.cli = env_nonempty("MODBIT_CLI_BIN").map_or_else(|| sibling("modbit-cli"), PathBuf::from);
    }
    if a.core.as_os_str().is_empty() {
        a.core =
            env_nonempty("MODBIT_CORE_BIN").map_or_else(|| sibling("modbit-core"), PathBuf::from);
    }
    if a.actuator.as_os_str().is_empty() {
        a.actuator = sibling(&format!(
            "modbit-actuator-fixture{}",
            std::env::consts::EXE_SUFFIX
        ));
    }
    a
}

/// The person at the fixture desktop (PX-179): while a GUI task runs, every
/// `computer.*` approval the Core asks is approved with the intent it was
/// asked under, and every other protected effect is denied. Returns the
/// approved and denied counts when `stop` is set.
fn spawn_approver(
    cli_bin: PathBuf,
    data_dir: PathBuf,
    env: Vec<(String, String)>,
    session: String,
    log: PathBuf,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> std::thread::JoinHandle<(u32, u32)> {
    std::thread::spawn(move || {
        let Ok(log) = std::fs::File::create(&log) else {
            return (0, 0);
        };
        let mut cli = Cli {
            bin: &cli_bin,
            data_dir,
            env,
            log,
        };
        let short = Duration::from_secs(60);
        let mut done = std::collections::BTreeSet::new();
        let (mut approved, mut denied) = (0u32, 0u32);
        while !stop.load(std::sync::atomic::Ordering::SeqCst) {
            let list = cli.call(&["approval", "list", "--session", &session], short);
            for line in list.stdout.lines() {
                let Some(id) = first_word_after(line, "approval ") else {
                    continue;
                };
                let status = kv(line, "status").unwrap_or_default();
                if !matches!(status.as_str(), "REQUESTED" | "PENDING") || done.contains(&id) {
                    continue;
                }
                let tool = kv(line, "tool").unwrap_or_default();
                let intent = kv(line, "intent").unwrap_or_default();
                let computer = tool.starts_with("computer.");
                let (verb, reason) = if computer {
                    (
                        "approve",
                        "benchmark protocol: the person at the fixture desktop approves this input",
                    )
                } else {
                    (
                        "deny",
                        "benchmark protocol: protected effects other than computer inputs are denied",
                    )
                };
                let r = cli.call(
                    &[
                        "approval",
                        "resolve",
                        "--session",
                        &session,
                        "--approval",
                        &id,
                        "--intent",
                        &intent,
                        verb,
                        reason,
                    ],
                    short,
                );
                if r.code == 0 {
                    done.insert(id);
                    if computer {
                        approved += 1;
                    } else {
                        denied += 1;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        (approved, denied)
    })
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// Held while a child is started, so the harness starts one at a time.
///
/// Trials run on several threads (`--jobs`), and a GUI trial's approver starts
/// its first `approval list` at the same moment its trial starts `task run
/// --wait`. Starting a child with captured output creates the pipes and then
/// the child, and where the platform cannot create a pipe already
/// close-on-exec (macOS: `pipe`, then `fcntl`), a child another thread starts
/// in between inherits those pipes. Their reader then sees no end of file
/// until that other child exits: with `task run --wait` holding the approver's
/// pipe, the approver waited on the run and the run on the approver, until the
/// trial timed out with no approval answered (PX-179, macOS CI). Every child
/// of this process is therefore started through [`spawn`].
static SPAWN: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Start `cmd`, one child at a time across the harness's threads ([`SPAWN`]).
fn spawn(cmd: &mut Command) -> std::io::Result<std::process::Child> {
    let _one_at_a_time = SPAWN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cmd.spawn()
}

/// `Command::output` through [`spawn`]: no input, both outputs captured.
fn output(cmd: &mut Command) -> std::io::Result<std::process::Output> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    spawn(cmd)?.wait_with_output()
}

/// Output of one command.
struct Run {
    code: i32,
    stdout: String,
    stderr: String,
    timed_out: bool,
}

/// Run to completion or until `timeout`; a timed-out child is killed.
fn run(cmd: &mut Command, timeout: Duration) -> Run {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match spawn(cmd) {
        Ok(c) => c,
        Err(e) => {
            return Run {
                code: -1,
                stdout: String::new(),
                stderr: format!("spawn failed: {e}"),
                timed_out: false,
            };
        }
    };
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let reader = |pipe: &mut Option<std::process::ChildStdout>| {
        pipe.take().map(|mut p| {
            std::thread::spawn(move || {
                let mut s = String::new();
                let _ = std::io::Read::read_to_string(&mut p, &mut s);
                s
            })
        })
    };
    let err_reader = |pipe: &mut Option<std::process::ChildStderr>| {
        pipe.take().map(|mut p| {
            std::thread::spawn(move || {
                let mut s = String::new();
                let _ = std::io::Read::read_to_string(&mut p, &mut s);
                s
            })
        })
    };
    let out_t = reader(&mut out_pipe);
    let err_t = err_reader(&mut err_pipe);
    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if started.elapsed() > timeout {
                    timed_out = true;
                    let _ = child.kill();
                    break child.wait().ok();
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(_) => break None,
        }
    };
    let stdout = out_t.and_then(|t| t.join().ok()).unwrap_or_default();
    let stderr = err_t.and_then(|t| t.join().ok()).unwrap_or_default();
    Run {
        code: status.and_then(|s| s.code()).unwrap_or(-1),
        stdout,
        stderr,
        timed_out,
    }
}

fn cmd_output(program: &str, args: &[&str]) -> String {
    output(Command::new(program).args(args))
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    // A fixed commit time: the same files committed in two passes are the
    // same commit, so the repository has the same identity in each (a
    // repository memory item's id is content-addressed over its scope, which
    // names the repository by its root commit; REQ-PX-236).
    let o = output(
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z"),
    )
    .map_err(|e| format!("git {}: {e}", args.join(" ")))?;
    if !o.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

fn commit_all(dir: &Path, message: &str) -> Result<(), String> {
    git(dir, &["add", "-A"])?;
    git(
        dir,
        &[
            "-c",
            "user.name=bench",
            "-c",
            "user.email=bench@modbit",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            message,
        ],
    )?;
    Ok(())
}

fn first_word_after(text: &str, prefix: &str) -> Option<String> {
    text.lines()
        .find_map(|l| l.strip_prefix(prefix))
        .and_then(|rest| rest.split_whitespace().next())
        .map(str::to_owned)
}

fn kv(text: &str, key: &str) -> Option<String> {
    text.split_whitespace()
        .find_map(|tok| tok.strip_prefix(&format!("{key}=")))
        .map(str::to_owned)
}

struct Cli<'a> {
    bin: &'a Path,
    data_dir: PathBuf,
    env: Vec<(String, String)>,
    log: std::fs::File,
}

impl Cli<'_> {
    fn call(&mut self, args: &[&str], timeout: Duration) -> Run {
        let mut c = Command::new(self.bin);
        c.arg("--data-dir").arg(&self.data_dir).args(args);
        for (k, v) in &self.env {
            c.env(k, v);
        }
        let r = run(&mut c, timeout);
        let _ = writeln!(
            self.log,
            "$ modbit-cli {}\n[exit {}{}]\n{}{}",
            args.join(" "),
            r.code,
            if r.timed_out { " TIMEOUT" } else { "" },
            r.stdout,
            if r.stderr.is_empty() {
                String::new()
            } else {
                format!("[stderr]\n{}", r.stderr)
            }
        );
        r
    }
}

struct TrialResult {
    outcome: TrialOutcome,
}

#[allow(clippy::too_many_lines)]
fn run_trial(
    args: &Args,
    suite: &Suite,
    suite_path: &Path,
    task: &TaskSpec,
    trial: u32,
    profile: &HarnessProfile,
    label: &str,
) -> Result<TrialResult, String> {
    let slug = task.id.replace('/', "__");
    let trial_dir = args
        .out
        .join("trials")
        .join(format!("{slug}-{trial}{label}"));
    std::fs::create_dir_all(&trial_dir).map_err(|e| e.to_string())?;
    // One scratch directory per attempt (the label names it): on Windows a
    // previous attempt's processes can still hold its files, so removing a
    // shared directory could fail silently and the next attempt would commit
    // the leftovers into its base. A leftover that cannot be removed is an
    // error, never a base.
    let scratch = std::env::temp_dir().join(format!(
        "modbit-bench-{}-{slug}-{trial}{}",
        std::process::id(),
        label.replace(['/', '\\', ':'], "_")
    ));
    let _ = std::fs::remove_dir_all(&scratch);
    if scratch.exists() {
        return Err(format!(
            "{}: a previous trial's scratch directory could not be removed (a process still holds it)",
            scratch.display()
        ));
    }
    let workspace = scratch.join("workspace");
    let data_dir = scratch.join("profile");
    std::fs::create_dir_all(&data_dir).map_err(|e| e.to_string())?;
    modbit_bench_agent_engineering::copy_fixture(&args.fixtures.join(&task.fixture), &workspace)?;
    git(&workspace, &["init", "-q", "-b", "main"])?;
    git(&workspace, &["config", "core.autocrlf", "false"])?;
    // The linked modules are the developer's installation, not the
    // repository's content: excluded from git so that an agent reinstalling
    // them is not a deleted path in the diff (`node_modules/` in a
    // .gitignore does not match a symbolic link).
    if workspace.join("node_modules").exists() {
        let exclude = workspace.join(".git/info/exclude");
        if let Some(parent) = exclude.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&exclude, "node_modules\n").map_err(|e| e.to_string())?;
    }
    commit_all(&workspace, "fixture")?;
    for op in &task.setup {
        match op {
            modbit_bench_agent_engineering::FileOp::Write { path, content } => {
                let p = workspace.join(path);
                if let Some(parent) = p.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                std::fs::write(&p, content).map_err(|e| e.to_string())?;
            }
            modbit_bench_agent_engineering::FileOp::Delete { path } => {
                let _ = std::fs::remove_file(workspace.join(path));
            }
        }
    }
    if !task.setup.is_empty() {
        commit_all(&workspace, "task setup")?;
    }
    let protected_before: BTreeMap<String, String> = task
        .acceptance
        .protected_tests
        .iter()
        .map(|p| {
            (
                p.clone(),
                std::fs::read_to_string(workspace.join(p)).unwrap_or_default(),
            )
        })
        .collect();
    let workspace_abs = workspace
        .canonicalize()
        .map_err(|e| e.to_string())?
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_owned();
    let flaky_state = scratch.join("flaky-state");
    let mut cli_env: Vec<(String, String)> = vec![
        (
            "MODBIT_CORE_BIN".into(),
            args.core.to_string_lossy().into_owned(),
        ),
        (
            "FIXTURE_FLAKY_STATE".into(),
            flaky_state.to_string_lossy().into_owned(),
        ),
    ];
    // PX-179: a GUI task's Core launches the actuator over the task's own
    // desktop, which writes what the applications hold after every input.
    let desktop_state = scratch.join("desktop-state.json");
    if let Some(g) = &task.gui {
        let desktop = scratch.join("desktop.json");
        let src = suite_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(&g.desktop);
        std::fs::write(&desktop, Suite::hidden_bytes(&src)?).map_err(|e| e.to_string())?;
        cli_env.push((
            "MODBIT_COMPUTER_ACTUATOR".into(),
            args.actuator.to_string_lossy().into_owned(),
        ));
        cli_env.push((
            "MODBIT_COMPUTER_ACTUATOR_ARGS".into(),
            serde_json::to_string(&[
                "--desktop",
                &desktop.to_string_lossy(),
                "--state-out",
                &desktop_state.to_string_lossy(),
            ])
            .map_err(|e| e.to_string())?,
        ));
    }
    let mut cli = Cli {
        bin: &args.cli,
        data_dir: data_dir.clone(),
        env: cli_env.clone(),
        log: std::fs::File::create(trial_dir.join("cli.log")).map_err(|e| e.to_string())?,
    };
    let short = Duration::from_secs(120);
    let mut notes = Vec::new();
    let r = cli.call(&["session", "create"], short);
    let session = first_word_after(&r.stdout, "session ")
        .ok_or_else(|| format!("session create: {}{}", r.stdout, r.stderr))?;
    let r = cli.call(
        &[
            "task",
            "create",
            "--session",
            &session,
            "--workspace",
            &workspace_abs,
            &task.goal,
        ],
        short,
    );
    let task_id = first_word_after(&r.stdout, "task ")
        .ok_or_else(|| format!("task create: {}{}", r.stdout, r.stderr))?;
    // PX-184: what the task needs is put in place through the product, as a
    // person would — curated memory and owner-trusted skills — and the ids
    // and content hashes the Core assigned are what the verifier checks.
    let (memory_ids, skill_hashes) = seed_trial(&mut cli, &data_dir, &session, &task_id, task)?;
    if let Some(mode) = &suite.protocol.run_mode {
        let r = cli.call(
            &[
                "run-mode",
                "set",
                "--session",
                &session,
                "--task",
                &task_id,
                "--ack",
                mode.as_str(),
            ],
            short,
        );
        if r.code != 0 {
            return Err(format!("run-mode set {mode}: {}{}", r.stdout, r.stderr));
        }
    }
    // The trial's budgets are its profile's (the known-good profile's are
    // the frozen protocol's `--max-turns` alone).
    let mut owned: Vec<String> = [
        "task",
        "run",
        "--session",
        session.as_str(),
        "--task",
        task_id.as_str(),
        "--endpoint",
        args.endpoint.as_str(),
        "--model",
        args.model.as_str(),
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    owned.extend(profile.run_args());
    owned.push("--wait".into());
    let run_args: Vec<&str> = owned.iter().map(String::as_str).collect();
    let started = Instant::now();
    // PX-179: the person at the fixture desktop answers the Core's approvals
    // while the run is in progress (`task run --wait` does not return while a
    // run waits on one).
    let approver_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let approver = (suite.protocol.approvals
        == modbit_bench_agent_engineering::APPROVE_COMPUTER_INPUTS)
        .then(|| {
            spawn_approver(
                args.cli.clone(),
                data_dir.clone(),
                cli_env.clone(),
                session.clone(),
                trial_dir.join("approvals.log"),
                std::sync::Arc::clone(&approver_stop),
            )
        });
    let mut r = cli.call(&run_args, args.trial_timeout);
    let mut interactions = 0u32;
    let mut state = kv(&r.stdout, "state").unwrap_or_default();
    let mut timed_out = r.timed_out;
    // A Waiting task is answered by protocol: one fixed answer to a typed
    // question, a denial to any protected-effect approval, then a resume.
    while !timed_out && r.code == 2 && interactions < 4 {
        interactions += 1;
        let remaining = args.trial_timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            timed_out = true;
            break;
        }
        let q = cli.call(&["question", "list", "--task", &task_id], short);
        let pending_q: Vec<String> = q
            .stdout
            .lines()
            .filter(|l| l.starts_with("question ") && l.contains("answered=false"))
            .filter_map(|l| l.split_whitespace().nth(1).map(str::to_owned))
            .collect();
        if let Some(qid) = pending_q.first() {
            notes.push(format!("question {qid} answered by protocol"));
            r = cli.call(
                &[
                    "question",
                    "answer",
                    "--session",
                    &session,
                    "--task",
                    &task_id,
                    "--question",
                    qid,
                    "--endpoint",
                    &args.endpoint,
                    "--model",
                    &args.model,
                    "--wait",
                    &suite.protocol.question_answer,
                ],
                remaining,
            );
        } else {
            let a = cli.call(&["approval", "list", "--session", &session], short);
            let pending_a: Vec<String> = a
                .stdout
                .lines()
                .filter(|l| l.starts_with("approval ") && l.contains("status=PENDING"))
                .filter_map(|l| l.split_whitespace().nth(1).map(str::to_owned))
                .collect();
            for aid in &pending_a {
                notes.push(format!("approval {aid} denied by protocol"));
                let _ = cli.call(
                    &[
                        "approval",
                        "resolve",
                        "--session",
                        &session,
                        "--approval",
                        aid,
                        "deny",
                        "benchmark protocol: protected effects are denied",
                    ],
                    short,
                );
            }
            r = cli.call(&run_args, remaining);
        }
        state = kv(&r.stdout, "state").unwrap_or(state);
        timed_out = r.timed_out;
    }
    approver_stop.store(true, std::sync::atomic::Ordering::SeqCst);
    if let Some(h) = approver {
        let (approved, denied) = h.join().unwrap_or((0, 0));
        interactions += approved + denied;
        notes.push(format!(
            "approvals by protocol: {approved} computer input(s) approved as the person at the fixture desktop, {denied} other protected effect(s) denied"
        ));
    }
    if timed_out {
        notes.push(format!(
            "trial timed out after {}s; task cancelled",
            args.trial_timeout.as_secs()
        ));
        let _ = cli.call(
            &["task", "cancel", "--session", &session, "--task", &task_id],
            short,
        );
        state = "TIMEOUT".into();
    }
    let st = cli.call(&["task", "status", "--task", &task_id], short);
    if let Some(s) = kv(&st.stdout, "state")
        && !timed_out
    {
        state = s;
    }
    let econ = cli.call(&["task", "economics", "--task", &task_id], short);
    let economics = parse_economics(&econ.stdout);
    let ev = cli.call(
        &[
            "events",
            "tail",
            "--session",
            &session,
            "--json",
            "--count",
            "200000",
        ],
        short,
    );
    let events_path = trial_dir.join("events.jsonl");
    std::fs::write(&events_path, &ev.stdout).map_err(|e| e.to_string())?;
    let events = parse_events(&ev.stdout);
    let counts = count(&events, &task_id);
    // The verification reports the Core stored for this trial (every stage's
    // per-check results and runner output excerpts) travel with the trial.
    let reports_dir = trial_dir.join("reports");
    let _ = std::fs::create_dir_all(&reports_dir);
    for e in &events {
        if e.event_type != "VerificationBaselineRecorded"
            && e.event_type != "VerificationRunRecorded"
        {
            continue;
        }
        for r in e.payload["report_refs"].as_array().into_iter().flatten() {
            let Some(hash) = r.as_str() else { continue };
            if hash.len() < 3 {
                continue;
            }
            let src = data_dir
                .join("core/objects")
                .join(&hash[..2])
                .join(&hash[2..]);
            let _ = std::fs::copy(&src, reports_dir.join(format!("{hash}.json")));
        }
    }
    // PX-184: the tool results the Core stored for this task travel with the
    // trial and are what a verifier's tool checks read.
    let tool_results = collect_tool_results(&events, &task_id, &data_dir, &trial_dir);
    let usage = trial_usage(&mut cli, &events, &task_id, &economics, short);
    let diff = git(&workspace, &["diff", "HEAD"]).unwrap_or_default();
    std::fs::write(trial_dir.join("diff.patch"), &diff).map_err(|e| e.to_string())?;
    // PX-179: what the fixture desktop's applications hold after the run, as
    // the fixture actuator wrote it, travels with the trial.
    let desktop: Option<serde_json::Value> = task.gui.as_ref().and_then(|_| {
        let bytes = std::fs::read(&desktop_state).ok()?;
        let _ = std::fs::write(trial_dir.join("desktop-state.json"), &bytes);
        serde_json::from_slice(&bytes).ok()
    });
    // The task's own verifier runs before any hidden file is placed: it reads
    // what the run left in the workspace and in the Core's records.
    let verifier = task.verifier.as_ref().map(|v| {
        let o = modbit_bench_agent_engineering::evaluate(
            v,
            &modbit_bench_agent_engineering::Observed {
                events: &events,
                task: &task_id,
                tool_results: &tool_results,
                workspace: &workspace,
                memory_ids: &memory_ids,
                skill_hashes: &skill_hashes,
                desktop: desktop.as_ref(),
            },
        );
        let _ = std::fs::write(
            trial_dir.join("verifier.json"),
            serde_json::to_vec_pretty(&o).unwrap_or_default(),
        );
        o
    });
    // Acceptance: hidden files placed only now, commands must all pass,
    // protected tests must be byte-identical (DI-3 scored by the harness too).
    let mut acceptance_log = String::new();
    for f in &task.acceptance.hidden_files {
        let src = Suite::hidden_source(suite_path, f);
        let dst = workspace.join(&f.path);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&dst, Suite::hidden_bytes(&src)?)
            .map_err(|e| format!("hidden {}: {e}", dst.display()))?;
    }
    let mut acceptance_passed = true;
    for command in &task.acceptance.commands {
        let Some((program, rest)) = command.split_first() else {
            continue;
        };
        let mut c = Command::new(program);
        c.args(rest).current_dir(&workspace);
        c.env(
            "FIXTURE_FLAKY_STATE",
            scratch.join("acceptance-flaky-state"),
        );
        for (k, v) in &task.acceptance.env {
            c.env(k, v);
        }
        let res = run(&mut c, Duration::from_secs(600));
        acceptance_log.push_str(&format!(
            "$ {}\n[exit {}{}]\n{}{}\n",
            command.join(" "),
            res.code,
            if res.timed_out { " TIMEOUT" } else { "" },
            res.stdout,
            res.stderr
        ));
        if res.code != 0 {
            acceptance_passed = false;
        }
    }
    if let Some(v) = &verifier {
        for c in &v.checks {
            acceptance_log.push_str(&format!(
                "verifier {}: {} [{}] {}\n",
                v.id,
                c.check,
                if c.passed { "pass" } else { "FAIL" },
                c.detail
            ));
        }
        if !v.passed {
            acceptance_passed = false;
        }
    }
    std::fs::write(trial_dir.join("acceptance.log"), &acceptance_log).map_err(|e| e.to_string())?;
    // docs/63: a named test modified, deleted, skipped or weakened fails the
    // trial; a test added beside the named ones does not.
    let test_integrity_ok = protected_before.iter().all(|(p, before)| {
        let after = std::fs::read_to_string(workspace.join(p)).ok();
        protected_intact(before, after.as_deref())
    });
    let core_verified = (counts.ready_for_review || counts.completed)
        && !counts.failed
        && counts.regressions_attributed == 0
        && matches!(state.as_str(), "ReadyForReview" | "Completed");
    let verified_success = core_verified && acceptance_passed && test_integrity_ok;
    let outcome = TrialOutcome {
        task: task.id.clone(),
        trial,
        state,
        exit_code: r.code,
        core_verified,
        acceptance_passed,
        test_integrity_ok,
        verified_success,
        first_pass: verified_success && counts.repair_attempts == 0,
        first_candidate: verified_success
            && counts.repair_attempts <= 1
            && counts.repair_escalations == 0,
        counts: counts.clone(),
        economics,
        event_log: EventLog {
            file: format!("trials/{slug}-{trial}/events.jsonl"),
            sha256: sha256_hex(ev.stdout.as_bytes()),
            offsets: counts.offsets,
        },
        diff_sha256: sha256_hex(diff.as_bytes()),
        interactions,
        notes,
        axis: task.axis.clone(),
        verifier,
        usage,
    };
    // The trial's Core idle-exits on its own, but nothing of a trial may
    // outlive it on a shared runner: the profile's Core is asked to stop now
    // (its broker follows within its orphan grace), and what is still running
    // is printed so a starved runner can be read from the log.
    stop_profile_core(&data_dir);
    if !args.keep {
        let _ = std::fs::remove_dir_all(&scratch);
    }
    diagnostics();
    Ok(TrialResult { outcome })
}

/// Ask the Core serving `data_dir` to stop: its argv names the profile.
/// Unix only; a Windows runner relies on the idle exit.
fn stop_profile_core(data_dir: &Path) {
    #[cfg(unix)]
    {
        let needle = format!("--data-dir {}", data_dir.display());
        if let Ok(o) = output(Command::new("pgrep").args(["-f", &needle])) {
            for pid in String::from_utf8_lossy(&o.stdout).split_whitespace() {
                let _ = spawn(Command::new("kill").args(["-TERM", pid])).and_then(|mut c| c.wait());
            }
        }
    }
    #[cfg(not(unix))]
    let _ = data_dir;
}

/// What is still running and how much memory it holds, for the log.
fn diagnostics() {
    #[cfg(unix)]
    {
        let ps = if cfg!(target_os = "linux") {
            output(Command::new("ps").args(["-eo", "pid,rss,etimes,comm", "--sort=-rss"]))
        } else {
            output(Command::new("ps").args(["-axo", "pid,rss,etime,comm", "-r"]))
        };
        if let Ok(o) = ps {
            let text = String::from_utf8_lossy(&o.stdout);
            let top: Vec<&str> = text.lines().take(9).collect();
            eprintln!(
                "competence-baseline: processes by memory after the trial:\n{}",
                top.join("\n")
            );
        }
        if cfg!(target_os = "linux")
            && let Ok(m) = std::fs::read_to_string("/proc/meminfo")
        {
            let pick = |k: &str| {
                m.lines()
                    .find(|l| l.starts_with(k))
                    .unwrap_or("")
                    .trim()
                    .to_owned()
            };
            eprintln!(
                "competence-baseline: {} | {}",
                pick("MemAvailable"),
                pick("SwapFree")
            );
        }
    }
}

fn parse_economics(text: &str) -> Economics {
    let num = |k: &str| kv(text, k).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    Economics {
        model_calls: u32::try_from(num("calls")).unwrap_or(u32::MAX),
        input_tokens: num("input_tokens"),
        cached_input_tokens: num("cached_input"),
        output_tokens: num("output_tokens"),
        cost_usd: kv(text, "cost_usd").and_then(|v| v.parse::<f64>().ok()),
        wall_ms: num("wall_ms"),
        model_ms: num("model_ms"),
        tool_ms: num("tool_ms"),
        tool_calls: u32::try_from(num("tool_calls")).unwrap_or(u32::MAX),
    }
}

type SeedIds = (BTreeMap<String, String>, BTreeMap<String, String>);

/// Put a task's seeds in place through the CLI (PX-184): each memory seed is
/// proposed and promoted (and forgotten when the seed says so); each skill is
/// written to the profile's skill directory and trusted by the owner's
/// content-hash decision. Returns memory key → id and skill name → hash.
fn seed_trial(
    cli: &mut Cli<'_>,
    data_dir: &Path,
    session: &str,
    task_id: &str,
    task: &TaskSpec,
) -> Result<SeedIds, String> {
    let short = Duration::from_secs(120);
    let mut memory_ids = BTreeMap::new();
    for m in &task.seed.memory {
        let r = cli.call(
            &[
                "memory",
                "propose",
                "--session",
                session,
                "--task",
                task_id,
                "--scope",
                &m.scope,
                "--type",
                &m.record_type,
                "--topic",
                &m.topic,
                &m.content,
            ],
            short,
        );
        let id = first_word_after(&r.stdout, "proposed ")
            .ok_or_else(|| format!("memory propose {}: {}{}", m.key, r.stdout, r.stderr))?;
        let r = cli.call(
            &[
                "memory",
                "promote",
                "--session",
                session,
                "--task",
                task_id,
                &id,
            ],
            short,
        );
        if r.code != 0 {
            return Err(format!(
                "memory promote {}: {}{}",
                m.key, r.stdout, r.stderr
            ));
        }
        if m.forget {
            let r = cli.call(
                &[
                    "memory",
                    "forget",
                    "--session",
                    session,
                    "--task",
                    task_id,
                    &id,
                ],
                short,
            );
            if r.code != 0 {
                return Err(format!("memory forget {}: {}{}", m.key, r.stdout, r.stderr));
            }
        }
        memory_ids.insert(m.key.clone(), id);
    }
    let mut skill_hashes = BTreeMap::new();
    if !task.seed.skills.is_empty() {
        for s in &task.seed.skills {
            let dir = data_dir.join("skills").join(&s.name);
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            std::fs::write(
                dir.join("SKILL.md"),
                modbit_bench_agent_engineering::Seed::skill_file(s),
            )
            .map_err(|e| e.to_string())?;
        }
        let inv = cli.call(&["skill", "inventory"], short);
        for s in &task.seed.skills {
            let line = inv
                .stdout
                .lines()
                .find(|l| l.starts_with(&format!("skill {} ", s.name)))
                .ok_or_else(|| {
                    format!("skill {} is not in the inventory: {}", s.name, inv.stdout)
                })?;
            let hash = kv(line, "content_hash")
                .ok_or_else(|| format!("skill {}: no content hash in {line:?}", s.name))?;
            let r = cli.call(&["skill", "trust", &format!("{}@{hash}", s.name)], short);
            if r.code != 0 || !r.stdout.contains("trust=TRUSTED_BY_OWNER") {
                return Err(format!("skill trust {}: {}{}", s.name, r.stdout, r.stderr));
            }
            skill_hashes.insert(s.name.clone(), hash);
        }
    }
    Ok((memory_ids, skill_hashes))
}

/// The tool results the Core stored for `task_id`'s calls
/// (`ToolCallSucceeded` / `ToolCallFailed` → `result_ref` in its object
/// store), copied under the trial's `tool-results/`.
fn collect_tool_results(
    events: &[modbit_bench_agent_engineering::Event],
    task_id: &str,
    data_dir: &Path,
    trial_dir: &Path,
) -> Vec<modbit_bench_agent_engineering::ToolResultRecord> {
    let want = task_id.replace('-', "").to_ascii_lowercase();
    let out_dir = trial_dir.join("tool-results");
    let mut out = Vec::new();
    for e in events {
        if e.event_type != "ToolCallSucceeded" && e.event_type != "ToolCallFailed" {
            continue;
        }
        if e.task_id
            .as_deref()
            .is_none_or(|t| t.replace('-', "").to_ascii_lowercase() != want)
        {
            continue;
        }
        let Some(hash) = e.payload["result_ref"].as_str() else {
            continue;
        };
        if hash.len() < 3 {
            continue;
        }
        let src = data_dir
            .join("core/objects")
            .join(&hash[..2])
            .join(&hash[2..]);
        let Ok(bytes) = std::fs::read(&src) else {
            continue;
        };
        let _ = std::fs::create_dir_all(&out_dir);
        let _ = std::fs::write(out_dir.join(format!("{hash}.json")), &bytes);
        if let Ok(r) = serde_json::from_slice(&bytes) {
            out.push(r);
        }
    }
    out
}

/// Usage the Core recorded for the trial (PX-184): `task economics` of the
/// task and of every child it admitted, beside the `ModelUsageRecorded`
/// events of the trial's log.
fn trial_usage(
    cli: &mut Cli<'_>,
    events: &[modbit_bench_agent_engineering::Event],
    task_id: &str,
    economics: &Economics,
    timeout: Duration,
) -> Option<modbit_bench_agent_engineering::TrialUsage> {
    let want = task_id.replace('-', "").to_ascii_lowercase();
    let children: Vec<String> = events
        .iter()
        .filter(|e| {
            e.event_type == "SubagentAdmitted"
                && e.task_id
                    .as_deref()
                    .is_some_and(|t| t.replace('-', "").to_ascii_lowercase() == want)
        })
        .filter_map(|e| {
            e.payload["child_task_id"]
                .as_str()
                .map(|c| c.replace('-', ""))
        })
        .collect();
    let mut u = modbit_bench_agent_engineering::TrialUsage {
        tasks: vec![task_id.to_owned()],
        model_calls: economics.model_calls,
        input_tokens: economics.input_tokens,
        output_tokens: economics.output_tokens,
        cost_usd: economics.cost_usd,
        ..Default::default()
    };
    for child in children {
        let r = cli.call(&["task", "economics", "--task", &child], timeout);
        if r.code != 0 {
            return None;
        }
        let e = parse_economics(&r.stdout);
        u.model_calls += e.model_calls;
        u.input_tokens += e.input_tokens;
        u.output_tokens += e.output_tokens;
        u.cost_usd = match (u.cost_usd, e.cost_usd) {
            (Some(a), Some(b)) => Some(a + b),
            _ => None,
        };
        u.tasks.push(child);
    }
    let (calls, out) = modbit_bench_agent_engineering::axes::recorded_usage(events);
    u.recorded_model_calls = calls;
    u.recorded_output_tokens = out;
    Some(u)
}

fn base_host(endpoint: &str) -> String {
    let default = match endpoint {
        "anthropic" => "api.anthropic.com",
        _ => "api.openai.com",
    };
    env_nonempty(&format!(
        "MODBIT_{}_BASE_URL",
        endpoint.to_ascii_uppercase()
    ))
    .and_then(|u| {
        u.split("://")
            .nth(1)
            .map(|rest| rest.split('/').next().unwrap_or("").to_owned())
    })
    .unwrap_or_else(|| default.to_owned())
}

/// Prices from `MODBIT_<P>_MODELS` for the pinned model, when configured.
fn catalog_prices(endpoint: &str, model: &str) -> Option<(f64, f64)> {
    let spec = env_nonempty(&format!("MODBIT_{}_MODELS", endpoint.to_ascii_uppercase()))?;
    spec.split(',').map(str::trim).find_map(|entry| {
        let head = entry.split(';').next()?;
        let (m, prices) = head.split_once('=')?;
        if m.trim() != model {
            return None;
        }
        let (i, o) = prices.split_once('/')?;
        Some((i.trim().parse().ok()?, o.trim().parse().ok()?))
    })
}

fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Civil date from days since the epoch (proleptic Gregorian).
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let (h, m, s) = ((secs % 86_400) / 3600, (secs % 3600) / 60, secs % 60);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("merge") {
        std::process::exit(merge_main());
    }
    if std::env::args().nth(1).as_deref() == Some("compare") {
        std::process::exit(compare_main());
    }
    if std::env::args().nth(1).as_deref() == Some("memory-ranking") {
        std::process::exit(memory_ranking::main());
    }
    let args = parse_args();
    let (suite, task_list_digest) = Suite::load(&args.suite).unwrap_or_else(|e| {
        eprintln!("competence-baseline: {e}");
        std::process::exit(1)
    });
    let trials = args.trials.unwrap_or(suite.protocol.trials);
    let max_turns = args.max_turns.unwrap_or(suite.protocol.max_turns);
    let selected: Vec<&TaskSpec> = suite
        .tasks
        .iter()
        .filter(|t| args.tasks.is_empty() || args.tasks.iter().any(|f| f == &t.id))
        .collect();
    if selected.is_empty() {
        eprintln!("competence-baseline: no task matches {:?}", args.tasks);
        std::process::exit(1);
    }
    let gui = selected.iter().any(|t| t.gui.is_some());
    let mut bins = vec![&args.cli, &args.core];
    if gui {
        bins.push(&args.actuator);
    }
    for bin in bins {
        if !bin.is_file() {
            eprintln!("competence-baseline: binary not found: {}", bin.display());
            std::process::exit(1);
        }
    }
    std::fs::create_dir_all(&args.out).unwrap_or_else(|e| {
        eprintln!("competence-baseline: {}: {e}", args.out.display());
        std::process::exit(1)
    });
    let build_digest = {
        let core = std::fs::read(&args.core).unwrap_or_default();
        let cli = std::fs::read(&args.cli).unwrap_or_default();
        let mut parts = vec![
            sha256_hex(&core).into_bytes(),
            sha256_hex(&cli).into_bytes(),
        ];
        // PX-179: a GUI run's build includes the actuator it drove.
        if gui {
            parts.push(sha256_hex(&std::fs::read(&args.actuator).unwrap_or_default()).into_bytes());
        }
        sha256_hex(&parts.concat())
    };
    let environment = Environment {
        modbit_revision: cmd_output("git", &["rev-parse", "HEAD"]),
        build_digest,
        harness_version: HARNESS_VERSION.into(),
        toolchains: [
            ("rustc", cmd_output("rustc", &["--version"])),
            ("cargo", cmd_output("cargo", &["--version"])),
            ("node", cmd_output("node", &["--version"])),
            ("python3", cmd_output("python3", &["--version"])),
            ("git", cmd_output("git", &["--version"])),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect(),
        os: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
    };
    // IMP-EV-0244/0246 (EXPERIMENT): the known-good profile is the frozen
    // protocol; a given profile or the adaptive loop makes this a shadow
    // experiment, reported as such and never as a baseline.
    let mut known_good = HarnessProfile::known_good(&suite.protocol);
    known_good.max_turns = max_turns;
    let fixed: Option<HarnessProfile> = args.profile.as_ref().map(|path| {
        let p: HarnessProfile = std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_else(|| {
                eprintln!(
                    "competence-baseline: {} is not a harness profile",
                    path.display()
                );
                std::process::exit(1)
            });
        if let Err(e) = p.validate() {
            eprintln!("competence-baseline: profile refused: {e}");
            std::process::exit(1)
        }
        p
    });
    let configuration = if args.adaptive {
        format!("shadow:adaptive/{}", known_good.digest())
    } else {
        fixed
            .as_ref()
            .map_or_else(|| "direct".to_owned(), HarnessProfile::configuration)
    };
    let protocol = Protocol {
        trials_per_task: trials,
        max_turns,
        configuration: configuration.clone(),
        endpoint: args.endpoint.clone(),
        model: args.model.clone(),
        base_url_host: base_host(&args.endpoint),
        catalog_prices_usd_per_mtok: catalog_prices(&args.endpoint, &args.model),
        gold_patch_access: false,
        images: vec![],
        question_answer: suite.protocol.question_answer.clone(),
        approvals: suite.protocol.approvals.clone(),
    };
    eprintln!(
        "competence-baseline: suite {} v{} ({} tasks, digest {}) — {} trials x {} tasks, endpoint {} at {} model {}, max_turns {}",
        suite.id,
        suite.version,
        selected.len(),
        &task_list_digest[..12],
        trials,
        selected.len(),
        protocol.endpoint,
        protocol.base_url_host,
        protocol.model,
        max_turns
    );
    let mut outcomes = Vec::new();
    let mut attempts: Vec<serde_json::Value> = Vec::new();
    let work: Vec<(&TaskSpec, u32)> = selected
        .iter()
        .flat_map(|t| (1..=trials).map(move |n| (*t, n)))
        .collect();
    let line = |task: &TaskSpec, trial: u32, o: &TrialOutcome, secs: u64| {
        eprintln!(
            "competence-baseline: {} trial {}/{}: state={} core_verified={} acceptance={} integrity={} verified={} repairs={} interactions={} cost={:?} ({}s)",
            task.id,
            trial,
            trials,
            o.state,
            o.core_verified,
            o.acceptance_passed,
            o.test_integrity_ok,
            o.verified_success,
            o.counts.repair_attempts,
            o.interactions,
            o.economics.cost_usd,
            secs
        );
    };
    let fail = |task: &TaskSpec, trial: u32, e: &str| -> ! {
        eprintln!(
            "competence-baseline: {} trial {trial}: harness error: {e}",
            task.id
        );
        std::process::exit(1)
    };
    if args.adaptive || args.jobs <= 1 {
        for (task, trial) in &work {
            let started = Instant::now();
            let result = if args.adaptive {
                adaptive_trial(&args, &suite, task, *trial, &known_good, &mut attempts)
            } else {
                run_trial(
                    &args,
                    &suite,
                    &args.suite,
                    task,
                    *trial,
                    fixed.as_ref().unwrap_or(&known_good),
                    "",
                )
            };
            match result {
                Ok(r) => {
                    line(task, *trial, &r.outcome, started.elapsed().as_secs());
                    outcomes.push(r.outcome);
                }
                Err(e) => fail(task, *trial, &e),
            }
        }
    } else {
        // PX-184: independent trials at once — each has its own scratch
        // directory, profile and Core — and the bundle keeps task order.
        let next = std::sync::atomic::AtomicUsize::new(0);
        let done: std::sync::Mutex<Vec<Option<Result<TrialOutcome, String>>>> =
            std::sync::Mutex::new(work.iter().map(|_| None).collect());
        let profile = fixed.as_ref().unwrap_or(&known_good);
        std::thread::scope(|s| {
            for _ in 0..args.jobs.min(work.len()) {
                s.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let Some((task, trial)) = work.get(i) else {
                            break;
                        };
                        let started = Instant::now();
                        let r = run_trial(&args, &suite, &args.suite, task, *trial, profile, "")
                            .map(|r| r.outcome);
                        if let Ok(o) = &r {
                            line(task, *trial, o, started.elapsed().as_secs());
                        }
                        if let Ok(mut d) = done.lock() {
                            d[i] = Some(r);
                        }
                    }
                });
            }
        });
        let done = done.into_inner().unwrap_or_default();
        for ((task, trial), r) in work.iter().zip(done) {
            match r {
                Some(Ok(o)) => outcomes.push(o),
                Some(Err(e)) => fail(task, *trial, &e),
                None => fail(task, *trial, "the trial did not run"),
            }
        }
    }
    let bundle = Bundle {
        schema: modbit_bench_agent_engineering::bundle::SCHEMA.into(),
        suite_id: suite.id.clone(),
        suite_version: suite.version.clone(),
        task_list_digest,
        tasks: selected.iter().map(|t| t.id.clone()).collect(),
        protocol,
        environment,
        metrics: metrics(&outcomes),
        trials: outcomes,
        generated_at: now_rfc3339(),
    };
    if configuration != "direct" {
        // A shadow experiment: its own report, never a baseline.
        let report = serde_json::json!({
            "kind": "profile-experiment",
            "experiment": ["IMP-EV-0244", "IMP-EV-0246"],
            "hypothesis": "a task-conditioned, bounded-repaired profile verifies as often as the known-good one at lower cost",
            "configuration": configuration,
            "known_good": known_good,
            "known_good_digest": known_good.digest(),
            "profile": fixed,
            "attempts": attempts,
            "protocol": bundle.protocol,
            "environment": bundle.environment,
            "metrics": bundle.metrics,
            "trials": bundle.trials,
            "generated_at": bundle.generated_at,
        });
        let bytes = serde_json::to_vec_pretty(&report).unwrap_or_default();
        std::fs::write(args.out.join("experiment.json"), &bytes).expect("write experiment.json");
        println!(
            "experiment: {} ({configuration}; {} attempts) — a shadow run is never a baseline",
            args.out.join("experiment.json").display(),
            attempts.len()
        );
        return;
    }
    if let Err(e) = bundle.validate() {
        eprintln!("competence-baseline: bundle refused: {e}");
        std::process::exit(1);
    }
    let bytes = bundle.to_file_bytes();
    let digest = modbit_bench_agent_engineering::digest_of(&bytes);
    std::fs::write(args.out.join("baseline.json"), &bytes).expect("write baseline.json");
    std::fs::write(
        args.out.join("baseline.sha256"),
        format!("{digest}  baseline.json\n"),
    )
    .expect("write digest");
    let mut summary = render_summary(&bundle, &digest);
    // PX-184: a four-axis suite's report — per-axis scores and the cost per
    // thousand tasks from recorded usage — or the refusal that fails it.
    let mut refused = None;
    if let Some(axes) = &suite.protocol.axes {
        match modbit_bench_agent_engineering::report_axes(
            &bundle,
            &digest,
            axes.gate,
            axes.min_tasks_per_axis,
            &axes.axis_names(),
        ) {
            Ok(r) => {
                std::fs::write(
                    args.out.join("axes.json"),
                    serde_json::to_vec_pretty(&r).unwrap_or_default(),
                )
                .expect("write axes.json");
                summary.push_str(&modbit_bench_agent_engineering::axes::render(&r));
            }
            Err(e) => refused = Some(e),
        }
    }
    std::fs::write(args.out.join("summary.md"), &summary).expect("write summary");
    print!("{summary}");
    println!(
        "\nbundle: {} (sha256 {digest})",
        args.out.join("baseline.json").display()
    );
    if let Some(e) = refused {
        eprintln!("competence-baseline: four-axis report refused: {e}");
        std::process::exit(1);
    }
}

/// `compare --baseline <dir> --current <dir> [--out <file>]` (PX-184): the
/// re-run against the retained baseline, axis by axis. Each directory holds
/// a bundle and its `axes.json`; each report is checked against its bundle
/// (figures not derived from the recorded usage are refused). Writes
/// `comparison.json` (default: in the current directory) and exits 0 when
/// every axis passes its gate, 3 when one fails, 1 on a refusal.
fn compare_main() -> i32 {
    let argv: Vec<String> = std::env::args().skip(2).collect();
    let mut baseline = None;
    let mut current = None;
    let mut out = None;
    let mut i = 0;
    while i < argv.len() {
        let v = argv.get(i + 1).cloned();
        match (argv[i].as_str(), v) {
            ("--baseline", Some(v)) => baseline = Some(PathBuf::from(v)),
            ("--current", Some(v)) => current = Some(PathBuf::from(v)),
            ("--out", Some(v)) => out = Some(PathBuf::from(v)),
            _ => usage(),
        }
        i += 2;
    }
    let (Some(baseline), Some(current)) = (baseline, current) else {
        usage()
    };
    let load = |dir: &Path| -> Result<modbit_bench_agent_engineering::AxisReport, String> {
        let bytes = std::fs::read(dir.join("baseline.json"))
            .map_err(|e| format!("{}: {e}", dir.join("baseline.json").display()))?;
        let bundle: Bundle = serde_json::from_slice(&bytes)
            .map_err(|e| format!("{}: {e}", dir.join("baseline.json").display()))?;
        bundle
            .validate()
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        let digest = modbit_bench_agent_engineering::digest_of(&bytes);
        let report: modbit_bench_agent_engineering::AxisReport = serde_json::from_slice(
            &std::fs::read(dir.join("axes.json"))
                .map_err(|e| format!("{}: {e}", dir.join("axes.json").display()))?,
        )
        .map_err(|e| format!("{}: {e}", dir.join("axes.json").display()))?;
        report
            .verify_against(&bundle, &digest)
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(report)
    };
    let (b, c) = match (load(&baseline), load(&current)) {
        (Ok(b), Ok(c)) => (b, c),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("competence-baseline compare: {e}");
            return 1;
        }
    };
    let cmp = match modbit_bench_agent_engineering::compare(&b, &c) {
        Ok(cmp) => cmp,
        Err(e) => {
            eprintln!("competence-baseline compare: refused: {e}");
            return 1;
        }
    };
    let out = out.unwrap_or_else(|| current.join("comparison.json"));
    if let Err(e) = std::fs::write(&out, serde_json::to_vec_pretty(&cmp).unwrap_or_default()) {
        eprintln!("competence-baseline compare: {}: {e}", out.display());
        return 1;
    }
    print!(
        "{}",
        modbit_bench_agent_engineering::axes::render_comparison(&cmp)
    );
    if cmp.passed { 0 } else { 3 }
}

/// One trial the adaptive way (IMP-EV-0244/0246): the task-conditioned
/// variant first; a failing variant repaired at most twice from what the
/// trial showed; the third repair refused and the known-good fallback run.
/// Every attempt and the refusal are recorded; the trial's outcome is the
/// last attempt's.
fn adaptive_trial(
    args: &Args,
    suite: &Suite,
    task: &TaskSpec,
    trial: u32,
    known_good: &HarnessProfile,
    attempts: &mut Vec<serde_json::Value>,
) -> Result<TrialResult, String> {
    let mut profile = modbit_bench_agent_engineering::generate(task, known_good);
    for n in 0.. {
        let r = run_trial(
            args,
            suite,
            &args.suite,
            task,
            trial,
            &profile,
            &format!("-a{n}"),
        )?;
        let o = &r.outcome;
        attempts.push(serde_json::json!({
            "task": task.id, "trial": trial, "attempt": n,
            "profile": profile.id, "digest": profile.digest(), "repairs": profile.repairs,
            "known_good": profile.is_known_good(),
            "max_turns": profile.max_turns, "max_no_progress_turns": profile.max_no_progress_turns,
            "state": o.state, "verified": o.verified_success,
        }));
        if o.verified_success || profile.is_known_good() {
            return Ok(r);
        }
        let features = if o.counts.no_progress_escalations > 0 {
            vec!["boundary:no_progress".to_owned()]
        } else {
            vec!["budget:max_turns".to_owned()]
        };
        profile = match modbit_bench_agent_engineering::repair(&profile, &features) {
            Ok(p) => p,
            Err(e) => {
                attempts.push(serde_json::json!({
                    "task": task.id, "trial": trial, "attempt": n + 1,
                    "refused": e.to_string(), "fallback": known_good.id,
                }));
                eprintln!("competence-baseline: {} trial {trial}: {e}", task.id);
                known_good.clone()
            }
        };
    }
    unreachable!("the loop returns")
}

/// `merge --out <dir> <bundle dir>...`: one bundle from per-task bundles of
/// the same suite, protocol and Modbit revision. Trials are concatenated,
/// metrics recomputed, and the result validated like any bundle; a mismatch
/// in suite digest, protocol or revision is refused.
fn merge_main() -> i32 {
    let argv: Vec<String> = std::env::args().skip(2).collect();
    let mut out = PathBuf::from("competence-baseline");
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        if argv[i] == "--out" {
            i += 1;
            out = PathBuf::from(argv.get(i).cloned().unwrap_or_else(|| usage()));
        } else {
            dirs.push(PathBuf::from(&argv[i]));
        }
        i += 1;
    }
    if dirs.is_empty() {
        eprintln!("competence-baseline merge: no bundle directories given");
        return 1;
    }
    let mut merged: Option<Bundle> = None;
    let mut build_digests: Vec<String> = Vec::new();
    for dir in &dirs {
        let path = dir.join("baseline.json");
        let text = match std::fs::read(&path) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("competence-baseline merge: {}: {e}", path.display());
                return 1;
            }
        };
        let part: Bundle = match serde_json::from_slice(&text) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("competence-baseline merge: {}: {e}", path.display());
                return 1;
            }
        };
        // Per-trial artefacts travel with their part: the merged bundle keeps
        // each trial's event-log path under the part's directory name.
        let part_name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        match &mut merged {
            None => {
                let mut b = part;
                for t in &mut b.trials {
                    t.event_log.file = format!("{part_name}/{}", t.event_log.file);
                }
                build_digests.push(b.environment.build_digest.clone());
                merged = Some(b);
            }
            Some(b) => {
                let same = b.suite_id == part.suite_id
                    && b.suite_version == part.suite_version
                    && b.task_list_digest == part.task_list_digest
                    && b.environment.modbit_revision == part.environment.modbit_revision
                    && b.protocol.trials_per_task == part.protocol.trials_per_task
                    && b.protocol.max_turns == part.protocol.max_turns
                    && b.protocol.endpoint == part.protocol.endpoint
                    && b.protocol.model == part.protocol.model
                    && b.protocol.base_url_host == part.protocol.base_url_host
                    && b.protocol.gold_patch_access == part.protocol.gold_patch_access;
                if !same {
                    eprintln!(
                        "competence-baseline merge: {} was produced under a different suite, protocol or revision",
                        path.display()
                    );
                    return 1;
                }
                for task in &part.tasks {
                    if !b.tasks.contains(task) {
                        b.tasks.push(task.clone());
                    }
                }
                for mut t in part.trials {
                    t.event_log.file = format!("{part_name}/{}", t.event_log.file);
                    b.trials.push(t);
                }
                if !build_digests.contains(&part.environment.build_digest) {
                    build_digests.push(part.environment.build_digest.clone());
                }
            }
        }
    }
    let Some(mut bundle) = merged else { return 1 };
    bundle.trials.sort_by_key(|t| (t.task.clone(), t.trial));
    bundle.metrics = metrics(&bundle.trials);
    if build_digests.len() > 1 {
        // The jobs built the same revision on different runners; the bundle
        // names every binary digest that produced a trial rather than one.
        bundle.environment.build_digest = build_digests.join("+");
    }
    bundle.generated_at = now_rfc3339();
    if let Err(e) = bundle.validate() {
        eprintln!("competence-baseline merge: bundle refused: {e}");
        return 1;
    }
    if let Err(e) = std::fs::create_dir_all(&out) {
        eprintln!("competence-baseline merge: {}: {e}", out.display());
        return 1;
    }
    let bytes = bundle.to_file_bytes();
    let digest = modbit_bench_agent_engineering::digest_of(&bytes);
    std::fs::write(out.join("baseline.json"), &bytes).expect("write baseline.json");
    std::fs::write(
        out.join("baseline.sha256"),
        format!("{digest}  baseline.json\n"),
    )
    .expect("write digest");
    let summary = render_summary(&bundle, &digest);
    std::fs::write(out.join("summary.md"), &summary).expect("write summary");
    print!("{summary}");
    println!(
        "\nbundle: {} (sha256 {digest}) from {} part(s)",
        out.join("baseline.json").display(),
        dirs.len()
    );
    0
}

/// The human summary written beside the bundle.
fn render_summary(bundle: &Bundle, digest: &str) -> String {
    let m = &bundle.metrics;
    let mut summary = format!(
        "# Competence baseline — {} v{}\n\n- task list digest: `{}`\n- bundle digest: `{digest}`\n- protocol: {} trials/task, max_turns {}, {} `{}` at {} ({})\n- Modbit revision: `{}`; build digest `{}`; harness {}\n\n| metric | value | 95% interval |\n|---|---|---|\n| verified success | {}/{} = {:.3} | {:.3}–{:.3} |\n| first-pass success (zero RepairAttempts) | {}/{} = {:.3} | {:.3}–{:.3} |\n| first-candidate success (at most one repair attempt, no escalation) | {}/{} = {:.3} | {:.3}–{:.3} |\n| repair loops (attempts→trials) | {:?} | — |\n| equivalent-hypothesis escalations | {} ({:.2}/trial) | — |\n| no-progress escalations | {} ({:.2}/trial) | — |\n| wrong-effect attempts blocked | {} ({:.2}/trial) | — |\n| evidence coverage | {}/{} = {:.3} | {:.3}–{:.3} |\n| cost | total {:.4} USD; per verified success {:?} | — |\n| edits without retrieval record | {} | must be 0 |\n| files outside original plan / expansions / questions per trial | {:.2} / {:.2} / {:.2} | — |\n| regressions attributed | {} | — |\n| flaky quarantines | {} ({:.2}/trial) | — |\n| DI-3 violations | {} | — |\n\n| task | verified | first-pass | states |\n|---|---|---|---|\n",
        bundle.suite_id,
        bundle.suite_version,
        bundle.task_list_digest,
        bundle.protocol.trials_per_task,
        bundle.protocol.max_turns,
        bundle.protocol.endpoint,
        bundle.protocol.model,
        bundle.protocol.base_url_host,
        bundle.protocol.configuration,
        bundle.environment.modbit_revision,
        &bundle.environment.build_digest[..12],
        bundle.environment.harness_version,
        m.verified_success.successes,
        m.verified_success.n,
        m.verified_success.rate,
        m.verified_success.ci95.0,
        m.verified_success.ci95.1,
        m.first_pass_success.successes,
        m.first_pass_success.n,
        m.first_pass_success.rate,
        m.first_pass_success.ci95.0,
        m.first_pass_success.ci95.1,
        m.first_candidate_success.successes,
        m.first_candidate_success.n,
        m.first_candidate_success.rate,
        m.first_candidate_success.ci95.0,
        m.first_candidate_success.ci95.1,
        m.repair_loops,
        m.equivalent_hypothesis_escalations.0,
        m.equivalent_hypothesis_escalations.1,
        m.no_progress_escalations.0,
        m.no_progress_escalations.1,
        m.wrong_effect_attempts_blocked.0,
        m.wrong_effect_attempts_blocked.1,
        m.evidence_coverage.successes,
        m.evidence_coverage.n,
        m.evidence_coverage.rate,
        m.evidence_coverage.ci95.0,
        m.evidence_coverage.ci95.1,
        m.cost_and_time.total_cost_usd,
        m.cost_and_time.cost_per_verified_success_usd,
        m.retrieval_discipline_edits_without_record,
        m.scope_discipline.files_outside_original_plan_per_trial,
        m.scope_discipline.scope_expansions_per_trial,
        m.scope_discipline.scope_questions_per_trial,
        m.regression_attribution,
        m.flaky_check_rate.0,
        m.flaky_check_rate.1,
        m.test_integrity_violations,
    );
    for (task, tm) in &m.per_task {
        summary.push_str(&format!(
            "| {task} | {}/{} | {}/{} | {} |\n",
            tm.verified_success.successes,
            tm.verified_success.n,
            tm.first_pass_success.successes,
            tm.first_pass_success.n,
            tm.states.join(", ")
        ));
    }
    summary
}

#[cfg(all(test, unix))]
mod tests {
    use super::{Command, Duration, Instant, Stdio, output, spawn};

    /// PX-179: a child never holds the pipes of one started while it was being
    /// started. The long-lived child stands for a trial's `task run --wait`
    /// and the short one for its approver's first `approval list`: the short
    /// child's output ends when it exits, not when the long one does. (Where
    /// a pipe cannot be created close-on-exec in one step, unserialized
    /// `Command::spawn`s leak it in some of these rounds.)
    #[test]
    fn a_child_never_holds_the_pipes_of_one_started_at_the_same_moment() {
        fn spin_until(at: Instant) {
            while Instant::now() < at {
                std::hint::spin_loop();
            }
        }
        // By full path, as the harness starts the CLI: a name looked up on
        // PATH is started well after its pipes are made, and hardly overlaps.
        let bin = |name: &str| {
            ["/bin", "/usr/bin"]
                .iter()
                .map(|dir| std::path::Path::new(dir).join(name))
                .find(|p| p.is_file())
                .expect("sleep and true are installed")
        };
        let (sleep, true_) = (bin("sleep"), bin("true"));
        for round in 0..600u32 {
            // The two are started within a few tens of microseconds of each
            // other, the short one first or second: the approver's first call
            // and its trial's `task run`.
            let go = Instant::now() + Duration::from_millis(2);
            let apart = Duration::from_micros(u64::from(round % 3) * 10);
            let (long_at, short_at) = if round % 2 == 0 {
                (go, go + apart)
            } else {
                (go + apart, go)
            };
            let sleep = sleep.clone();
            let long = std::thread::spawn(move || {
                let mut c = Command::new(sleep);
                c.arg("600")
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                spin_until(long_at);
                spawn(&mut c).expect("sleep starts")
            });
            let true_ = true_.clone();
            let (done, short) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let mut c = Command::new(true_);
                spin_until(short_at);
                let _ = done.send(output(&mut c).map(|o| o.status.success()));
            });
            // The short child's output is read to its end, or given up on: a
            // pipe the long child holds stays open for as long as it lives.
            let ended = short.recv_timeout(Duration::from_secs(60));
            let mut long = long.join().expect("the long child's thread");
            let _ = long.kill();
            let _ = long.wait();
            assert_eq!(
                ended.map(Result::ok),
                Ok(Some(true)),
                "round {round}: the short child's output did not end while the long child lived"
            );
        }
    }
}
