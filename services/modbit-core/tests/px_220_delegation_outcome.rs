//! PX-220 (QUAL-PX-220) on the real Core: a delegation leaves a record.
//!
//! The child's result envelope carries cost, time, verification verdict and
//! first-pass flag read from the child's own accounting record; the child's
//! terminal result settles the work node it owned, with the envelope as the
//! node's evidence; a child whose verification failed never closes a node,
//! whatever it says about itself; a spawn on a node with an open dependency
//! is refused with a typed reason; a Core that dies at the child's end comes
//! back to one envelope and one settlement.
//!
//! Real: the `modbit-core` binary and its socket, the SQLite store, real
//! child tasks in real Git worktrees, the repository's real verification
//! commands, the priced model registry. Stand-in: the model, a scripted
//! OpenAI-compatible server. The repositories' checks are `git` commands, so
//! the file runs on Windows, Linux and macOS alike.

mod px_common;

use std::sync::Arc;

use modbit_protocol::client::Client;
use modbit_protocol::v1::{
    ActivateModelRegistry, CancelTask, GetRequestOutcome, Id, ModelRegistryView,
    RequestOutcomeView, TaskCancelRequested,
};
use prost::Message;
use px_common::*;
use serde_json::{Value, json};

const PRICE: u64 = 50_000;

fn registry(key: &ed25519_dalek::SigningKey) -> String {
    use ed25519_dalek::Signer;
    use modbit_providers::registry::{
        Economics, Governance, Latency, QualityFloor, REGISTRY_SCHEMA_VERSION, RegistryDocument,
        RegistryEntry, SignedRegistry,
    };
    let now = modbit_domain::Timestamp::now().0;
    let document = RegistryDocument {
        promotion: None,
        schema_version: REGISTRY_SCHEMA_VERSION,
        registry_generation: "registry-px220".into(),
        stats_version: "stats-1".into(),
        issued_at_ms: now - 60_000,
        expires_at_ms: now + 86_400_000,
        quality_floors: vec![QualityFloor {
            mode: "auto".into(),
            min_quality: 0.72,
            max_cost_minor: 5_000,
            currency: "USD".into(),
            scale: 2,
        }],
        entries: vec![RegistryEntry {
            endpoint: "openai".into(),
            provider: "openai".into(),
            family: "gpt-5".into(),
            model: "gpt-5-mini".into(),
            roles: vec!["solver".into(), "reviewer".into()],
            input_modalities: vec!["text".into()],
            context_tokens: 400_000,
            max_output_tokens: 64_000,
            tools: true,
            vision: false,
            reasoning: true,
            structured_output: true,
            economics: Economics {
                input_per_mtok_minor: PRICE,
                output_per_mtok_minor: PRICE,
                currency: "USD".into(),
                scale: 2,
                cached_input_per_mtok_minor: Some(PRICE),
                cache_write_per_mtok_minor: None,
                cache_ttl_ms: None,
            },
            latency: Latency {
                p50_ms: 900,
                p95_ms: 4_200,
            },
            governance: Governance {
                data_residency: "us".into(),
                retains_prompts: false,
                allowed_profiles: vec![],
            },
            revoked: false,
            fallbacks: vec![],
        }],
    };
    let json = serde_json::to_string(&document).unwrap();
    serde_json::to_string(&SignedRegistry {
        key_id: "ops".into(),
        signature_hex: hex::encode(key.sign(json.as_bytes()).to_bytes()),
        document_json: json,
    })
    .unwrap()
}

fn id_of(task: &str) -> Id {
    Id {
        value: hex::decode(task.replace('-', "")).unwrap(),
    }
}

/// The child's accounting record: as derived from the log now, and as the
/// last one written with its end.
async fn outcomes(c: &mut Client, task: &str) -> (Value, Value) {
    let id = id_of(task);
    let ack = c
        .command(envelope(
            rand_id(),
            "GetRequestOutcome",
            GetRequestOutcome { task_id: Some(id) }.encode_to_vec(),
        ))
        .await
        .unwrap();
    let v: RequestOutcomeView = Client::result(&ack).unwrap();
    (
        serde_json::from_str(&v.record_json).unwrap(),
        serde_json::from_str(&v.recorded_json).unwrap_or_default(),
    )
}

async fn outcome(c: &mut Client, task: &str) -> Value {
    outcomes(c, task).await.0
}

/// A client's own `CancelTask`; whether a loop was alive to take it.
async fn cancel_task(c: &mut Client, task: &str, g: Option<u64>) -> bool {
    let payload = CancelTask {
        task_id: Some(id_of(task)),
    };
    let ack = c
        .command(envelope_fenced(
            rand_id(),
            "CancelTask",
            payload.encode_to_vec(),
            g,
        ))
        .await
        .unwrap();
    let r: TaskCancelRequested = Client::result(&ack).unwrap();
    r.was_running
}

fn child(dir: &str, file: &str, follow_ups: &[&str]) -> Vec<Value> {
    vec![
        json!({"calls": [{"name": "plan.update", "args": {"outcome": "the file exists", "expected_files": [format!("{dir}/{file}")]}}]}),
        json!({"calls": [{"name": "change.apply", "args": {"path": format!("{dir}/{file}"), "op": "replace", "content": "x\n"}}]}),
        json!({"calls": [{"name": "task.complete", "args": {"summary": "done, verified and ready to merge", "follow_ups": follow_ups, "self_review": {"findings": []}}}]}),
    ]
}

/// What src/b/b.txt holds while the repository's check passes.
const GOOD: &str = "good\n";

/// A child whose one change breaks the repository's check.
fn overwriting_child() -> Vec<Value> {
    use sha2::Digest;
    let hash = hex::encode(sha2::Sha256::digest(GOOD.as_bytes()));
    vec![
        json!({"calls": [{"name": "plan.update", "args": {"outcome": "the file is written", "expected_files": ["src/b/b.txt"]}}]}),
        json!({"calls": [{"name": "change.apply", "args": {"path": "src/b/b.txt", "op": "replace", "content": "x\n", "expected_content_hash": hash}}]}),
        json!({"calls": [{"name": "task.complete", "args": {"summary": "done, verified and ready to merge", "self_review": {"findings": []}}}]}),
    ]
}

/// The envelope's outcome is the child's own accounting record, field by
/// field: cost, time and verdict alike.
fn assert_equals_record(node: &str, o: &Value, record: &Value) {
    let (req, cost) = (&record["request"], &record["cost"]);
    assert_eq!(
        o["cost_minor"], cost["total_minor"],
        "{node}: cost\n{o}\n{cost}"
    );
    assert_eq!(o["subtree_minor"], cost["subtree_minor"], "{node}");
    assert_eq!(o["input_tokens"], cost["input_tokens"], "{node}");
    assert_eq!(o["output_tokens"], cost["output_tokens"], "{node}");
    assert_eq!(o["currency"], cost["currency"], "{node}");
    // Time: the run's, from its first event to its end. What the Core does
    // about a run that is over (its ticket, its worktree) is not in it.
    assert_eq!(
        o["wall_clock_ms"], cost["wall_clock_ms"],
        "{node}: time\n{o}\n{cost}"
    );
    assert_eq!(
        o["verification"], req["verification"],
        "{node}: verdict\n{o}\n{req}"
    );
    assert_eq!(o["first_pass"], req["first_pass_success"], "{node}");
    assert_eq!(o["final_outcome"], req["final_outcome"], "{node}");
    assert_eq!(o["review_pending"], req["review_pending"], "{node}");
    assert_eq!(o["review_unmet"], req["review_unmet"], "{node}");
    assert_eq!(
        o["verified"].as_bool().unwrap(),
        req["verified_success"].as_bool().unwrap()
            && req["final_outcome"] == "pass"
            && req["review_unmet"] == false,
        "{node}"
    );
    assert_eq!(
        o["accounting_version"], record["accounting_version"],
        "{node}"
    );
}

/// The result object an envelope names, from the Core's object store.
fn result_object(data: &std::path::Path, envelope: &Value) -> Value {
    let r = envelope["result_ref"].as_str().unwrap();
    let path = data
        .join("core")
        .join("objects")
        .join(&r[..2])
        .join(&r[2..]);
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// The latest state of each work node of `task`, from the log.
fn work_nodes(events: &[Value], task: &str) -> std::collections::BTreeMap<String, Value> {
    let mut nodes = std::collections::BTreeMap::new();
    for e in events {
        if e["event_type"] == "WorkNodesChanged" && e["task_id"] == task {
            for n in e["payload"]["payload"]["changed"].as_array().unwrap() {
                nodes.insert(n["id"].as_str().unwrap().to_owned(), n.clone());
            }
        }
    }
    nodes
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::too_many_lines)]
async fn qual_px_220_a_delegation_records_its_cost_and_verdict_and_settles_the_node_it_owned() {
    let key = ed25519_dalek::SigningKey::from_bytes(&[220u8; 32]);
    let keys = format!("ops:{}", hex::encode(key.verifying_key().to_bytes()));
    let signed = registry(&key);
    // The repository's one mandatory check fails once src/b/b.txt is
    // overwritten: the child that writes it cannot be verified, whatever its
    // summary says.
    let (_repo, root) = plain_repo(&[
        ("notes.md", "notes\n"),
        ("src/a/.keep", ""),
        ("src/b/b.txt", GOOD),
        ("src/c/.keep", ""),
        (
            ".modbit/verification.json",
            "{\"commands\": [{\"id\": \"no-b\", \"argv\": [\"git\", \"grep\", \"-q\", \"good\", \"--\", \"src/b/b.txt\"]}]}",
        ),
    ]);
    let parent = vec![
        json!({"calls": [{"name": "plan.update", "args": {"outcome": "note", "expected_files": ["notes.md"], "protected_effects": ["git.merge"]}}]}),
        json!({"calls": [{"name": "agent.spawn", "args": {"idempotency_key": "k1", "objective": "create src/a/a.txt", "write_scope": ["src/a/"], "work_node": "wa", "expected_artifacts": ["src/a/a.txt"], "verification": "the repository check passes"}}]}),
        json!({"calls": [{"name": "agent.spawn", "args": {"idempotency_key": "k2", "objective": "create src/b/b.txt", "write_scope": ["src/b/"], "work_node": "wb"}}]}),
        json!({"calls": [{"name": "agent.wait", "args": {"idempotency_key": "k1", "timeout_ms": 60000}}]}),
        json!({"calls": [{"name": "agent.wait", "args": {"idempotency_key": "k2", "timeout_ms": 60000}}]}),
        // wb is not done: a child that needs it is not admitted.
        json!({"calls": [{"name": "agent.spawn", "args": {"idempotency_key": "k3", "objective": "create src/c/c.txt", "write_scope": ["src/c/"], "work_node": "wc", "depends_on": ["wb"]}}]}),
        // wa is done: a child that needs only it is.
        json!({"calls": [{"name": "agent.spawn", "args": {"idempotency_key": "k4", "objective": "create src/c/c.txt", "write_scope": ["src/c/"], "work_node": "wd", "depends_on": ["wa"]}}]}),
        json!({"calls": [{"name": "agent.wait", "args": {"idempotency_key": "k4", "timeout_ms": 60000}}]}),
        json!({"calls": [{"name": "git.merge.abort", "args": {"child": "k1", "discard": true, "reason": "fixture"}}]}),
        json!({"calls": [{"name": "git.merge.abort", "args": {"child": "k2", "discard": true, "reason": "fixture"}}]}),
        json!({"calls": [{"name": "git.merge.abort", "args": {"child": "k4", "discard": true, "reason": "fixture"}}]}),
        json!({"calls": [{"name": "task.complete", "args": {"summary": "done", "self_review": {"findings": []}}}]}),
    ];
    let (a, b, d) = (
        child("src/a", "a.txt", &["add a test for src/a/a.txt", "  "]),
        overwriting_child(),
        child("src/c", "c.txt", &[]),
    );
    let reply: Reply = Arc::new(move |body, results| {
        let text = body["messages"].to_string();
        let pick = |s: &Vec<Value>| {
            s.get(results)
                .cloned()
                .unwrap_or_else(|| json!({"text": "nothing further"}))
        };
        if text.contains("Task goal: create src/a/a.txt") {
            pick(&a)
        } else if text.contains("Task goal: create src/b/b.txt") {
            pick(&b)
        } else if text.contains("Task goal: create src/c/c.txt") {
            pick(&d)
        } else {
            pick(&parent)
        }
    });
    let (base, seen) = scripted_model_fn(reply).await;
    let dir = tempfile::tempdir().unwrap();
    let mut env = model_env(&base);
    env.push(("MODBIT_CAPACITY".into(), "model=4,provider=8".into()));
    env.push(("MODBIT_REGISTRY_KEYS".into(), keys));
    let refs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let core = CoreProcess::spawn_with_env(dir.path(), &refs);
    let mut c = core.client().await;
    let ack = c
        .command(envelope(
            rand_id(),
            "ActivateModelRegistry",
            ActivateModelRegistry {
                signed_json: signed,
                expected_generation: String::new(),
            }
            .encode_to_vec(),
        ))
        .await
        .unwrap();
    let r: ModelRegistryView = Client::result(&ack).unwrap();
    assert!(r.active, "{r:?}");
    let (session, g) = session_with_lease(&mut c, 0x31).await;
    let _approver = spawn_approver(&core, &session, g).await;
    let task = create_task(
        &mut c,
        &session,
        g,
        &root,
        0x32,
        "local_trusted",
        "delegate three files",
    )
    .await;
    let ack = c
        .command(envelope_fenced(
            id16(0x33),
            "StartTask",
            modbit_protocol::v1::StartTask {
                task_id: Some(task.clone()),
                endpoint: String::new(),
                model: "gpt-5-mini".into(),
                max_turns: 60,
                max_tool_calls: 0,
                max_no_progress_turns: 6,
                skills: vec![],
                ..Default::default()
            }
            .encode_to_vec(),
            g,
        ))
        .await
        .unwrap();
    let _: modbit_protocol::v1::TaskRunStarted = Client::result(&ack).unwrap();
    let st = wait_task(&mut c, &task, 240).await;
    let events = replay(&core, &session).await;
    let parent_id = hex_id(&task);
    let results: Vec<&Value> = events
        .iter()
        .filter(|e| e["event_type"] == "SubagentResultRecorded")
        .map(|e| &e["payload"]["payload"])
        .collect();
    let brief: Vec<String> = events
        .iter()
        .filter(|e| {
            matches!(
                e["event_type"].as_str().unwrap_or(""),
                "SubagentResultRecorded"
                    | "SubagentAdmissionRefused"
                    | "SubagentAdmitted"
                    | "WorkNodesChanged"
                    | "TaskNeedsAttention"
                    | "TaskFailed"
            )
        })
        .map(|e| format!("{} {}", e["event_type"], e["payload"]["payload"]))
        .collect();
    assert!(!st.loop_alive, "{st:?}\n{brief:#?}");

    let admitted: std::collections::HashMap<String, String> = events
        .iter()
        .filter(|e| e["event_type"] == "SubagentAdmitted")
        .map(|e| {
            let p = &e["payload"]["payload"];
            (
                p["work_node"].as_str().unwrap().to_owned(),
                p["child_task_id"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        admitted
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>(),
        ["wa", "wb", "wd"].iter().map(|s| (*s).to_owned()).collect(),
        "{brief:#?}"
    );
    let result_of = |node: &str| -> &Value {
        results
            .iter()
            .rev()
            .find(|p| p["work_node"] == node)
            .copied()
            .unwrap_or_else(|| panic!("no result envelope for {node}: {brief:#?}"))
    };

    // 1. Every envelope's outcome equals the child's own accounting record.
    for node in ["wa", "wb", "wd"] {
        let env = result_of(node);
        let o = &env["outcome"];
        assert!(
            o.is_object(),
            "{node}: the envelope carries no outcome: {env}"
        );
        let record = outcome(&mut c, &admitted[node]).await;
        assert_equals_record(node, o, &record);
        assert!(
            o["cost_minor"].as_u64().unwrap() > 0,
            "{node}: a priced run costs something"
        );
        assert!(
            o["wall_clock_ms"].as_u64().unwrap() > 0,
            "{node}: a run takes time"
        );
    }

    // 2. The verified child closed its node, with the envelope as evidence,
    //    and carried what the parent expected and what the child proposed.
    let nodes = work_nodes(&events, &parent_id);
    let wa = result_of("wa");
    assert_eq!(wa["status"], "COMPLETED", "{wa}");
    assert_eq!(wa["outcome"]["verification"], "PASSED", "{wa}");
    assert_eq!(wa["outcome"]["verified"], true, "{wa}");
    assert_eq!(wa["outcome"]["first_pass"], true, "{wa}");
    assert_eq!(nodes["wa"]["status"], "DONE", "{:#?}", nodes["wa"]);
    let evidence = format!("result:{}", wa["result_ref"].as_str().unwrap());
    assert!(
        nodes["wa"]["evidence_refs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r == &json!(evidence)),
        "the node's evidence is the envelope: {:#?}",
        nodes["wa"]
    );
    assert_eq!(
        wa["proposed_follow_ups"],
        json!(["add a test for src/a/a.txt"]),
        "{wa}"
    );

    // ... and what the parent expected of the delegation is recorded with it,
    //    beside what the child changed.
    let kept = result_object(dir.path(), wa);
    assert_eq!(kept["expected_artifacts"], json!(["src/a/a.txt"]), "{kept}");
    assert_eq!(
        kept["expected_verification"], "the repository check passes",
        "{kept}"
    );
    assert_eq!(kept["artifacts"], json!(["src/a/a.txt"]), "{kept}");
    assert_eq!(kept["outcome"], wa["outcome"], "{kept}");
    // A delegation that stated no expectation records none.
    let kept = result_object(dir.path(), result_of("wb"));
    assert!(
        kept["expected_artifacts"]
            .as_array()
            .is_none_or(Vec::is_empty)
            && kept["expected_verification"]
                .as_str()
                .is_none_or(str::is_empty),
        "{kept}"
    );

    // 3. The child whose verification failed did not close its node, though
    //    it called its work done, verified and ready to merge.
    let wb = result_of("wb");
    assert_eq!(wb["outcome"]["verified"], false, "{wb}");
    assert_ne!(wb["outcome"]["verification"], "PASSED", "{wb}");
    assert_ne!(nodes["wb"]["status"], "DONE", "{:#?}", nodes["wb"]);
    for (id, n) in &nodes {
        if n["status"] == "DONE" {
            let child = &admitted[id];
            let record = outcome(&mut c, child).await;
            assert_eq!(
                record["request"]["verified_success"], true,
                "{id} is DONE on an unverified child"
            );
        }
    }

    // 4. The spawn on a node with an open dependency was refused with its
    //    typed reason, nothing was admitted for it, and the model was told.
    let refused: Vec<&Value> = events
        .iter()
        .filter(|e| e["event_type"] == "SubagentAdmissionRefused")
        .map(|e| &e["payload"]["payload"])
        .collect();
    assert_eq!(refused.len(), 1, "{refused:#?}");
    assert_eq!(refused[0]["code"], "WORK_DEPENDENCY_OPEN", "{refused:#?}");
    assert_eq!(refused[0]["stage"], "WORK_GRAPH", "{refused:#?}");
    assert!(
        refused[0]["detail"].as_str().unwrap().contains("wb ("),
        "the refusal names the open dependency: {refused:#?}"
    );
    assert!(!nodes.contains_key("wc"), "a refused spawn leaves no node");
    let told = seen
        .lock()
        .unwrap()
        .iter()
        .any(|b| b["messages"].to_string().contains("WORK_DEPENDENCY_OPEN"));
    assert!(told, "the parent's model saw the typed refusal");
    // ... while the spawn whose dependency was done was admitted and settled.
    assert_eq!(nodes["wd"]["status"], "DONE", "{:#?}", nodes["wd"]);

    // 5. The parent's model read the measured outcome through agent.wait.
    let read = seen.lock().unwrap().iter().any(|b| {
        let t = b["messages"].to_string();
        t.contains("cost_minor") && t.contains("first_pass")
    });
    assert!(read, "agent.wait returns the outcome to the parent");

    // 6. A child that has its result keeps it: cancelling its task later,
    //    and again, records no second envelope and reopens no node.
    for _ in 0..2 {
        assert!(!cancel_task(&mut c, &admitted["wa"], g).await);
    }
    let events = replay(&core, &session).await;
    let of_wa: Vec<Value> = envelopes(&events)
        .into_iter()
        .filter(|e| e["work_node"] == "wa")
        .collect();
    assert_eq!(of_wa.len(), 1, "{of_wa:#?}");
    assert_eq!(of_wa[0]["status"], "COMPLETED");
    assert_eq!(work_nodes(&events, &parent_id)["wa"], nodes["wa"]);
    let agent = of_wa[0]["agent_id"].as_str().unwrap();
    assert_eq!(agent_status(&events, agent), "COMPLETED");
}

const LOGIN: &str = "def login(u, p):\n    return u == 'a'\n";

/// A registry with a solver and a reviewer on different models.
fn reviewed_registry(key: &ed25519_dalek::SigningKey) -> String {
    use ed25519_dalek::Signer;
    use modbit_providers::registry::{
        Economics, Governance, Latency, QualityFloor, REGISTRY_SCHEMA_VERSION, RegistryDocument,
        RegistryEntry, SignedRegistry,
    };
    let now = modbit_domain::Timestamp::now().0;
    let entry = |model: &str, roles: &[&str], input: u64, output: u64| RegistryEntry {
        endpoint: "openai".into(),
        provider: "openai".into(),
        family: "gpt-5".into(),
        model: model.into(),
        roles: roles.iter().map(|r| (*r).to_owned()).collect(),
        input_modalities: vec!["text".into()],
        context_tokens: 400_000,
        max_output_tokens: 64_000,
        tools: true,
        vision: false,
        reasoning: true,
        structured_output: true,
        economics: Economics {
            input_per_mtok_minor: input,
            output_per_mtok_minor: output,
            currency: "USD".into(),
            scale: 2,
            cached_input_per_mtok_minor: None,
            cache_write_per_mtok_minor: None,
            cache_ttl_ms: None,
        },
        latency: Latency {
            p50_ms: 900,
            p95_ms: 4_200,
        },
        governance: Governance {
            data_residency: "us".into(),
            retains_prompts: false,
            allowed_profiles: vec![],
        },
        revoked: false,
        fallbacks: vec![],
    };
    let document = RegistryDocument {
        promotion: None,
        schema_version: REGISTRY_SCHEMA_VERSION,
        registry_generation: "registry-px220-review".into(),
        stats_version: "stats-1".into(),
        issued_at_ms: now - 60_000,
        expires_at_ms: now + 86_400_000,
        quality_floors: vec![QualityFloor {
            mode: "auto".into(),
            min_quality: 0.72,
            max_cost_minor: 5_000,
            currency: "USD".into(),
            scale: 2,
        }],
        entries: vec![
            entry("gpt-5-mini", &["solver"], 25, 200),
            entry("gpt-5", &["solver", "reviewer"], 125, 1_000),
        ],
    };
    let json = serde_json::to_string(&document).unwrap();
    serde_json::to_string(&SignedRegistry {
        key_id: "ops".into(),
        signature_hex: hex::encode(key.sign(json.as_bytes()).to_bytes()),
        document_json: json,
    })
    .unwrap()
}

/// A child whose change is risky has ended and left its envelope; the
/// reviewer its change requires, where this host can run one, is held.
struct Risky {
    _repo: tempfile::TempDir,
    _dir: tempfile::TempDir,
    _hold: tempfile::TempDir,
    _approver: tokio::task::JoinHandle<()>,
    _core: CoreProcess,
    c: Client,
    events: Vec<Value>,
    /// The parent's task.
    parent: String,
    /// The child's envelope.
    result: Value,
    release: std::path::PathBuf,
    seen: Seen,
}

/// Run one such child on a Core with `extra` in its environment.
#[allow(clippy::too_many_lines)]
async fn risky_child(extra: &[(&str, &str)]) -> Risky {
    use sha2::Digest;
    let key = ed25519_dalek::SigningKey::from_bytes(&[221u8; 32]);
    let keys = format!("ops:{}", hex::encode(key.verifying_key().to_bytes()));
    let (repo, root) = plain_repo(&[
        ("src/auth/login.py", LOGIN),
        ("db/migrations/001_init.sql", "create table t (id int);\n"),
        (
            "tests/test_login.py",
            "def test_login():\n    assert True\n",
        ),
        ("notes.md", "notes\n"),
        (
            ".modbit/verification.json",
            "{\"commands\": [{\"id\": \"gate\", \"argv\": [\"git\", \"grep\", \"-q\", \"validated\", \"--\", \"src/auth/login.py\"]}]}",
        ),
    ]);
    let hash = hex::encode(sha2::Sha256::digest(LOGIN.as_bytes()));
    let files = json!(["src/auth/login.py", "db/migrations/002_add.sql"]);
    let child = vec![
        json!({"calls": [{"name": "plan.update", "args": {"outcome": "validate the login and add the migration", "expected_files": files, "verification": ["git grep -q validated -- src/auth/login.py"]}}]}),
        json!({"calls": [{"name": "fs.read", "args": {"path": "src/auth/login.py"}}]}),
        json!({"calls": [{"name": "change.apply", "args": {"path": "src/auth/login.py", "op": "replace", "content": "def login(u, p):\n    # validated\n    return u == 'a' and p\n", "expected_content_hash": hash}}]}),
        json!({"calls": [{"name": "change.apply", "args": {"path": "db/migrations/002_add.sql", "op": "create", "content": "alter table t add column name text;\n"}}]}),
        // The migration is declared again once it exists (diff invariant DI-2).
        json!({"calls": [{"name": "plan.update", "args": {"outcome": "validate the login and add the migration", "expected_files": files, "verification": ["git grep -q validated -- src/auth/login.py"], "reason": "the migration is part of the plan"}}]}),
        json!({"calls": [{"name": "test.run", "args": {"argv": ["git", "grep", "-q", "validated", "--", "src/auth/login.py"], "inherit_env": true}}]}),
        json!({"calls": [{"name": "task.complete", "args": {"summary": "validated login, migration added, all verified", "self_review": {"findings": []}, "verification": ["git grep -q validated -- src/auth/login.py"]}}]}),
    ];
    let parent = vec![
        json!({"calls": [{"name": "plan.update", "args": {"outcome": "note", "expected_files": ["notes.md"], "protected_effects": ["git.merge"]}}]}),
        json!({"calls": [{"name": "agent.spawn", "args": {"idempotency_key": "k1", "objective": "harden the login", "write_scope": ["src/auth/", "db/migrations/"], "work_node": "wa", "max_turns": 12}}]}),
        json!({"calls": [{"name": "agent.wait", "args": {"idempotency_key": "k1", "timeout_ms": 60000}}]}),
        json!({"calls": [{"name": "agent.wait", "args": {"idempotency_key": "k1", "timeout_ms": 60000}}]}),
    ];
    let hold = tempfile::tempdir().unwrap();
    let release = hold.path().join("release-the-review");
    let wait_file = release.to_string_lossy().into_owned();
    let reply: Reply = Arc::new(move |body, results| {
        let text = body["messages"].to_string();
        if body["model"] == "gpt-5" && text.contains("[REVIEW BRIEF]") {
            return if results == 0 {
                json!({"calls": [{"name": "fs.read", "args": {"path": "src/auth/login.py"}}], "wait_file": wait_file})
            } else {
                json!({"calls": [{"name": "review.report", "args": {"verdict": "PASS", "confidence": 85, "summary": "reviewed", "findings": [], "unresolved_questions": []}}]})
            };
        }
        let script = if text.contains("Task goal: harden the login") {
            &child
        } else {
            &parent
        };
        script
            .get(results)
            .cloned()
            .unwrap_or_else(|| json!({"text": "nothing further"}))
    });
    let (base, seen) = scripted_model_fn(reply).await;
    let dir = tempfile::tempdir().unwrap();
    let mut env = model_env(&base);
    env.push(("MODBIT_CAPACITY".into(), "model=4,provider=8".into()));
    env.push(("MODBIT_REGISTRY_KEYS".into(), keys));
    let mut refs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    refs.extend_from_slice(extra);
    let core = CoreProcess::spawn_with_env(dir.path(), &refs);
    let mut c = core.client().await;
    let ack = c
        .command(envelope(
            rand_id(),
            "ActivateModelRegistry",
            ActivateModelRegistry {
                signed_json: reviewed_registry(&key),
                expected_generation: String::new(),
            }
            .encode_to_vec(),
        ))
        .await
        .unwrap();
    let view: ModelRegistryView = Client::result(&ack).unwrap();
    assert!(view.active, "{view:?}");
    let (session, g) = session_with_lease(&mut c, 0x51).await;
    let approver = spawn_approver(&core, &session, g).await;
    let task = create_task(
        &mut c,
        &session,
        g,
        &root,
        0x52,
        "local_trusted",
        "delegate the login",
    )
    .await;
    let ack = c
        .command(envelope_fenced(
            id16(0x53),
            "StartTask",
            modbit_protocol::v1::StartTask {
                task_id: Some(task.clone()),
                endpoint: String::new(),
                model: String::new(),
                max_turns: 40,
                max_tool_calls: 0,
                max_no_progress_turns: 6,
                skills: vec![],
                ..Default::default()
            }
            .encode_to_vec(),
            g,
        ))
        .await
        .unwrap();
    let _: modbit_protocol::v1::TaskRunStarted = Client::result(&ack).unwrap();
    // The child's envelope arrives while the reviewer is still held.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let events = loop {
        let events = replay(&core, &session).await;
        if events
            .iter()
            .any(|e| e["event_type"] == "SubagentResultRecorded")
        {
            break events;
        }
        let brief: Vec<String> = events
            .iter()
            .map(|e| e["event_type"].as_str().unwrap_or("").to_owned())
            .filter(|t| {
                t.starts_with("Subagent") || t.starts_with("Review") || t.starts_with("Task")
            })
            .collect();
        assert!(
            std::time::Instant::now() < deadline,
            "no envelope: {brief:#?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    };
    let result = envelopes(&events).remove(0);
    Risky {
        _repo: repo,
        _dir: dir,
        _hold: hold,
        _approver: approver,
        _core: core,
        c,
        events,
        parent: hex_id(&task),
        result,
        release,
        seen,
    }
}

impl Risky {
    /// What holds whether or not a reviewer could be started: the child
    /// called itself done and its check passed, and that closes nothing.
    fn assert_unverified_and_blocked(&self) -> Value {
        let r = &self.result;
        let child_trail: Vec<String> = self
            .seen
            .lock()
            .unwrap()
            .iter()
            .rfind(|b| {
                b["messages"]
                    .to_string()
                    .contains("Task goal: harden the login")
            })
            .map(|b| {
                b["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|m| m["role"] == "tool")
                    .map(|m| {
                        let t = m["content"].to_string();
                        t[..t.len().min(300)].to_owned()
                    })
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(
            r["status"], "COMPLETED",
            "the child called itself done: {r}\n{child_trail:#?}"
        );
        assert_eq!(
            r["outcome"]["verification"], "PASSED",
            "its completion check passed: {r}"
        );
        assert_eq!(r["outcome"]["verified"], false, "{r}");
        let wa = work_nodes(&self.events, &self.parent)["wa"].clone();
        assert_eq!(
            wa["status"], "BLOCKED",
            "an unverified child does not close its node: {wa:#?}"
        );
        assert!(
            wa["blockers"][0]
                .as_str()
                .unwrap()
                .contains("without a verified outcome"),
            "{wa:#?}"
        );
        assert_eq!(
            wa["evidence_refs"],
            json!([format!("result:{}", r["result_ref"].as_str().unwrap())]),
            "the envelope is the node's evidence: {wa:#?}"
        );
        wa
    }

    /// The host has no review sandbox: the obligation stands, no reviewer
    /// was started, and the envelope, the record written with the child's
    /// end and the record derived now all say exactly that.
    async fn assert_review_unmet(&mut self) {
        let wa = self.assert_unverified_and_blocked();
        assert!(
            wa["blockers"][0]
                .as_str()
                .unwrap()
                .contains("independent review"),
            "the parent is told what is missing: {wa:#?}"
        );
        let stays: Vec<&Value> = self
            .events
            .iter()
            .filter(|e| e["event_type"] == "RouteReevaluated")
            .map(|e| &e["payload"]["payload"])
            .filter(|p| p["boundary"] == "REVIEW")
            .collect();
        assert_eq!(stays.len(), 1, "{stays:#?}");
        assert_eq!(stays[0]["decision"], "STAY", "{stays:#?}");
        assert!(
            stays[0]["reason"]
                .as_str()
                .unwrap()
                .contains("SANDBOX_UNAVAILABLE"),
            "{stays:#?}"
        );
        assert!(
            !self
                .events
                .iter()
                .any(|e| e["event_type"] == "ReviewLegActivated"),
            "no reviewer was started"
        );
        let o = self.result["outcome"].clone();
        assert_eq!(o["review_pending"], false, "no review is under way: {o}");
        assert_eq!(o["review_unmet"], true, "the obligation stands: {o}");
        let child = self.result["child_task_id"].as_str().unwrap().to_owned();
        let (derived, recorded) = outcomes(&mut self.c, &child).await;
        assert_equals_record("derived", &o, &derived);
        assert_equals_record("recorded", &o, &recorded);
        assert_eq!(derived["request"], recorded["request"]);
        let r = &derived["request"];
        assert_eq!(r["verification"], "PASSED", "what the checks showed: {r}");
        assert_eq!(r["verified_success"], false, "{r}");
        assert_eq!(r["final_outcome"], "open", "{r}");
    }
}

/// A child can end `COMPLETED` with its completion check passed and still
/// not be verified: its change is risky, so an independent review of its
/// candidate is under way. Its status and its summary say done; its
/// accounting record does not say verified. The node it owned is not closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_220_a_completed_child_under_review_does_not_close_the_node_it_owned() {
    let mut risky = risky_child(&[]).await;
    if cfg!(windows) {
        // No review sandbox on this host: no review is ever under way.
        risky.assert_review_unmet().await;
        return;
    }
    assert!(!risky.release.exists(), "the reviewer has not been let go");
    risky.assert_unverified_and_blocked();
    let r = risky.result.clone();
    assert_eq!(
        r["outcome"]["review_pending"], true,
        "its candidate is under review: {r}"
    );
    assert_eq!(r["outcome"]["review_unmet"], false, "{r}");
    let record = outcome(&mut risky.c, r["child_task_id"].as_str().unwrap()).await;
    assert_eq!(
        record["request"]["review_pending"], true,
        "{}",
        record["request"]
    );
    assert_eq!(
        record["request"]["review_unmet"], false,
        "{}",
        record["request"]
    );
    std::fs::write(&risky.release, b"go").unwrap();
}

/// The same child where the host has no review sandbox (always so on
/// Windows; switched off here elsewhere): the review its change requires
/// cannot run. Nothing is pending, and nothing is verified either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_220_a_child_whose_required_review_cannot_run_does_not_close_its_node() {
    risky_child(&[("MODBIT_REVIEW_SANDBOX_DISABLE", "1")])
        .await
        .assert_review_unmet()
        .await;
}

/// A committed repository with no verification command at all.
fn unchecked_repo(files: &[(&str, &str)]) -> (tempfile::TempDir, String) {
    let repo = tempfile::tempdir().unwrap();
    for (p, c) in files {
        let path = repo.path().join(p);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, c).unwrap();
    }
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["config", "core.autocrlf", "false"],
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
            std::process::Command::new("git")
                .arg("-C")
                .arg(repo.path())
                .args(&args)
                .status()
                .unwrap()
                .success()
        );
    }
    let root = repo
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_owned();
    (repo, root)
}

/// In a repository with no check the Core refuses the child's completion,
/// so the child cannot end `COMPLETED`: its envelope says it is unverified
/// and it settles nothing. The node stays the parent's to decide.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_220_a_child_with_no_check_to_pass_cannot_complete_and_settles_nothing() {
    let (_repo, root) = unchecked_repo(&[("notes.md", "notes\n"), ("src/a/.keep", "")]);
    let parent = vec![
        json!({"calls": [{"name": "plan.update", "args": {"outcome": "note", "expected_files": ["notes.md"], "protected_effects": ["git.merge"]}}]}),
        json!({"calls": [{"name": "agent.spawn", "args": {"idempotency_key": "k1", "objective": "create src/a/a.txt", "write_scope": ["src/a/"], "work_node": "wa"}}]}),
        json!({"calls": [{"name": "agent.wait", "args": {"idempotency_key": "k1", "timeout_ms": 60000}}]}),
        json!({"calls": [{"name": "git.merge.abort", "args": {"child": "k1", "discard": true, "reason": "fixture"}}]}),
        json!({"calls": [{"name": "task.complete", "args": {"summary": "done", "self_review": {"findings": []}}}]}),
    ];
    let a = child("src/a", "a.txt", &[]);
    let reply: Reply = Arc::new(move |body, results| {
        let script = if body["messages"]
            .to_string()
            .contains("Task goal: create src/a/a.txt")
        {
            &a
        } else {
            &parent
        };
        script
            .get(results)
            .cloned()
            .unwrap_or_else(|| json!({"text": "nothing further"}))
    });
    let (base, _seen) = scripted_model_fn(reply).await;
    let dir = tempfile::tempdir().unwrap();
    let mut env = model_env(&base);
    env.push(("MODBIT_CAPACITY".into(), "model=4,provider=8".into()));
    let refs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let core = CoreProcess::spawn_with_env(dir.path(), &refs);
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x41).await;
    let _approver = spawn_approver(&core, &session, g).await;
    let task = create_task(
        &mut c,
        &session,
        g,
        &root,
        0x42,
        "local_trusted",
        "delegate one file",
    )
    .await;
    let ack = c
        .command(envelope_fenced(
            id16(0x43),
            "StartTask",
            modbit_protocol::v1::StartTask {
                task_id: Some(task.clone()),
                endpoint: String::new(),
                model: "gpt-5-mini".into(),
                max_turns: 40,
                max_tool_calls: 0,
                max_no_progress_turns: 6,
                skills: vec![],
                ..Default::default()
            }
            .encode_to_vec(),
            g,
        ))
        .await
        .unwrap();
    let _: modbit_protocol::v1::TaskRunStarted = Client::result(&ack).unwrap();
    let st = wait_task(&mut c, &task, 180).await;
    let events = replay(&core, &session).await;
    assert!(!st.loop_alive, "{st:?}");
    let results: Vec<&Value> = events
        .iter()
        .filter(|e| e["event_type"] == "SubagentResultRecorded")
        .map(|e| &e["payload"]["payload"])
        .collect();
    assert_eq!(results.len(), 1, "{results:#?}");
    let r = results[0];
    assert_ne!(r["status"], "COMPLETED", "nothing verified it: {r}");
    assert_eq!(r["work_node"], "wa", "{r}");
    assert_ne!(r["outcome"]["verification"], "PASSED", "{r}");
    assert_eq!(r["outcome"]["verified"], false, "{r}");
    let record = outcome(&mut c, r["child_task_id"].as_str().unwrap()).await;
    assert_eq!(record["request"]["verified_success"], false, "{record}");
    let nodes = work_nodes(&events, &hex_id(&task));
    assert_ne!(nodes["wa"]["status"], "DONE", "{:#?}", nodes["wa"]);
}

/// One parent that delegates, its children and the Core they run on. The
/// Core can be killed and started again on the same data directory.
struct Rig {
    _repo: tempfile::TempDir,
    dir: tempfile::TempDir,
    base: String,
    seen: Seen,
    session: Id,
    task: Id,
    core: CoreProcess,
    c: Client,
    g: Option<u64>,
    _approver: tokio::task::JoinHandle<()>,
}

/// Start `parent` on a Core with `fault` in its environment. `children` are
/// scripts by the goal that selects them.
async fn rig(parent: Vec<Value>, children: Vec<(&str, Vec<Value>)>, fault: &[(&str, &str)]) -> Rig {
    // The check passes until src/b/b.txt is overwritten.
    let (repo, root) = plain_repo(&[
        ("notes.md", "notes\n"),
        ("src/a/.keep", ""),
        ("src/b/b.txt", GOOD),
        (
            ".modbit/verification.json",
            "{\"commands\": [{\"id\": \"good-b\", \"argv\": [\"git\", \"grep\", \"-q\", \"good\", \"--\", \"src/b/b.txt\"]}]}",
        ),
    ]);
    let children: Vec<(String, Vec<Value>)> = children
        .into_iter()
        .map(|(goal, script)| (format!("Task goal: {goal}"), script))
        .collect();
    let reply: Reply = Arc::new(move |body, results| {
        let text = body["messages"].to_string();
        children
            .iter()
            .find(|(goal, _)| text.contains(goal.as_str()))
            .map_or(&parent, |(_, script)| script)
            .get(results)
            .cloned()
            .unwrap_or_else(|| json!({"text": "nothing further"}))
    });
    let (base, seen) = scripted_model_fn(reply).await;
    let dir = tempfile::tempdir().unwrap();
    let core = spawn_core(dir.path(), &base, fault);
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x61).await;
    let approver = spawn_approver(&core, &session, g).await;
    let task = create_task(
        &mut c,
        &session,
        g,
        &root,
        0x62,
        "local_trusted",
        "delegate the work",
    )
    .await;
    start(&mut c, &task, g).await;
    Rig {
        _repo: repo,
        dir,
        base,
        seen,
        session,
        task,
        core,
        c,
        g,
        _approver: approver,
    }
}

fn spawn_core(data: &std::path::Path, base: &str, fault: &[(&str, &str)]) -> CoreProcess {
    let mut env = model_env(base);
    env.push(("MODBIT_CAPACITY".into(), "model=4,provider=8".into()));
    let mut refs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    refs.extend_from_slice(fault);
    CoreProcess::spawn_with_env(data, &refs)
}

/// `StartTask`, which also resumes a suspended one; whether it did.
async fn start(c: &mut Client, task: &Id, g: Option<u64>) -> bool {
    let ack = c
        .command(envelope_fenced(
            rand_id(),
            "StartTask",
            modbit_protocol::v1::StartTask {
                task_id: Some(task.clone()),
                endpoint: String::new(),
                model: "gpt-5-mini".into(),
                max_turns: 40,
                max_tool_calls: 0,
                max_no_progress_turns: 6,
                skills: vec![],
                ..Default::default()
            }
            .encode_to_vec(),
            g,
        ))
        .await
        .unwrap();
    let r: modbit_protocol::v1::TaskRunStarted = Client::result(&ack).unwrap();
    r.resumed
}

impl Rig {
    /// Wait for the injected fault to take the Core down at its point.
    async fn wait_for_death(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while !self.core.has_exited() {
            assert!(
                std::time::Instant::now() < deadline,
                "the fault point was never reached"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// The same data directory under a new Core, killed first if it lives.
    async fn restart(&mut self) {
        self.core.kill();
        self.core = spawn_core(self.dir.path(), &self.base, &[]);
        self.c = self.core.client().await;
        let ack = self
            .c
            .command(envelope(
                rand_id(),
                "AcquireSessionLease",
                modbit_protocol::v1::AcquireSessionLease {
                    session_id: Some(self.session.clone()),
                    owner: "after-the-kill".into(),
                }
                .encode_to_vec(),
            ))
            .await
            .unwrap();
        let l: modbit_protocol::v1::SessionLeaseAcquired = Client::result(&ack).unwrap();
        self.g = Some(l.lease_generation);
        self._approver = spawn_approver(&self.core, &self.session, self.g).await;
    }

    async fn resume(&mut self) {
        assert!(start(&mut self.c, &self.task, self.g).await, "resumed");
    }

    async fn events(&self) -> Vec<Value> {
        replay(&self.core, &self.session).await
    }

    /// The log once the parked child has left its interim envelope.
    async fn until_parked(&self) -> Vec<Value> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        loop {
            let events = self.events().await;
            if envelopes(&events).iter().any(|e| e["status"] == "PARKED") {
                return events;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the child never parked: {:#?}",
                brief(&events)
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    /// The parent's run over, and the log as it then stands.
    async fn finish(&mut self) -> Vec<Value> {
        let st = wait_task(&mut self.c, &self.task, 180).await;
        let events = self.events().await;
        assert!(
            !st.loop_alive && st.state == "ReadyForReview",
            "the parent completes: {st:?}\n{:#?}\n{:#?}",
            brief(&events),
            self.tool_results()
        );
        events
    }

    /// What the parent's model was last told by its tools, shortened.
    fn tool_results(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .rfind(|b| {
                b["messages"]
                    .to_string()
                    .contains("Task goal: delegate the work")
            })
            .map(|b| {
                b["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|m| m["role"] == "tool")
                    .map(|m| m["content"].to_string().chars().take(4_000).collect())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// The delegation's events, for a failure message.
fn brief(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .filter(|e| {
            let t = e["event_type"].as_str().unwrap_or_default();
            t.starts_with("Subagent")
                || t.starts_with("Task")
                || (t.starts_with("Run") && t != "RunStepStarted")
                || t == "WorkNodesChanged"
                || t == "AgentNodeTransitioned"
        })
        .map(|e| {
            format!(
                "{} {} {}",
                e["task_id"].as_str().unwrap_or_default(),
                e["event_type"],
                e["payload"]["payload"]
            )
            .chars()
            .take(500)
            .collect()
        })
        .collect()
}

/// The child admitted for work node `node`: its agent and its task.
fn admitted(events: &[Value], node: &str) -> (String, String) {
    events
        .iter()
        .filter(|e| e["event_type"] == "SubagentAdmitted")
        .map(|e| &e["payload"]["payload"])
        .find(|p| p["work_node"] == node)
        .map(|p| {
            (
                p["agent_id"].as_str().unwrap().to_owned(),
                p["child_task_id"].as_str().unwrap().to_owned(),
            )
        })
        .unwrap_or_else(|| panic!("no child for {node}: {:#?}", brief(events)))
}

fn envelopes(events: &[Value]) -> Vec<Value> {
    events
        .iter()
        .filter(|e| e["event_type"] == "SubagentResultRecorded")
        .map(|e| e["payload"]["payload"].clone())
        .collect()
}

/// Where `agent` stands on its parent's graph, from the log.
fn agent_status(events: &[Value], agent: &str) -> String {
    events
        .iter()
        .rev()
        .filter(|e| e["event_type"] == "AgentNodeTransitioned")
        .map(|e| &e["payload"]["payload"])
        .find(|p| p["agent_id"] == agent)
        .map(|p| p["to"].as_str().unwrap().to_owned())
        .unwrap_or_default()
}

/// How many times work node `id` of `task` was recorded in `status`.
fn settlements(events: &[Value], task: &str, id: &str, status: &str) -> usize {
    events
        .iter()
        .filter(|e| e["event_type"] == "WorkNodesChanged" && e["task_id"] == task)
        .flat_map(|e| {
            e["payload"]["payload"]["changed"]
                .as_array()
                .unwrap()
                .clone()
        })
        .filter(|n| n["id"] == id && n["status"] == status)
        .count()
}

fn plan_step() -> Value {
    json!({"calls": [{"name": "plan.update", "args": {"outcome": "note", "expected_files": ["notes.md"], "protected_effects": ["git.merge"]}}]})
}

fn spawn_step(node: &str, objective: &str, dir: &str) -> Value {
    json!({"calls": [{"name": "agent.spawn", "args": {"idempotency_key": "k1", "objective": objective, "write_scope": [dir], "work_node": node}}]})
}

fn wait_step() -> Value {
    json!({"calls": [{"name": "agent.wait", "args": {"idempotency_key": "k1", "timeout_ms": 20000}}]})
}

fn complete_step() -> Value {
    json!({"calls": [{"name": "task.complete", "args": {"summary": "done", "self_review": {"findings": []}}}]})
}

/// The Core dies between a child's end and the update of the node it owned:
/// right before the append that holds the envelope, and right after the one
/// that holds the child's terminal events. Either way the restart converges
/// to one envelope and one settlement, the parent reads the result and
/// completes, and another restart adds nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_220_a_core_killed_between_the_childs_end_and_the_node_update_converges() {
    for fault in [
        ("MODBIT_FAULT_KILL_BEFORE_EVENT", "SubagentResultRecorded:1"),
        ("MODBIT_FAULT_KILL_AFTER_EVENT", "TaskReadyForReview:1"),
    ] {
        // Brought back with its completion accepted and its end lost, the
        // child's model is asked again, and completes again.
        let mut script = child("src/a", "a.txt", &["add a test for src/a/a.txt"]);
        script.push(script[2].clone());
        let mut rig = rig(
            vec![
                plan_step(),
                spawn_step("wa", "create src/a/a.txt", "src/a/"),
                wait_step(),
                json!({"calls": [{"name": "git.merge.abort", "args": {"child": "k1", "discard": true, "reason": "fixture"}}]}),
                complete_step(),
            ],
            vec![("create src/a/a.txt", script)],
            &[fault],
        )
        .await;
        rig.wait_for_death().await;
        rig.restart().await;
        // The child's end and the parent's record of it are one append: the
        // log holds both or neither, before anything is resumed.
        let events = rig.events().await;
        let (agent, child_task) = admitted(&events, "wa");
        let child_log = child_task.replace('-', "");
        let ended = events
            .iter()
            .any(|e| e["event_type"] == "TaskReadyForReview" && e["task_id"] == child_log);
        assert_eq!(
            ended,
            envelopes(&events).len() == 1,
            "{fault:?}: the child ended {ended}, and the parent's record says otherwise: {:#?}",
            brief(&events)
        );
        assert_eq!(ended, fault.0 == "MODBIT_FAULT_KILL_AFTER_EVENT");

        rig.resume().await;
        let events = rig.finish().await;
        let parent = hex_id(&rig.task);
        let check = |events: &[Value]| -> Value {
            let all = envelopes(events);
            assert_eq!(
                all.len(),
                1,
                "{fault:?}: one envelope: {:#?}",
                brief(events)
            );
            assert_eq!(all[0]["status"], "COMPLETED", "{fault:?}: {}", all[0]);
            assert_eq!(all[0]["summary"], "done, verified and ready to merge");
            assert_eq!(
                all[0]["proposed_follow_ups"],
                json!(["add a test for src/a/a.txt"])
            );
            assert_eq!(all[0]["outcome"]["verified"], true, "{fault:?}: {}", all[0]);
            assert_eq!(
                settlements(events, &parent, "wa", "DONE"),
                1,
                "{fault:?}: one settlement: {:#?}",
                brief(events)
            );
            assert_eq!(
                work_nodes(events, &parent)["wa"]["evidence_refs"],
                json!([format!("result:{}", all[0]["result_ref"].as_str().unwrap())]),
                "{fault:?}"
            );
            assert_eq!(agent_status(events, &agent), "COMPLETED", "{fault:?}");
            all[0].clone()
        };
        let result = check(&events);
        let record = outcome(&mut rig.c, &child_task).await;
        assert_equals_record("wa", &result["outcome"], &record);
        assert!(
            rig.tool_results()
                .iter()
                .any(|t| t.contains("status: SUCCESS") && t.contains("first_pass")),
            "{fault:?}: agent.wait handed the result over: {:#?}",
            rig.tool_results()
        );
        // Again: recovery has nothing left to do and does nothing.
        rig.restart().await;
        assert_eq!(check(&rig.events().await), result, "{fault:?}");
    }
}

/// The same window for a child whose check fails: its end and its envelope
/// are on the log together, its node stays open and the agent's node follows
/// the child, so the parent is never left waiting for a child that stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_220_a_core_killed_at_an_unverified_childs_end_leaves_no_closed_node() {
    for fault in [
        ("MODBIT_FAULT_KILL_BEFORE_EVENT", "SubagentResultRecorded:1"),
        ("MODBIT_FAULT_KILL_AFTER_EVENT", "TaskWaiting:1"),
    ] {
        let mut rig = rig(
            vec![
                plan_step(),
                spawn_step("wb", "overwrite src/b/b.txt", "src/b/"),
                wait_step(),
            ],
            vec![("overwrite src/b/b.txt", overwriting_child())],
            &[fault],
        )
        .await;
        rig.wait_for_death().await;
        rig.restart().await;
        let events = rig.events().await;
        let (agent, child_task) = admitted(&events, "wb");
        let parent = hex_id(&rig.task);
        let stopped_itself = fault.0 == "MODBIT_FAULT_KILL_AFTER_EVENT";
        let all = envelopes(&events);
        assert_eq!(
            all.len(),
            usize::from(stopped_itself),
            "{fault:?}: {:#?}",
            brief(&events)
        );
        assert_eq!(
            agent_status(&events, &agent),
            "WAITING",
            "{fault:?}: the node follows the child: {:#?}",
            brief(&events)
        );
        if stopped_itself {
            assert_eq!(all[0]["outcome"]["verified"], false, "{}", all[0]);
            let record = outcome(&mut rig.c, &child_task).await;
            assert_equals_record("wb", &all[0]["outcome"], &record);
        }
        // Resumed, the child stops short again; the node never closes.
        rig.resume().await;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        let events = loop {
            let events = rig.events().await;
            if envelopes(&events).len() > all.len() {
                break events;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{fault:?}: no envelope after the resume: {:#?}",
                brief(&events)
            );
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        };
        assert_eq!(
            settlements(&events, &parent, "wb", "DONE"),
            0,
            "{fault:?}: {:#?}",
            brief(&events)
        );
        for e in envelopes(&events) {
            assert_eq!(e["outcome"]["verified"], false, "{fault:?}: {e}");
        }
    }
}

/// A child's CANCELLED envelope leaves its node BLOCKED with the reason.
fn assert_cancelled(events: &[Value], parent: &str, agent: &str, why: &str) -> Value {
    let all: Vec<Value> = envelopes(events)
        .into_iter()
        .filter(|e| e["status"] != "PARKED")
        .collect();
    assert_eq!(all.len(), 1, "{why}: {:#?}", brief(events));
    let r = all[0].clone();
    assert_eq!(r["status"], "CANCELLED", "{why}: {r}");
    assert_eq!(r["work_node"], "wa", "{why}: {r}");
    assert_eq!(r["outcome"]["verified"], false, "{why}: {r}");
    assert_eq!(r["outcome"]["final_outcome"], "cancelled", "{why}: {r}");
    let wa = &work_nodes(events, parent)["wa"];
    assert_eq!(wa["status"], "BLOCKED", "{why}: {wa:#?}");
    assert!(
        wa["blockers"][0].as_str().unwrap().contains("cancelled"),
        "{why}: {wa:#?}"
    );
    assert_eq!(
        wa["evidence_refs"].as_array().unwrap().last().unwrap(),
        &json!(format!("result:{}", r["result_ref"].as_str().unwrap())),
        "{why}: {wa:#?}"
    );
    assert_eq!(settlements(events, parent, "wa", "DONE"), 0, "{why}");
    assert_eq!(agent_status(events, agent), "CANCELLED", "{why}");
    r
}

/// A cancelled child is a terminal child: it leaves one envelope equal to its
/// record and a node that is blocked, not done and not still active - when
/// its loop ends it, when it had no loop because it was parked, when the Core
/// died before the loop could end it, and when a client cancelled the parked
/// child's own task instead of its parent doing it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_220_a_cancelled_child_leaves_its_envelope_and_a_blocked_node() {
    let cancel = json!({"calls": [{"name": "agent.cancel", "args": {"idempotency_key": "k1", "reason": "no longer needed"}}]});
    let park = json!({"calls": [{"name": "agent.park", "args": {"idempotency_key": "k1"}}]});
    let spawn = || spawn_step("wa", "create src/a/a.txt", "src/a/");
    let collect = json!({"calls": [{"name": "agent.wait", "args": {"idempotency_key": "k1", "timeout_ms": 15000}}]});
    let none: &[(&str, &str)] = &[];
    // The parent's next answer comes only once a client has cancelled.
    let hold = tempfile::tempdir().unwrap();
    let held = |name: &str| {
        let path = hold.path().join(name);
        let mut step = collect.clone();
        step["wait_file"] = json!(path.to_string_lossy());
        (Some(path), step)
    };
    let (live, live_step) = held("live");
    let (dead, dead_step) = held("dead");
    for (why, parent, fault, client) in [
        (
            "a running child",
            vec![
                plan_step(),
                spawn(),
                cancel.clone(),
                collect.clone(),
                complete_step(),
            ],
            none,
            None,
        ),
        (
            "a parked child",
            vec![
                plan_step(),
                spawn(),
                park.clone(),
                collect.clone(),
                cancel.clone(),
                collect.clone(),
                complete_step(),
            ],
            none,
            None,
        ),
        (
            "a child whose Core died before it ended",
            vec![
                plan_step(),
                spawn(),
                cancel.clone(),
                collect.clone(),
                complete_step(),
            ],
            &[("MODBIT_FAULT_KILL_BEFORE_EVENT", "RunCancelled:1")][..],
            None,
        ),
        (
            "a parked child whose Core died as it was cancelled",
            vec![
                plan_step(),
                spawn(),
                park.clone(),
                collect.clone(),
                cancel,
                collect.clone(),
                complete_step(),
            ],
            &[("MODBIT_FAULT_KILL_AFTER_EVENT", "TaskCancelled:1")][..],
            None,
        ),
        (
            "a parked child a client cancelled",
            vec![
                plan_step(),
                spawn(),
                park.clone(),
                collect.clone(),
                live_step,
                complete_step(),
            ],
            none,
            live,
        ),
        (
            "a parked child whose Core died as a client cancelled it",
            vec![
                plan_step(),
                spawn(),
                park,
                collect.clone(),
                dead_step,
                complete_step(),
            ],
            &[("MODBIT_FAULT_KILL_AFTER_EVENT", "TaskCancelled:1")][..],
            dead,
        ),
    ] {
        // The child's second answer never comes: it is running, and has
        // changed nothing, when the parent acts on it.
        let dir = tempfile::tempdir().unwrap();
        let never = dir.path().join("never").to_string_lossy().into_owned();
        let mut script = child("src/a", "a.txt", &[]);
        script[1]["wait_file"] = json!(never);
        let mut rig = rig(parent, vec![("create src/a/a.txt", script)], fault).await;
        if let Some(release) = &client {
            let parked = rig.until_parked().await;
            let (_, child_task) = admitted(&parked, "wa");
            if fault.is_empty() {
                assert!(!cancel_task(&mut rig.c, &child_task, rig.g).await);
            } else {
                // The Core goes down with the command; the parent is not
                // running when the client says it again.
                let payload = CancelTask {
                    task_id: Some(id_of(&child_task)),
                };
                let sent = envelope_fenced(rand_id(), "CancelTask", payload.encode_to_vec(), rig.g);
                assert!(rig.c.command(sent).await.is_err(), "{why}");
                rig.wait_for_death().await;
                rig.restart().await;
                let events = rig.events().await;
                assert!(
                    envelopes(&events).iter().all(|e| e["status"] == "PARKED"),
                    "{why}: the premise: cancelled and not settled: {:#?}",
                    brief(&events)
                );
                assert!(!cancel_task(&mut rig.c, &child_task, rig.g).await);
            }
            // Settled at once, with nobody's loop to do it; again, nothing.
            let parent = hex_id(&rig.task);
            let (agent, _) = admitted(&parked, "wa");
            let r = assert_cancelled(&rig.events().await, &parent, &agent, why);
            assert!(!cancel_task(&mut rig.c, &child_task, rig.g).await);
            assert_eq!(
                assert_cancelled(&rig.events().await, &parent, &agent, why),
                r,
                "{why}: a repeated cancel adds nothing"
            );
            std::fs::write(release, b"go").unwrap();
            if !fault.is_empty() {
                rig.resume().await;
            }
        } else if !fault.is_empty() {
            rig.wait_for_death().await;
            rig.restart().await;
            rig.resume().await;
        }
        let events = rig.finish().await;
        let parent = hex_id(&rig.task);
        let (agent, child_task) = admitted(&events, "wa");
        let r = assert_cancelled(&events, &parent, &agent, why);
        // The record written with the child's end, the one derived from the
        // log now and the envelope state one outcome and one duration.
        let (derived, recorded) = outcomes(&mut rig.c, &child_task).await;
        assert_equals_record(why, &r["outcome"], &derived);
        assert_equals_record(&format!("{why}, recorded"), &r["outcome"], &recorded);
        assert!(
            rig.tool_results()
                .iter()
                .any(|t| t.contains("status: SUCCESS") && t.contains("CANCELLED")),
            "{why}: agent.wait says the child was cancelled: {:#?}",
            rig.tool_results()
        );
        rig.restart().await;
        assert_eq!(
            assert_cancelled(&rig.events().await, &parent, &agent, why),
            r,
            "{why}: a restart adds nothing"
        );
    }
}

/// A child admitted whose run could not start has failed: its envelope says
/// so, and the node it was given is FAILED, not left active under an agent
/// that will never work it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qual_px_220_a_failed_child_fails_the_node_it_owned_and_never_closes_it() {
    let mut rig = rig(
        vec![
            plan_step(),
            spawn_step("wa", "create src/a/a.txt", "src/a/"),
            wait_step(),
            complete_step(),
        ],
        vec![("create src/a/a.txt", child("src/a", "a.txt", &[]))],
        &[("MODBIT_FAULT_SPAWN", "START")],
    )
    .await;
    let events = rig.finish().await;
    let parent = hex_id(&rig.task);
    let (agent, child_task) = admitted(&events, "wa");
    assert_eq!(
        agent_status(&events, &agent),
        "FAILED",
        "{:#?}",
        brief(&events)
    );
    let all = envelopes(&events);
    assert_eq!(all.len(), 1, "{:#?}", brief(&events));
    let r = &all[0];
    assert_eq!(r["status"], "FAILED", "{r}");
    assert_eq!(r["outcome"]["verified"], false, "{r}");
    let record = outcome(&mut rig.c, &child_task).await;
    assert_equals_record("wa", &r["outcome"], &record);
    let wa = &work_nodes(&events, &parent)["wa"];
    assert_eq!(wa["status"], "FAILED", "{wa:#?}");
    assert!(
        wa["blockers"][0]
            .as_str()
            .unwrap()
            .contains("the child failed"),
        "{wa:#?}"
    );
    assert_eq!(
        wa["evidence_refs"],
        json!([format!("result:{}", r["result_ref"].as_str().unwrap())]),
        "{wa:#?}"
    );
    assert_eq!(settlements(&events, &parent, "wa", "DONE"), 0);
}
