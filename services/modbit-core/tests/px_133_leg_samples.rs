//! PX-133 (QUAL-PX-133) on the real Core: what the legs of a request leave in
//! the Outcome Statistics when a leg was cancelled, retried, failed over to
//! another provider, or ended without a verdict. The cost of every such leg is
//! counted, once; a leg nothing decided is neither a success nor a failure.
//!
//! Real: the `modbit-core` binary, its socket, the SQLite store, the object
//! store, a Git repository, the check, the reviewer's sandbox. Stand-in: the
//! model. The decided cases are in `surface_protocol.rs` (EPR-010, EPR-007).

mod px_common;

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use ed25519_dalek::{Signer, SigningKey};
use modbit_domain::routing::{
    Budget, ConditionalExecutionPlan, Money, Provenance, ROUTING_SCHEMA_VERSION, Slot, Trigger,
};
use modbit_protocol::client::Client;
use modbit_protocol::v1::{
    ActivateModelRegistry, AdmitRoutingPlan, CancelTask, DecideReview, GetOutcomeStatistics,
    GetRequestOutcome, Id, MaterializeOutcomeStatistics, ModelRegistryView, OutcomeStatisticsView,
    RequestOutcomeView, ReviewDecided, RoutingAdmissionView, StatAggregateView,
    TaskCancelRequested, TaskStatus,
};
use modbit_providers::registry::{
    Economics, Governance, Latency, QualityFloor, REGISTRY_SCHEMA_VERSION, RegistryDocument,
    RegistryEntry, SignedRegistry,
};
use prost::Message;
use px_common::*;
use serde_json::{Value, json};

const MINI: &str = "gpt-5-mini";
const STRONG: &str = "gpt-5";
const ESCALATION: &str = "escalation|gpt-5-mini|gpt-5|acceptance|workspace|configured";
const REGISTRY: &str = "registry-px133";
const OVERLOADED: &str = "the service is overloaded";
const GOOD: &str = "quantity = 5\nvalidated = yes\n";

fn calls(name: &str, args: Value) -> Value {
    json!({"calls": [{"name": name, "args": args}]})
}

fn complete(summary: &str) -> Value {
    calls(
        "task.complete",
        json!({"summary": summary, "self_review": {"findings": []}}),
    )
}

/// A registry of the two models; with `fallback` the economical one names the
/// other as its approved fallback.
fn registry(key: &SigningKey, fallback: bool) -> String {
    let now = modbit_domain::Timestamp::now().0;
    let entry = |model: &str, input: u64, output: u64, fallbacks: Vec<String>| RegistryEntry {
        endpoint: "openai".into(),
        provider: "openai".into(),
        family: "gpt-5".into(),
        model: model.into(),
        roles: vec!["solver".into(), "reviewer".into()],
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
        fallbacks,
    };
    let chain = if fallback {
        vec![format!("openai/{STRONG}")]
    } else {
        vec![]
    };
    let document_json = serde_json::to_string(&RegistryDocument {
        promotion: None,
        schema_version: REGISTRY_SCHEMA_VERSION,
        registry_generation: REGISTRY.into(),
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
            entry(MINI, 25, 200, chain),
            entry(STRONG, 125, 1_000, vec![]),
        ],
    })
    .unwrap();
    serde_json::to_string(&SignedRegistry {
        key_id: "ops".into(),
        signature_hex: hex::encode(key.sign(document_json.as_bytes()).to_bytes()),
        document_json,
    })
    .unwrap()
}

/// One request on one Core.
struct Seat {
    data: tempfile::TempDir,
    _repo: tempfile::TempDir,
    env: Vec<(String, String)>,
    core: CoreProcess,
    c: Client,
    session: Id,
    g: Option<u64>,
    task: Id,
}

fn spawn(data: &std::path::Path, env: &[(String, String)]) -> CoreProcess {
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    CoreProcess::spawn_with_env(data, &env)
}

impl Seat {
    async fn open(files: &[(&str, &str)], reply: Reply, fallback: bool) -> Self {
        let key = SigningKey::from_bytes(&[33u8; 32]);
        let (base, _seen) = scripted_model_fn(reply).await;
        let (repo, root) = plain_repo(files);
        let data = tempfile::tempdir().unwrap();
        let mut env = model_env(&base);
        env.push((
            "MODBIT_REGISTRY_KEYS".into(),
            format!("ops:{}", hex::encode(key.verifying_key().to_bytes())),
        ));
        let core = spawn(data.path(), &env);
        let mut c = core.client().await;
        let msg = ActivateModelRegistry {
            signed_json: registry(&key, fallback),
            expected_generation: String::new(),
        };
        let ack = c
            .command(envelope(
                rand_id(),
                "ActivateModelRegistry",
                msg.encode_to_vec(),
            ))
            .await
            .unwrap();
        let v: ModelRegistryView = Client::result(&ack).unwrap();
        assert!(v.active, "{v:?}");
        let (session, g) = session_with_lease(&mut c, 0x31).await;
        let task = create_task(&mut c, &session, g, &root, 0x32, "local_trusted", "set it").await;
        Self {
            data,
            _repo: repo,
            env,
            core,
            c,
            session,
            g,
            task,
        }
    }

    async fn call<R: Message + Default>(&mut self, command: &str, msg: impl Message) -> R {
        let env = envelope_fenced(rand_id(), command, msg.encode_to_vec(), self.g);
        Client::result(&self.c.command(env).await.unwrap()).unwrap()
    }

    /// The Core dies; another opens the same data directory.
    async fn restart(&mut self) {
        self.core.kill();
        self.core = spawn(self.data.path(), &self.env);
        self.c = self.core.client().await;
    }

    async fn until(&mut self, state: &str) -> TaskStatus {
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            let task = self.task.clone();
            let st = wait_task(&mut self.c, &task, 180).await;
            if st.state == state {
                return st;
            }
            assert!(Instant::now() < deadline, "not {state}: {st:?}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn record(&mut self) -> Value {
        let msg = GetRequestOutcome {
            task_id: Some(self.task.clone()),
        };
        let v: RequestOutcomeView = self.call("GetRequestOutcome", msg).await;
        serde_json::from_str(&v.record_json).unwrap()
    }

    async fn statistics(&mut self, version: &str) -> OutcomeStatisticsView {
        let msg = MaterializeOutcomeStatistics {
            session_id: Some(self.session.clone()),
            stats_version: version.into(),
        };
        self.call("MaterializeOutcomeStatistics", msg).await
    }

    /// The same events give the same snapshot: materialized again, and by a
    /// Core that was killed and started again, it has the same digest.
    async fn replays_equal(&mut self, first: &OutcomeStatisticsView) {
        let again = self.statistics(&first.stats_version).await;
        assert_eq!(again.snapshot_digest, first.snapshot_digest, "{again:?}");
        self.restart().await;
        let msg = GetOutcomeStatistics {
            session_id: Some(self.session.clone()),
            stats_version: first.stats_version.clone(),
        };
        let read: OutcomeStatisticsView = self.call("GetOutcomeStatistics", msg).await;
        assert_eq!(
            (&read.snapshot_digest, &read.aggregates),
            (&first.snapshot_digest, &first.aggregates),
            "read back"
        );
        // A restarted Core's client holds no lease of the session yet.
        self.g = lease(&mut self.c, &self.session).await;
        let replayed = self.statistics(&first.stats_version).await;
        assert_eq!(
            (&replayed.snapshot_digest, &replayed.aggregates),
            (&first.snapshot_digest, &first.aggregates),
            "replayed after a kill"
        );
    }

    /// Run the economical leg into its rejection, then admit the plan whose
    /// stronger slot continues it.
    async fn rejected_then_continued(&mut self) {
        let (task, g) = (self.task.clone(), self.g);
        start_task(&mut self.c, &task, g, 0x33, "").await;
        let st = self.until("Waiting").await;
        assert_eq!(st.failure_code, "NO_PROGRESS", "{st:?}");
        let events = replay(&self.core, &self.session).await;
        let first: ConditionalExecutionPlan = events
            .iter()
            .find(|e| e["event_type"] == "RoutingPlanCompiled")
            .map(|e| serde_json::from_value(e["payload"]["payload"]["plan"].clone()).unwrap())
            .unwrap();
        let msg = AdmitRoutingPlan {
            task_id: Some(self.task.clone()),
            plan_json: serde_json::to_string(&cascade(&first)).unwrap(),
        };
        let a: RoutingAdmissionView = self.call("AdmitRoutingPlan", msg).await;
        assert!(a.admitted, "{a:?}");
        start_task(&mut self.c, &task, g, 0x34, "").await;
    }
}

async fn lease(c: &mut Client, session: &Id) -> Option<u64> {
    use modbit_protocol::v1::{AcquireSessionLease, SessionLeaseAcquired};
    let msg = AcquireSessionLease {
        session_id: Some(session.clone()),
        owner: "test".into(),
    };
    let env = envelope(rand_id(), "AcquireSessionLease", msg.encode_to_vec());
    let l: SessionLeaseAcquired = Client::result(&c.command(env).await.unwrap()).unwrap();
    Some(l.lease_generation)
}

/// The economical solver, continued by the stronger one when it is rejected.
fn cascade(first: &ConditionalExecutionPlan) -> ConditionalExecutionPlan {
    let usd = |m: u64| Money {
        minor_units: m,
        currency: "USD".into(),
        scale: 2,
    };
    let slot = |id: &str, model: &str, pred: Option<&str>, trigger, reserved| Slot {
        slot_id: id.into(),
        predecessor: pred.map(str::to_owned),
        trigger,
        max_activations: 1,
        endpoint: "openai".into(),
        model: model.into(),
        role: "solver".into(),
        budget: Budget {
            timeout_ms: 120_000,
            max_output_tokens: 4096,
            max_retries: 0,
            reserved: usd(reserved),
        },
    };
    ConditionalExecutionPlan {
        schema_version: ROUTING_SCHEMA_VERSION,
        plan_id: "cascade-px133".into(),
        routing_epoch: 1,
        provenance: Provenance {
            policy_version: "policy-1".into(),
            registry_generation: REGISTRY.into(),
            profiler_version: "none".into(),
            statistics_version: "stats-1".into(),
            compiler_version: "operator".into(),
            gate_version: "gate-1".into(),
            risk_version: "risk-1".into(),
            legacy_decode: None,
            skill_set: String::new(),
        },
        input_digest: "e".repeat(64),
        slots: vec![
            slot("initial", MINI, None, Trigger::Initial, 100),
            slot(
                "stronger",
                STRONG,
                Some("initial"),
                Trigger::QualityRejected,
                300,
            ),
        ],
        max_total_attempts: 8,
        max_revisions: 1,
        verification_reserve: usd(50),
        total_budget: usd(2_000),
        content_digest: String::new(),
        ..first.clone()
    }
    .sealed()
}

/// A repository whose check wants a positive quantity and the validation line;
/// `git grep` is the check, so it runs on every system.
const QTY: [(&str, &str); 2] = [
    ("qty.txt", GOOD),
    (
        ".modbit/verification.json",
        "{\"commands\": [{\"id\": \"gate\", \"argv\": [\"git\", \"grep\", \"-q\", \"^validated = yes\", \"--\", \"qty.txt\"]}]}",
    ),
];

/// The economical model proposes a candidate the check rejects and gives up.
fn economical(results: usize) -> Value {
    economical_at("qty.txt", results)
}

fn economical_at(path: &str, results: usize) -> Value {
    match results {
        0 => calls(
            "plan.update",
            json!({"outcome": "the quantity is 7", "expected_files": [path]}),
        ),
        1 => calls("fs.read", json!({"path": path})),
        2 => calls(
            "change.apply",
            json!({"path": path, "op": "replace", "content": "quantity = -7\n"}),
        ),
        3 => complete("set to 7"),
        _ => json!({"text": "I cannot see why the check fails."}),
    }
}

fn correction() -> Value {
    correction_at("qty.txt")
}

fn correction_at(path: &str) -> Value {
    calls(
        "change.apply",
        json!({"path": path, "op": "replace", "content": "quantity = 7\nvalidated = yes\n"}),
    )
}

/// The leg of the record with this role and trigger, alone.
fn leg<'a>(record: &'a Value, role: &str, trigger: &str) -> &'a Value {
    let mut of = record["executed_path"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|l| l["role"] == role && l["trigger"] == trigger);
    let one = of
        .next()
        .unwrap_or_else(|| panic!("no {role} {trigger}: {record:#}"));
    assert!(of.next().is_none(), "{record:#}");
    one
}

fn only<'a>(v: &'a OutcomeStatisticsView, key: &str) -> &'a StatAggregateView {
    assert!(v.materialized, "{v:?}");
    assert_eq!(v.aggregates.len(), 1, "{v:?}");
    let a = &v.aggregates[0];
    assert_eq!(a.key_id, key);
    a
}

/// A person cancels while the stronger solver works. Its leg is over and
/// nothing decided it: the sample holds what the leg spent - the answer it
/// got, at its price, and the reservation of the one it was waiting for - and
/// counts as no outcome.
#[tokio::test]
async fn qual_px_133_a_cancelled_escalation_leaves_its_cost_and_no_outcome() {
    let gate = tempfile::tempdir().unwrap();
    let release = gate.path().join("release");
    let held = std::sync::Arc::new(AtomicU32::new(0));
    let (path, asked) = (release.to_string_lossy().into_owned(), held.clone());
    let reply: Reply = std::sync::Arc::new(move |body, results| {
        if body["model"] != STRONG {
            return economical(results);
        }
        if results < 5 {
            return correction();
        }
        asked.fetch_add(1, Ordering::SeqCst);
        json!({"wait_file": path, "text": "too late"})
    });
    let mut s = Seat::open(&QTY, reply, false).await;
    s.rejected_then_continued().await;
    let deadline = Instant::now() + Duration::from_secs(120);
    while held.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline, "the stronger leg never asked");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Under way, it is not over: no sample yet, as for any open request.
    let open = s.statistics("stats-open").await;
    assert_eq!(open.refusal_code, "STATS_NO_SOURCE", "{open:?}");

    let msg = CancelTask {
        task_id: Some(s.task.clone()),
    };
    let r: TaskCancelRequested = s.call("CancelTask", msg).await;
    assert!(r.was_running);
    s.until("Cancelled").await;
    std::fs::write(&release, "").unwrap();

    let record = s.record().await;
    assert_eq!(record["request"]["final_outcome"], "cancelled");
    assert_eq!(record["legs"]["escalations"][0]["success"], Value::Null);
    let stronger = leg(&record, "solver", "QUALITY_REJECTED");
    assert_eq!(stronger["outcome"], "CANCELLED", "{stronger:#}");
    let priced = stronger["cost_minor"].as_u64().unwrap();
    let held = stronger["held_minor"].as_u64().unwrap();
    assert!(priced > 0 && held > 0, "the premise: {stronger:#}");

    let v = s.statistics("stats-cancelled").await;
    let a = only(&v, ESCALATION);
    assert_eq!((v.samples, a.samples, a.successes), (0, 0, 0), "{a:?}");
    assert!(a.low_confidence && !a.cost_known, "{a:?}");
    let u = a.undecided.as_ref().expect("the cancelled leg");
    assert_eq!(
        (u.samples, u.cost_minor, u.held_minor),
        (1, priced, held),
        "{u:?}"
    );
    assert_eq!(u.unknown_cost_samples, 1, "its last answer never came");
    s.replays_equal(&v).await;
}

/// A leg whose model call had to be made again is one sample with the cost of
/// every attempt. Refused by the provider (503), the call was not billed and
/// the gateway repeats it inside the attempt. Cut off by a Core that died, it
/// may have been: it stays an attempt of unknown usage with its reservation
/// held, and the sample's cost is unknown, never the part that is known.
#[tokio::test]
async fn qual_px_133_a_retried_leg_is_one_sample_with_every_attempt() {
    for cut_off in [false, true] {
        let gate = tempfile::tempdir().unwrap();
        let release = gate.path().join("release");
        let asked = std::sync::Arc::new(AtomicU32::new(0));
        let (path, count) = (release.to_string_lossy().into_owned(), asked.clone());
        let reply: Reply = std::sync::Arc::new(move |body, results| {
            if body["model"] != STRONG {
                return economical(results);
            }
            if results < 5 {
                return correction();
            }
            match (count.fetch_add(1, Ordering::SeqCst), cut_off) {
                (0, true) => json!({"wait_file": path, "text": "nobody reads this"}),
                (0, false) => json!({"http_error": {"status": 503, "body": OVERLOADED}}),
                _ => complete("quantity is 7, validated"),
            }
        });
        let mut s = Seat::open(&QTY, reply, false).await;
        s.rejected_then_continued().await;
        if cut_off {
            let deadline = Instant::now() + Duration::from_secs(120);
            while asked.load(Ordering::SeqCst) == 0 {
                assert!(Instant::now() < deadline, "the stronger leg never asked");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            s.restart().await;
            s.g = lease(&mut s.c, &s.session).await;
            let (task, g) = (s.task.clone(), s.g);
            start_task(&mut s.c, &task, g, 0x35, "").await;
        }
        s.until("ReadyForReview").await;
        std::fs::write(&release, "").unwrap();
        assert!(asked.load(Ordering::SeqCst) >= 2, "the premise: retried");

        let record = s.record().await;
        let stronger = leg(&record, "solver", "QUALITY_REJECTED");
        assert_eq!(stronger["outcome"], "SUCCEEDED", "{stronger:#}");
        let attempts = stronger["attempts"].as_array().unwrap();
        let lost = attempts.iter().filter(|a| a["usage"] == "UNKNOWN").count();
        assert_eq!(lost, usize::from(cut_off), "{stronger:#}");
        assert_eq!(stronger["held_minor"] != 0, cut_off, "{stronger:#}");
        let priced: u64 = attempts
            .iter()
            .filter_map(|a| a["cost_minor"].as_u64())
            .sum();
        assert!(priced > 0, "{stronger:#}");

        let v = s.statistics("stats-retried").await;
        let a = only(&v, ESCALATION);
        assert_eq!((v.samples, a.samples, a.successes), (1, 1, 1), "{a:?}");
        assert_eq!(a.undecided, None, "{a:?}");
        assert_eq!(a.cost_known, !cut_off, "{a:?}");
        assert_eq!(a.unknown_cost_samples, u32::from(cut_off), "{a:?}");
        assert_eq!(a.mean_cost_minor, if cut_off { 0 } else { priced }, "{a:?}");
        s.replays_equal(&v).await;
    }
}

/// The economical model's provider is down and the approved fallback does the
/// work: the fallback leg's sample has that leg's cost.
#[tokio::test]
async fn qual_px_133_a_fallback_leg_keeps_its_cost() {
    let reply: Reply = std::sync::Arc::new(|body, results| {
        if body["model"] != STRONG {
            return json!({"http_error": {"status": 503, "body": OVERLOADED}});
        }
        match results {
            2 => correction(),
            3 => complete("set to 7"),
            n => economical(n),
        }
    });
    let mut s = Seat::open(&QTY, reply, true).await;
    let (task, g) = (s.task.clone(), s.g);
    start_task(&mut s.c, &task, g, 0x33, "").await;
    s.until("ReadyForReview").await;
    let record = s.record().await;
    let fallback = leg(&record, "solver", "LEG_FAILED");
    assert_eq!(fallback["outcome"], "SUCCEEDED", "{fallback:#}");
    let cost = fallback["cost_minor"].as_u64().unwrap();
    assert!(cost > 0 && fallback["held_minor"] == 0, "{fallback:#}");
    let v = s.statistics("stats-fallback").await;
    let a = only(&v, ESCALATION);
    assert_eq!((a.samples, a.successes), (1, 1), "{a:?}");
    assert!(a.cost_known, "{a:?}");
    assert_eq!(a.mean_cost_minor, cost, "{a:?}");
    assert!(a.mean_wall_ms > 0, "{a:?}");
}

/// The stronger solver gives up as well, and the person then cancels the
/// request that is stuck. Before the cancel its failure is an observation; a
/// cancelled request decides none of its legs, so after it the leg is a cost
/// and the failure is no longer one. This pins what is, for the owner to
/// decide on (evidence/m10/PX-133).
#[tokio::test]
async fn qual_px_133_cancelling_a_stuck_request_takes_its_failed_escalation_back() {
    let reply: Reply = std::sync::Arc::new(|body, results| {
        if body["model"] != STRONG {
            return economical(results);
        }
        json!({"text": "I cannot see why the check fails either."})
    });
    let mut s = Seat::open(&QTY, reply, false).await;
    s.rejected_then_continued().await;
    s.until("Waiting").await;
    let record = s.record().await;
    assert_eq!(record["request"]["final_outcome"], "fail", "{record:#}");
    assert_eq!(record["legs"]["escalations"][0]["success"], false);
    let cost = leg(&record, "solver", "QUALITY_REJECTED")["cost_minor"]
        .as_u64()
        .unwrap();
    assert!(cost > 0, "{record:#}");
    let v = s.statistics("stats-stuck").await;
    let a = only(&v, ESCALATION);
    assert_eq!((a.samples, a.successes), (1, 0), "{a:?}");
    assert_eq!((a.mean_cost_minor, &a.undecided), (cost, &None), "{a:?}");

    let msg = CancelTask {
        task_id: Some(s.task.clone()),
    };
    let _: TaskCancelRequested = s.call("CancelTask", msg).await;
    s.until("Cancelled").await;
    let v = s.statistics("stats-stuck-cancelled").await;
    let a = only(&v, ESCALATION);
    assert_eq!((a.samples, a.successes), (0, 0), "{a:?}");
    let u = a.undecided.as_ref().expect("the failed leg");
    assert_eq!((u.samples, u.cost_minor), (1, cost), "{u:?}");
    s.replays_equal(&v).await;
}

/// A continuation that passed its checks and owes a review nobody ran (the
/// plan has no reviewer) has an open request. It is no sample, its cost
/// included, until a person decides; then it is one, with that cost.
#[tokio::test]
async fn qual_px_133_a_continuation_that_owes_a_review_is_a_sample_once_decided() {
    const PATH: &str = "src/auth/qty.txt";
    let check = QTY[1].1.replace("qty.txt", PATH);
    let files = [(PATH, GOOD), (QTY[1].0, check.as_str())];
    let reply: Reply = std::sync::Arc::new(|body, results| {
        if body["model"] != STRONG {
            return economical_at(PATH, results);
        }
        if results < 5 {
            return correction_at(PATH);
        }
        complete("quantity is 7, validated")
    });
    let mut s = Seat::open(&files, reply, false).await;
    s.rejected_then_continued().await;
    s.until("ReadyForReview").await;
    let record = s.record().await;
    assert_eq!(record["request"]["verification"], "PASSED", "{record:#}");
    assert_eq!(record["request"]["review_unmet"], true, "{record:#}");
    assert_eq!(record["request"]["final_outcome"], "open", "{record:#}");
    let cost = leg(&record, "solver", "QUALITY_REJECTED")["cost_minor"]
        .as_u64()
        .unwrap();
    assert!(cost > 0, "{record:#}");
    let v = s.statistics("stats-owed").await;
    assert_eq!(v.refusal_code, "STATS_NO_SOURCE", "{v:?}");

    let msg = DecideReview {
        task_id: Some(s.task.clone()),
        decision: "ACCEPT".into(),
        rejected: vec![],
        note: "read by a person".into(),
        expected_workspace_revision: 0,
    };
    let _: ReviewDecided = s.call("DecideReview", msg).await;
    let v = s.statistics("stats-accepted").await;
    let a = only(&v, ESCALATION);
    assert_eq!((a.samples, a.successes), (1, 1), "{a:?}");
    assert_eq!((a.mean_cost_minor, &a.undecided), (cost, &None), "{a:?}");
    s.replays_equal(&v).await;
}

/// The solver of a candidate that needs an independent review.
fn auth_solver(results: usize) -> Value {
    match results {
        0 => calls(
            "plan.update",
            json!({"outcome": "the password counts", "expected_files": ["src/auth/login.py"]}),
        ),
        1 => calls("fs.read", json!({"path": "src/auth/login.py"})),
        2 => calls(
            "change.apply",
            json!({"path": "src/auth/login.py", "op": "replace", "content": "def login(u, p):\n    return u == 'a' and p\n"}),
        ),
        _ => complete("the password counts"),
    }
}

const AUTH: [(&str, &str); 1] = [(
    "src/auth/login.py",
    "def login(u, p):\n    return u == 'a'\n",
)];

/// A person cancels the request while its reviewer works. The reviewer's leg
/// is over when its run is: it answers and stops, or the Core dies under it
/// and nothing resumes it. Either way it is one undecided sample with what it
/// spent. When the Core lives, the review environment is given back too. (A
/// host with no review sandbox, Windows, starts no reviewer to cancel under.)
#[cfg(not(windows))]
#[tokio::test]
async fn qual_px_133_a_reviewer_whose_request_is_cancelled_keeps_its_cost() {
    for cut_off in [false, true] {
        let gate = tempfile::tempdir().unwrap();
        let release = gate.path().join("release");
        let asked = std::sync::Arc::new(AtomicU32::new(0));
        let (path, count) = (release.to_string_lossy().into_owned(), asked.clone());
        let reply: Reply = std::sync::Arc::new(move |body, results| {
            if body["model"] != STRONG {
                return auth_solver(results);
            }
            if results == 0 {
                return calls("fs.read", json!({"path": "src/auth/login.py"}));
            }
            count.fetch_add(1, Ordering::SeqCst);
            json!({"wait_file": path, "text": "I have nothing to report."})
        });
        let mut s = Seat::open(&AUTH, reply, false).await;
        let (task, g) = (s.task.clone(), s.g);
        start_task(&mut s.c, &task, g, 0x33, "").await;
        s.until("ReadyForReview").await;
        let deadline = Instant::now() + Duration::from_secs(120);
        while asked.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "the reviewer never asked");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let msg = CancelTask {
            task_id: Some(s.task.clone()),
        };
        let _: TaskCancelRequested = s.call("CancelTask", msg).await;
        s.until("Cancelled").await;
        // Still at work, it is not over: what it spends is not known yet.
        let record = s.record().await;
        assert_eq!(record["request"]["final_outcome"], "cancelled");
        let reviewer = leg(&record, "reviewer", "REVIEW_REQUIRED");
        assert_eq!(reviewer["outcome"], "OPEN", "{reviewer:#}");
        let v = s.statistics("stats-reviewing").await;
        assert_eq!(v.refusal_code, "STATS_NO_SOURCE", "{v:?}");

        if cut_off {
            s.restart().await;
            s.g = lease(&mut s.c, &s.session).await;
        }
        std::fs::write(&release, "").unwrap();
        let record = loop {
            let record = s.record().await;
            let reviewer = leg(&record, "reviewer", "REVIEW_REQUIRED");
            if reviewer["outcome"] != "OPEN" {
                break record;
            }
            assert!(Instant::now() < deadline, "{reviewer:#}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        assert_eq!(record["request"]["final_outcome"], "cancelled");
        let reviewer = leg(&record, "reviewer", "REVIEW_REQUIRED");
        assert_eq!(reviewer["outcome"], "NO_REPORT", "{reviewer:#}");
        let priced = reviewer["cost_minor"].as_u64().unwrap();
        let held = reviewer["held_minor"].as_u64().unwrap();
        assert!(priced > 0, "the premise: {reviewer:#}");
        assert_eq!(held > 0, cut_off, "{reviewer:#}");

        if !cut_off {
            let deadline = Instant::now() + Duration::from_secs(60);
            let gone = loop {
                let events = replay(&s.core, &s.session).await;
                let of = |t: &str| events.iter().find(|e| e["event_type"] == t).cloned();
                if let Some(e) = of("ReviewEnvironmentDisposed") {
                    assert!(of("CapabilityLeaseRevoked").is_some());
                    break e["payload"]["payload"].clone();
                }
                assert!(Instant::now() < deadline, "the environment stays");
                tokio::time::sleep(Duration::from_millis(100)).await;
            };
            assert_eq!(gone["worktree_removed"], true, "{gone:#}");
            let left = std::fs::read_dir(s.data.path().join("review")).unwrap();
            assert_eq!(left.count(), 0, "a scratch tree is left");
        }
        let v = s.statistics("stats-cancelled-review").await;
        let a = only(&v, "reviewer|gpt-5");
        assert_eq!((v.samples, a.samples, a.successes), (0, 0, 0), "{a:?}");
        let u = a.undecided.as_ref().expect("the reviewer's leg");
        assert_eq!(
            (
                u.samples,
                u.cost_minor,
                u.held_minor,
                u.unknown_cost_samples
            ),
            (1, priced, held, u32::from(cut_off)),
            "{u:?}"
        );
        s.replays_equal(&v).await;
    }
}

/// A reviewer that reads, says something and ends without reporting has a
/// cost and no verdict. On a host with no review sandbox (Windows) no reviewer
/// starts, and there is no leg to count.
#[tokio::test]
async fn qual_px_133_a_reviewer_without_a_report_leaves_its_cost_and_no_outcome() {
    let reply: Reply = std::sync::Arc::new(|body, results| {
        if body["model"] == STRONG {
            return json!({"text": "I have nothing to report."});
        }
        auth_solver(results)
    });
    let mut s = Seat::open(&AUTH, reply, false).await;
    let (task, g) = (s.task.clone(), s.g);
    start_task(&mut s.c, &task, g, 0x33, "").await;
    s.until("ReadyForReview").await;
    let deadline = Instant::now() + Duration::from_secs(120);
    let record = loop {
        let record = s.record().await;
        if record["request"]["review_unmet"] == true {
            break record;
        }
        assert!(Instant::now() < deadline, "{:#}", record["request"]);
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(record["request"]["final_outcome"], "open", "unchanged");
    assert_eq!(record["request"]["verified_success"], false, "unchanged");
    let v = s.statistics("stats-no-report").await;
    if cfg!(windows) {
        assert!(record["legs"]["reviews"].as_array().unwrap().is_empty());
        assert_eq!(v.refusal_code, "STATS_NO_SOURCE", "{v:?}");
        return;
    }
    let reviewer = leg(&record, "reviewer", "REVIEW_REQUIRED");
    assert_eq!(reviewer["outcome"], "NO_REPORT", "{reviewer:#}");
    let cost = reviewer["cost_minor"].as_u64().unwrap();
    assert!(cost > 0, "the premise: {reviewer:#}");
    assert_eq!(reviewer["held_minor"], 0, "{reviewer:#}");
    let a = only(&v, "reviewer|gpt-5");
    assert_eq!((v.samples, a.samples, a.successes), (0, 0, 0), "{a:?}");
    let u = a.undecided.as_ref().expect("the reviewer's leg");
    assert_eq!(
        (
            u.samples,
            u.cost_minor,
            u.held_minor,
            u.unknown_cost_samples
        ),
        (1, cost, 0, 0),
        "{u:?}"
    );
    s.replays_equal(&v).await;
}
