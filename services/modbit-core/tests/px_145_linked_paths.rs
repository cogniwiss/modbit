//! QUAL-PX-145 (negative clause) on the real Core: text from outside the
//! workspace never reaches the model because a path inside it is a link.
//!
//! The actual `modbit-core` binary over its real socket, real git
//! repositories, the real verification stage and the real index; the model is
//! the scripted stand-in and every request body it receives is searched for a
//! value that exists only outside the workspace. The links are symbolic links
//! on Unix and directory junctions on Windows (which need no privilege).

mod px_common;

use px_common::*;
use serde_json::{Value, json};

const SECRET: &str = "OUTSIDE-THE-WORKSPACE-7f3a";
const INSIDE: &str = "INSIDE-THE-WORKSPACE-11c2";

/// `at` becomes a link to the directory `target`.
fn link_dir(target: &std::path::Path, at: &std::path::Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, at).unwrap();
    #[cfg(windows)]
    {
        let out = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(at)
            .arg(target)
            .output()
            .unwrap();
        assert!(out.status.success(), "mklink: {out:?}");
    }
    assert!(at.is_dir(), "the link resolves");
}

/// A directory beside the workspace holding the secret in two files.
fn outside() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    for f in ["notes.txt", "shared.md"] {
        std::fs::write(d.path().join(f), format!("first\n{SECRET} {f}\nthird\n")).unwrap();
    }
    d
}

fn calls(name: &str, args: Value) -> Value {
    json!({"calls": [{"name": name, "args": args}]})
}

/// The notices of the Core's own verification one request carries.
fn notices(body: &Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["role"] == "user")
        .filter_map(|m| m["content"].as_str())
        .filter(|t| t.starts_with("[modbit: automatic verification]"))
        .map(str::to_owned)
        .collect()
}

fn spawn(data: &std::path::Path, base: &str) -> CoreProcess {
    let env = model_env(base);
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    CoreProcess::spawn_with_env(data, &env)
}

/// No request the model received, and no event on the log, holds the secret.
fn assert_not_sent(seen: &Seen, events: &[Value]) {
    for (i, b) in seen.lock().unwrap().iter().enumerate() {
        let text = b.to_string();
        if let Some(at) = text.find(SECRET) {
            panic!(
                "request {i} carries text from outside the workspace: ...{}...",
                text[at.saturating_sub(200)..]
                    .chars()
                    .take(400)
                    .collect::<String>()
            );
        }
    }
    for e in events {
        assert!(!e.to_string().contains(SECRET), "{e}");
    }
}

/// A failing check names a file inside the workspace, a file behind a
/// directory that is a link out of it, and one behind a link to the project's
/// own `node_modules`. The notice quotes the first and neither of the others.
#[tokio::test]
async fn qual_px_145_a_notice_never_quotes_a_file_reached_through_a_linked_directory() {
    let out = outside();
    let (repo, root) = plain_repo(&[
        ("src/a.txt", "old\n"),
        (
            "report.sh",
            "echo 'src/linked/notes.txt:2:1: error'\necho 'src/deps/pkg/i.js:1:1: error'\necho 'src/a.txt:1:1: error'\nexit 1\n",
        ),
        (".gitignore", "node_modules/\nsrc/linked\nsrc/deps\n"),
        (
            ".modbit/verification.json",
            // `sh` by way of Git, which ships one on every platform.
            r#"{"commands":[{"id":"report","argv":["git","-c","alias.report=!sh report.sh","report"]}]}"#,
        ),
    ]);
    std::fs::create_dir_all(repo.path().join("node_modules/pkg")).unwrap();
    std::fs::write(
        repo.path().join("node_modules/pkg/i.js"),
        format!("{SECRET}\n"),
    )
    .unwrap();
    link_dir(out.path(), &repo.path().join("src/linked"));
    link_dir(
        &repo.path().join("node_modules"),
        &repo.path().join("src/deps"),
    );

    let (base, seen) = scripted_model_fn(std::sync::Arc::new(|body, results| {
        if !notices(body).is_empty() {
            return json!({"text": "I have read what the Core found."});
        }
        match results {
            0 => calls(
                "plan.update",
                json!({"outcome": "x", "expected_files": ["src/a.txt"], "verification": ["report"]}),
            ),
            1 => calls("fs.read", json!({"path": "src/a.txt"})),
            2 => calls(
                "change.apply",
                json!({"path": "src/a.txt", "op": "replace", "content": format!("{INSIDE}\n")}),
            ),
            _ => json!({"text": "waiting for the Core"}),
        }
    }))
    .await;
    let data = tempfile::tempdir().unwrap();
    let core = spawn(data.path(), &base);
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x21).await;
    let t = create_task(&mut c, &session, g, &root, 0x22, "local_trusted", "x").await;
    start_task(&mut c, &t, g, 0x23, "gpt-5-mini").await;
    wait_task(&mut c, &t, 120).await;
    let events = replay(&core, &session).await;
    let delivered: Vec<&Value> = events
        .iter()
        .filter(|e| e["event_type"] == "AutoVerificationDelivered")
        .collect();
    assert!(!delivered.is_empty(), "the Core verified the edit");
    let told: Vec<String> = seen.lock().unwrap().iter().flat_map(notices).collect();
    let first = told.first().expect("the model read the notice");
    // The control: the file that is really in the workspace is quoted, and
    // the check really named the linked ones.
    assert!(
        first.contains("--- src/a.txt (line 1) ---") && first.contains(INSIDE),
        "{first}"
    );
    assert!(first.contains("src/linked/notes.txt:2:1"), "{first}");
    assert_not_sent(&seen, &events);
}
