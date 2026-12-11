//! PX-113: the `memory_items` table is a projection of the `Memory`
//! aggregate's events. It is kept in the transaction that appends them,
//! rebuilds from the log to the same rows, drops a row the log does not
//! hold, and a legacy row (one written before memory mutations were events)
//! is put on the log exactly once.

use modbit_domain::event::{Actor, AggregateType};
use modbit_domain::{SessionId, TenantId};
use modbit_event_store::{AppendRequest, EventStore, MemoryRow, NewEvent, memory_aggregate_id};
use serde_json::json;

fn row(id: &str, status: &str, content: &str) -> MemoryRow {
    MemoryRow {
        id: id.into(),
        scope_key: "user:u1".into(),
        record_type: "fact".into(),
        topic: "t".into(),
        status: status.into(),
        sensitivity: "normal".into(),
        created_at_ms: 1,
        expires_at_ms: None,
        updated_at_ms: 1,
        doc: format!("{{\"status\":\"{status}\",\"content\":\"{content}\"}}"),
    }
}

/// The tenant of these tests' events (an item belongs to the tenant whose
/// event wrote it, REQ-PX-236).
fn tenant() -> TenantId {
    TenantId::from_bytes([0xA1; 16])
}

fn append(
    store: &mut EventStore,
    session: SessionId,
    id: &str,
    kind: &str,
    payload: serde_json::Value,
) {
    append_as(store, tenant(), session, id, kind, payload);
}

fn append_as(
    store: &mut EventStore,
    tenant: TenantId,
    session: SessionId,
    id: &str,
    kind: &str,
    payload: serde_json::Value,
) {
    let tenant_of_event = tenant;
    let tenant = move || tenant_of_event;
    store
        .append(AppendRequest {
            tenant_id: tenant(),
            session_id: session,
            task_id: None,
            run_id: None,
            turn_id: None,
            step_id: None,
            aggregate_type: AggregateType::Memory,
            aggregate_id: memory_aggregate_id(id),
            expected_sequence: None,
            events: vec![NewEvent::new(kind, payload, Actor::Core("test".into()))],
        })
        .unwrap();
}

fn snapshot(store: &EventStore) -> Vec<(String, String, String)> {
    let mut v: Vec<_> = store
        .memory_all()
        .unwrap()
        .into_iter()
        .map(|r| (r.id, r.status, r.doc))
        .collect();
    v.sort();
    v
}

#[test]
fn memory_events_project_into_the_table_and_a_rebuild_replays_them_to_the_same_rows() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = EventStore::open(dir.path()).unwrap();
    let (s1, s2) = (SessionId::new(), SessionId::new());
    // Proposed on one session's log, promoted and forgotten on another's:
    // memory is cross-session, and the projection reads them all.
    append(
        &mut store,
        s1,
        "a",
        "MemoryProposed",
        json!({"memory_id": "a", "row": row("a", "proposed", "x")}),
    );
    append(
        &mut store,
        s1,
        "b",
        "MemoryProposed",
        json!({"memory_id": "b", "row": row("b", "proposed", "y")}),
    );
    append(
        &mut store,
        s2,
        "a",
        "MemoryPromoted",
        json!({"memory_id": "a", "row": row("a", "curated", "x")}),
    );
    append(
        &mut store,
        s2,
        "b",
        "MemoryForgotten",
        json!({"memory_id": "b", "removed": true, "mode": "delete"}),
    );
    let before = snapshot(&store);
    assert_eq!(before.len(), 1, "{before:?}");
    assert_eq!(
        (before[0].0.as_str(), before[0].1.as_str()),
        ("a", "curated")
    );
    // The ledger is readable across sessions, oldest first.
    let events = store.read_memory_events(0, 100).unwrap();
    let kinds: Vec<&str> = events
        .iter()
        .map(|e| e.envelope.event_type.as_str())
        .collect();
    assert_eq!(
        kinds,
        [
            "MemoryProposed",
            "MemoryProposed",
            "MemoryPromoted",
            "MemoryForgotten"
        ]
    );
    // A rebuild replays to the same table.
    store.rebuild_projections().unwrap();
    assert_eq!(snapshot(&store), before);
    // A row written straight into the table is not on the log: a rebuild
    // drops it, and a recovery that finds the cursor behind does too.
    store.memory_upsert(&row("rogue", "curated", "z")).unwrap();
    assert_eq!(snapshot(&store).len(), 2);
    store.rebuild_projections().unwrap();
    assert_eq!(snapshot(&store), before, "a direct write does not survive");
}

#[test]
fn a_legacy_row_is_imported_once_and_is_then_a_pure_projection() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = EventStore::open(dir.path()).unwrap();
    // A row from before mutations were events.
    store
        .memory_upsert(&row("legacy", "curated", "old"))
        .unwrap();
    let ledger = SessionId::from_bytes([0x4D; 16]);
    assert_eq!(
        store
            .backfill_legacy_memory(TenantId::new(), ledger)
            .unwrap(),
        1
    );
    assert_eq!(
        store
            .backfill_legacy_memory(TenantId::new(), ledger)
            .unwrap(),
        0,
        "once per database"
    );
    store.rebuild_projections().unwrap();
    assert_eq!(
        snapshot(&store).len(),
        1,
        "the imported row survives a rebuild"
    );
    // From now on a row the log does not hold is not memory.
    store
        .memory_upsert(&row("late-direct-write", "curated", "z"))
        .unwrap();
    assert_eq!(
        store
            .backfill_legacy_memory(TenantId::new(), ledger)
            .unwrap(),
        0
    );
    store.rebuild_projections().unwrap();
    let rows = snapshot(&store);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "legacy");
}

/// REQ-PX-236: a row is bound to the tenant whose event wrote it and carries
/// its learning scope; a read names its tenant; an event of another tenant on
/// the same item id neither replaces nor removes the row; a rebuild derives
/// the same binding from the log.
#[test]
fn a_memory_row_is_bound_to_its_events_tenant_and_another_tenants_event_does_not_touch_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = EventStore::open(dir.path()).unwrap();
    let other = TenantId::from_bytes([0xB2; 16]);
    let s = SessionId::new();
    let mut shared_key = row("a", "curated", "x");
    shared_key.scope_key = "repository:git:0123".into();
    append(
        &mut store,
        s,
        "a",
        "MemoryPromoted",
        json!({"memory_id": "a", "row": shared_key}),
    );
    let mut theirs = row("b", "curated", "theirs");
    theirs.scope_key = "repository:git:0123".into();
    append_as(
        &mut store,
        other,
        s,
        "b",
        "MemoryPromoted",
        json!({"memory_id": "b", "row": theirs}),
    );
    let check = |store: &EventStore| {
        let keys = ["repository:git:0123".to_owned()];
        let ids = |t: TenantId| -> Vec<String> {
            store
                .memory_in_scopes_for(t, &keys)
                .unwrap()
                .into_iter()
                .map(|r| r.id)
                .collect()
        };
        assert_eq!(ids(tenant()), ["a"]);
        assert_eq!(ids(other), ["b"]);
        assert!(store.memory_get_for(tenant(), "a").unwrap().is_some());
        assert!(store.memory_get_for(other, "a").unwrap().is_none());
        assert!(store.memory_get_for(tenant(), "b").unwrap().is_none());
        assert_eq!(store.memory_all_for(other).unwrap().len(), 1);
        assert_eq!(
            store.memory_binding("a").unwrap(),
            Some((Some(tenant()), "REPOSITORY".to_owned()))
        );
        assert_eq!(
            store.memory_binding("b").unwrap(),
            Some((Some(other), "REPOSITORY".to_owned()))
        );
        assert!(store.memory_binding("nope").unwrap().is_none());
    };
    check(&store);
    // The other tenant's events on item `a`: a rewrite and a removal.
    append_as(
        &mut store,
        other,
        s,
        "a",
        "MemoryEdited",
        json!({"memory_id": "a", "row": row("a", "curated", "rewritten by another tenant")}),
    );
    append_as(
        &mut store,
        other,
        s,
        "a",
        "MemoryForgotten",
        json!({"memory_id": "a", "removed": true, "mode": "delete"}),
    );
    check(&store);
    let before = snapshot(&store);
    assert!(before.iter().all(|(_, _, doc)| !doc.contains("rewritten")));
    store.rebuild_projections().unwrap();
    assert_eq!(snapshot(&store), before);
    check(&store);
    // A row that is on no log has no tenant: no tenant's read returns it.
    store.memory_upsert(&row("direct", "curated", "z")).unwrap();
    assert_eq!(
        store.memory_binding("direct").unwrap(),
        Some((None, String::new()))
    );
    assert!(store.memory_get_for(tenant(), "direct").unwrap().is_none());
    assert!(
        store
            .memory_all_for(tenant())
            .unwrap()
            .iter()
            .all(|r| r.id != "direct")
    );
}
