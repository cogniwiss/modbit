//! QUAL-PX-145 (negative clause) on the real Core: text from outside the
//! workspace never reaches the model because a path inside it is a link.
//!
//! The actual `modbit-core` binary over its real socket, real git
//! repositories, the real verification stage and the real index; the model is
//! the scripted stand-in and every request body it receives is searched for a
//! value that exists only outside the workspace. The links are symbolic links
//! on Unix and directory junctions on Windows (which need no privilege).

mod px_common;

use modbit_protocol::v1::TrustRepository;
use prost::Message;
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
            // `mklink` reads a `/` in a path as a switch.
            .args([at, target].map(|p| p.to_string_lossy().replace('/', "\\")))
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

/// The workspace index and what is read through it: a tracked name that is a
/// link out of the workspace, and a tracked directory later replaced by one.
/// Neither reaches the model by a search, a retrieval or a pack, while a link
/// to a file of the workspace is still found.
#[tokio::test]
async fn qual_px_145_search_and_retrieval_never_return_a_file_outside_the_workspace() {
    let out = outside();
    let (repo, root) = plain_repo(&[
        ("a.txt", &format!("{INSIDE} alpha\n")),
        ("docs/notes.txt", "first\nnothing to see\nthird\n"),
    ]);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            out.path().join("shared.md"),
            repo.path().join("linked-file.md"),
        )
        .unwrap();
        std::os::unix::fs::symlink("a.txt", repo.path().join("alias.txt")).unwrap();
    }
    // Git still lists `docs/notes.txt`; the path now leads outside.
    std::fs::remove_dir_all(repo.path().join("docs")).unwrap();
    link_dir(out.path(), &repo.path().join("docs"));

    // The query does not carry the value itself, or every request would.
    let half = "OUTSIDE-THE-WORK";
    let (base, seen) = scripted_model_fn(std::sync::Arc::new(move |_, results| match results {
        0 => calls("search.exact", json!({"query": half})),
        1 => calls("search.regex", json!({"query": "WORKSPACE-[0-9a-f]+"})),
        2 => calls("search.lexical", json!({"query": half})),
        3 => calls("search.retrieve", json!({"query": half})),
        4 => calls("context.pack", json!({"query": half})),
        _ => json!({"text": "done"}),
    }))
    .await;
    let data = tempfile::tempdir().unwrap();
    let core = spawn(data.path(), &base);
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x31).await;
    let t = create_task(&mut c, &session, g, &root, 0x32, "local_trusted", "x").await;
    start_task(&mut c, &t, g, 0x33, "gpt-5-mini").await;
    wait_task(&mut c, &t, 120).await;
    let events = replay(&core, &session).await;
    let last = seen.lock().unwrap().last().cloned().unwrap();
    let results: Vec<&str> = last["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .filter_map(|m| m["content"].as_str())
        .collect();
    assert_eq!(results.len(), 5, "{results:#?}");
    // The control: the regex did find what is in the workspace.
    assert!(results[1].contains("a.txt") && results[1].contains(INSIDE));
    #[cfg(unix)]
    assert!(
        results[1].contains("alias.txt"),
        "a link inside is still read"
    );
    assert_not_sent(&seen, &events);
}

/// The repository's own rules: a rule file that is a link out of the
/// repository is not put in front of the model, and one whose directory is a
/// link is not either; a rule file of the repository is.
#[tokio::test]
async fn qual_px_145_a_repository_rule_that_links_out_of_the_repository_is_not_loaded() {
    for whole_directory in [true, false] {
        if !whole_directory && cfg!(windows) {
            continue; // a file link needs a privilege there
        }
        let out = outside();
        let (repo, root) = plain_repo(&[("a.txt", "alpha\n")]);
        let rules = repo.path().join(".modbit/rules");
        if whole_directory {
            link_dir(out.path(), &rules);
        } else {
            std::fs::create_dir_all(&rules).unwrap();
            std::fs::write(rules.join("own.md"), format!("{INSIDE}\n")).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(out.path().join("shared.md"), rules.join("shared.md"))
                .unwrap();
        }
        let (base, seen) = scripted_model(vec![json!({"text": "done"})], vec![]).await;
        let data = tempfile::tempdir().unwrap();
        let core = spawn(data.path(), &base);
        let mut c = core.client().await;
        let (session, g) = session_with_lease(&mut c, 0x41).await;
        c.command(envelope_fenced(
            rand_id(),
            "TrustRepository",
            TrustRepository {
                session_id: Some(session.clone()),
                workspace_root: root.clone(),
                scope: "repository".into(),
            }
            .encode_to_vec(),
            g,
        ))
        .await
        .unwrap();
        let t = create_task(&mut c, &session, g, &root, 0x42, "local_trusted", "x").await;
        start_task(&mut c, &t, g, 0x43, "gpt-5-mini").await;
        wait_task(&mut c, &t, 120).await;
        let events = replay(&core, &session).await;
        assert!(!seen.lock().unwrap().is_empty());
        if !whole_directory {
            assert!(
                seen.lock().unwrap()[0].to_string().contains(INSIDE),
                "the control: the repository's rules are loaded"
            );
        }
        assert_not_sent(&seen, &events);
    }
}
