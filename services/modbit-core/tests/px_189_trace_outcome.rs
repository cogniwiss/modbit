//! PX-189 correction: whether a sealed lab trace says `VERIFIED` is the
//! accounting record's to decide (EPR-010), never a second definition in the
//! producer. On the real Core, over its real socket, with real git
//! repositories and the scripted provider:
//!
//! * a run that completes having verified nothing is sealed `FAILED`, a run
//!   whose completion verification passed is sealed `VERIFIED`, and in both
//!   the trace agrees with `GetRequestOutcome`;
//! * a candidate that needs an independent review is not sealed while the
//!   review is pending; it is sealed `FAILED` when the reviewer returns it and
//!   `VERIFIED` when the reviewer passes it; the request leaves one trace;
//! * a candidate whose required review cannot run is open and not verified,
//!   and it is not sealed either until a person decides.
//!
//! The model is a stand-in; the Core, its log, its verification engine, its
//! isolated review and the lab are real.

mod px_common;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use modbit_protocol::client::Client;
use modbit_protocol::v1::{GetRequestOutcome, Id, RequestOutcomeView};
use modbit_skills::evolution::{EvolutionTrace, Lab};
use prost::Message;
use px_common::*;
use serde_json::{Value, json};

/// A committed repository with no verification configuration at all: no
/// check exists that a completion run could pass.
fn bare_repo(files: &[(&str, &str)]) -> (tempfile::TempDir, String) {
    let repo = tempfile::tempdir().unwrap();
    for (p, c) in files {
        std::fs::write(repo.path().join(p), c).unwrap();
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
            Command::new("git")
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

async fn outcome(c: &mut Client, task: &Id) -> Value {
    let ack = c
        .command(envelope(
            rand_id(),
            "GetRequestOutcome",
            GetRequestOutcome {
                task_id: Some(task.clone()),
            }
            .encode_to_vec(),
        ))
        .await
        .unwrap();
    let v: RequestOutcomeView = Client::result(&ack).unwrap();
    serde_json::from_str(&v.record_json).unwrap()
}

/// What one scripted run left behind: its run-end events, the verification
/// runs on its log, the accounting record and the one trace the lab sealed.
struct Ran {
    ends: Vec<String>,
    verification_runs: Vec<(String, String)>,
    record: Value,
    trace: EvolutionTrace,
}

async fn run_and_seal(root: &str, goal: &str, script: Vec<Value>) -> Ran {
    let data = tempfile::tempdir().unwrap();
    let lab_dir = data.path().join("lab");
    let (base, _seen) = scripted_model(script, vec![]).await;
    let lab_env = lab_dir.to_string_lossy().into_owned();
    let mut env: Vec<(String, String)> = model_env(&base);
    env.push(("MODBIT_SKILL_LAB_DIR".into(), lab_env));
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let core = CoreProcess::spawn_with_env(data.path(), &env);
    let mut c = core.client().await;
    let (session, g) = session_with_lease(&mut c, 0x31).await;
    let task = create_task(&mut c, &session, g, root, 0x32, "local_trusted", goal).await;
    start_task(&mut c, &task, g, 0x33, "gpt-5-mini").await;
    let st = wait_task(&mut c, &task, 180).await;
    assert!(!st.loop_alive, "the run did not end: {st:?}");
    let want = hex_id(&task);
    let events: Vec<Value> = replay(&core, &session)
        .await
        .into_iter()
        .filter(|e| e["task_id"].as_str() == Some(want.as_str()))
        .collect();
    let payload = |e: &Value| -> Value {
        if e["payload"]["kind"] == "inline" {
            e["payload"]["payload"].clone()
        } else {
            e["payload"].clone()
        }
    };
    let ends: Vec<String> = events
        .iter()
        .filter_map(|e| e["event_type"].as_str())
        .filter(|t| matches!(*t, "RunCompleted" | "RunFailed" | "RunCancelled"))
        .map(str::to_owned)
        .collect();
    let verification_runs: Vec<(String, String)> = events
        .iter()
        .filter(|e| e["event_type"] == "VerificationRunRecorded")
        .map(|e| {
            let p = payload(e);
            (
                p["stage"].as_str().unwrap_or_default().to_owned(),
                p["status"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    let record = outcome(&mut c, &task).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let trace = loop {
        if let Some(t) = sealed(&lab_dir) {
            break t;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no trace was sealed; run ends {ends:?}; the task's log: {:?}",
            events
                .iter()
                .map(|e| format!(
                    "{} {}",
                    e["event_type"].as_str().unwrap_or_default(),
                    payload(e)
                ))
                .collect::<Vec<_>>()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    Ran {
        ends,
        verification_runs,
        record,
        trace,
    }
}

fn all_sealed(lab_dir: &Path) -> Vec<EvolutionTrace> {
    Lab::open(lab_dir)
        .ok()
        .and_then(|lab| lab.traces().ok())
        .unwrap_or_default()
        .into_iter()
        .map(|t| t.trace)
        .collect()
}

fn sealed(lab_dir: &Path) -> Option<EvolutionTrace> {
    let mut traces = all_sealed(lab_dir);
    assert!(traces.len() <= 1, "one trace per run");
    traces.pop()
}

/// The trace's outcome is the accounting record's verified success, in a run
/// that verified nothing and in a run whose completion verification passed.
#[tokio::test(flavor = "multi_thread")]
async fn px_189_a_trace_is_verified_only_when_the_accounting_record_says_the_request_was() {
    // A run that reads, changes nothing and completes, in a repository with
    // no check to run: it ends RunCompleted and nothing was verified.
    let (_r1, root1) = bare_repo(&[("NOTES.md", "# notes\n")]);
    let unverified = run_and_seal(
        &root1,
        "say what the notes hold",
        vec![
            json!({"calls": [{"name": "plan.update", "args": {"outcome": "read the notes", "expected_files": []}}]}),
            json!({"calls": [{"name": "fs.read", "args": {"path": "NOTES.md"}}]}),
            json!({"calls": [{"name": "task.complete", "args": {"summary": "done", "self_review": {"findings": []}}}]}),
        ],
    )
    .await;
    assert_eq!(
        unverified.ends,
        ["RunCompleted"],
        "the premise: the run completed"
    );
    assert!(
        !unverified
            .verification_runs
            .iter()
            .any(|(stage, status)| stage == "COMPLETION" && status == "PASSED"),
        "the premise: no completion verification passed: {:?}",
        unverified.verification_runs
    );
    assert_eq!(
        unverified.record["request"]["verified_success"], false,
        "the accounting record does not call it verified: {}",
        unverified.record["request"]
    );
    assert_eq!(
        unverified.trace.outcome, "FAILED",
        "a run that verified nothing is not a verified trace: {:?} / {:?}",
        unverified.trace.verification_result, unverified.verification_runs
    );
    assert_eq!(
        unverified.trace.verification_result,
        unverified.record["request"]["verification"]
            .as_str()
            .unwrap_or_default(),
        "the trace carries the record's verification status"
    );

    // A run that changes a file in a repository with a mandatory check: the
    // completion run passes and the record calls the request verified.
    let (_r2, root2) = plain_repo(&[("NOTES.md", "# notes\n")]);
    let verified = run_and_seal(
        &root2,
        "add a line to the notes",
        vec![
            json!({"calls": [{"name": "plan.update", "args": {"outcome": "notes gain a line", "expected_files": ["NOTES.md"]}}]}),
            json!({"calls": [{"name": "fs.read", "args": {"path": "NOTES.md"}}]}),
            json!({"calls": [{"name": "change.apply", "args": {"path": "NOTES.md", "op": "replace", "content": "# notes\n\none more line\n"}}]}),
            json!({"calls": [{"name": "task.complete", "args": {"summary": "added a line", "self_review": {"findings": []}}}]}),
        ],
    )
    .await;
    assert_eq!(verified.ends, ["RunCompleted"], "the run completed");
    assert_eq!(
        verified.record["request"]["verified_success"], true,
        "the accounting record calls it verified: {} / {:?}",
        verified.record["request"], verified.verification_runs
    );
    assert_eq!(
        verified.trace.outcome, "VERIFIED",
        "{:?}",
        verified.trace.verification_result
    );
    assert_eq!(verified.trace.verification_result, "PASSED");
}

#[cfg(unix)]
mod reviewed {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use modbit_protocol::v1::{
        AcquireSessionLease, ActivateModelRegistry, DecideReview, ModelRegistryView, ReviewDecided,
        SessionLeaseAcquired, StartTask, TaskRunStarted,
    };
    use modbit_providers::registry::{
        Economics, Governance, Latency, QualityFloor, REGISTRY_SCHEMA_VERSION, RegistryDocument,
        RegistryEntry, SignedRegistry,
    };
    use sha2::Digest;

    const LOGIN: &str = "def login(u, p):\n    return u == 'a'\n";

    /// A registry with a solver and a reviewer on different models, signed by
    /// a key the Core is told to trust.
    fn signed_registry(key: &SigningKey) -> String {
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
            registry_generation: "registry-px189".into(),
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

    /// The solver: a risky change (an auth edit and a migration), so that the
    /// acceptance gate requires an independent review; its completion check
    /// passes.
    fn solver_script() -> Vec<Value> {
        let hash = hex::encode(sha2::Sha256::digest(LOGIN.as_bytes()));
        vec![
            json!({"calls": [{"name": "plan.update", "args": {"outcome": "validate the login and add the migration", "expected_files": ["src/auth/login.py", "db/migrations/002_add.sql"], "verification": ["sh check.sh"]}}]}),
            json!({"calls": [{"name": "fs.read", "args": {"path": "src/auth/login.py"}}]}),
            json!({"calls": [{"name": "change.apply", "args": {"path": "src/auth/login.py", "op": "replace", "content": "def login(u, p):\n    # validated\n    return u == 'a' and p\n", "expected_content_hash": hash}}]}),
            json!({"calls": [{"name": "change.apply", "args": {"path": "db/migrations/002_add.sql", "op": "create", "content": "alter table t add column name text;\n"}}]}),
            json!({"calls": [{"name": "plan.update", "args": {"outcome": "validate the login and add the migration", "expected_files": ["src/auth/login.py", "db/migrations/002_add.sql"], "verification": ["sh check.sh"], "reason": "the migration is authored by hand: there is no generator in this repository"}}]}),
            json!({"calls": [{"name": "test.run", "args": {"argv": ["sh", "check.sh"], "inherit_env": true}}]}),
            json!({"calls": [{"name": "task.complete", "args": {"summary": "validated login, migration added", "self_review": {"findings": []}, "verification": ["sh check.sh"]}}]}),
        ]
    }

    fn report(verdict: &str) -> Value {
        let findings = if verdict == "BLOCK" {
            json!([{"id": "f1", "severity": "HIGH", "category": "security", "path": "src/auth/login.py", "line": 3,
                "claim": "`and p` only checks the password is non-empty", "evidence_refs": ["src/auth/login.py:3"],
                "suggested_action": "compare against a stored hash"}])
        } else {
            json!([])
        };
        json!({"calls": [{"name": "review.report", "args": {
            "verdict": verdict, "confidence": 85,
            "summary": "reviewed the login change",
            "findings": findings, "unresolved_questions": []}}]})
    }

    /// What a reviewed request left: the session's log, the candidate's
    /// record and every trace in the lab, read before the reviewer was let
    /// go and after it reported.
    pub struct Reviewed {
        pub candidate: String,
        pub events: Vec<Value>,
        pub record: Value,
        pub held: Vec<EvolutionTrace>,
        pub traces: Vec<EvolutionTrace>,
    }

    pub async fn run(verdict: &'static str) -> Reviewed {
        decided(verdict, None, false).await
    }

    /// The same candidate on a host with no review sandbox, so that the
    /// review it requires cannot run and `person` decides, after the Core
    /// was killed and started again when `restart`.
    pub async fn unreviewed(person: &'static str, restart: bool) -> Reviewed {
        decided("", Some(person), restart).await
    }

    async fn decide(c: &mut Client, task: &Id, decision: &str, g: Option<u64>) {
        let ack = c
            .command(envelope_fenced(
                rand_id(),
                "DecideReview",
                DecideReview {
                    task_id: Some(task.clone()),
                    decision: decision.into(),
                    rejected: vec![],
                    note: "read by a person".into(),
                    expected_workspace_revision: 0,
                }
                .encode_to_vec(),
                g,
            ))
            .await
            .unwrap();
        let _: ReviewDecided = Client::result(&ack).unwrap();
    }

    async fn lease(c: &mut Client, session: &Id) -> Option<u64> {
        let ack = c
            .command(envelope(
                rand_id(),
                "AcquireSessionLease",
                AcquireSessionLease {
                    session_id: Some(session.clone()),
                    owner: "after the restart".into(),
                }
                .encode_to_vec(),
            ))
            .await
            .unwrap();
        let l: SessionLeaseAcquired = Client::result(&ack).unwrap();
        Some(l.lease_generation)
    }

    async fn decided(verdict: &'static str, person: Option<&str>, restart: bool) -> Reviewed {
        let key = SigningKey::from_bytes(&[43u8; 32]);
        let keys = format!("ops:{}", hex::encode(key.verifying_key().to_bytes()));
        let (_repo, root) = plain_repo(&[
            ("src/auth/login.py", LOGIN),
            ("db/migrations/001_init.sql", "create table t (id int);\n"),
            (
                "tests/test_login.py",
                "def test_login():\n    assert True\n",
            ),
            ("check.sh", "grep -q 'validated' src/auth/login.py\n"),
            (
                ".modbit/verification.json",
                "{\"commands\": [{\"id\": \"gate\", \"argv\": [\"sh\", \"check.sh\"]}]}",
            ),
        ]);
        let hold = tempfile::tempdir().unwrap();
        let release = hold.path().join("release-the-review");
        let wait_file = release.to_string_lossy().into_owned();
        let solver = solver_script();
        // The reviewer (`gpt-5`) is told from the solver by its model name and
        // its brief; its first request waits until the test lets it go.
        let (base, _seen) = scripted_model_fn(std::sync::Arc::new(move |body, results| {
            let text = serde_json::to_string(&body["messages"]).unwrap_or_default();
            if body["model"] == "gpt-5" && text.contains("[REVIEW BRIEF]") {
                return if results == 0 {
                    json!({
                        "calls": [{"name": "fs.read", "args": {"path": "src/auth/login.py"}}],
                        "wait_file": wait_file,
                    })
                } else {
                    report(verdict)
                };
            }
            solver
                .get(script_steps_done(body))
                .cloned()
                .unwrap_or_else(|| json!({"text": "I have nothing further to do."}))
        }))
        .await;
        let data = tempfile::tempdir().unwrap();
        let lab_dir = data.path().join("lab");
        let lab_env = lab_dir.to_string_lossy().into_owned();
        let mut env: Vec<(String, String)> = model_env(&base);
        env.push(("MODBIT_REGISTRY_KEYS".into(), keys));
        if person.is_some() {
            env.push(("MODBIT_REVIEW_SANDBOX_DISABLE".into(), "1".into()));
        }
        env.push(("MODBIT_SKILL_LAB_DIR".into(), lab_env));
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let mut core = CoreProcess::spawn_with_env(data.path(), &env);
        let mut c = core.client().await;
        let ack = c
            .command(envelope(
                rand_id(),
                "ActivateModelRegistry",
                ActivateModelRegistry {
                    signed_json: signed_registry(&key),
                    expected_generation: String::new(),
                }
                .encode_to_vec(),
            ))
            .await
            .unwrap();
        let view: ModelRegistryView = Client::result(&ack).unwrap();
        assert!(view.active, "{view:?}");
        let (session, g) = session_with_lease(&mut c, 0x41).await;
        let task = create_task(&mut c, &session, g, &root, 0x42, "local_trusted", "x").await;
        let ack = c
            .command(envelope_fenced(
                rand_id(),
                "StartTask",
                StartTask {
                    task_id: Some(task.clone()),
                    endpoint: String::new(),
                    model: String::new(),
                    max_turns: 20,
                    max_tool_calls: 0,
                    max_no_progress_turns: 4,
                    skills: vec![],
                    ..Default::default()
                }
                .encode_to_vec(),
                g,
            ))
            .await
            .unwrap();
        let _: TaskRunStarted = Client::result(&ack).unwrap();
        let candidate = hex_id(&task);
        let types = |evs: &[Value], ty: &str| -> usize {
            evs.iter().filter(|e| e["event_type"] == ty).count()
        };
        // The candidate's run completes; its review is pending.
        let deadline = std::time::Instant::now() + Duration::from_secs(180);
        loop {
            let evs = replay(&core, &session).await;
            if evs.iter().any(|e| {
                e["event_type"] == "RunCompleted" && e["task_id"].as_str() == Some(&candidate)
            }) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the candidate's run did not complete: {:?}",
                evs.iter()
                    .filter_map(|e| e["event_type"].as_str())
                    .collect::<Vec<_>>()
            );
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        // Well past the producer's tick: what the lab holds while the review
        // is still out.
        tokio::time::sleep(Duration::from_secs(2)).await;
        let held = all_sealed(&lab_dir);
        let mut g = g;
        if restart {
            drop(c);
            core.kill();
            core = CoreProcess::spawn_with_env(data.path(), &env);
            c = core.client().await;
            g = lease(&mut c, &session).await;
        }
        let settled_by = if let Some(decision) = person {
            let before = outcome(&mut c, &task).await;
            let r = &before["request"];
            assert_eq!(r["review_unmet"], true, "{r}");
            assert_eq!(r["review_pending"], false, "{r}");
            assert_eq!(r["verification"], "PASSED", "{r}");
            assert_eq!(r["verified_success"], false, "{r}");
            assert_eq!(r["final_outcome"], "open", "{r}");
            decide(&mut c, &task, decision, g).await;
            "ReviewDecisionRecorded"
        } else {
            std::fs::write(&release, b"go").unwrap();
            "ReviewerResultRecorded"
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(180);
        let events = loop {
            let evs = replay(&core, &session).await;
            if types(&evs, settled_by) > 0 {
                break evs;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no {settled_by}: {:?}",
                evs.iter()
                    .filter_map(|e| e["event_type"].as_str())
                    .collect::<Vec<_>>()
            );
            tokio::time::sleep(Duration::from_millis(300)).await;
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while all_sealed(&lab_dir).is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "no trace was sealed after {settled_by}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // Long enough for a second trace to have been sealed, were one made.
        tokio::time::sleep(Duration::from_secs(2)).await;
        let record = outcome(&mut c, &task).await;
        if verdict == "PASS" {
            // The run's trace is sealed. A person who then sends the
            // candidate back decides about the request, and the run leaves no
            // second trace.
            decide(&mut c, &task, "RETURN", g).await;
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        Reviewed {
            candidate,
            events,
            record,
            held,
            traces: all_sealed(&lab_dir),
        }
    }
}

/// A candidate under independent review is sealed once, by what its review
/// decided.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn px_189_a_reviewed_candidate_is_sealed_once_by_what_its_review_decided() {
    for (verdict, verified, outcome) in [("BLOCK", false, "FAILED"), ("PASS", true, "VERIFIED")] {
        let r = reviewed::run(verdict).await;
        assert!(
            r.events.iter().any(|e| {
                e["event_type"] == "RunCompleted" && e["task_id"].as_str() == Some(&r.candidate)
            }),
            "{verdict}: the premise: the candidate's run completed"
        );
        let reported: Vec<&str> = r
            .events
            .iter()
            .filter(|e| e["event_type"] == "ReviewerResultRecorded")
            .filter_map(|e| e["payload"]["payload"]["verdict"].as_str())
            .collect();
        assert_eq!(
            reported,
            [verdict],
            "the premise: the independent review reported"
        );
        assert!(
            r.events.iter().any(|e| {
                let p = &e["payload"]["payload"];
                e["event_type"] == "VerificationRunRecorded"
                    && p["stage"] == "COMPLETION"
                    && p["status"] == "PASSED"
            }),
            "{verdict}: the premise: the candidate's completion verification passed"
        );
        assert!(
            r.held.is_empty(),
            "{verdict}: nothing is sealed while the review is pending: {:?}",
            r.held.iter().map(|t| &t.outcome).collect::<Vec<_>>()
        );
        assert_eq!(
            r.record["request"]["verified_success"], verified,
            "{verdict}: {}",
            r.record["request"]
        );
        assert_eq!(
            r.traces.len(),
            1,
            "{verdict}: the request leaves one trace, the candidate's run: {:?}",
            r.traces
                .iter()
                .map(|t| (
                    &t.outcome,
                    t.steps.iter().map(|s| &s.tool).collect::<Vec<_>>()
                ))
                .collect::<Vec<_>>()
        );
        let t = &r.traces[0];
        assert!(
            t.steps.iter().any(|s| s.tool == "change.apply"),
            "{verdict}: the trace is the candidate's run"
        );
        assert_eq!(
            t.outcome, outcome,
            "{verdict}: the trace says what the record says: {}",
            r.record["request"]
        );
        assert_eq!(t.verification_result, "PASSED", "{verdict}");
    }
}

/// A candidate whose required review cannot run is nobody's success yet: its
/// request is open, the lab holds its run, and a person's decision settles
/// both.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn px_189_a_candidate_whose_review_cannot_run_is_sealed_by_what_a_person_decides() {
    for (decision, restart, verified, outcome) in [
        ("RETURN", false, false, "FAILED"),
        ("ACCEPT", false, true, "VERIFIED"),
        ("RETURN", true, false, "FAILED"),
        ("ACCEPT", true, true, "VERIFIED"),
    ] {
        let r = reviewed::unreviewed(decision, restart).await;
        assert!(
            !r.events
                .iter()
                .any(|e| e["event_type"] == "ReviewLegActivated"),
            "{decision}: the premise: no reviewer was started"
        );
        assert!(
            r.held.is_empty(),
            "{decision}: nothing is sealed before a person decides: {:?}",
            r.held.iter().map(|t| &t.outcome).collect::<Vec<_>>()
        );
        let request = &r.record["request"];
        assert_eq!(
            request["verified_success"], verified,
            "{decision}: {request}"
        );
        if verified {
            assert_eq!(request["final_outcome"], "pass", "{decision}: {request}");
            assert_eq!(request["review_unmet"], false, "{decision}: {request}");
        }
        assert_eq!(r.traces.len(), 1, "{decision}: one trace");
        assert_eq!(r.traces[0].outcome, outcome, "{decision}: {request}");
    }
}
