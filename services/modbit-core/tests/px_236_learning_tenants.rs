//! PX-236 (QUAL-PX-236) on the real Core: what one tenant's runs taught is
//! never another tenant's. Outcome baselines and statistics, what routing
//! reads of them, and the Skill Lab's traces and what is learnt from them —
//! on one store that two tenants' Cores open in turn, and in a Core that
//! admitted another tenant's session as a handoff.
//!
//! Real: the `modbit-core` binary, its socket, the SQLite store, the object
//! store, the lab directory, a real Git repository. Stand-in: the model.
//! Engineering Memory's half of the qualification is in
//! `memory_graph_index.rs`.

mod px_common;

use std::path::Path;
use std::time::Duration;

use ed25519_dalek::{Signer, SigningKey};
use modbit_protocol::client::{Client, ClientError};
use modbit_protocol::v1::{
    AcquireSessionLease, ActivateModelRegistry, ClientKind, GetOutcomeStatistics, Id,
    ImportMirroredEvents, ImportObjects, ListMemory, MaterializeOutcomeStatistics, MemoryList,
    MemoryPromoted, MemoryProposed, MirrorEvents, MirroredEventsImported, ModelRegistryView,
    ObjectsImported, OutcomeBaselinePublished, OutcomeStatisticsView, PolicySearchView,
    PromoteMemory, ProposeMemory, PublishOutcomeBaseline, ReadMirrorEvents, SearchPolicy,
    SessionLeaseAcquired,
};
use modbit_providers::registry::{
    Economics, Governance, Latency, QualityFloor, REGISTRY_SCHEMA_VERSION, RegistryDocument,
    RegistryEntry, SignedRegistry,
};
use modbit_skills::evolution::{
    KnowledgeStore, Lab, LabError, Maintainer, Proposer, SealedTrace, TemplateProposer,
};
use prost::Message;
use px_common::*;
use serde_json::{Value, json};

const TENANT_A: &str = "a1a1a1a1-a1a1-a1a1-a1a1-a1a1a1a1a1a1";
const TENANT_B: &str = "b2b2b2b2-b2b2-b2b2-b2b2-b2b2b2b2b2b2";
const MODEL: &str = "gpt-5-mini";

fn calls(name: &str, args: Value) -> Value {
    json!({"calls": [{"name": name, "args": args}]})
}

/// Read, edit, check, complete: a verified request.
fn script() -> Vec<Value> {
    vec![
        calls(
            "plan.update",
            json!({"outcome": "the parser counts", "expected_files": ["src/lib.rs"]}),
        ),
        calls("fs.read", json!({"path": "src/lib.rs"})),
        calls(
            "task.complete",
            json!({"summary": "done", "self_review": {"findings": []}}),
        ),
    ]
}

fn registry_document() -> RegistryDocument {
    let now = modbit_domain::Timestamp::now().0;
    RegistryDocument {
        promotion: None,
        schema_version: REGISTRY_SCHEMA_VERSION,
        registry_generation: "registry-px236".into(),
        stats_version: "stats-a".into(),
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
            model: MODEL.into(),
            roles: vec!["solver".into(), "reviewer".into()],
            input_modalities: vec!["text".into()],
            context_tokens: 400_000,
            max_output_tokens: 64_000,
            tools: true,
            vision: false,
            reasoning: true,
            structured_output: true,
            economics: Economics {
                input_per_mtok_minor: 25,
                output_per_mtok_minor: 200,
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
        }],
    }
}

/// One tenant's Core on a data directory, with a client of it.
struct Seat {
    core: CoreProcess,
    c: Client,
    /// What carries a session between Cores: a worker's client.
    mirror: Client,
}

impl Seat {
    async fn open(data: &Path, lab: &Path, base: &str, tenant: &str, key: &SigningKey) -> Self {
        let mut env = model_env(base);
        env.push((
            "MODBIT_SKILL_LAB_DIR".into(),
            lab.to_string_lossy().into_owned(),
        ));
        env.push((
            "MODBIT_REGISTRY_KEYS".into(),
            format!("ops:{}", hex::encode(key.verifying_key().to_bytes())),
        ));
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let core = CoreProcess::spawn_with_args(data, &env, &["--tenant-id", tenant]);
        let c = core.client().await;
        let mirror = core.client_of_kind(ClientKind::CloudWorker).await;
        Self { core, c, mirror }
    }

    async fn call<R: Message + Default>(
        &mut self,
        command: &str,
        msg: impl Message,
        g: Option<u64>,
    ) -> Result<R, (String, String)> {
        let env = envelope_fenced(rand_id(), command, msg.encode_to_vec(), g);
        let c = if command.contains("Mirror") || command == "ImportObjects" {
            &mut self.mirror
        } else {
            &mut self.c
        };
        match c.command(env).await {
            Ok(ack) => Ok(Client::result(&ack).unwrap()),
            Err(ClientError::Rejected { code, message }) => Err((code, message)),
            Err(e) => panic!("{command}: {e}"),
        }
    }

    async fn activate_registry(&mut self, key: &SigningKey) {
        let document_json = serde_json::to_string(&registry_document()).unwrap();
        let signed_json = serde_json::to_string(&SignedRegistry {
            key_id: "ops".into(),
            signature_hex: hex::encode(key.sign(document_json.as_bytes()).to_bytes()),
            document_json,
        })
        .unwrap();
        let msg = ActivateModelRegistry {
            signed_json,
            expected_generation: String::new(),
        };
        let v: ModelRegistryView = self.call("ActivateModelRegistry", msg, None).await.unwrap();
        assert!(v.active, "{v:?}");
    }

    async fn lease(&mut self, session: &Id) -> Option<u64> {
        let msg = AcquireSessionLease {
            session_id: Some(session.clone()),
            owner: "test".into(),
        };
        let l: SessionLeaseAcquired = self.call("AcquireSessionLease", msg, None).await.unwrap();
        Some(l.lease_generation)
    }

    /// A task of `session` run to its end.
    async fn run(&mut self, session: &Id, g: Option<u64>, root: &str, n: u8, goal: &str) -> Id {
        let task = create_task(&mut self.c, session, g, root, n, "local_trusted", goal).await;
        start_task(&mut self.c, &task, g, n + 1, MODEL).await;
        let st = wait_task(&mut self.c, &task, 120).await;
        assert!(!st.loop_alive, "{st:?}");
        task
    }

    async fn publish(&mut self, session: &Id, g: Option<u64>) -> OutcomeBaselinePublished {
        let msg = PublishOutcomeBaseline {
            session_id: Some(session.clone()),
            repository_revision: "r1".into(),
        };
        self.call("PublishOutcomeBaseline", msg, g).await.unwrap()
    }

    async fn materialize(
        &mut self,
        session: &Id,
        g: Option<u64>,
        version: &str,
    ) -> OutcomeStatisticsView {
        let msg = MaterializeOutcomeStatistics {
            session_id: Some(session.clone()),
            stats_version: version.into(),
        };
        self.call("MaterializeOutcomeStatistics", msg, g)
            .await
            .unwrap()
    }

    async fn statistics(&mut self, session: &Id, version: &str) -> OutcomeStatisticsView {
        let msg = GetOutcomeStatistics {
            session_id: Some(session.clone()),
            stats_version: version.into(),
        };
        self.call("GetOutcomeStatistics", msg, None).await.unwrap()
    }

    /// Wait until the lab holds `n` traces.
    async fn traces(&self, lab: &Path, n: usize) -> Vec<SealedTrace> {
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            let all = Lab::open(lab).unwrap().traces().unwrap();
            if all.len() >= n {
                assert_eq!(all.len(), n, "{all:?}");
                return all;
            }
            assert!(std::time::Instant::now() < deadline, "{} traces", all.len());
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// The statistics version each routing admission of a task read.
fn stats_read(events: &[Value], task: &Id) -> Vec<String> {
    events
        .iter()
        .filter(|e| e["task_id"] == hex_id(task).as_str())
        .filter_map(|e| e["payload"]["payload"]["stats_version"].as_str())
        .map(str::to_owned)
        .collect()
}

/// Every object a data directory's stores hold (`<2 hex>/<62 hex>`).
fn objects(dir: &Path) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(objects(&p));
        } else if p.file_name().is_some_and(|n| n.len() == 62) {
            out.push(std::fs::read(&p).unwrap());
        }
    }
    out
}

fn of<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events.iter().filter(|e| e["event_type"] == kind).collect()
}

/// Outcome statistics: another tenant can neither read a tenant's snapshot,
/// nor derive one of its own from that tenant's baselines, nor have its
/// routing read it, nor search a policy over it.
#[tokio::test(flavor = "multi_thread")]
async fn qual_px_236_one_tenants_statistics_teach_another_tenant_nothing() {
    let key = SigningKey::from_bytes(&[36u8; 32]);
    let (base, _) = scripted_model(script(), vec![]).await;
    let (_repo, root) = plain_repo(&[("src/lib.rs", "pub fn parse() {}\n")]);
    let (data, lab) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());

    let mut a = Seat::open(data.path(), lab.path(), &base, TENANT_A, &key).await;
    a.activate_registry(&key).await;
    let (session, g) = session_with_lease(&mut a.c, 1).await;
    a.run(&session, g, &root, 0x10, "tenant A's work").await;
    assert_eq!(a.publish(&session, g).await.tasks, 1);
    let made = a.materialize(&session, g, "stats-a").await;
    assert!(made.materialized && made.samples >= 1, "{made:?}");
    assert_eq!(
        modbit_bench_outcome_statistics::LEARNING_SCOPE,
        modbit_domain::learning::LearningScope::Tenant.label()
    );
    // The premise: tenant A's own routing reads it.
    let again = a.run(&session, g, &root, 0x20, "tenant A again").await;
    let read = stats_read(&replay(&a.core, &session).await, &again);
    assert!(read.iter().any(|v| v == "stats-a"), "{read:?}");
    a.core.kill();

    let mut b = Seat::open(data.path(), lab.path(), &base, TENANT_B, &key).await;
    for version in ["", "stats-a"] {
        let v = b.statistics(&session, version).await;
        assert!(!v.materialized && v.aggregates.is_empty(), "{v:?}");
        assert!(!v.refusal_code.is_empty(), "{v:?}");
        assert!(v.source_digests.is_empty() && v.snapshot_ref.is_empty());
    }
    let searched: PolicySearchView = b
        .call(
            "SearchPolicy",
            SearchPolicy {
                spec_json: json!({
                    "candidate_generation": "registry-px236", "target": 0.5, "floors": [0.5],
                    "train_stats_version": "stats-a", "holdout_stats_version": "stats-a",
                })
                .to_string(),
                candidate_document_json: serde_json::to_string(&registry_document()).unwrap(),
                train_session_id: Some(session.clone()),
                holdout_session_id: Some(session.clone()),
            },
            None,
        )
        .await
        .unwrap();
    assert!(!searched.refusal_code.is_empty(), "{searched:?}");
    assert!(searched.report_json.is_empty(), "{searched:?}");

    // Holding the session's lease does not make what it recorded B's: a run
    // of tenant B there is routed on no evidence.
    let g = b.lease(&session).await;
    let own = b.run(&session, g, &root, 0x30, "tenant B's work").await;
    let events = replay(&b.core, &session).await;
    let read = stats_read(&events, &own);
    assert!(!read.is_empty(), "the run was admitted on a plan");
    assert!(read.iter().all(|v| v == "none"), "{read:?}");
    // Nor is a snapshot derived from tenant A's baseline, the only one there.
    let made = b.materialize(&session, g, "stats-b").await;
    assert!(
        !made.materialized && made.samples == 0,
        "tenant B's snapshot was derived from tenant A's baseline: {made:?}"
    );
    // And tenant B's own baseline is of its own task alone.
    assert_eq!(b.publish(&session, g).await.tasks, 1);
    let made = b.materialize(&session, g, "stats-b").await;
    assert!(made.materialized && made.samples == 1, "{made:?}");
    assert_eq!(b.statistics(&session, "stats-b").await.samples, 1);
    b.core.kill();

    // Tenant A still reads its own, and not B's, which is newer.
    let mut a = Seat::open(data.path(), lab.path(), &base, TENANT_A, &key).await;
    let mine = a.statistics(&session, "stats-a").await;
    assert!(mine.materialized, "{mine:?}");
    assert_eq!(mine.snapshot_digest, made_by_a(&events));
}

/// The digest of the snapshot tenant A materialized.
fn made_by_a(events: &[Value]) -> String {
    let made = of(events, "OutcomeStatisticsMaterialized");
    let p = &made[0]["payload"]["payload"];
    assert_eq!(p["stats_version"], "stats-a");
    p["snapshot_digest"].as_str().unwrap().to_owned()
}

/// The Skill Lab: two tenants' Cores seal into one lab directory. Each
/// trace is its tenant's, what is consolidated from them stays apart, and a
/// candidate is never proposed across the two.
#[tokio::test(flavor = "multi_thread")]
async fn qual_px_236_two_tenants_in_one_lab_learn_apart() {
    let key = SigningKey::from_bytes(&[36u8; 32]);
    let (base, _) = scripted_model(script(), vec![]).await;
    let (_repo, root) = plain_repo(&[("src/lib.rs", "pub fn parse() {}\n")]);
    let (data, lab_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    for (n, tenant) in [TENANT_A, TENANT_B].into_iter().enumerate() {
        let mut s = Seat::open(data.path(), lab_dir.path(), &base, tenant, &key).await;
        let id = 0x40 + 0x10 * u8::try_from(n).unwrap();
        let (session, g) = session_with_lease(&mut s.c, id).await;
        s.run(&session, g, &root, id + 1, "look at the parser")
            .await;
        s.traces(lab_dir.path(), n + 1).await;
        s.core.kill();
    }
    let lab = Lab::open(lab_dir.path()).unwrap();
    for t in [TENANT_A, TENANT_B] {
        let mine = lab.traces_of(t).unwrap();
        assert_eq!(mine.len(), 1, "{t}");
        assert_eq!(mine[0].trace.tenant, t);
    }
    // Handed every trace there is, the maintainer still keeps them apart.
    Maintainer::consolidate(&lab, &lab.traces().unwrap(), 1).unwrap();
    let patterns = KnowledgeStore::patterns(&lab).unwrap();
    for p in &patterns {
        let from: Vec<SealedTrace> = lab
            .traces()
            .unwrap()
            .into_iter()
            .filter(|t| p.supporting.contains(&t.trace_id) || p.contradicting.contains(&t.trace_id))
            .collect();
        assert_eq!(from.len(), 1, "a pattern over two tenants' runs: {p:?}");
    }
    let alike = |t: &str| lab.traces_of(t).unwrap()[0].trace.observations.len();
    assert_eq!(patterns.len(), alike(TENANT_A) + alike(TENANT_B));
    // What one tenant lists, reads and proposes from is its own.
    let skill = tempfile::tempdir().unwrap();
    std::fs::write(
        skill.path().join("SKILL.md"),
        "---\nname: house\nversion: 1.0.0\ndescription: d\n---\nbody\n",
    )
    .unwrap();
    let skill = modbit_skills::load_package(skill.path()).unwrap();
    let refused =
        |r: Result<(), LabError>| assert!(matches!(r, Err(LabError::ScopeRefused { .. })));
    let seats = [TENANT_A, TENANT_B].map(|t| {
        let binding = lab.traces_of(t).unwrap()[0].trace.binding();
        assert_eq!(binding.learning_scope, "REPOSITORY");
        let own = Lab::open_for(lab_dir.path(), &binding).unwrap();
        let ids: Vec<String> = KnowledgeStore::index(&own)
            .unwrap()
            .into_iter()
            .map(|e| e.pattern_id)
            .collect();
        (own, ids)
    });
    for (me, other) in [(0, 1), (1, 0)] {
        let (own, ids) = &seats[me];
        let theirs = &seats[other].1;
        assert_eq!(own.traces().unwrap().len(), 1);
        assert_eq!(own.traces().unwrap()[0].trace.binding(), patterns_of(own));
        assert!(!ids.is_empty() && ids.iter().all(|i| !theirs.contains(i)));
        refused(KnowledgeStore::hydrate(own, &theirs[..1], 1_000_000).map(drop));
        refused(Maintainer::consolidate(own, &lab.traces().unwrap(), 2).map(drop));
        let mut evidence = KnowledgeStore::hydrate(own, ids, 1_000_000).unwrap();
        let c = Proposer::propose(own, &skill, "o", &evidence, &TemplateProposer, 1).unwrap();
        assert_eq!(c.binding, patterns_of(own));
        // Evidence put together by hand, around the store's own refusal.
        evidence.patterns.clone_from(&patterns);
        for l in [own, &lab] {
            refused(Proposer::propose(l, &skill, "o", &evidence, &TemplateProposer, 1).map(drop));
        }
    }
}

/// The one binding of every pattern a reader holds.
fn patterns_of(lab: &Lab) -> modbit_domain::learning::LearningBinding {
    let mut all: Vec<_> = KnowledgeStore::patterns(lab)
        .unwrap()
        .into_iter()
        .map(|p| p.binding)
        .collect();
    all.dedup();
    assert_eq!(all.len(), 1, "{all:?}");
    all.remove(0)
}

/// A session admitted from another tenant as a handoff (M8.7) keeps its
/// origin: the receiving Core seals no trace of the origin's run, lists and
/// selects none of its memory, and takes nothing of it into its statistics.
#[tokio::test(flavor = "multi_thread")]
async fn qual_px_236_an_admitted_handoff_brings_no_learning_across() {
    const NOTE: &str = "tenant A's parser entry point is parse in src/lib.rs";
    let key = SigningKey::from_bytes(&[36u8; 32]);
    let (base, seen) = scripted_model(script(), vec![]).await;
    let (_repo, root) = plain_repo(&[("src/lib.rs", "pub fn parse() {}\n")]);
    let dirs: Vec<tempfile::TempDir> = (0..4).map(|_| tempfile::tempdir().unwrap()).collect();

    let mut a = Seat::open(dirs[0].path(), dirs[1].path(), &base, TENANT_A, &key).await;
    let (session, g) = session_with_lease(&mut a.c, 1).await;
    let task = a
        .run(&session, g, &root, 0x10, "explain the parser entry point")
        .await;
    for scope in ["repository", "user"] {
        let msg = ProposeMemory {
            task_id: Some(task.clone()),
            scope: scope.into(),
            record_type: "convention".into(),
            topic: "parser entry point".into(),
            content: NOTE.into(),
            confidence: 0.9,
            ..Default::default()
        };
        let m: MemoryProposed = a.call("ProposeMemory", msg, g).await.unwrap();
        let msg = PromoteMemory {
            task_id: Some(task.clone()),
            memory_id: m.memory_id,
        };
        let m: MemoryPromoted = a.call("PromoteMemory", msg, g).await.unwrap();
        assert_eq!(m.outcome, "curated", "{m:?}");
    }
    a.publish(&session, g).await;
    assert_eq!(a.traces(dirs[1].path(), 1).await.len(), 1);
    let msg = ReadMirrorEvents {
        session_id: Some(session.clone()),
        after_offset: 0,
        limit: 2_000,
    };
    let log: MirrorEvents = a.call("ReadMirrorEvents", msg, None).await.unwrap();
    a.core.kill();

    let mut b = Seat::open(dirs[2].path(), dirs[3].path(), &base, TENANT_B, &key).await;
    let import = |admitted_handoff| ImportMirroredEvents {
        events: log.events.clone(),
        admitted_handoff,
        ..Default::default()
    };
    let refused = b
        .call::<MirroredEventsImported>("ImportMirroredEvents", import(false), None)
        .await
        .unwrap_err();
    assert_eq!(refused.0, "TENANT_MISMATCH", "{refused:?}");
    let done: MirroredEventsImported = b
        .call("ImportMirroredEvents", import(true), None)
        .await
        .unwrap();
    assert_eq!(done.imported as usize, log.events.len());
    // With everything the log names, the published baseline among it.
    let carried = ImportObjects {
        objects: objects(dirs[0].path()),
    };
    assert!(!carried.objects.is_empty());
    let _: ObjectsImported = b.call("ImportObjects", carried, None).await.unwrap();

    // The receiver works on in that session, in the same repository.
    let asked = seen.lock().unwrap().len();
    let g = b.lease(&session).await;
    let own = b
        .run(&session, g, &root, 0x30, "explain the parser entry point")
        .await;
    let msg = ListMemory {
        task_id: Some(own.clone()),
        ..Default::default()
    };
    let listed: MemoryList = b.call("ListMemory", msg, None).await.unwrap();
    assert!(listed.items.is_empty(), "{listed:?}");
    let bodies = seen.lock().unwrap()[asked..].to_vec();
    assert!(!bodies.is_empty());
    assert!(bodies.iter().all(|b| !b.to_string().contains(NOTE)));

    // Only the receiver's own run is sealed into the receiver's lab.
    let traces = b.traces(dirs[3].path(), 1).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(b.traces(dirs[3].path(), 1).await, traces);
    let mine: String = own.value.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(traces[0].trace.task.replace('-', ""), mine);
    assert_eq!(traces[0].trace.tenant, TENANT_B);

    assert_eq!(b.publish(&session, g).await.tasks, 1, "its own task alone");
    let made = b.materialize(&session, g, "stats-b").await;
    assert!(made.materialized && made.samples == 1, "{made:?}");
}
