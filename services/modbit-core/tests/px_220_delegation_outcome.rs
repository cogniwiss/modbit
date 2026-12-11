//! PX-220 (QUAL-PX-220) on the real Core: a delegation leaves a record.
//!
//! The child's result envelope carries cost, time, verification verdict and
//! first-pass flag read from the child's own accounting record; the child's
//! terminal result settles the work node it owned, with the envelope as the
//! node's evidence; a child whose verification failed never closes a node,
//! whatever it says about itself; a spawn on a node with an open dependency
//! is refused with a typed reason.
//!
//! Real: the `modbit-core` binary and its socket, the SQLite store, real
//! child tasks in real Git worktrees, the repository's real verification
//! commands, the priced model registry. Stand-in: the model, a scripted
//! OpenAI-compatible server.
#![cfg(unix)]

mod px_common;

use std::sync::Arc;

use modbit_protocol::client::Client;
use modbit_protocol::v1::{
    ActivateModelRegistry, GetRequestOutcome, Id, ModelRegistryView, RequestOutcomeView,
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

async fn outcome(c: &mut Client, task: &str) -> Value {
    let id = Id {
        value: hex::decode(task.replace('-', "")).unwrap(),
    };
    let ack = c
        .command(envelope(
            rand_id(),
            "GetRequestOutcome",
            GetRequestOutcome { task_id: Some(id) }.encode_to_vec(),
        ))
        .await
        .unwrap();
    let v: RequestOutcomeView = Client::result(&ack).unwrap();
    serde_json::from_str(&v.record_json).unwrap()
}

fn child(dir: &str, file: &str, follow_ups: &[&str]) -> Vec<Value> {
    vec![
        json!({"calls": [{"name": "plan.update", "args": {"outcome": "the file exists", "expected_files": [format!("{dir}/{file}")]}}]}),
        json!({"calls": [{"name": "change.apply", "args": {"path": format!("{dir}/{file}"), "op": "replace", "content": "x\n"}}]}),
        json!({"calls": [{"name": "task.complete", "args": {"summary": "done, verified and ready to merge", "follow_ups": follow_ups, "self_review": {"findings": []}}}]}),
    ]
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
    // The repository's one mandatory check fails once src/b/b.txt exists: the
    // child that writes it cannot be verified, whatever its summary says.
    let (_repo, root) = plain_repo(&[
        ("notes.md", "notes\n"),
        ("src/a/.keep", ""),
        ("src/b/.keep", ""),
        ("src/c/.keep", ""),
        (
            ".modbit/verification.json",
            "{\"commands\": [{\"id\": \"no-b\", \"argv\": [\"test\", \"!\", \"-e\", \"src/b/b.txt\"]}]}",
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
        child("src/b", "b.txt", &[]),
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
        let (req, cost) = (&record["request"], &record["cost"]);
        assert_eq!(
            o["cost_minor"], cost["total_minor"],
            "{node}: cost\n{o}\n{cost}"
        );
        assert_eq!(o["subtree_minor"], cost["subtree_minor"], "{node}");
        assert_eq!(o["input_tokens"], cost["input_tokens"], "{node}");
        assert_eq!(o["output_tokens"], cost["output_tokens"], "{node}");
        assert_eq!(o["currency"], cost["currency"], "{node}");
        assert_eq!(
            o["verification"], req["verification"],
            "{node}: verdict\n{o}\n{req}"
        );
        assert_eq!(o["first_pass"], req["first_pass_success"], "{node}");
        assert_eq!(o["final_outcome"], req["final_outcome"], "{node}");
        assert_eq!(
            o["verified"].as_bool().unwrap(),
            req["verified_success"].as_bool().unwrap() && req["final_outcome"] == "pass",
            "{node}"
        );
        assert_eq!(
            o["accounting_version"], record["accounting_version"],
            "{node}"
        );
        // Time is the record's as it stood when the run ended: never more
        // than the record read afterwards, and a real duration.
        let (at_end, later) = (
            o["wall_clock_ms"].as_u64().unwrap(),
            cost["wall_clock_ms"].as_u64().unwrap(),
        );
        assert!(at_end > 0 && at_end <= later, "{node}: {at_end} vs {later}");
        assert!(
            o["cost_minor"].as_u64().unwrap() > 0,
            "{node}: a priced run costs something"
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

/// A child can end `COMPLETED` with its completion check passed and still
/// not be verified: its change is risky, so an independent review of its
/// candidate is under way. Its status and its summary say done; its
/// accounting record does not say verified. The node it owned is not closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::too_many_lines)]
async fn qual_px_220_a_completed_child_under_review_does_not_close_the_node_it_owned() {
    use sha2::Digest;
    let key = ed25519_dalek::SigningKey::from_bytes(&[221u8; 32]);
    let keys = format!("ops:{}", hex::encode(key.verifying_key().to_bytes()));
    let (_repo, root) = plain_repo(&[
        ("src/auth/login.py", LOGIN),
        ("db/migrations/001_init.sql", "create table t (id int);\n"),
        (
            "tests/test_login.py",
            "def test_login():\n    assert True\n",
        ),
        ("check.sh", "grep -q 'validated' src/auth/login.py\n"),
        ("notes.md", "notes\n"),
        (
            ".modbit/verification.json",
            "{\"commands\": [{\"id\": \"gate\", \"argv\": [\"sh\", \"check.sh\"]}]}",
        ),
    ]);
    let hash = hex::encode(sha2::Sha256::digest(LOGIN.as_bytes()));
    let files = json!(["src/auth/login.py", "db/migrations/002_add.sql"]);
    let child = vec![
        json!({"calls": [{"name": "plan.update", "args": {"outcome": "validate the login and add the migration", "expected_files": files, "verification": ["sh check.sh"]}}]}),
        json!({"calls": [{"name": "fs.read", "args": {"path": "src/auth/login.py"}}]}),
        json!({"calls": [{"name": "change.apply", "args": {"path": "src/auth/login.py", "op": "replace", "content": "def login(u, p):\n    # validated\n    return u == 'a' and p\n", "expected_content_hash": hash}}]}),
        json!({"calls": [{"name": "change.apply", "args": {"path": "db/migrations/002_add.sql", "op": "create", "content": "alter table t add column name text;\n"}}]}),
        // The migration is declared again once it exists (diff invariant DI-2).
        json!({"calls": [{"name": "plan.update", "args": {"outcome": "validate the login and add the migration", "expected_files": files, "verification": ["sh check.sh"], "reason": "the migration is part of the plan"}}]}),
        json!({"calls": [{"name": "test.run", "args": {"argv": ["sh", "check.sh"], "inherit_env": true}}]}),
        json!({"calls": [{"name": "task.complete", "args": {"summary": "validated login, migration added, all verified", "self_review": {"findings": []}, "verification": ["sh check.sh"]}}]}),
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
    let refs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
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
    let _approver = spawn_approver(&core, &session, g).await;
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
    let r = events
        .iter()
        .find(|e| e["event_type"] == "SubagentResultRecorded")
        .map(|e| &e["payload"]["payload"])
        .unwrap();
    assert!(!release.exists(), "the reviewer has not been let go");
    let child_trail: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|b| {
            b["messages"]
                .to_string()
                .contains("Task goal: harden the login")
        })
        .next_back()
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
    assert_eq!(
        r["outcome"]["review_pending"], true,
        "its candidate is under review: {r}"
    );
    assert_eq!(r["outcome"]["verified"], false, "{r}");
    let record = outcome(&mut c, r["child_task_id"].as_str().unwrap()).await;
    assert_eq!(
        record["request"]["review_pending"], true,
        "{}",
        record["request"]
    );
    let nodes = work_nodes(&events, &hex_id(&task));
    let wa = &nodes["wa"];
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
    std::fs::write(&release, b"go").unwrap();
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
        .into_owned();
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
