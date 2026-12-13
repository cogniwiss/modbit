//! Running a task's hidden tests on its own trees: real files, real
//! processes. A task whose hidden tests pass before any change, whose
//! reference change does not satisfy them, or whose reference change breaks
//! an invariant is refused.

// PX-168 lint policy: this file runs a task's hidden tests; new spawns need review.
#![allow(clippy::disallowed_methods)]

use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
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

/// How long one command of a task may run. Each takes a second or so; one that
/// is still running after this is refused, so that it cannot hang a run.
pub const COMMAND_LIMIT: Duration = Duration::from_secs(300);

/// Run `argv` in `dir` with `python` for the word `python`. The exit code
/// (`-1` when a signal ended it) and the combined output. Refused when it is
/// still running after [`COMMAND_LIMIT`].
pub fn run(python: &str, argv: &[String], dir: &Path) -> Result<(i32, String), Refused> {
    run_within(python, argv, dir, COMMAND_LIMIT)
}

/// [`run`], with a limit of its own.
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
    let failed = |e: std::io::Error| Refused::Process(format!("{program}: {e}"));
    // To a file beside the tree, not a pipe: a grandchild that outlives the
    // command would hold a pipe open and block the reader past the limit.
    let log = dir.with_extension("out");
    let sink = fs::File::create(&log).map_err(failed)?;
    let mut command = Command::new(word(program));
    command
        .args(rest.iter().map(word))
        .current_dir(dir)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env_remove("PYTHONPATH")
        .env_remove("PYTHONSTARTUP")
        .stdin(Stdio::null())
        .stdout(sink.try_clone().map_err(failed)?)
        .stderr(sink);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn().map_err(failed)?;
    let deadline = Instant::now() + limit;
    let status = loop {
        if let Some(status) = child.try_wait().map_err(failed)? {
            break status;
        }
        if Instant::now() >= deadline {
            kill_tree(&mut child);
            return Err(Refused::Process(format!(
                "`{}` was still running after {} s",
                argv.join(" "),
                limit.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let text = String::from_utf8_lossy(&fs::read(&log).map_err(failed)?).into_owned();
    Ok((status.code().unwrap_or(-1), text))
}

/// End a command and what it started.
fn kill_tree(child: &mut Child) {
    let id = child.id().to_string();
    let mut command = if cfg!(windows) {
        let mut c = Command::new("taskkill");
        c.args(["/T", "/F", "/PID", &id]);
        c
    } else {
        // The command leads its own process group.
        let mut c = Command::new("kill");
        c.args(["-KILL", "--", &format!("-{id}")]);
        c
    };
    let _ = command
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
