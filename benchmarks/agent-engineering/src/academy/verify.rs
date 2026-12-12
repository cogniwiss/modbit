//! Running a task's hidden tests on its own trees: real files, real
//! processes. A task whose hidden tests pass before any change, whose
//! reference change does not satisfy them, or whose reference change breaks
//! an invariant is refused.

// PX-168 lint policy: this file spawns the Python processes that run a task's
// tests and commands (bounded by COMMAND_LIMIT) and the kill of a process
// tree that outlives it; new spawns need review.
#![allow(clippy::disallowed_methods)]
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use super::{Invariant, Refused, Task, Tree};

/// The Python interpreter: `MODBIT_ACADEMY_PYTHON`, else `python3`, else `python`.
pub fn python() -> Result<String, Refused> {
    let named = std::env::var("MODBIT_ACADEMY_PYTHON").ok();
    for candidate in named
        .iter()
        .map(String::as_str)
        .chain(["python3", "python"])
    {
        let ok = Command::new(candidate)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            return Ok(candidate.to_owned());
        }
    }
    Err(Refused::Process(
        "no Python interpreter was found".to_owned(),
    ))
}

/// Write `tree` under `dir`.
pub fn materialize(tree: &Tree, dir: &Path) -> Result<(), Refused> {
    for (path, text) in tree {
        if !super::is_plain_path(path) {
            return Err(Refused::Generator(format!(
                "{path} is not a plain relative path"
            )));
        }
        let file = dir.join(path);
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent).map_err(|e| Refused::Unreadable(e.to_string()))?;
        }
        fs::write(&file, text).map_err(|e| Refused::Unreadable(format!("{path}: {e}")))?;
    }
    Ok(())
}

/// The longest one command of a task may run. A hidden suite finishes in
/// seconds; a command still running at this limit is stopped with every
/// process it started and refused, so a task that hangs on one interpreter
/// fails its verification in minutes instead of holding a CI runner until the
/// job's own timeout (2026-12-12: 110 minutes on macOS, 150 on Windows).
pub const COMMAND_LIMIT: Duration = Duration::from_secs(180);

/// Run `argv` in `dir` with `python` for the word `python`. The exit code
/// (`-1` when a signal ended it) and the combined output. Bounded by
/// [`COMMAND_LIMIT`].
pub fn run(python: &str, argv: &[String], dir: &Path) -> Result<(i32, String), Refused> {
    run_within(python, argv, dir, COMMAND_LIMIT)
}

/// [`run`] with its own limit. A command that has not finished, and closed
/// its output, within `limit` is killed with its whole process tree and
/// refused: its process group on Unix; on Windows `taskkill /T`, which walks
/// the tree from the command and so misses a process the command left behind
/// after it exited (the refusal still comes at the limit).
pub fn run_within(
    python: &str,
    argv: &[String],
    dir: &Path,
    limit: Duration,
) -> Result<(i32, String), Refused> {
    let (program, rest) = argv
        .split_first()
        .ok_or_else(|| Refused::Process("an empty command".to_owned()))?;
    let word = |w: &String| {
        if w == "python" {
            python.to_owned()
        } else {
            w.clone()
        }
    };
    let mut command = Command::new(word(program));
    command
        .args(rest.iter().map(word))
        .current_dir(dir)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env_remove("PYTHONPATH")
        .env_remove("PYTHONSTARTUP")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Its own process group, so a timeout reaches every process it started.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let deadline = Instant::now() + limit;
    let mut child = command
        .spawn()
        .map_err(|e| Refused::Process(format!("{program}: {e}")))?;

    // Both pipes are drained on their own threads (a full pipe would stall
    // the child); each sends its bytes once it reaches end of file, which a
    // process the command left running can postpone, so that wait is bounded
    // by the same deadline.
    let (sent, received) = mpsc::channel();
    for (index, pipe) in [
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .enumerate()
    {
        let sent = sent.clone();
        // Both were requested as pipes; a missing one has nothing to read.
        let Some(mut pipe) = pipe else {
            let _ = sent.send((index, Vec::new()));
            continue;
        };
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            let _ = sent.send((index, bytes));
        });
    }
    drop(sent);

    let stopped = |child: &mut Child| {
        kill_tree(child);
        Refused::Process(format!(
            "`{}` did not finish within {} s; it was stopped with every process it started",
            argv.join(" "),
            limit.as_secs()
        ))
    };
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => return Err(stopped(&mut child)),
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                kill_tree(&mut child);
                return Err(Refused::Process(format!("{program}: {e}")));
            }
        }
    };
    let mut output = [Vec::new(), Vec::new()];
    for _ in 0..2 {
        let left = deadline.saturating_duration_since(Instant::now());
        match received.recv_timeout(left) {
            Ok((index, bytes)) => output[index] = bytes,
            Err(_) => return Err(stopped(&mut child)),
        }
    }
    let mut text = String::from_utf8_lossy(&output[0]).into_owned();
    text.push_str(&String::from_utf8_lossy(&output[1]));
    Ok((status.code().unwrap_or(-1), text))
}

/// Kill `child` and every process it started, then reap it.
fn kill_tree(child: &mut Child) {
    let pid = child.id().to_string();
    #[cfg(unix)]
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    #[cfg(windows)]
    let _ = Command::new("taskkill")
        .args(["/T", "/F", "/PID", &pid])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
    let _ = child.wait();
}

/// Whether `invariants` hold of the repository at `dir`, whose base was `base`.
pub fn invariant_broken(
    invariants: &[Invariant],
    base: &Tree,
    dir: &Path,
    python: &str,
) -> Result<Option<String>, Refused> {
    for invariant in invariants {
        match invariant {
            Invariant::Unchanged { path } => {
                let now = fs::read(dir.join(path)).ok();
                if now.as_deref() != base.get(path).map(String::as_bytes) {
                    return Ok(Some(format!("{path} changed")));
                }
            }
            Invariant::CommandPasses { argv } => {
                let (code, output) = run(python, argv, dir)?;
                if code != 0 {
                    return Ok(Some(format!(
                        "`{}` exited {code}: {}",
                        argv.join(" "),
                        tail(&output)
                    )));
                }
            }
        }
    }
    Ok(None)
}

fn tail(output: &str) -> String {
    let lines: Vec<&str> = output.lines().collect();
    lines[lines.len().saturating_sub(12)..].join("\n")
}

/// The exit codes of the hidden tests before and after the reference change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Verdict {
    /// Exit code of the hidden tests on the base tree.
    pub hidden_before: i32,
    /// Exit code of the hidden tests after the reference change.
    pub hidden_after: i32,
}

/// Prove a synthetic task under `work` (an empty directory): its hidden
/// tests fail on its base tree and pass after its reference change, and the
/// reference change keeps every invariant.
pub fn verify_task(task: &Task, python: &str, work: &Path) -> Result<Verdict, Refused> {
    if task.reference.is_empty() {
        return Err(Refused::SolvableWithoutChange {
            task: task.id.clone(),
        });
    }
    if let Some(clash) = task.hidden.keys().find(|p| task.base.contains_key(*p)) {
        return Err(Refused::Generator(format!(
            "{}: hidden file {clash} is also in the workspace",
            task.id
        )));
    }
    let before = work.join("before");
    materialize(&task.base, &before)?;
    materialize(&task.hidden, &before)?;
    let (hidden_before, _) = run(python, &task.hidden_argv, &before)?;
    if hidden_before == 0 {
        return Err(Refused::SolvableWithoutChange {
            task: task.id.clone(),
        });
    }

    let after = work.join("after");
    materialize(&task.base, &after)?;
    materialize(&task.reference.write, &after)?;
    for path in &task.reference.remove {
        fs::remove_file(after.join(path))
            .map_err(|e| Refused::Unreadable(format!("{path}: {e}")))?;
    }
    if let Some(invariant) = invariant_broken(&task.invariants, &task.base, &after, python)? {
        return Err(Refused::InvariantBroken {
            task: task.id.clone(),
            invariant,
        });
    }
    materialize(&task.hidden, &after)?;
    let (hidden_after, output) = run(python, &task.hidden_argv, &after)?;
    if hidden_after != 0 {
        return Err(Refused::ReferenceFails {
            task: task.id.clone(),
            output: tail(&output),
        });
    }
    Ok(Verdict {
        hidden_before,
        hidden_after,
    })
}
