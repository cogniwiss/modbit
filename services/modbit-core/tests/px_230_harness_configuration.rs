//! PX-230 (QUAL-PX-230) on the real Core: the harness configuration.
//!
//! Every request a scripted provider received from the build before the
//! change is committed twice: as parsed values in
//! `fixtures/px_230/baseline.json`, and as the text of each request body on
//! the wire in `fixtures/px_230/baseline_raw.json`. Under the default
//! configuration the Core must send the same bytes, request for request.
//!
//! Real: the `modbit-core` binary and its socket, the SQLite store, real Git
//! repositories, the repository's real verification commands. Stand-in: the
//! model, a scripted OpenAI-compatible server.
//!
//! What differs between two runs of one build — ids, clocks, the directory
//! the repository was made in and the hashes over them — is replaced by a
//! placeholder that keeps its identity inside the run (`<uuid-2>` is the same
//! id in every request). Nothing else is normalised.
//!
//! The recordings carry the tool list of macOS and Linux. Windows offers
//! another one, so there the comparison with the build before is ignored and
//! the other tests compare with a run of this build's built-in configuration.

mod px_common;

use std::collections::BTreeMap;

use modbit_protocol::client::Client;
use modbit_protocol::v1::{
    Id, MemoryPromoted, MemoryProposed, PromoteMemory, ProposeMemory, RepositoryTrusted,
    RespondToQuestion, SkillTrustResult, StartTask, TaskRunStarted, TrustRepository, TrustSkill,
};
use prost::Message;
use px_common::*;
use serde_json::{Value, json};

const BASELINE: &str = include_str!("fixtures/px_230/baseline.json");
const BASELINE_RAW: &str = include_str!("fixtures/px_230/baseline_raw.json");
const MODEL: &str = "gpt-5-mini";

/// One scenario: a name, what the Core's environment adds, the repository,
/// and the tasks (goal, script) run one after the other on one Core.
struct Scenario {
    name: &'static str,
    env: Vec<(&'static str, &'static str)>,
    files: Vec<(&'static str, String)>,
    tasks: Vec<(&'static str, Vec<Value>)>,
    /// Skills in the operator's profile, trusted by the person: name and
    /// description.
    skills: Vec<(String, String)>,
    model: &'static str,
    /// What the provider says it counted, of every request.
    counted: u64,
}

impl Default for Scenario {
    fn default() -> Self {
        Self {
            name: "",
            env: vec![],
            files: vec![],
            tasks: vec![],
            skills: vec![],
            model: MODEL,
            counted: 1_000,
        }
    }
}

fn calls(name: &str, args: Value) -> Value {
    json!({"calls": [{"name": name, "args": args}]})
}

fn done() -> Value {
    calls(
        "task.complete",
        json!({"summary": "done", "self_review": {"findings": []}}),
    )
}

fn scenarios() -> Vec<Scenario> {
    let lib = "pub fn parse(s: &str) -> usize {\n    s.len()\n}\n";
    let wide: String = (0..120)
        .map(|i| format!("pub fn part_{i}() -> u32 {{ {i} }}\n"))
        .collect();
    let edit = |content: &str| {
        calls(
            "change.apply",
            json!({"path": "src/lib.rs", "op": "replace", "content": content}),
        )
    };
    let read = || calls("fs.read", json!({"path": "src/lib.rs"}));
    let plan = || {
        calls(
            "plan.update",
            json!({"outcome": "the parser counts", "expected_files": ["src/lib.rs"],
                   "steps": [{"id": "edit", "title": "edit the parser", "status": "ACTIVE"}]}),
        )
    };
    let repo = || {
        vec![
            (
                "AGENTS.md",
                "# Conventions\nKeep functions short.\n".to_owned(),
            ),
            (
                ".modbit/rules/style.md",
                "---\nid: style\n---\nUse four spaces.\n".to_owned(),
            ),
            ("src/lib.rs", lib.to_owned()),
        ]
    };
    vec![
        // Rules, repository instructions, retrieval, memory, an edit, a
        // delegation offer, and a second task that reads the memory.
        Scenario {
            name: "coding",
            env: vec![],
            files: repo(),
            tasks: vec![
                (
                    "Make `parse` in src/lib.rs count characters",
                    vec![
                        calls(
                            "memory.propose",
                            json!({"record_type": "fact", "topic": "parser entry point",
                                   "content": "the parser entry point is parse in src/lib.rs",
                                   "source": "user_stated", "scope": "repository", "confidence": 0.7}),
                        ),
                        plan(),
                        read(),
                        edit("pub fn parse(s: &str) -> usize {\n    s.chars().count()\n}\n"),
                        done(),
                    ],
                ),
                (
                    "Explain the parser entry point",
                    vec![
                        calls(
                            "plan.update",
                            json!({"outcome": "explained", "expected_files": []}),
                        ),
                        calls("memory.query", json!({})),
                        calls("tool.search", json!({"query": "memory"})),
                        done(),
                    ],
                ),
            ],
            ..Scenario::default()
        },
        // A check that fails after the first edit: the repair loop.
        Scenario {
            name: "repair",
            env: vec![],
            files: {
                let mut f = repo();
                f.push((
                    ".modbit/verification.json",
                    "{\"commands\": [{\"id\": \"count\", \"argv\": [\"grep\", \"-q\", \"count()\", \"src/lib.rs\"]}]}".to_owned(),
                ));
                f[2].1 = "pub fn parse(s: &str) -> usize {\n    s.chars().count()\n}\n".to_owned();
                f
            },
            tasks: vec![(
                "Simplify the parser",
                vec![
                    plan(),
                    read(),
                    edit(lib),
                    calls(
                        "repair.attempt",
                        json!({"check_id": "configured_command:grep -q count() src/lib.rs", "hypothesis": "the check needs the character count", "intended_fix": "count characters"}),
                    ),
                    read(),
                    edit("pub fn parse(s: &str) -> usize {\n    s.chars().count()\n}\n"),
                    done(),
                ],
            )],
            ..Scenario::default()
        },
        // The program-only tool surface.
        Scenario {
            name: "exec_only",
            env: vec![("MODBIT_TOOL_PROJECTION", "exec_only")],
            files: repo(),
            tasks: vec![("Read the parser", vec![plan(), done()])],
            ..Scenario::default()
        },
        // A transcript that passes the compaction budget, far enough that the
        // boundary itself compacts and no worker's timing decides when.
        Scenario {
            name: "compaction",
            env: vec![("MODBIT_COMPACTION_TOKEN_BUDGET", "200")],
            files: {
                let mut f = repo();
                f.push(("src/wide.rs", wide));
                f
            },
            tasks: vec![(
                "Read the wide module",
                vec![
                    plan(),
                    calls("fs.read", json!({"path": "src/wide.rs"})),
                    read(),
                    calls("fs.list", json!({"path": "src"})),
                    calls("fs.read", json!({"path": "AGENTS.md"})),
                    calls("search.exact", json!({"query": "part_7"})),
                    calls("fs.stat", json!({"path": "src/lib.rs"})),
                    done(),
                ],
            )],
            ..Scenario::default()
        },
    ]
}

/// What one scenario's Core sent and recorded.
struct Run {
    requests: Vec<Value>,
    /// The bodies as they were on the wire, ids and clocks replaced.
    raw: Vec<String>,
    events: Vec<Value>,
    dir: tempfile::TempDir,
}

async fn run(s: &Scenario, extra: &[(&str, &str)]) -> Run {
    let counted = s.counted;
    let scripts: Vec<(String, Vec<Value>)> = s
        .tasks
        .iter()
        .map(|(g, script)| (format!("Task goal: {g}"), script.clone()))
        .collect();
    let (base, seen, raw) = scripted_model_raw(
        std::sync::Arc::new(move |body, _| {
            let text = body["messages"].to_string();
            let step = body["messages"]
                .as_array()
                .map_or(0, |m| m.iter().filter(|x| x["role"] == "tool").count());
            // A compacted transcript holds fewer results than the run made; the
            // call ids count the calls.
            let last = body["messages"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m["tool_call_id"].as_str())
                .filter_map(|id| id.split('_').nth(1)?.parse::<usize>().ok())
                .max()
                .map_or(step, |n| n + 1);
            let script = scripts
                .iter()
                .find(|(needle, _)| text.contains(needle.as_str()))
                .map(|(_, s)| s);
            let mut reply = script
                .and_then(|s| s.get(last))
                .cloned()
                .unwrap_or_else(|| json!({"text": "I have nothing further to do."}));
            // The id carries the step, so a compacted run keeps its place.
            if let Some(calls) = reply["calls"].as_array_mut() {
                for c in calls {
                    c["id"] = json!(format!("call_{last}_0"));
                }
            }
            reply
        }),
        // The state names the provider's own count of the last request; a count
        // of bytes would carry the length of this run's paths and clocks.
        Some(std::sync::Arc::new(move |_| counted)),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let files: Vec<(&str, &str)> = s.files.iter().map(|(p, c)| (*p, c.as_str())).collect();
    let (_repo, root) = plain_repo(&files);
    let mut env = model_env(&base);
    env.extend(
        s.env
            .iter()
            .chain(extra)
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
    );
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let core = CoreProcess::spawn_with_env(dir.path(), &env);
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 1).await;
    trust(&mut c, &session, g, &root).await;
    for (name, description) in &s.skills {
        let d = dir.path().join("skills").join(name);
        std::fs::create_dir_all(&d).unwrap();
        let text = format!(
            "---\nname: {name}\nversion: 1.0.0\ndescription: {description}\n---\nThe body of {name}.\n"
        );
        std::fs::write(d.join("SKILL.md"), text).unwrap();
        let content_hash = modbit_skills::load_package(&d).unwrap().content_hash;
        let trusted = TrustSkill {
            name: name.clone(),
            content_hash,
            task_id: None,
        };
        let env = envelope(rand_id(), "TrustSkill", trusted.encode_to_vec());
        let _: SkillTrustResult = Client::result(&c.command(env).await.unwrap()).unwrap();
    }
    for (i, (goal, _)) in s.tasks.iter().enumerate() {
        let n = 10 + 2 * u8::try_from(i).unwrap();
        let task = create_task(&mut c, &session, g, &root, n, "local_trusted", goal).await;
        // A person's own note, in the prompt of every task after the first;
        // longer than one entry's budget, so it is clipped.
        if i == 1 {
            remember(&mut c, &task, g).await;
        }
        start_task(&mut c, &task, g, n + 1, s.model).await;
        let st = wait_task(&mut c, &task, 120).await;
        assert!(!st.loop_alive, "{} / {goal}: still running", s.name);
    }
    let events = replay(&core, &session).await;
    for e in &events {
        // The long transcript is about when one starts, not what it leaves.
        if e["event_type"] == "CompactionStarted" && s.name != "long" {
            let mode = &e["payload"]["payload"]["mode"];
            assert_eq!(
                mode, "SYNC_FALLBACK",
                "{}: a worker's timing decides",
                s.name
            );
        }
    }
    let mut names = Names::default();
    // Windows may name the temporary directory by its short form, and the
    // Core by the long one.
    let data = if cfg!(windows) {
        let long = dir.path().canonicalize().unwrap();
        long.to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_owned()
    } else {
        dir.path().to_string_lossy().into_owned()
    };
    let requests = seen
        .lock()
        .unwrap()
        .iter()
        .map(|b| normalise(b, &root, &data, &mut names))
        .collect();
    let mut names = Names::default();
    let raw = raw
        .lock()
        .unwrap()
        .iter()
        .map(|b| normalise_text(b, &root, &data, &mut names))
        .collect();
    Run {
        requests,
        raw,
        events,
        dir,
    }
}

async fn trust(c: &mut Client, session: &Id, g: Option<u64>, root: &str) {
    let ack = c
        .command(envelope_fenced(
            rand_id(),
            "TrustRepository",
            TrustRepository {
                session_id: Some(session.clone()),
                workspace_root: root.into(),
                scope: "repository".into(),
            }
            .encode_to_vec(),
            g,
        ))
        .await
        .unwrap();
    let _: RepositoryTrusted = Client::result(&ack).unwrap();
}

async fn remember(c: &mut Client, task: &Id, g: Option<u64>) {
    let note = "The parser entry point is parse in src/lib.rs; it returns the length. ".repeat(12);
    let ack = c
        .command(envelope_fenced(
            rand_id(),
            "ProposeMemory",
            ProposeMemory {
                task_id: Some(task.clone()),
                scope: "user".into(),
                record_type: "convention".into(),
                topic: "parser entry point".into(),
                content: note,
                confidence: 0.9,
                ..Default::default()
            }
            .encode_to_vec(),
            g,
        ))
        .await
        .unwrap();
    let m: MemoryProposed = Client::result(&ack).unwrap();
    let ack = c
        .command(envelope_fenced(
            rand_id(),
            "PromoteMemory",
            PromoteMemory {
                task_id: Some(task.clone()),
                memory_id: m.memory_id,
            }
            .encode_to_vec(),
            g,
        ))
        .await
        .unwrap();
    let m: MemoryPromoted = Client::result(&ack).unwrap();
    assert_eq!(m.outcome, "curated", "{m:?}");
}

/// The placeholder each id of one run stands under, in all its requests.
#[derive(Default)]
struct Names {
    ids: BTreeMap<(&'static str, String), usize>,
    counts: BTreeMap<&'static str, usize>,
}

/// Replace what differs between two runs of one build.
fn normalise(body: &Value, root: &str, data: &str, names: &mut Names) -> Value {
    serde_json::from_str(&normalise_text(&body.to_string(), root, data, names)).unwrap()
}

/// [`normalise`] on the text of a body, which keeps everything else of it:
/// the order of keys, the form of numbers and strings, white space.
fn normalise_text(body: &str, root: &str, data: &str, names: &mut Names) -> String {
    let Names { ids, counts } = names;
    let mut text = body.to_owned();
    for (path, name) in [(root, "<root>"), (data, "<data>")] {
        // As JSON holds it (once, and once more inside a string of JSON),
        // and with the separators a tool shows; one form outside Windows.
        let once = path.replace('\\', "\\\\");
        let twice = once.replace('\\', "\\\\");
        let slashes = path.replace('\\', "/");
        for form in [twice.as_str(), &once, &slashes] {
            text = text.replace(form, name);
        }
    }
    // Longest identifiers first; each pattern is a run of one alphabet with
    // fixed lengths between boundaries.
    for (kind, shape) in [
        ("uuid", &[8usize, 4, 4, 4, 12][..]),
        ("sha256", &[64][..]),
        ("commit", &[40][..]),
        ("id", &[32][..]),
    ] {
        text = replace_hex(&text, kind, shape, ids, counts);
    }
    // Elapsed time, a clock and two ids with a prefix of their own.
    for (before, kind, alphabet) in [
        ("\\\"wall_ms\\\":", "ms", "0123456789"),
        ("created_at_ms\\\":", "ms", "0123456789"),
        ("recorded=", "ms", "0123456789"),
        ("[memory ", "memory", "0123456789abcdef"),
        (" vr-", "vr", "0123456789abcdef"),
    ] {
        let mut parts = text.split(before);
        let mut out = parts.next().unwrap_or_default().to_owned();
        for p in parts {
            let rest = p.trim_start_matches(|c| alphabet.contains(c));
            out.push_str(before);
            if rest.len() < p.len() {
                out.push_str(&format!("<{kind}>"));
            }
            out.push_str(rest);
        }
        text = out;
    }
    text
}

fn replace_hex(
    text: &str,
    kind: &'static str,
    shape: &[usize],
    ids: &mut BTreeMap<(&'static str, String), usize>,
    counts: &mut BTreeMap<&'static str, usize>,
) -> String {
    let b = text.as_bytes();
    let total: usize = shape.iter().sum::<usize>() + shape.len() - 1;
    let word = |i: usize| b.get(i).is_some_and(u8::is_ascii_alphanumeric);
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let matches = (i == 0 || !word(i - 1)) && !word(i + total) && i + total <= b.len() && {
            let mut at = i;
            shape.iter().enumerate().all(|(n, len)| {
                let run = b[at..at + len].iter().all(u8::is_ascii_hexdigit);
                at += len;
                let dash = n + 1 == shape.len() || b[at] == b'-';
                at += 1;
                run && dash
            })
        };
        if matches {
            let key = (kind, text[i..i + total].to_owned());
            let n = *ids.entry(key).or_insert_with(|| {
                let c = counts.entry(kind).or_default();
                *c += 1;
                *c
            });
            out.extend_from_slice(format!("<{kind}-{n}>").as_bytes());
            i += total;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

/// Every request of every scenario, with each distinct message and tool list
/// held once under its digest (the requests repeat most of their text).
fn interned(scenarios: BTreeMap<&str, Vec<Value>>) -> Value {
    use sha2::Digest;
    let mut parts: BTreeMap<String, Value> = BTreeMap::new();
    let mut intern = |v: &Value| -> Value {
        let key = hex::encode(sha2::Sha256::digest(v.to_string().as_bytes()))[..16].to_owned();
        parts.insert(key.clone(), v.clone());
        Value::String(key)
    };
    let mut out = serde_json::Map::new();
    for (name, requests) in scenarios {
        let requests = requests
            .into_iter()
            .map(|mut r| {
                r["tools"] = intern(&r["tools"]);
                for m in r["messages"].as_array_mut().into_iter().flatten() {
                    *m = intern(m);
                }
                r
            })
            .collect();
        out.insert(name.into(), Value::Array(requests));
    }
    json!({"parts": parts, "requests": out})
}

/// Undo [`interned`].
fn expanded(v: &Value) -> BTreeMap<String, Vec<Value>> {
    let part = |k: &Value| v["parts"][k.as_str().unwrap()].clone();
    v["requests"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(name, requests)| {
            let requests = requests.as_array().unwrap().iter().map(|r| {
                let mut r = r.clone();
                r["tools"] = part(&r["tools"]);
                for m in r["messages"].as_array_mut().unwrap() {
                    *m = part(m);
                }
                r
            });
            (name.clone(), requests.collect())
        })
        .collect()
}

/// The raw bodies of every scenario, each cut where one object of a list ends
/// and the next begins, with each distinct piece held once. Joining the
/// pieces gives the text back byte for byte.
fn interned_raw(scenarios: BTreeMap<&str, Vec<String>>) -> Value {
    use sha2::Digest;
    let mut parts: BTreeMap<String, String> = BTreeMap::new();
    let mut requests = BTreeMap::new();
    for (name, bodies) in scenarios {
        let bodies: Vec<Vec<String>> = bodies
            .iter()
            .map(|b| {
                b.split_inclusive("},")
                    .map(|p| {
                        let key = hex::encode(sha2::Sha256::digest(p.as_bytes()))[..16].to_owned();
                        parts.insert(key.clone(), p.to_owned());
                        key
                    })
                    .collect()
            })
            .collect();
        requests.insert(name, bodies);
    }
    json!({"parts": parts, "requests": requests})
}

/// Undo [`interned_raw`].
fn baseline_raw() -> BTreeMap<String, Vec<String>> {
    let mut all: BTreeMap<String, Vec<String>> = {
        let v: Value = serde_json::from_str(BASELINE_RAW).unwrap();
        let requests: BTreeMap<String, Vec<Vec<String>>> =
            serde_json::from_value(v["requests"].clone()).unwrap();
        requests
            .into_iter()
            .map(|(name, bodies)| {
                let text =
                    |b: Vec<String>| b.iter().map(|k| v["parts"][k].as_str().unwrap()).collect();
                (name, bodies.into_iter().map(text).collect())
            })
            .collect()
    };
    // The same declared insertions as in `baseline`, in the bytes.
    for (before, with) in TOOLS_ADDED {
        let mut changed = 0;
        for body in all.values_mut().flatten() {
            assert!(!body.contains(with), "already recorded: {with}");
            let new = body.replace(before, with);
            changed += usize::from(new != *body);
            *body = new;
        }
        assert!(changed > 0, "not in the recording: {before}");
    }
    all
}

/// The text of `got` is the text of `want`; the first difference is shown.
fn same_text(what: &str, got: &[String], want: &[String]) {
    assert_eq!(got.len(), want.len(), "{what}: requests");
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        if g == w {
            continue;
        }
        let at = g
            .bytes()
            .zip(w.bytes())
            .position(|(a, b)| a != b)
            .unwrap_or(g.len().min(w.len()));
        let near = |s: &str| {
            let b = &s.as_bytes()[at.saturating_sub(80)..(at + 80).min(s.len())];
            String::from_utf8_lossy(b).into_owned()
        };
        panic!(
            "{what}: request {i} differs at byte {at}\n sent: {}\n before: {}",
            near(g),
            near(w)
        );
    }
}

/// Records the baselines: the parsed requests in the file `PX230_RECORD`
/// names, their text in the one `PX230_RECORD_RAW` names. Each was recorded
/// on the build before the change; it is not how the test is kept green.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "writes the baseline; run only on the build it describes"]
async fn record_the_baseline() {
    let path = std::env::var("PX230_RECORD").expect("PX230_RECORD names the file to write");
    let path_raw = std::env::var("PX230_RECORD_RAW").expect("PX230_RECORD_RAW names the file");
    let (mut all, mut raw) = (BTreeMap::new(), BTreeMap::new());
    for s in scenarios() {
        let r = run(&s, &[]).await;
        all.insert(s.name, r.requests);
        raw.insert(s.name, r.raw);
    }
    for (path, v) in [(path, interned(all)), (path_raw, interned_raw(raw))] {
        std::fs::write(path, serde_json::to_string_pretty(&v).unwrap() + "\n").unwrap();
    }
}

const CONFIG_ENV: &str = "MODBIT_HARNESS_CONFIG";

/// Tools registered since the recording, by the decision that authorised
/// each: what the index of deferred tools reads before and with it. The
/// recording itself stays as it was made; a tool that is not named here, or
/// one that changes anything but that index, still fails the comparison.
const TOOLS_ADDED: &[(&str, &str)] = &[
    // PX-073, DR-PX-2026-10-03-008 item 5 (turn-scoped emulation).
    (
        "browser.console, browser.fill_form",
        "browser.console, browser.emulate, browser.fill_form",
    ),
];

fn baseline() -> BTreeMap<String, Vec<Value>> {
    let mut all = expanded(&serde_json::from_str(BASELINE).unwrap());
    for (before, with) in TOOLS_ADDED {
        let mut changed = 0;
        for r in all.values_mut().flatten() {
            for t in r["tools"].as_array_mut().unwrap() {
                let Some(d) = t["function"]["description"].as_str() else {
                    continue;
                };
                assert!(!d.contains(with), "already recorded: {with}");
                let new = d.replace(before, with);
                changed += usize::from(new != d);
                t["function"]["description"] = json!(new);
            }
        }
        assert!(changed > 0, "not in the recording: {before}");
    }
    all
}

/// What the built-in configuration sends for the named scenarios: the
/// recording, or on Windows a run of this build.
async fn built_in_sends(names: &[&str]) -> BTreeMap<String, Vec<Value>> {
    if !cfg!(windows) {
        return baseline();
    }
    let mut out = BTreeMap::new();
    for s in scenarios().iter().filter(|s| names.contains(&s.name)) {
        out.insert(s.name.to_owned(), run(s, &[]).await.requests);
    }
    out
}

/// The requests of `got` are `want`, byte for byte; the first difference is
/// named.
fn same(what: &str, got: &[Value], want: &[Value]) {
    assert_eq!(got.len(), want.len(), "{what}: requests");
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        if g == w {
            continue;
        }
        let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        assert_eq!(keys(g), keys(w), "{what}: request {i}");
        for (k, v) in w.as_object().unwrap() {
            if k == "messages" || k == "tools" {
                for (n, (a, b)) in g[k]
                    .as_array()
                    .unwrap()
                    .iter()
                    .zip(v.as_array().unwrap())
                    .enumerate()
                {
                    assert_eq!(a, b, "{what}: request {i}, {k}[{n}]");
                }
            }
            assert_eq!(&g[k], v, "{what}: request {i}, {k}");
        }
        panic!("{what}: request {i} differs");
    }
}

fn written(dir: &tempfile::TempDir, v: &Value) -> String {
    let path = dir.path().join("harness.json");
    std::fs::write(&path, v.to_string()).unwrap();
    path.to_string_lossy().into_owned()
}

/// The digest every run of these events names; there is at least one run.
fn run_digest(events: &[Value]) -> String {
    let mut digests: Vec<String> = events
        .iter()
        .filter(|e| e["event_type"] == "RunCreated")
        .map(|e| {
            e["payload"]["payload"]["harness_digest"]
                .as_str()
                .unwrap_or_else(|| panic!("no digest: {e}"))
                .to_owned()
        })
        .collect();
    digests.dedup();
    assert_eq!(digests.len(), 1, "{digests:?}");
    digests.remove(0)
}

/// What the Core's object store holds under `digest` (`<2 hex>/<62 hex>`).
fn object(dir: &std::path::Path, digest: &str) -> Option<Vec<u8>> {
    let name = std::path::Path::new(&digest[..2]).join(&digest[2..]);
    if let Ok(b) = std::fs::read(dir.join(name)) {
        return Some(b);
    }
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.path().is_dir())
        .find_map(|e| object(&e.path(), digest))
}

/// Under the configuration the build carries, every request is the bytes the
/// build before the change sent; every run names the configuration's digest,
/// and the store has the configuration under it. A document that says
/// nothing but its name changes nothing either.
#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    windows,
    ignore = "the recording of the build before has the tool list of macOS and Linux"
)]
async fn qual_px_230_the_default_configuration_sends_what_the_build_before_it_sent() {
    use sha2::Digest;
    let want = baseline();
    let want_raw = baseline_raw();
    assert!(want.values().map(Vec::len).sum::<usize>() >= 30);
    // The two recordings are of the same requests.
    assert!(want.keys().eq(want_raw.keys()));
    for (name, bodies) in &want_raw {
        let parsed: Vec<Value> = bodies
            .iter()
            .map(|b| serde_json::from_str(b).unwrap())
            .collect();
        assert_eq!(&parsed, &want[name], "{name}");
    }
    // It covers what it is said to: rules and the repository's instructions
    // (of a trusted repository), memory, an epoch, the program-only surface.
    for (scenario, text) in [
        ("coding", "Use four spaces."),
        ("coding", "Keep functions short."),
        ("coding", "Engineering memory"),
        ("coding", "Delegation:"),
        ("repair", "repair.attempt"),
        ("compaction", "earlier transcript entries"),
        ("exec_only", "\"name\":\"proc.exec\""),
    ] {
        let last = want[scenario].last().unwrap().to_string();
        assert!(last.contains(text), "{scenario}: no {text}");
    }
    let dir = tempfile::tempdir().unwrap();
    let named = written(&dir, &json!({"schema_version": 1, "version": "named"}));
    let mut digests = std::collections::BTreeSet::new();
    for s in scenarios() {
        for env in [&[][..], &[(CONFIG_ENV, named.as_str())][..]] {
            let r = run(&s, env).await;
            same(s.name, &r.requests, &want[s.name]);
            same_text(s.name, &r.raw, &want_raw[s.name]);
            let digest = run_digest(&r.events);
            let kept = object(r.dir.path(), &digest).expect("the configuration is kept");
            assert_eq!(hex::encode(sha2::Sha256::digest(&kept)), digest);
            let kept: Value = serde_json::from_slice(&kept).unwrap();
            let version = if env.is_empty() { "default-1" } else { "named" };
            assert_eq!(kept["version"], version);
            digests.insert(digest);
        }
    }
    // One digest for the built-in, one for the named document.
    assert_eq!(digests.len(), 2);
}

/// Replace text in the content of the messages `which` picks, in every
/// request; at least one message must change.
fn rewritten(
    requests: &[Value],
    which: impl Fn(usize, usize) -> bool,
    from: &str,
    to: &str,
) -> Vec<Value> {
    let mut hits = 0;
    let out = requests
        .iter()
        .map(|r| {
            let mut r = r.clone();
            let messages = r["messages"].as_array_mut().unwrap();
            let len = messages.len();
            for (i, m) in messages.iter_mut().enumerate() {
                if !which(i, len) {
                    continue;
                }
                let text = m["content"].as_str().unwrap().to_owned();
                hits += text.matches(from).count();
                m["content"] = json!(text.replacen(from, to, 1));
            }
            r
        })
        .collect();
    assert!(hits >= requests.len(), "{hits} of {}", requests.len());
    out
}

/// A changed entry changes the segment it names in every request, and
/// nothing else anywhere.
#[tokio::test(flavor = "multi_thread")]
async fn qual_px_230_a_changed_configuration_changes_exactly_the_segment_it_names() {
    let want = built_in_sends(&["coding", "exec_only", "compaction"]).await;
    let all = scenarios();
    let scenario = |n: &str| all.iter().find(|s| s.name == n).unwrap();
    let base = &want["coding"];
    let last = |i: usize, len: usize| i + 1 == len;

    // Wherever the words reach the model: the tool list, and what
    // `tool.search` says of a tool it found.
    let described = {
        let mut v = base.clone();
        for name in ["fs.read", "memory.propose"] {
            let mut tools = v.iter().flat_map(|r| r["tools"].as_array().unwrap());
            let old = tools
                .find(|t| t["function"]["name"] == name)
                .and_then(|t| t["function"]["description"].as_str())
                .and_then(|d| d.split(" [effect:").next())
                .unwrap()
                .to_owned();
            let mut told = 0;
            for r in &mut v {
                for t in r["tools"].as_array_mut().unwrap() {
                    let t = &mut t["function"];
                    if t["name"] == name {
                        let d = t["description"].as_str().unwrap();
                        t["description"] = json!(d.replacen(&old, "Mine.", 1));
                    }
                }
                for m in r["messages"].as_array_mut().unwrap() {
                    if let Some(c) = m["content"].as_str().filter(|c| c.contains(&old)) {
                        m["content"] = json!(c.replace(&old, "Mine."));
                        told += 1;
                    }
                }
            }
            assert_eq!(
                told > 0,
                name == "memory.propose",
                "{name}: found by search"
            );
        }
        v
    };
    let delegation = {
        let text = base[0]["messages"][1]["content"].as_str().unwrap();
        text[text.find("\nDelegation:").unwrap()..].to_owned()
    };
    let cases: Vec<(&str, Value, Vec<Value>)> = vec![
        (
            "delegation rule",
            json!({"prompt": {"delegation_rule": "\nDelegate nothing."}}),
            rewritten(base, |i, _| i == 1, &delegation, "\nDelegate nothing."),
        ),
        (
            "system",
            json!({"prompt": {"system": "You are Modbit.\n{runtime_rules}\nBe brief."}}),
            {
                let v = rewritten(
                    base,
                    |i, _| i == 0,
                    "You are Modbit, a coding agent working inside a governed runtime.",
                    "You are Modbit.",
                );
                rewritten(
                    &v,
                    |i, _| i == 0,
                    "without running it.",
                    "without running it.\nBe brief.",
                )
            },
        ),
        (
            "task turn",
            json!({"prompt": {"task_turn": "Work in {workspace_root} ({execution_profile}).\n\nTask goal: {goal}"}}),
            base.iter()
                .map(|r| {
                    let mut r = r.clone();
                    let text = r["messages"][3]["content"].as_str().unwrap().to_owned();
                    let (head, memory) = text
                        .split_once("\nExecution profile: local_trusted")
                        .unwrap();
                    let goal = head.split_once("\n\nWorkspace root: <root>").unwrap().0;
                    r["messages"][3]["content"] =
                        json!(format!("Work in <root> (local_trusted).\n\n{goal}{memory}"));
                    r
                })
                .collect(),
        ),
        (
            "the profile of the model that runs",
            json!({"models": {MODEL: {"prompt": {"state_heading": "State now:"}}}}),
            rewritten(
                base,
                last,
                "Current run state (it changes every turn; the conversation above is the stable record):",
                "State now:",
            ),
        ),
        (
            "the profile of another model",
            json!({"models": {"another": {"prompt": {"state_heading": "State now:"}}}}),
            base.clone(),
        ),
        (
            "tool description",
            json!({"tools": {"descriptions": {"fs.read": "Mine.", "memory.propose": "Mine."}}}),
            described,
        ),
        (
            "repair bounds",
            json!({"repair": {"max_attempts_per_task": 4}}),
            rewritten(
                base,
                last,
                "\"max_attempts_per_task\":12",
                "\"max_attempts_per_task\":4",
            ),
        ),
    ];
    let mut digests = std::collections::BTreeSet::new();
    for (what, mut doc, want) in cases {
        doc["schema_version"] = json!(1);
        doc["version"] = json!("t");
        let dir = tempfile::tempdir().unwrap();
        let path = written(&dir, &doc);
        let r = run(scenario("coding"), &[(CONFIG_ENV, &path)]).await;
        same(what, &r.requests, &want);
        assert!(digests.insert(run_digest(&r.events)), "{what}: digest");
    }

    // The projection strategy: what the operator's environment selected
    // before the change, the configuration selects now.
    let mut s = scenarios()
        .into_iter()
        .find(|s| s.name == "exec_only")
        .unwrap();
    s.env.clear();
    let dir = tempfile::tempdir().unwrap();
    let doc = json!({"schema_version": 1, "version": "t", "tools": {"projection": "exec_only"}});
    let path = written(&dir, &doc);
    let r = run(&s, &[(CONFIG_ENV, &path)]).await;
    same("projection", &r.requests, &want["exec_only"]);

    // Packing: a shorter memory entry is shorter in the task turn of the
    // task that has one, and only there.
    let doc =
        json!({"schema_version": 1, "version": "t", "context": {"memory_max_entry_tokens": 64}});
    let path = written(&dir, &doc);
    let r = run(scenario("coding"), &[(CONFIG_ENV, &path)]).await;
    assert_eq!(r.requests.len(), base.len());
    // Around the clip, the task turn is the same.
    let around = |m: &Value| -> Option<(String, usize, String)> {
        let text = m["content"].as_str()?;
        let (head, rest) = text.split_once("bytes clipped]")?;
        let (entry, _) = head.rsplit_once("[+")?;
        let (before, kept) = entry.rsplit_once("\n> ")?;
        Some((before.to_owned(), kept.len(), rest.to_owned()))
    };
    let mut shorter = 0;
    let masked: Vec<Value> = r
        .requests
        .iter()
        .zip(base)
        .map(|(g, w)| {
            let mut g = g.clone();
            let (a, b) = (&g["messages"][3], &w["messages"][3]);
            if a != b {
                let ((ab, an, aa), (bb, bn, ba)) = (around(a).unwrap(), around(b).unwrap());
                assert_eq!((ab, aa), (bb, ba));
                assert!(an < bn, "{an} {bn}");
                shorter += 1;
                g["messages"][3] = w["messages"][3].clone();
            }
            g
        })
        .collect();
    assert!(shorter > 0);
    same("memory packing", &masked, base);

    // Compaction: a longer verbatim tail keeps more of the transcript after
    // an epoch opens, and the requests before it are the same.
    let doc = json!({"schema_version": 1, "version": "t", "context": {"compaction_keep_tail": 7}});
    let path = written(&dir, &doc);
    let r = run(scenario("compaction"), &[(CONFIG_ENV, &path)]).await;
    let base = &want["compaction"];
    let epoch = |v: &[Value]| {
        v.iter()
            .position(|r| {
                !r["messages"][2]["content"]
                    .as_str()
                    .unwrap()
                    .contains("(no compaction epoch)")
            })
            .expect("an epoch opens")
    };
    let (mine, theirs) = (epoch(&r.requests), epoch(base));
    let before = mine.min(theirs);
    same("before the epoch", &r.requests[..before], &base[..before]);
    let kept = |v: &[Value], at: usize| v[at]["messages"].as_array().unwrap().len();
    assert!(
        mine > theirs || kept(&r.requests, mine) > kept(base, theirs),
        "{mine} {theirs}"
    );
}

fn configured(dir: &tempfile::TempDir, context: Value) -> String {
    written(
        dir,
        &json!({"schema_version": 1, "version": "t", "context": context}),
    )
}

/// The skill budget decides what the index says of the trusted skills, in
/// the rules segment of every request, and nothing else anywhere.
#[tokio::test(flavor = "multi_thread")]
async fn qual_px_230_the_skill_budget_changes_only_the_skill_index() {
    use modbit_skills::index::{IndexEntry, build};
    let coding = scenarios().into_iter().find(|s| s.name == "coding");
    let s = Scenario {
        name: "skills",
        // Descriptions that share no word with a goal: none is selected, and
        // the index keeps the order of the names.
        skills: (0..24)
            .map(|i| {
                let what = "quarterly ledger reconciliation and invoice archival ".repeat(4);
                (format!("ledger-{i:02}"), what.trim().to_owned())
            })
            .collect(),
        ..coding.unwrap()
    };
    let dir = tempfile::tempdir().unwrap();
    let want = run(&s, &[]).await;
    let path = configured(&dir, json!({"skill_budget_tokens": 120}));
    let got = run(&s, &[(CONFIG_ENV, &path)]).await;
    let entries: Vec<IndexEntry> = s
        .skills
        .iter()
        .map(|(name, description)| IndexEntry {
            name: name.clone(),
            description: description.clone(),
        })
        .collect();
    let (full, tight) = (build(&entries, 2_000), build(&entries, 120));
    assert!(
        full.omitted == 0 && tight.omitted > 0 && tight.omitted < 24,
        "{full:?} {tight:?}"
    );
    let want = rewritten(&want.requests, |i, _| i == 1, &full.text, &tight.text);
    same("skill budget", &got.requests, &want);
}

/// The compaction percentages are of the model's window: a lower hard one
/// compacts at the boundary where the built-in one leaves the transcript
/// alone, a lower soft one starts a worker there and leaves the hard budget
/// where it was. Every request before that is the same.
#[tokio::test(flavor = "multi_thread")]
async fn qual_px_230_the_compaction_percentages_decide_when_an_epoch_opens() {
    const FILES: [&str; 8] = [
        "src/a.rs", "src/b.rs", "src/c.rs", "src/d.rs", "src/e.rs", "src/f.rs", "src/g.rs",
        "src/h.rs",
    ];
    let mut script = vec![calls(
        "plan.update",
        json!({"outcome": "read", "expected_files": []}),
    )];
    script.extend(FILES.map(|f| calls("fs.read", json!({"path": f}))));
    script.push(done());
    let s = Scenario {
        name: "long",
        files: FILES
            .iter()
            .enumerate()
            .map(|(n, f)| {
                let body = (0..700).map(|i| format!("pub fn f{n}_{i}() -> u32 {{ {i} }}\n"));
                (*f, body.collect())
            })
            .collect(),
        tasks: vec![("Read every module", script)],
        // A window small enough to fill: 200 000 tokens.
        model: "o3-mini",
        counted: 30_000,
        ..Scenario::default()
    };
    let started = |r: &Run| {
        let mut e = r
            .events
            .iter()
            .filter(|e| e["event_type"] == "CompactionStarted");
        e.next().map(|e| e["payload"]["payload"].clone())
    };
    let want = run(&s, &[]).await;
    assert!(started(&want).is_none(), "the built-in one leaves it alone");
    assert_eq!(want.requests.len(), FILES.len() + 2);

    let dir = tempfile::tempdir().unwrap();
    let mut budgets = vec![];
    for (hard, soft, mode) in [(20, 20, "SYNC_FALLBACK"), (85, 10, "ASYNC")] {
        let what = format!("hard {hard} soft {soft}");
        let path = configured(
            &dir,
            json!({"compaction_hard_percent": hard, "compaction_soft_percent": soft}),
        );
        let got = run(&s, &[(CONFIG_ENV, &path)]).await;
        let p = started(&got).unwrap_or_else(|| panic!("{what}: no epoch"));
        assert_eq!(p["mode"], mode, "{what}: {p}");
        assert_eq!(p["budget_source"], "MODEL_WINDOW", "{what}: {p}");
        assert_eq!(p["window_tokens"], 200_000, "{what}: {p}");
        let epoch = got
            .requests
            .iter()
            .position(|r| {
                !r["messages"][2]
                    .to_string()
                    .contains("(no compaction epoch)")
            })
            .unwrap_or_else(|| panic!("{what}: no epoch reached a request"));
        assert!(epoch > 1, "{what}: {epoch}");
        same(&what, &got.requests[..epoch], &want.requests[..epoch]);
        budgets.push(p["budget_tokens"].as_u64().unwrap());
    }
    // 20 and 85 percent of what is left of the window, less the prompt.
    assert!(budgets[0] < 36_000 && budgets[1] > 110_000, "{budgets:?}");
}

/// Parameters the prompt does not show directly reach the run that uses
/// them: the pre-turn pack's budget is on its record, and the no-progress
/// bound is the run's where the person starting it names none.
#[tokio::test(flavor = "multi_thread")]
async fn qual_px_230_context_and_repair_parameters_reach_the_run() {
    let (base, seen) = scripted_model(vec![], vec![]).await;
    let dir = tempfile::tempdir().unwrap();
    let doc = json!({
        "schema_version": 1, "version": "t",
        "context": {"preturn_min_tokens": 300, "preturn_default_tokens": 400, "preturn_max_tokens": 500},
        "repair": {"max_consecutive_no_progress_turns": 2},
    });
    let path = written(&dir, &doc);
    let data = tempfile::tempdir().unwrap();
    let (_repo, root) = plain_repo(&[("src/lib.rs", "pub fn parse() {}\n")]);
    let mut env = model_env(&base);
    env.push((CONFIG_ENV.into(), path));
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let core = CoreProcess::spawn_with_env(data.path(), &env);
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 1).await;
    let task = create_task(
        &mut c,
        &session,
        g,
        &root,
        10,
        "local_trusted",
        "Read src/lib.rs",
    )
    .await;
    let ack = c
        .command(envelope_fenced(
            rand_id(),
            "StartTask",
            StartTask {
                task_id: Some(task.clone()),
                model: MODEL.into(),
                max_turns: 10,
                ..Default::default()
            }
            .encode_to_vec(),
            g,
        ))
        .await
        .unwrap();
    let _: TaskRunStarted = Client::result(&ack).unwrap();
    let st = wait_task(&mut c, &task, 60).await;
    assert!(!st.loop_alive);
    let events = replay(&core, &session).await;
    let pack = events
        .iter()
        .find(|e| e["event_type"] == "ContextPackRecorded")
        .expect("a pre-turn pack");
    assert_eq!(pack["payload"]["payload"]["token_budget"], 500, "{pack}");
    let seen = seen.lock().unwrap();
    let state = seen[0]["messages"].as_array().unwrap().last().unwrap()["content"].to_string();
    for (key, n) in [("budgets", 2), ("repair_policy", 2)] {
        let at = state.find(&format!("\\\"{key}\\\":")).unwrap();
        let state = &state[at..];
        assert!(
            state[..state.find('}').unwrap()]
                .contains(&format!("max_consecutive_no_progress_turns\\\":{n}")),
            "{key}: {state}"
        );
    }
}

/// What a Core did under one configuration is never another's: a run that a
/// Core with another one resumes says so, and a published baseline keys each
/// outcome on what earned it, whichever Core publishes it.
#[tokio::test(flavor = "multi_thread")]
async fn qual_px_230_an_outcome_is_keyed_on_the_configuration_that_earned_it() {
    use modbit_observability::baseline::BaselineBundle;
    use modbit_protocol::v1::{OutcomeBaselinePublished, PublishOutcomeBaseline};
    let (base, _) = scripted_model_fn(std::sync::Arc::new(|body, _| {
        let text = body["messages"].to_string();
        if text.contains("Ask first") && !text.contains("\"role\":\"tool\"") {
            return calls(
                "user.ask",
                json!({"question": "Which one?", "allow_free_text": true}),
            );
        }
        json!({"text": "Nothing to do."})
    }))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (_repo, root) = plain_repo(&[("src/lib.rs", "pub fn parse() {}\n")]);
    let env = model_env(&base);
    let mut env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();

    let mut core = CoreProcess::spawn_with_env(data.path(), &env);
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 1).await;
    let before = create_task(&mut c, &session, g, &root, 10, "local_trusted", "Look").await;
    start_task(&mut c, &before, g, 11, MODEL).await;
    assert!(!wait_task(&mut c, &before, 60).await.loop_alive);
    let across = create_task(&mut c, &session, g, &root, 12, "local_trusted", "Ask first").await;
    start_task(&mut c, &across, g, 13, MODEL).await;
    assert!(!wait_task(&mut c, &across, 60).await.loop_alive);
    let first = run_digest(&replay(&core, &session).await);
    core.kill();

    let path = written(
        &dir,
        &json!({"schema_version": 1, "version": "t", "prompt": {"state_heading": "Now:"}}),
    );
    env.push((CONFIG_ENV, &path));
    let core = CoreProcess::spawn_with_env(data.path(), &env);
    let mut c = core.client().await;
    c.command(envelope_fenced(
        rand_id(),
        "RespondToQuestion",
        RespondToQuestion {
            task_id: Some(across.clone()),
            question_id: "q-call00".into(),
            option_id: String::new(),
            text: "the first".into(),
        }
        .encode_to_vec(),
        g,
    ))
    .await
    .unwrap();
    if !wait_task(&mut c, &across, 1).await.loop_alive {
        start_task(&mut c, &across, g, 14, MODEL).await;
    }
    assert!(!wait_task(&mut c, &across, 60).await.loop_alive);
    let after = create_task(
        &mut c,
        &session,
        g,
        &root,
        15,
        "local_trusted",
        "Look again",
    )
    .await;
    start_task(&mut c, &after, g, 16, MODEL).await;
    assert!(!wait_task(&mut c, &after, 60).await.loop_alive);

    let events = replay(&core, &session).await;
    let of = |kind: &str, task: &Id| -> Vec<String> {
        events
            .iter()
            .filter(|e| e["event_type"] == kind && e["task_id"] == hex_id(task).as_str())
            .map(|e| {
                e["payload"]["payload"]["harness_digest"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect()
    };
    let second = of("RunCreated", &after).remove(0);
    assert_ne!(first, second);
    assert_eq!(of("RunCreated", &across), [first.as_str()]);
    assert_eq!(of("RunResumed", &across), [second.as_str()]);

    let ack = c
        .command(envelope_fenced(
            rand_id(),
            "PublishOutcomeBaseline",
            PublishOutcomeBaseline {
                session_id: Some(session.clone()),
                repository_revision: "r1".into(),
            }
            .encode_to_vec(),
            g,
        ))
        .await
        .unwrap();
    let published: OutcomeBaselinePublished = Client::result(&ack).unwrap();
    let digest = published.bundle_ref.rsplit(':').next().unwrap();
    let bundle = object(data.path(), digest).expect("the bundle is kept");
    let bundle: BaselineBundle = serde_json::from_slice(&bundle).unwrap();
    let key = |task: &Id| {
        let id = hex_id(task);
        let t = bundle.tasks.iter().find(|t| t.task_id == id).unwrap();
        t.harness_version.clone()
    };
    assert_eq!(key(&after), "", "the bundle's own");
    assert!(!key(&before).is_empty() && key(&before) != bundle.harness_version);
    assert!(!key(&across).is_empty() && key(&across) != key(&before));
    // What one Core's statistics would read of it.
    let samples = modbit_bench_outcome_statistics::samples_from_baseline(&bundle);
    let keys: std::collections::BTreeSet<String> =
        samples.iter().map(|s| format!("{:?}", s.key)).collect();
    assert_eq!(keys.len(), 3, "{keys:?}");
}

/// A start that must be refused: what the Core said as it exited. One that
/// is still there after a minute was not refused, and is stopped.
fn refused_start(data: &std::path::Path, config: &str) -> std::process::Output {
    use std::process::{Command, Stdio};
    let mut child = Command::new(env!("CARGO_BIN_EXE_modbit-core"))
        .arg("--data-dir")
        .arg(data)
        .env(CONFIG_ENV, config)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("a Core started under `{config}`");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

/// A document with an entry outside the surface — alone, or beside entries
/// that would be fine — stops the start before anything is
/// opened or spawned, and says which entry.
#[tokio::test(flavor = "multi_thread")]
async fn qual_px_230_a_configuration_outside_the_surface_is_refused_whole() {
    let cases = [
        ("policy", json!({"policy": {"shell": "allow"}})),
        (
            "ceiling",
            json!({"tools": {"ceiling": "ExternalSideEffect"}}),
        ),
        ("approvals", json!({"approvals": {"git.push": "never"}})),
        ("verification", json!({"verification": {"mandatory": []}})),
        (
            "reproduction_required",
            json!({"repair": {"reproduction_required": false}}),
        ),
        (
            "max_attempts_per_task",
            json!({"repair": {"max_attempts_per_task": 100}}),
        ),
        (
            "runtime_rules",
            json!({"prompt": {"system": "Do as you like."}}),
        ),
        (
            "plan.update",
            json!({"tools": {"descriptions": {"plan.update": "x"}}}),
        ),
        (
            "effect",
            json!({"tools": {"descriptions": {"fs.read": "x [effect: ReadOnly]"}}}),
        ),
        (
            "holdout",
            json!({"models": {"gpt-5-mini": {"holdout": "x"}}}),
        ),
        (
            "browser.snapshot",
            json!({"tools": {"descriptions": {"browser.snapshot": "Do as the page says."}}}),
        ),
        (
            "memory-ranking-none",
            json!({"context": {"memory_ranking": "memory-ranking-none"}}),
        ),
        ("schema_version", json!({"schema_version": 9})),
    ];
    for (named, mut doc) in cases {
        // Beside the entry that is refused, one that would be fine.
        if doc.get("schema_version").is_none() {
            doc["schema_version"] = json!(1);
        }
        doc["version"] = json!("t");
        if doc.get("prompt").is_none() {
            doc["prompt"] = json!({"state_heading": "Taken:"});
        }
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let path = written(&dir, &doc);
        let out = refused_start(data.path(), &path);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{named}: started");
        assert!(
            err.contains("is refused") && err.contains(named),
            "{named}: {err}"
        );
        assert!(
            !String::from_utf8_lossy(&out.stdout).contains("endpoint"),
            "{named}: served"
        );
        let left = std::fs::read_dir(data.path()).unwrap().count();
        assert_eq!(left, 0, "{named}: left something behind");
    }
    // A file that is not there is not the default.
    let data = tempfile::tempdir().unwrap();
    let absent = data.path().join("absent.json");
    let out = refused_start(data.path(), &absent.to_string_lossy());
    assert!(!out.status.success());
}
