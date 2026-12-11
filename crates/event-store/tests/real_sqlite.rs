//! Real-effect tests for the Event Store: real SQLite files on disk, a real
//! object directory, process reopen, a hard kill (SIGKILL / TerminateProcess)
//! of a writer process mid-append, and row-level tampering.
//!
//! These tests exercise the raw log with the `Checkpoint` aggregate, whose
//! projection belongs to a later milestone, so payloads stay free-form.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use modbit_domain::event::{Actor, AggregateType, PayloadRef};
use modbit_domain::{SessionId, TaskId, TenantId};
use modbit_event_store::{AppendRequest, Error, EventStore, NewEvent};
use serde_json::json;

fn req(
    session: SessionId,
    agg: [u8; 16],
    expected: Option<u64>,
    events: Vec<NewEvent>,
) -> AppendRequest {
    AppendRequest {
        tenant_id: TenantId::from_bytes([7; 16]),
        session_id: session,
        task_id: None,
        run_id: None,
        turn_id: None,
        step_id: None,
        aggregate_type: AggregateType::Checkpoint,
        aggregate_id: agg,
        expected_sequence: expected,
        events,
    }
}

fn ev(t: &str, payload: serde_json::Value) -> NewEvent {
    NewEvent::new(t, payload, Actor::Core("test".into()))
}

#[test]
fn append_read_chain_and_reopen_on_real_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let session = SessionId::new();
    let task = *TaskId::new().as_bytes();
    let mut store = EventStore::open(dir.path()).unwrap();
    let stored = store
        .append(req(
            session,
            task,
            Some(0),
            vec![
                ev("TaskCreated", json!({"goal": "x"})),
                ev("TaskQueued", json!({})),
            ],
        ))
        .unwrap();
    assert_eq!(
        stored
            .iter()
            .map(|s| s.envelope.sequence)
            .collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!(
        stored.iter().map(|s| s.offset).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_ne!(
        stored[0].envelope.integrity_hash,
        stored[1].envelope.integrity_hash
    );

    // Optimistic concurrency: a stale expectation is rejected and nothing is written.
    let err = store
        .append(req(
            session,
            task,
            Some(0),
            vec![ev("TaskStarted", json!({}))],
        ))
        .unwrap_err();
    assert!(
        matches!(
            err,
            Error::SequenceConflict {
                expected: 0,
                actual: 2,
                ..
            }
        ),
        "{err}"
    );
    assert_eq!(store.head(&task).unwrap().0, 2);

    // Large payloads go to the object store and verify on read.
    let big = json!({"blob": "z".repeat(100_000)});
    let s3 = store
        .append(req(
            session,
            task,
            Some(2),
            vec![ev("TaskSteered", big.clone())],
        ))
        .unwrap();
    assert!(matches!(s3[0].envelope.payload, PayloadRef::Object { .. }));
    assert_eq!(store.payload(&s3[0].envelope).unwrap(), big);
    assert_eq!(store.verify_aggregate(&task).unwrap(), 3);
    store.integrity_check().unwrap();
    drop(store);

    // Reopen from disk: everything is still there, in order, with the same hashes.
    let store = EventStore::open(dir.path()).unwrap();
    let events = store.read_aggregate(&task, 0, 100).unwrap();
    assert_eq!(events.len(), 3);
    assert_eq!(events[2].envelope.event_type, "TaskSteered");
    assert_eq!(
        events[0].envelope.integrity_hash,
        stored[0].envelope.integrity_hash
    );
    assert_eq!(store.verify_aggregate(&task).unwrap(), 3);
    assert!(dir.path().join("core.db").exists());
    assert!(dir.path().join("objects").is_dir());
}

#[test]
fn session_stream_resumes_from_offset_across_aggregates() {
    let dir = tempfile::tempdir().unwrap();
    let session = SessionId::new();
    let other_session = SessionId::new();
    let a = *TaskId::new().as_bytes();
    let b = *TaskId::new().as_bytes();
    let mut store = EventStore::open(dir.path()).unwrap();
    store
        .append(req(
            session,
            a,
            None,
            vec![ev("A1", json!({})), ev("A2", json!({}))],
        ))
        .unwrap();
    store
        .append(req(other_session, b, None, vec![ev("OTHER", json!({}))]))
        .unwrap();
    store
        .append(req(session, b, None, vec![ev("B1", json!({}))]))
        .unwrap();
    store
        .append(req(session, a, None, vec![ev("A3", json!({}))]))
        .unwrap();

    let first = store.read_session(&session, 0, 2).unwrap();
    assert_eq!(
        first
            .iter()
            .map(|e| e.envelope.event_type.as_str())
            .collect::<Vec<_>>(),
        ["A1", "A2"]
    );
    let cursor = first.last().unwrap().offset;
    let rest = store.read_session(&session, cursor, 100).unwrap();
    assert_eq!(
        rest.iter()
            .map(|e| e.envelope.event_type.as_str())
            .collect::<Vec<_>>(),
        ["B1", "A3"]
    );
    let all: Vec<_> = store.read_session(&session, 0, 100).unwrap();
    assert_eq!(all.len(), 4, "other session's events are excluded");
    assert_eq!(store.last_offset().unwrap(), 5);
}

#[test]
fn tampered_row_fails_verification() {
    let dir = tempfile::tempdir().unwrap();
    let session = SessionId::new();
    let task = *TaskId::new().as_bytes();
    let mut store = EventStore::open(dir.path()).unwrap();
    store
        .append(req(
            session,
            task,
            None,
            vec![
                ev("TaskCreated", json!({"goal": "honest"})),
                ev("TaskQueued", json!({})),
            ],
        ))
        .unwrap();
    drop(store);
    let conn = rusqlite::Connection::open(dir.path().join("core.db")).unwrap();
    conn.execute(
        "UPDATE events SET payload_inline = '{\"goal\":\"forged\"}' WHERE sequence = 1",
        [],
    )
    .unwrap();
    drop(conn);
    let store = EventStore::open(dir.path()).unwrap();
    let err = store.verify_aggregate(&task).unwrap_err();
    assert!(matches!(err, Error::Integrity { sequence: 1, .. }), "{err}");

    // A deleted row leaves a gap the chain check reports too.
    let conn = rusqlite::Connection::open(dir.path().join("core.db")).unwrap();
    conn.execute(
        "UPDATE events SET payload_inline = '{\"goal\":\"honest\"}' WHERE sequence = 1",
        [],
    )
    .unwrap();
    conn.execute("DELETE FROM events WHERE sequence = 1", [])
        .unwrap();
    drop(conn);
    let err = store.verify_aggregate(&task).unwrap_err();
    assert!(matches!(err, Error::Integrity { sequence: 2, .. }), "{err}");
}

#[test]
fn newer_schema_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    EventStore::open(dir.path()).unwrap();
    let conn = rusqlite::Connection::open(dir.path().join("core.db")).unwrap();
    conn.execute(
        "INSERT INTO schema_migrations (version, name, checksum, applied_at) VALUES (99, 'future', 'x', 0)",
        [],
    )
    .unwrap();
    drop(conn);
    let err = EventStore::open(dir.path()).unwrap_err();
    assert!(
        matches!(
            err,
            Error::SchemaTooNew {
                found: 99,
                supported: 20
            }
        ),
        "{err}"
    );
}

/// Writer role for the kill test: appends forever, one transaction per event.
fn writer_role(dir: &Path) -> ! {
    let session = SessionId::from_bytes([1; 16]);
    let task = [2u8; 16];
    let mut store = EventStore::open(dir).unwrap();
    let mut i = 0u64;
    loop {
        i += 1;
        store
            .append(req(
                session,
                task,
                None,
                vec![ev("Tick", json!({"i": i, "pad": "p".repeat(2000)}))],
            ))
            .unwrap();
    }
}

#[test]
fn hard_killed_writer_leaves_a_verifiable_prefix_and_no_torn_event() {
    if let Ok(dir) = std::env::var("MODBIT_EVENT_STORE_WRITER_DIR") {
        writer_role(Path::new(&dir));
    }
    let dir = tempfile::tempdir().unwrap();
    let exe: PathBuf = std::env::current_exe().unwrap();
    let mut child = Command::new(&exe)
        .args([
            "--exact",
            "hard_killed_writer_leaves_a_verifiable_prefix_and_no_torn_event",
            "--nocapture",
        ])
        .env("MODBIT_EVENT_STORE_WRITER_DIR", dir.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();

    // Let it commit a meaningful number of events, then kill it mid-flight.
    let task = [2u8; 16];
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut before_kill = 0;
    while Instant::now() < deadline {
        if let Ok(store) = EventStore::open(dir.path()) {
            before_kill = store.head(&task).unwrap().0;
            if before_kill >= 200 {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        before_kill >= 200,
        "writer produced only {before_kill} events in 30s"
    );
    child.kill().unwrap();
    let status = child.wait().unwrap();
    assert!(
        !status.success(),
        "child must have died from the kill, not exited cleanly"
    );

    // Recovery: the database opens, SQLite reports ok, and the hash chain is a
    // contiguous prefix of what the writer committed.
    let store = EventStore::open(dir.path()).unwrap();
    store.integrity_check().unwrap();
    let after = store.head(&task).unwrap().0;
    assert!(
        after >= before_kill,
        "committed events were lost: {after} < {before_kill}"
    );
    let verified = store.verify_aggregate(&task).unwrap();
    assert_eq!(verified, after);
    let last = store.read_aggregate(&task, after - 1, 1).unwrap().remove(0);
    assert_eq!(
        store.payload(&last.envelope).unwrap()["i"],
        json!(after),
        "last row is a whole event, not a torn one"
    );
}

/// QUAL-EV-0011: a multi-MB payload is content-addressed, retrievable by
/// digest after reopen, and a digest mismatch (tampered object) fails closed.
#[test]
fn qual_ev_0011_blob_addressed_payloads_survive_reopen_and_digest_mismatch_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let session = SessionId::new();
    let agg = *TaskId::new().as_bytes();
    let mut store = EventStore::open(dir.path()).unwrap();
    let blob = "z".repeat(3 * 1024 * 1024);
    let stored = store
        .append(req(
            session,
            agg,
            None,
            vec![ev("BigState", json!({"blob": blob}))],
        ))
        .unwrap();
    let PayloadRef::Object { object_hash, .. } = &stored[0].envelope.payload else {
        panic!("large payload must be stored by reference");
    };
    let hash = object_hash.clone();
    drop(store);
    let store = EventStore::open(dir.path()).unwrap();
    let bytes = store.objects().get(&hash).unwrap();
    assert!(bytes.len() > 3 * 1024 * 1024);
    assert_eq!(
        store.payload(&stored[0].envelope).unwrap()["blob"]
            .as_str()
            .unwrap()
            .len(),
        3 * 1024 * 1024
    );
    // Tamper with the object file: retrieval fails closed instead of returning corrupt bytes.
    let path = dir.path().join("objects").join(&hash[..2]).join(&hash[2..]);
    assert!(path.exists(), "{}", path.display());
    let mut corrupt = std::fs::read(&path).unwrap();
    corrupt[10] ^= 0xFF;
    std::fs::write(&path, corrupt).unwrap();
    assert!(
        store.objects().get(&hash).is_err(),
        "digest mismatch must fail closed"
    );
    assert!(store.payload(&stored[0].envelope).is_err());
}

/// REQ-EV-0132: evidence search answers by run/step and never crosses the
/// tenant, whatever scope ids are given.
#[test]
fn evidence_search_scopes_by_tenant_run_and_step() {
    use modbit_domain::ids::{RunId, RunStepId, TenantId};
    use modbit_event_store::EvidenceScope;
    let dir = tempfile::tempdir().unwrap();
    let mut store = EventStore::open(dir.path()).unwrap();
    let session = SessionId::new();
    let task = TaskId::new();
    let run_a = RunId::new();
    let run_b = RunId::new();
    let step = RunStepId::new();
    let tenant = TenantId::from_bytes([7; 16]);
    let other = TenantId::from_bytes([9; 16]);
    let mk = |tenant: TenantId,
              run: RunId,
              step: Option<RunStepId>,
              agg: [u8; 16],
              events: Vec<NewEvent>| AppendRequest {
        tenant_id: tenant,
        session_id: session,
        task_id: Some(task),
        run_id: Some(run),
        turn_id: None,
        step_id: step,
        aggregate_type: AggregateType::Checkpoint,
        aggregate_id: agg,
        expected_sequence: Some(0),
        events,
    };
    store
        .append(mk(
            tenant,
            run_a,
            Some(step),
            [1; 16],
            vec![ev(
                "StepFailed",
                json!({"failure_code": "COMPILE_ERROR", "note": "widget parser broke"}),
            )],
        ))
        .unwrap();
    store
        .append(mk(
            tenant,
            run_b,
            None,
            [2; 16],
            vec![ev("FileChanged", json!({"path": "src/widget.rs"}))],
        ))
        .unwrap();
    store
        .append(mk(
            other,
            run_a,
            Some(step),
            [3; 16],
            vec![ev(
                "StepFailed",
                json!({"failure_code": "COMPILE_ERROR", "note": "widget in another tenant"}),
            )],
        ))
        .unwrap();
    let all = store
        .search_evidence(&tenant, &EvidenceScope::default(), "widget", &[], 50)
        .unwrap();
    assert_eq!(all.len(), 2, "{all:?}");
    assert!(all.iter().all(|h| !h.snippet.contains("another tenant")));
    let kinds: Vec<&str> = all.iter().map(|h| h.kind.as_str()).collect();
    assert!(
        kinds.contains(&"error") && kinds.contains(&"file"),
        "{kinds:?}"
    );
    // By run.
    let by_run = store
        .search_evidence(
            &tenant,
            &EvidenceScope {
                run_id: Some(run_b),
                ..Default::default()
            },
            "widget",
            &[],
            50,
        )
        .unwrap();
    assert_eq!(by_run.len(), 1);
    assert_eq!(by_run[0].event_type, "FileChanged");
    assert_eq!(
        by_run[0].run_id.as_deref(),
        Some(run_b.to_string().as_str())
    );
    // By step.
    let by_step = store
        .search_evidence(
            &tenant,
            &EvidenceScope {
                step_id: Some(step),
                ..Default::default()
            },
            "compile_error",
            &[],
            50,
        )
        .unwrap();
    assert_eq!(by_step.len(), 1, "{by_step:?}");
    assert_eq!(
        by_step[0].step_id.as_deref(),
        Some(step.to_string().as_str())
    );
    // The other tenant sees only its own, even with the same run and step ids.
    let theirs = store
        .search_evidence(
            &other,
            &EvidenceScope {
                run_id: Some(run_a),
                step_id: Some(step),
                ..Default::default()
            },
            "widget",
            &[],
            50,
        )
        .unwrap();
    assert_eq!(theirs.len(), 1);
    assert!(theirs[0].snippet.contains("another tenant"));
    // Kind filter and a miss.
    assert!(
        store
            .search_evidence(
                &tenant,
                &EvidenceScope::default(),
                "widget",
                &["checkpoint".into()],
                50
            )
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .search_evidence(&tenant, &EvidenceScope::default(), "nothing_here", &[], 50)
            .unwrap()
            .is_empty()
    );
}

/// M8.2 (docs/24 "Sync model", docs/33 "Cloud worker lifecycle"): another
/// owner's log is imported verbatim — ids, sequences, actors, payloads and
/// integrity hashes unchanged — and it must continue each aggregate's chain
/// here: a second import of the same events writes nothing, an envelope
/// whose hash does not continue the chain is refused with the whole batch,
/// and after the import the local store's own appends chain on.
#[test]
fn qual_m8_2_imported_envelopes_are_verbatim_chain_checked_and_idempotent() {
    let src_dir = tempfile::tempdir().unwrap();
    let dst_dir = tempfile::tempdir().unwrap();
    let session = SessionId::new();
    let a = *TaskId::new().as_bytes();
    let b = *TaskId::new().as_bytes();
    let mut src = EventStore::open(src_dir.path()).unwrap();
    src.append(req(
        session,
        a,
        None,
        vec![ev("A1", json!({"n": 1})), ev("A2", json!({"n": 2}))],
    ))
    .unwrap();
    src.append(req(session, b, None, vec![ev("B1", json!({"n": 3}))]))
        .unwrap();
    src.append(req(session, a, None, vec![ev("A3", json!({"n": 4}))]))
        .unwrap();
    let exported: Vec<_> = src
        .read_session(&session, 0, 100)
        .unwrap()
        .into_iter()
        .map(|e| {
            let payload = src.payload(&e.envelope).unwrap();
            (e.envelope, payload)
        })
        .collect();
    assert_eq!(exported.len(), 4);

    let mut dst = EventStore::open(dst_dir.path()).unwrap();
    let (imported, present, last) = dst.import_envelopes(exported.clone()).unwrap();
    assert_eq!((imported, present, last), (4, 0, 4));
    let mirrored = dst.read_session(&session, 0, 100).unwrap();
    for (ours, theirs) in mirrored.iter().zip(&exported) {
        assert_eq!(ours.envelope.event_id, theirs.0.event_id);
        assert_eq!(ours.envelope.sequence, theirs.0.sequence);
        assert_eq!(ours.envelope.integrity_hash, theirs.0.integrity_hash);
        assert_eq!(ours.envelope.event_type, theirs.0.event_type);
        assert_eq!(dst.payload(&ours.envelope).unwrap(), theirs.1);
    }
    assert_eq!(dst.verify_aggregate(&a).unwrap(), 3);
    assert_eq!(dst.verify_aggregate(&b).unwrap(), 1);
    // Idempotent: the same batch again writes nothing.
    let (imported, present, last) = dst.import_envelopes(exported.clone()).unwrap();
    assert_eq!((imported, present, last), (0, 4, 4));
    // A fork: an envelope continuing the sequence but not the hash is
    // refused, and nothing of its batch is written.
    let mut forged = exported[3].0.clone();
    forged.event_id = modbit_domain::EventId::new();
    forged.sequence = 4;
    forged.integrity_hash = "0".repeat(64);
    let err = dst
        .import_envelopes(vec![(forged, json!({"n": 5}))])
        .unwrap_err();
    assert!(matches!(err, Error::Integrity { .. }), "{err:?}");
    assert_eq!(dst.read_session(&session, 0, 100).unwrap().len(), 4);
    // The local store chains its own appends on the imported prefix.
    let stored = dst
        .append(req(session, a, Some(3), vec![ev("A4", json!({"n": 6}))]))
        .unwrap();
    assert_eq!(stored[0].envelope.sequence, 4);
    assert_eq!(dst.verify_aggregate(&a).unwrap(), 4);
}

#[test]
fn engineering_memory_rows_round_trip_query_by_scope_and_survive_reopen() {
    use modbit_event_store::MemoryRow;
    let dir = tempfile::tempdir().unwrap();
    let row = |id: &str, scope: &str, status: &str, created: i64| MemoryRow {
        id: id.into(),
        scope_key: scope.into(),
        record_type: "fact".into(),
        topic: "test runner".into(),
        status: status.into(),
        sensitivity: "normal".into(),
        created_at_ms: created,
        expires_at_ms: None,
        updated_at_ms: created,
        doc: format!("{{\"id\":\"{id}\",\"content\":\"c-{id}\"}}"),
    };
    {
        let store = EventStore::open(dir.path()).unwrap();
        store
            .memory_upsert(&row("a", "user:u1", "proposed", 1000))
            .unwrap();
        store
            .memory_upsert(&row("b", "user:u1", "curated", 2000))
            .unwrap();
        store
            .memory_upsert(&row("c", "org:o1", "curated", 1500))
            .unwrap();
        // get by id.
        assert_eq!(store.memory_get("b").unwrap().unwrap().status, "curated");
        assert!(store.memory_get("nope").unwrap().is_none());
        // Upsert replaces by id (a promotion is a status change, one row).
        store
            .memory_upsert(&row("a", "user:u1", "curated", 1000))
            .unwrap();
        assert_eq!(store.memory_get("a").unwrap().unwrap().status, "curated");
        // in_scopes: only the named scopes, newest first.
        let in_user = store.memory_in_scopes(&["user:u1".into()]).unwrap();
        assert_eq!(
            in_user.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec!["b", "a"]
        );
        let both = store
            .memory_in_scopes(&["user:u1".into(), "org:o1".into()])
            .unwrap();
        assert_eq!(both.len(), 3);
        assert!(store.memory_in_scopes(&[]).unwrap().is_empty());
        assert_eq!(store.memory_all().unwrap().len(), 3);
    }
    // Reopen: the durable memory store survives (it is not a projection).
    let store = EventStore::open(dir.path()).unwrap();
    assert_eq!(store.memory_all().unwrap().len(), 3);
    assert_eq!(store.memory_get("c").unwrap().unwrap().scope_key, "org:o1");
}
