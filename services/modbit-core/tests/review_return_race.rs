//! REQ-EPR-007 / REQ-PX-189: a person returns a candidate while its isolated
//! reviewer is still running. On the real Core (the `modbit-core` binary, its
//! socket, its SQLite log, real git repositories, the real review environment,
//! gate, accounting and skill lab; the model is the scripted stand-in):
//!
//! * a late `REVISE` is recorded with its findings and reaches the solver,
//!   whether the returned candidate is waiting or at work again;
//! * a late `PASS` speaks for the revision its review was of, so it overrides
//!   nothing the reviewer of a later revision said;
//! * each run's lab trace is judged by that run: a returned run never takes
//!   the result of the run after it.

#![cfg(unix)]

mod px_common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use ed25519_dalek::{Signer, SigningKey};
use modbit_protocol::client::Client;
use modbit_protocol::v1::{
    ActivateModelRegistry, DecideReview, GetRequestOutcome, GetReviewBundle, GetTaskStatus, Id,
    ModelRegistryView, RequestOutcomeView, ReviewBundle, ReviewDecided, StartTask, TaskRunStarted,
    TaskStatus,
};
use modbit_providers::registry::{
    Economics, Governance, Latency, QualityFloor, REGISTRY_SCHEMA_VERSION, RegistryDocument,
    RegistryEntry, SignedRegistry,
};
use modbit_skills::evolution::{EvolutionTrace, Lab};
use prost::Message;
use px_common::*;
use serde_json::{Value, json};
use sha2::Digest;

const LOGIN: &str = "def login(u, p):\n    return u == 'a'\n";
/// In the candidate only after it was returned and worked on again.
const SECOND_CUT: &str = "SECOND-CUT";
const CLAIM: &str = "`and p` only checks the password is non-empty";

/// A registry with a solver and a reviewer on different models, signed by a
/// key the Core is told to trust.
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
        registry_generation: "registry-review-return".into(),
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

/// The solver: a risky change (an auth edit and a migration), so that the gate
/// requires an independent review; after the return, a second cut of it. The
/// first step after the return waits for `second`.
/// `also` are further files the plan names.
fn solver_script(second: &Path, also: &[&str]) -> Vec<Value> {
    let mut files = vec!["src/auth/login.py", "db/migrations/002_add.sql"];
    files.extend_from_slice(also);
    let hash = hex::encode(sha2::Sha256::digest(LOGIN.as_bytes()));
    vec![
        json!({"calls": [{"name": "plan.update", "args": {"outcome": "validate the login and add the migration", "expected_files": files, "verification": ["sh check.sh"]}}]}),
        json!({"calls": [{"name": "fs.read", "args": {"path": "src/auth/login.py"}}]}),
        json!({"calls": [{"name": "change.apply", "args": {"path": "src/auth/login.py", "op": "replace", "content": "def login(u, p):\n    # validated\n    return u == 'a' and p\n", "expected_content_hash": hash}}]}),
        json!({"calls": [{"name": "change.apply", "args": {"path": "db/migrations/002_add.sql", "op": "create", "content": "alter table t add column name text;\n"}}]}),
        json!({"calls": [{"name": "plan.update", "args": {"outcome": "validate the login and add the migration", "expected_files": files, "verification": ["sh check.sh"], "reason": "the migration is authored by hand: there is no generator in this repository"}}]}),
        json!({"calls": [{"name": "test.run", "args": {"argv": ["sh", "check.sh"], "inherit_env": true}}]}),
        json!({"calls": [{"name": "task.complete", "args": {"summary": "validated login, migration added", "self_review": {"findings": []}, "verification": ["sh check.sh"]}}]}),
        json!({"wait_file": second.to_string_lossy(), "calls": [{"name": "change.apply", "args": {"path": "src/auth/login.py", "op": "replace", "content": format!("# {SECOND_CUT}\ndef login(u, p):\n    # validated\n    return u == 'a' and p == STORED\n")}}]}),
        json!({"calls": [{"name": "test.run", "args": {"argv": ["sh", "check.sh"], "inherit_env": true}}]}),
        json!({"calls": [{"name": "task.complete", "args": {"summary": "compares the password", "self_review": {"findings": []}, "verification": ["sh check.sh"]}}]}),
    ]
}

fn report(verdict: &str) -> Value {
    let findings = if verdict == "PASS" {
        json!([])
    } else {
        json!([{"id": "f1", "severity": "HIGH", "category": "security", "path": "src/auth/login.py", "line": 3,
            "claim": CLAIM, "evidence_refs": ["src/auth/login.py:3"],
            "suggested_action": "compare against a stored hash"}])
    };
    json!({"calls": [{"name": "review.report", "args": {
        "verdict": verdict, "confidence": 85, "summary": format!("reviewed: {verdict}"),
        "findings": findings, "unresolved_questions": []}}]})
}

/// A Core with a candidate whose first reviewer is running and held.
struct Staged {
    core: CoreProcess,
    c: Client,
    session: Id,
    task: Id,
    g: Option<u64>,
    seen: Seen,
    hold: tempfile::TempDir,
    data: tempfile::TempDir,
    _repo: tempfile::TempDir,
}

fn start(task: &Id) -> StartTask {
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
}

/// Run the solver to its first proposal; `first` and `second` are what the
/// reviewers of the first and the second candidate report once released.
async fn stage(first: &'static str, second: &'static str) -> Staged {
    stage_in(first, second, &[], |_| {}).await
}

/// [`stage`], with files the plan also names left in the repository before
/// the run.
async fn stage_in(
    first: &'static str,
    second: &'static str,
    also: &[&str],
    prepare: impl FnOnce(&Path),
) -> Staged {
    let key = SigningKey::from_bytes(&[47u8; 32]);
    let keys = format!("ops:{}", hex::encode(key.verifying_key().to_bytes()));
    let (repo, root) = plain_repo(&[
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
    prepare(repo.path());
    let hold = tempfile::tempdir().unwrap();
    let gate = |n: &str| -> PathBuf { hold.path().join(n) };
    let (solve, r1, r2) = (gate("solve"), gate("review-1"), gate("review-2"));
    let solver = solver_script(&solve, also);
    let (base, seen) = scripted_model_fn(std::sync::Arc::new(move |body, results| {
        let text = serde_json::to_string(&body["messages"]).unwrap_or_default();
        if body["model"] == "gpt-5" && text.contains("[REVIEW BRIEF]") {
            // The brief carries the candidate's diff.
            let (wait, verdict) = if text.contains(SECOND_CUT) {
                (&r2, second)
            } else {
                (&r1, first)
            };
            return if results == 0 {
                json!({"wait_file": wait.to_string_lossy(),
                    "calls": [{"name": "fs.read", "args": {"path": "check.sh"}}]})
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
    let mut env: Vec<(String, String)> = model_env(&base);
    env.push(("MODBIT_REGISTRY_KEYS".into(), keys));
    env.push((
        "MODBIT_SKILL_LAB_DIR".into(),
        data.path().join("lab").to_string_lossy().into_owned(),
    ));
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let core = CoreProcess::spawn_with_env(data.path(), &env);
    let mut c = core.client().await;
    let view: ModelRegistryView = cmd(
        &mut c,
        "ActivateModelRegistry",
        ActivateModelRegistry {
            signed_json: signed_registry(&key),
            expected_generation: String::new(),
        },
        None,
    )
    .await;
    assert!(view.active, "{view:?}");
    let (session, g) = session_with_lease(&mut c, 0x51).await;
    let task = create_task(&mut c, &session, g, &root, 0x52, "local_trusted", "x").await;
    let _: TaskRunStarted = cmd(&mut c, "StartTask", start(&task), g).await;
    let s = Staged {
        core,
        c,
        session,
        task,
        g,
        seen,
        hold,
        data,
        _repo: repo,
    };
    s.until("the first candidate", |evs| {
        s.of(evs, "TaskReadyForReview").len() == 1
    })
    .await;
    s
}

async fn cmd<R: Message + Default>(
    c: &mut Client,
    command_type: &str,
    msg: impl Message,
    g: Option<u64>,
) -> R {
    let ack = c
        .command(envelope_fenced(
            rand_id(),
            command_type,
            msg.encode_to_vec(),
            g,
        ))
        .await
        .unwrap_or_else(|e| panic!("{command_type}: {e}"));
    Client::result(&ack).unwrap()
}

impl Staged {
    /// The payloads of the candidate's events of one type.
    fn of(&self, evs: &[Value], ty: &str) -> Vec<Value> {
        let mine = hex_id(&self.task);
        evs.iter()
            .filter(|e| e["event_type"] == ty && e["task_id"].as_str() == Some(mine.as_str()))
            .map(|e| e["payload"]["payload"].clone())
            .collect()
    }

    /// The decisions recorded as the reviewer's.
    fn reviewer_decisions(&self, evs: &[Value]) -> Vec<Value> {
        self.of(evs, "ReviewDecisionRecorded")
            .into_iter()
            .filter(|d| d["provenance"] == "independent_reviewer")
            .collect()
    }

    async fn until(&self, what: &str, done: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        loop {
            let evs = replay(&self.core, &self.session).await;
            if done(&evs) {
                return evs;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "never: {what}; the log: {:?}",
                evs.iter()
                    .map(|e| format!(
                        "{} {}",
                        e["event_type"].as_str().unwrap_or_default(),
                        e["task_id"].as_str().unwrap_or_default()
                    ))
                    .collect::<Vec<_>>()
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    fn release(&self, what: &str) {
        std::fs::write(self.hold.path().join(what), b"go").unwrap();
    }

    /// The person sends the candidate back, its reviewer still running.
    async fn give_back(&mut self) {
        let r: ReviewDecided = cmd(
            &mut self.c,
            "DecideReview",
            DecideReview {
                task_id: Some(self.task.clone()),
                decision: "RETURN".into(),
                rejected: vec![],
                note: "compare the password".into(),
                expected_workspace_revision: 0,
            },
            self.g,
        )
        .await;
        assert_eq!(r.task_state, "Waiting");
    }

    async fn work_again(&mut self) {
        let s = start(&self.task);
        let _: TaskRunStarted = cmd(&mut self.c, "StartTask", s, self.g).await;
    }

    /// The person returns the first candidate and the solver proposes a
    /// second; both reviewers are held.
    async fn second_candidate(&mut self) {
        self.give_back().await;
        self.work_again().await;
        self.release("solve");
        let evs = self
            .until("the second candidate", |evs| {
                self.of(evs, "TaskReadyForReview").len() == 2
            })
            .await;
        let legs = self.of(&evs, "ReviewLegActivated");
        assert_eq!(legs.len(), 2, "the premise: both were sent to review");
        assert_ne!(
            legs[0]["candidate_revision"], legs[1]["candidate_revision"],
            "the premise: the candidate changed"
        );
        assert!(
            self.of(&evs, "ReviewerResultRecorded").is_empty(),
            "the premise: neither has reported"
        );
    }

    async fn status(&mut self) -> TaskStatus {
        let task_id = Some(self.task.clone());
        cmd(
            &mut self.c,
            "GetTaskStatus",
            GetTaskStatus { task_id },
            None,
        )
        .await
    }

    async fn request(&mut self) -> Value {
        let task_id = Some(self.task.clone());
        let v: RequestOutcomeView = cmd(
            &mut self.c,
            "GetRequestOutcome",
            GetRequestOutcome { task_id },
            None,
        )
        .await;
        serde_json::from_str::<Value>(&v.record_json).unwrap()["request"].clone()
    }

    fn traces(&self) -> Vec<EvolutionTrace> {
        Lab::open(&self.data.path().join("lab"))
            .ok()
            .and_then(|lab| lab.traces().ok())
            .unwrap_or_default()
            .into_iter()
            .map(|t| t.trace)
            .collect()
    }

    /// Whether the solver was ever sent `text`.
    fn solver_saw(&self, text: &str) -> bool {
        self.seen.lock().unwrap().iter().any(|b| {
            let sent = serde_json::to_string(&b["messages"]).unwrap();
            !sent.contains("[REVIEW BRIEF]") && sent.contains(text)
        })
    }
}

/// Reports, and the reviewer's decision on each, are on the log.
async fn decided(s: &Staged, n: usize) -> Vec<Value> {
    s.until("the reviewer's decision", |evs| {
        s.of(evs, "ReviewerResultRecorded").len() == n && s.reviewer_decisions(evs).len() == n
    })
    .await
}

/// The returned candidate is waiting when its reviewer asks for a revision:
/// the decision and the findings are recorded and the revision starts on them.
#[tokio::test(flavor = "multi_thread")]
async fn a_revision_asked_of_a_candidate_already_returned_carries_its_findings() {
    let mut s = stage("REVISE", "PASS").await;
    s.give_back().await;
    assert!(s.status().await.state.starts_with("Waiting"));
    s.release("review-1");
    let evs = decided(&s, 1).await;
    assert_eq!(s.reviewer_decisions(&evs)[0]["decision"], "RETURN");
    let evs = s
        .until("the revision's run", |evs| {
            s.of(evs, "RunCreated").len() == 2
        })
        .await;
    let inputs = s.of(&evs, "TaskInputQueued");
    assert!(
        inputs
            .iter()
            .any(|i| i["text"].as_str().is_some_and(|t| t.contains(CLAIM))),
        "{inputs:#?}"
    );
    assert_eq!(s.of(&evs, "RevisionActivated").len(), 1);
    s.release("solve");
    s.until("the revised candidate", |evs| {
        s.of(evs, "TaskReadyForReview").len() == 2
    })
    .await;
    assert!(s.solver_saw(CLAIM), "the solver was given the findings");
}

/// The returned candidate is at work again when its reviewer asks for a
/// revision: the running task is not parked and no second run is started; the
/// findings are an input of the run at work.
#[tokio::test(flavor = "multi_thread")]
async fn a_revision_asked_of_a_candidate_at_work_again_does_not_stop_it() {
    let mut s = stage("REVISE", "PASS").await;
    s.give_back().await;
    s.work_again().await;
    s.release("review-1");
    let evs = decided(&s, 1).await;
    assert_eq!(s.reviewer_decisions(&evs)[0]["decision"], "RETURN");
    assert!(
        s.of(&evs, "TaskInputQueued")
            .iter()
            .any(|i| i["text"].as_str().is_some_and(|t| t.contains(CLAIM))),
        "the findings are queued"
    );
    // Long enough for a second start to have been tried.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let st = s.status().await;
    assert_eq!(st.state, "Running", "{st:?}");
    assert!(st.loop_alive);
    let evs = replay(&s.core, &s.session).await;
    assert_eq!(s.of(&evs, "RunCreated").len(), 2, "no third run");
    assert_eq!(
        s.of(&evs, "RevisionActivated").len(),
        0,
        "the run at work is the person's, not a revision of the plan's bound"
    );
    s.release("solve");
    s.until("the second candidate", |evs| {
        s.of(evs, "TaskReadyForReview").len() == 2
    })
    .await;
    assert!(s.solver_saw(CLAIM), "the solver was given the findings");
}

/// A REVISE on a candidate that has been replaced by another, already proposed,
/// does not take the new one away: it has its own reviewer.
#[tokio::test(flavor = "multi_thread")]
async fn a_revision_asked_of_a_replaced_candidate_leaves_the_new_one_standing() {
    let mut s = stage("REVISE", "PASS").await;
    s.second_candidate().await;
    s.release("review-1");
    let evs = decided(&s, 1).await;
    let legs = s.of(&evs, "ReviewLegActivated");
    assert_eq!(
        s.reviewer_decisions(&evs)[0]["candidate_revision"],
        legs[0]["candidate_revision"]
    );
    assert!(
        s.of(&evs, "TaskNeedsAttention")
            .iter()
            .any(|a| a["reason"].as_str().is_some_and(|r| r.contains(CLAIM))),
        "a person is told what the late reviewer found"
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(s.status().await.state, "ReadyForReview");
    let evs = replay(&s.core, &s.session).await;
    assert_eq!(s.of(&evs, "RunCreated").len(), 2);
    s.release("review-2");
    decided(&s, 2).await;
    s.until("the second review's record", |evs| {
        s.of(evs, "AcceptanceGateEvaluated")
            .iter()
            .any(|g| g["trigger"] == "INDEPENDENT_REVIEW")
    })
    .await;
    let r = s.request().await;
    assert_eq!(r["verified_success"], true, "{r}");
}

/// A PASS on the candidate the person returned, reported after the reviewer of
/// the next one blocked it, is a PASS of the first and of nothing else.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_pass_on_the_returned_candidate_does_not_override_a_block_on_the_next() {
    let mut s = stage("PASS", "BLOCK").await;
    s.second_candidate().await;
    s.release("review-2");
    decided(&s, 1).await;
    let r = s.request().await;
    assert_eq!(r["verified_success"], false, "the premise: {r}");
    s.release("review-1");
    let evs = decided(&s, 2).await;
    let legs = s.of(&evs, "ReviewLegActivated");
    for r in s.of(&evs, "ReviewerResultRecorded") {
        let leg = legs
            .iter()
            .find(|l| l["review_task_id"] == r["review_task_id"])
            .unwrap();
        assert_eq!(
            r["candidate_revision"], leg["candidate_revision"],
            "{}: a report is on the revision its leg was activated for",
            r["verdict"]
        );
    }
    // Past the decision: the gate and the record follow it.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let r = s.request().await;
    assert_eq!(r["verified_success"], false, "{r}");
    assert_ne!(r["final_outcome"], "pass", "{r}");
    let evs = replay(&s.core, &s.session).await;
    let last = s.of(&evs, "AcceptanceGateEvaluated").pop().unwrap();
    assert_ne!(last["verdict"], "ACCEPT", "{last}");
    assert_eq!(
        last["candidate_revision"], legs[1]["candidate_revision"],
        "the last gate record is the standing candidate's"
    );
    // What a person is shown is the standing candidate's review.
    let task_id = Some(s.task.clone());
    let b: ReviewBundle = cmd(
        &mut s.c,
        "GetReviewBundle",
        GetReviewBundle { task_id },
        None,
    )
    .await;
    assert_eq!(b.reviewer_verdict, "BLOCK", "{b:?}");
    assert_eq!(b.reviewer_state, "CURRENT");
}

/// The returned run is sealed as what it was; the run after it, as what that
/// one is.
#[tokio::test(flavor = "multi_thread")]
async fn a_returned_runs_trace_does_not_take_the_next_runs_result() {
    let mut s = stage("BLOCK", "PASS").await;
    s.second_candidate().await;
    s.release("review-2");
    decided(&s, 1).await;
    s.release("review-1");
    decided(&s, 2).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while s.traces().len() < 2 {
        assert!(
            std::time::Instant::now() < deadline,
            "two runs, {} trace(s)",
            s.traces().len()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    let traces = s.traces();
    assert_eq!(traces.len(), 2, "one trace a run");
    let r = s.request().await;
    assert_eq!(r["verified_success"], true, "the premise: {r}");
    let of = |second: bool| -> &EvolutionTrace {
        traces
            .iter()
            .find(|t| t.steps.iter().any(|x| x.arguments.contains(SECOND_CUT)) == second)
            .unwrap()
    };
    assert_eq!(of(false).outcome, "FAILED", "the blocked run");
    assert_eq!(of(true).outcome, "VERIFIED", "the run that passed");
}

/// QUAL-PX-145 (negative clause): the reviewer is given the candidate's
/// files, never the content of a file outside the repository that a link
/// among them points at.
#[tokio::test(flavor = "multi_thread")]
async fn the_reviewer_is_never_given_a_file_the_candidate_only_links_to() {
    const SECRET: &str = "OUTSIDE-THE-REPOSITORY-93b1";
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("keep.txt"), format!("{SECRET}\n")).unwrap();
    std::fs::write(outside.path().join("owned.txt"), "not the candidate's\n").unwrap();
    let at = outside.path().to_path_buf();
    let names = ["linked.txt", "plain.txt", "was-a-link.txt"];
    let s = stage_in("PASS", "PASS", &names, move |repo| {
        // At the base a link out of the repository; the candidate makes it a
        // file of its own, which the copy must not write through the link.
        let was = repo.join("was-a-link.txt");
        std::os::unix::fs::symlink(at.join("owned.txt"), &was).unwrap();
        for args in [
            &["add", "-A"][..],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@e",
                "commit",
                "-q",
                "-m",
                "link",
            ],
        ] {
            let git = std::process::Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .status();
            assert!(git.unwrap().success());
        }
        std::fs::remove_file(&was).unwrap();
        std::fs::write(&was, "THE-CANDIDATES-OWN\n").unwrap();
        std::os::unix::fs::symlink(at.join("keep.txt"), repo.join("linked.txt")).unwrap();
        std::fs::write(repo.join("plain.txt"), "IN-THE-REPOSITORY\n").unwrap();
    })
    .await;
    s.release("review-1");
    decided(&s, 1).await;
    let briefs: Vec<String> = s
        .seen
        .lock()
        .unwrap()
        .iter()
        .map(|b| b["messages"].to_string())
        .filter(|t| t.contains("[REVIEW BRIEF]"))
        .collect();
    assert!(!briefs.is_empty());
    assert!(
        briefs[0].contains("IN-THE-REPOSITORY"),
        "the control: an untracked file is in the brief: {}",
        briefs[0]
    );
    assert_eq!(
        std::fs::read_to_string(outside.path().join("owned.txt")).unwrap(),
        "not the candidate's\n",
        "preparing the review wrote outside the repository"
    );
    assert!(briefs[0].contains("THE-CANDIDATES-OWN"), "{}", briefs[0]);
    assert!(
        briefs[0].contains("linked.txt (a link to"),
        "the reviewer is told of the link: {}",
        briefs[0]
    );
    for b in &briefs {
        assert!(!b.contains(SECRET), "{b}");
    }
}
