//! The SQLite-backed store.

// PX-168 lint policy: this file baselined expect/unwrap sites; new ones need review.
#![allow(clippy::expect_used)]
use std::path::{Path, PathBuf};

use modbit_domain::event::{Actor, AggregateType, EventEnvelope, PayloadRef};
use modbit_domain::{
    EventId, RunId, RunStepId, SessionId, TaskId, TenantId, Timestamp, ToolCallId, TurnId,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};

use crate::migrations::MigrationReport;
use crate::objects::ObjectStore;
use crate::schema::INLINE_PAYLOAD_CEILING;
use crate::{Error, Result};

/// A stored event with its store-wide offset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredEvent {
    /// Store-wide monotonic offset (resume cursor).
    pub offset: u64,
    /// The envelope.
    pub envelope: EventEnvelope,
}

/// One row of the engineering-memory store (M9.1, docs/19). The `doc` is the
/// whole item as JSON (the Core's `modbit_memory::MemoryItem`); the other
/// columns index it for scoped query and conflict grouping. This store keeps
/// the row; the Core owns the item schema and the promotion/query logic.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MemoryRow {
    /// Item id.
    pub id: String,
    /// `kind:id` scope key.
    pub scope_key: String,
    /// Record type (snake_case).
    pub record_type: String,
    /// Topic (the conflict key within a scope and record type).
    pub topic: String,
    /// Lifecycle status (snake_case).
    pub status: String,
    /// Sensitivity (snake_case).
    pub sensitivity: String,
    /// Created (ms).
    pub created_at_ms: i64,
    /// Expiry (ms), if any.
    pub expires_at_ms: Option<i64>,
    /// Last write (ms).
    pub updated_at_ms: i64,
    /// The whole item as JSON.
    pub doc: String,
}

/// One row of the `projects` projection (PX-063).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectRow {
    /// Identity.
    pub project_id: modbit_domain::ProjectId,
    /// Display name.
    pub name: String,
    /// A palette role.
    pub color: String,
    /// An icon name.
    pub icon: String,
    /// The workspace root it is bound to.
    pub workspace_root: String,
    /// Whether it is archived.
    pub archived: bool,
    /// Created (ms).
    pub created_at_ms: i64,
    /// Last change (ms).
    pub updated_at_ms: i64,
    /// Offset of the event that created it.
    pub created_offset: u64,
    /// Offset of the latest event that changed it.
    pub last_offset: u64,
}

/// One row of the `project_members` projection: a task and the project that
/// holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectMemberRow {
    /// The task.
    pub task_id: TaskId,
    /// The project that holds it.
    pub project_id: modbit_domain::ProjectId,
    /// When it joined (ms).
    pub added_at_ms: i64,
    /// Offset of the event that added it.
    pub added_offset: u64,
}

const PROJECT_COLUMNS: &str = "project_id, name, color, icon, workspace_root, archived, created_at_ms, updated_at_ms, created_offset, last_offset";

fn project_row_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<ProjectRow> {
    Ok(ProjectRow {
        project_id: modbit_domain::ProjectId::from_bytes(blob16(r.get::<_, Vec<u8>>(0)?)?),
        name: r.get(1)?,
        color: r.get(2)?,
        icon: r.get(3)?,
        workspace_root: r.get(4)?,
        archived: r.get::<_, i64>(5)? != 0,
        created_at_ms: r.get(6)?,
        updated_at_ms: r.get(7)?,
        created_offset: u64::try_from(r.get::<_, i64>(8)?).unwrap_or_default(),
        last_offset: u64::try_from(r.get::<_, i64>(9)?).unwrap_or_default(),
    })
}

fn member_row_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<ProjectMemberRow> {
    Ok(ProjectMemberRow {
        task_id: TaskId::from_bytes(blob16(r.get::<_, Vec<u8>>(0)?)?),
        project_id: modbit_domain::ProjectId::from_bytes(blob16(r.get::<_, Vec<u8>>(1)?)?),
        added_at_ms: r.get(2)?,
        added_offset: u64::try_from(r.get::<_, i64>(3)?).unwrap_or_default(),
    })
}

/// The aggregate id of a memory item: the first sixteen bytes of the SHA-256
/// of its id (item ids are 64-character content hashes; the aggregate key is
/// a fixed sixteen bytes).
#[must_use]
pub fn memory_aggregate_id(memory_id: &str) -> [u8; 16] {
    let digest = Sha256::digest(memory_id.as_bytes());
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

fn memory_row_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryRow> {
    Ok(MemoryRow {
        id: r.get(0)?,
        scope_key: r.get(1)?,
        record_type: r.get(2)?,
        topic: r.get(3)?,
        status: r.get(4)?,
        sensitivity: r.get(5)?,
        created_at_ms: r.get(6)?,
        expires_at_ms: r.get(7)?,
        updated_at_ms: r.get(8)?,
        doc: r.get(9)?,
    })
}

/// Scope of an evidence search (REQ-EV-0132); every field narrows.
#[derive(Clone, Debug, Default)]
pub struct EvidenceScope {
    /// Session.
    pub session_id: Option<SessionId>,
    /// Task.
    pub task_id: Option<TaskId>,
    /// Run.
    pub run_id: Option<RunId>,
    /// Step.
    pub step_id: Option<RunStepId>,
}

/// One evidence hit: an event, a tool call, a step or a check that matched.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EvidenceHit {
    /// `message` | `tool` | `step` | `file` | `error` | `checkpoint` | `check` | `event`.
    pub kind: String,
    /// Store offset (events) or 0.
    pub offset: u64,
    /// Event type or row kind.
    pub event_type: String,
    /// Task.
    pub task_id: Option<String>,
    /// Run.
    pub run_id: Option<String>,
    /// Step.
    pub step_id: Option<String>,
    /// Tool call, when the hit is one.
    pub tool_call_id: Option<String>,
    /// Bounded excerpt around the match.
    pub snippet: String,
    /// When (ms), when known.
    pub occurred_at: Option<i64>,
}

/// One event to append. Lineage ids are copied onto the envelope.
#[derive(Clone, Debug)]
pub struct NewEvent {
    /// Canonical event type name.
    pub event_type: String,
    /// Payload JSON (stored inline or as an object depending on size).
    pub payload: serde_json::Value,
    /// Who caused it.
    pub actor: Actor,
    /// Causing event.
    pub causation_id: Option<EventId>,
    /// Correlation id.
    pub correlation_id: Option<EventId>,
    /// When it occurred (defaults to now when `None`).
    pub occurred_at: Option<Timestamp>,
}

impl NewEvent {
    /// Convenience constructor.
    pub fn new(event_type: impl Into<String>, payload: serde_json::Value, actor: Actor) -> Self {
        Self {
            event_type: event_type.into(),
            payload,
            actor,
            causation_id: None,
            correlation_id: None,
            occurred_at: None,
        }
    }
}

/// How hard an append is synced to the disk (DR-PX-2026-10-21-015).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Durability {
    /// `synchronous=FULL`: the commit is on the disk when the call returns.
    Full,
    /// `synchronous=NORMAL`: written to the WAL (survives the process), synced
    /// to the disk by the next full commit. Streamed assistant-text deltas only.
    Relaxed,
}

/// An append to one aggregate.
#[derive(Clone, Debug)]
pub struct AppendRequest {
    /// Tenant scope.
    pub tenant_id: TenantId,
    /// Session.
    pub session_id: SessionId,
    /// Task lineage.
    pub task_id: Option<TaskId>,
    /// Run lineage.
    pub run_id: Option<RunId>,
    /// Turn lineage.
    pub turn_id: Option<TurnId>,
    /// Step lineage.
    pub step_id: Option<RunStepId>,
    /// Aggregate kind.
    pub aggregate_type: AggregateType,
    /// Aggregate id bytes.
    pub aggregate_id: [u8; 16],
    /// Required current sequence of the aggregate (`0` for a new aggregate);
    /// `None` skips the optimistic check.
    pub expected_sequence: Option<u64>,
    /// Events in order.
    pub events: Vec<NewEvent>,
}

/// Fault injection for the kill-point suite (docs/54 faults 1 and 2; docs/19
/// "release-tested by process kill at every major state"; M4.6): the
/// process aborts right before or right after committing the n-th event of a
/// named type. `MODBIT_FAULT_KILL_BEFORE_EVENT="<EventType>:<n>"` and
/// `MODBIT_FAULT_KILL_AFTER_EVENT="<EventType>:<n>"`; unset in production.
#[derive(Debug, Default)]
struct FaultPlan {
    before: Option<(String, u32)>,
    after: Option<(String, u32)>,
    seen: std::collections::HashMap<String, u32>,
}

impl FaultPlan {
    fn from_env() -> Self {
        let parse = |var: &str| {
            let v = std::env::var(var).ok()?;
            let (ty, n) = v.split_once(':')?;
            Some((ty.to_owned(), n.parse::<u32>().ok()?))
        };
        Self {
            before: parse("MODBIT_FAULT_KILL_BEFORE_EVENT"),
            after: parse("MODBIT_FAULT_KILL_AFTER_EVENT"),
            seen: std::collections::HashMap::new(),
        }
    }

    fn armed(&self) -> bool {
        self.before.is_some() || self.after.is_some()
    }

    /// Count the events about to be committed; abort before the commit if
    /// the n-th event of the "before" type is among them.
    fn before_commit(&mut self, events: &[StoredEvent]) {
        if !self.armed() {
            return;
        }
        let mut hit = false;
        for e in events {
            let n = self.seen.entry(e.envelope.event_type.clone()).or_insert(0);
            *n += 1;
            if let Some((ty, at)) = &self.before
                && *ty == e.envelope.event_type
                && *n == *at
            {
                hit = true;
            }
        }
        if hit {
            eprintln!(
                "modbit-event-store: MODBIT_FAULT_KILL_BEFORE_EVENT hit; aborting before commit"
            );
            std::process::abort();
        }
    }

    /// Abort after the commit if the n-th event of the "after" type was in it.
    fn after_commit(&self, events: &[StoredEvent]) {
        let Some((ty, at)) = &self.after else {
            return;
        };
        // `seen` was counted in `before_commit` (the same batch).
        let count = self.seen.get(ty).copied().unwrap_or(0);
        let in_batch = events
            .iter()
            .filter(|e| e.envelope.event_type == *ty)
            .count() as u32;
        if in_batch > 0 && count >= *at && count - in_batch < *at {
            eprintln!(
                "modbit-event-store: MODBIT_FAULT_KILL_AFTER_EVENT hit; aborting after commit"
            );
            std::process::abort();
        }
    }
}

/// The canonical Event Store.
pub struct EventStore {
    conn: Connection,
    objects: ObjectStore,
    db_path: PathBuf,
    fault: FaultPlan,
    filter: Option<PayloadFilter>,
    /// Events loaded into memory by the read methods since this store
    /// opened: a reader that must not load a log can assert it did not move.
    events_read: std::sync::atomic::AtomicU64,
    /// A relaxed append could not return the connection to full durability:
    /// every further append is refused (fail closed).
    relaxed_stuck: bool,
}

/// What every appended payload passes before it is hashed and persisted
/// (docs/23 "Secrets": known secret fingerprints are removed before
/// persistence). The store holds no policy of its own; the host installs
/// one. Called with the event type and the payload, under the store's lock:
/// it must not reach back into the store.
pub type PayloadFilter = std::sync::Arc<dyn Fn(&str, &mut serde_json::Value) + Send + Sync>;

/// Seals a receipt: fills its `receipt_hash` from every other field
/// (`modbit_policy::ledger::seal`). The store links the chain; the ledger
/// owns the hash.
pub type ReceiptSealer =
    fn(modbit_domain::toolcall::EffectReceipt) -> modbit_domain::toolcall::EffectReceipt;

/// The event type that carries a protected-effect receipt.
const RECEIPT_EVENT: &str = "EffectReceiptAppended";

impl std::fmt::Debug for EventStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventStore")
            .field("db_path", &self.db_path)
            .finish_non_exhaustive()
    }
}

pub(crate) fn canonical_content(e: &EventEnvelope) -> Vec<u8> {
    // Deterministic byte string over every field except integrity_hash.
    let mut v = Vec::new();
    v.extend_from_slice(e.event_id.as_bytes());
    v.extend_from_slice(e.tenant_id.as_bytes());
    v.extend_from_slice(e.session_id.as_bytes());
    for id in [
        e.task_id.map(|x| *x.as_bytes()),
        e.run_id.map(|x| *x.as_bytes()),
        e.turn_id.map(|x| *x.as_bytes()),
        e.step_id.map(|x| *x.as_bytes()),
    ] {
        v.push(u8::from(id.is_some()));
        v.extend_from_slice(&id.unwrap_or([0; 16]));
    }
    v.extend_from_slice(e.aggregate_type.as_str().as_bytes());
    v.push(0);
    v.extend_from_slice(&e.aggregate_id);
    v.extend_from_slice(&e.sequence.to_be_bytes());
    v.extend_from_slice(e.event_type.as_bytes());
    v.push(0);
    v.extend_from_slice(&e.schema_version.to_be_bytes());
    v.extend_from_slice(&e.occurred_at.millis().to_be_bytes());
    v.extend_from_slice(
        serde_json::to_string(&e.actor)
            .expect("actor json")
            .as_bytes(),
    );
    v.push(0);
    for id in [e.causation_id, e.correlation_id] {
        v.push(u8::from(id.is_some()));
        v.extend_from_slice(id.map(|x| *x.as_bytes()).as_ref().unwrap_or(&[0; 16]));
    }
    match &e.payload {
        PayloadRef::Inline { payload } => {
            v.push(1);
            v.extend_from_slice(payload.to_string().as_bytes());
        }
        PayloadRef::Object {
            object_hash,
            byte_length,
        } => {
            v.push(2);
            v.extend_from_slice(object_hash.as_bytes());
            v.extend_from_slice(&byte_length.to_be_bytes());
        }
    }
    v
}

/// `sha256(previous_hash || canonical content)`.
pub(crate) fn chain_hash(previous: &str, e: &EventEnvelope) -> String {
    let mut h = Sha256::new();
    h.update(previous.as_bytes());
    h.update(canonical_content(e));
    hex::encode(h.finalize())
}

fn is_busy(e: &rusqlite::Error) -> bool {
    matches!(
        e,
        rusqlite::Error::SqliteFailure(f, _)
            if f.code == rusqlite::ErrorCode::DatabaseBusy || f.code == rusqlite::ErrorCode::DatabaseLocked
    )
}

fn opt_blob(id: Option<[u8; 16]>) -> Option<Vec<u8>> {
    id.map(|b| b.to_vec())
}

fn blob16(bytes: Vec<u8>) -> rusqlite::Result<[u8; 16]> {
    bytes.try_into().map_err(|_| rusqlite::Error::InvalidQuery)
}

impl EventStore {
    /// Install the filter every appended payload passes (see
    /// [`PayloadFilter`]); imported envelopes, already hashed, do not.
    pub fn set_payload_filter(&mut self, filter: PayloadFilter) {
        self.filter = Some(filter);
    }

    fn filtered(filter: Option<&PayloadFilter>, mut req: AppendRequest) -> AppendRequest {
        if let Some(f) = filter {
            for e in &mut req.events {
                f(&e.event_type, &mut e.payload);
            }
        }
        req
    }

    /// Open (creating) the store rooted at `dir`: `core.db` plus `objects/`.
    /// Applies pending migrations; refuses a newer schema.
    pub fn open(dir: &Path) -> Result<Self> {
        Self::open_with_report(dir).map(|(s, _)| s)
    }

    /// Open and return the migration report.
    pub fn open_with_report(dir: &Path) -> Result<(Self, MigrationReport)> {
        std::fs::create_dir_all(dir)?;
        let db_path = dir.join("core.db");
        // Opening sets pragmas and runs migrations, both of which take write
        // locks. The busy handler does not cover every lock-upgrade path
        // (SQLite returns BUSY immediately when waiting could deadlock), so a
        // concurrent opener retries with backoff for up to ten seconds.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let (conn, report) = loop {
            match Self::connect_and_migrate(&db_path) {
                Ok(v) => break v,
                Err(Error::Sqlite(e)) if is_busy(&e) && std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                Err(e) => return Err(e),
            }
        };
        let objects = ObjectStore::open(dir.join("objects"))?;
        let mut store = Self {
            conn,
            objects,
            db_path,
            fault: FaultPlan::from_env(),
            filter: None,
            events_read: std::sync::atomic::AtomicU64::new(0),
            relaxed_stuck: false,
        };
        if report.applied.iter().any(|v| *v >= 2) {
            // Projections were introduced after events may already exist: derive them.
            store.rebuild_after_migration()?;
        }
        Ok((store, report))
    }

    fn connect_and_migrate(db_path: &Path) -> Result<(Connection, MigrationReport)> {
        let mut conn = Connection::open(db_path)?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let report = crate::migrations::migrate(&mut conn)?;
        Ok((conn, report))
    }

    /// The object store.
    #[must_use]
    pub fn objects(&self) -> &ObjectStore {
        &self.objects
    }

    /// Path of `core.db`.
    #[must_use]
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Current sequence and integrity hash of an aggregate (`0`, empty for none).
    pub fn head(&self, aggregate_id: &[u8; 16]) -> Result<(u64, String)> {
        let row: Option<(i64, String)> = self
            .conn
            .query_row(
                "SELECT sequence, integrity_hash FROM events WHERE aggregate_id = ?1 ORDER BY sequence DESC LIMIT 1",
                params![aggregate_id.as_slice()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row
            .map(|(s, h)| (s as u64, h))
            .unwrap_or((0, String::new())))
    }

    /// Append events to one aggregate in a single transaction, updating the
    /// projections in that same transaction. Committed with full durability.
    pub fn append(&mut self, req: AppendRequest) -> Result<Vec<StoredEvent>> {
        self.append_with(req, Durability::Full)
    }

    /// [`Self::append`] with an explicit durability (DR-PX-2026-10-21-015).
    ///
    /// [`Durability::Relaxed`] commits with `synchronous=NORMAL`: the WAL
    /// frames are written (a killed process loses nothing) but not synced to
    /// the disk. It is accepted only for `AssistantTextDelta` events of an
    /// `AssistantStream` aggregate — the live preview of a message whose
    /// authoritative record is its completion event — and the connection is
    /// returned to `synchronous=FULL` before this call returns, whatever the
    /// outcome, so no other append is ever relaxed. The next full-durability
    /// commit syncs the whole WAL and so hardens every relaxed commit before
    /// it; a power loss can take only the tail after the last full commit.
    pub fn append_with(
        &mut self,
        req: AppendRequest,
        durability: Durability,
    ) -> Result<Vec<StoredEvent>> {
        let req = Self::filtered(self.filter.as_ref(), req);
        self.enter_durability(&req, durability)?;
        let result = self.append_committed(req);
        self.leave_durability(durability)?;
        result
    }

    /// [`Self::append_fenced`] with an explicit durability; see
    /// [`Self::append_with`].
    pub fn append_fenced_with(
        &mut self,
        req: AppendRequest,
        lease_generation: u64,
        durability: Durability,
    ) -> Result<Vec<StoredEvent>> {
        self.enter_durability(&req, durability)?;
        let result = self.append_fenced_committed(req, lease_generation);
        self.leave_durability(durability)?;
        result
    }

    /// The connection's `synchronous` level now (2 = FULL, 1 = NORMAL): outside
    /// a relaxed append it is always FULL. For diagnostics and tests.
    pub fn synchronous_level(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("PRAGMA synchronous", [], |r| r.get(0))?)
    }

    /// Check that `durability` is allowed for `req` and set the connection to it.
    fn enter_durability(&mut self, req: &AppendRequest, durability: Durability) -> Result<()> {
        if self.relaxed_stuck {
            return Err(Error::RelaxedRefused {
                detail: "the store could not return to full durability after a relaxed append"
                    .into(),
            });
        }
        if durability == Durability::Relaxed {
            let only_deltas = req.aggregate_type == AggregateType::AssistantStream
                && !req.events.is_empty()
                && req
                    .events
                    .iter()
                    .all(|e| e.event_type == "AssistantTextDelta");
            if !only_deltas {
                return Err(Error::RelaxedRefused {
                    detail: "relaxed durability is for AssistantTextDelta events of an AssistantStream aggregate only"
                        .into(),
                });
            }
            self.conn.pragma_update(None, "synchronous", "NORMAL")?;
        }
        Ok(())
    }

    /// Return the connection to full durability, whatever the append's outcome.
    /// Fail closed: a connection left relaxed would weaken every later commit.
    fn leave_durability(&mut self, durability: Durability) -> Result<()> {
        if durability == Durability::Relaxed
            && self
                .conn
                .pragma_update(None, "synchronous", "FULL")
                .is_err()
        {
            self.relaxed_stuck = true;
            return Err(Error::RelaxedRefused {
                detail: "the store could not return to full durability".into(),
            });
        }
        Ok(())
    }

    fn append_committed(&mut self, req: AppendRequest) -> Result<Vec<StoredEvent>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let out = append_in(&tx, &self.objects, req)?;
        self.fault.before_commit(&out);
        tx.commit()?;
        self.fault.after_commit(&out);
        Ok(out)
    }

    /// Import events another owner of the session recorded — the cloud
    /// log a Cloud Core Worker materializes locally (M8.2, docs/24 "Cloud
    /// Core Worker", docs/33 "Cloud worker lifecycle"). Each envelope is
    /// taken verbatim (its id, sequence, actor, payload and integrity hash);
    /// it must continue its aggregate's chain here — the next sequence, the
    /// hash recomputed over the previous one — or nothing of the batch is
    /// written. An envelope already present (same event id) is skipped.
    /// Projections are applied as for any append. Returns
    /// `(imported, already_present, last_offset)`.
    pub fn import_envelopes(
        &mut self,
        events: Vec<(EventEnvelope, serde_json::Value)>,
    ) -> Result<(u32, u32, u64)> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut imported = 0u32;
        let mut present = 0u32;
        let mut last = self_last_offset(&tx)?;
        let mut out = Vec::new();
        for (env, payload) in events {
            let exists: Option<i64> = tx
                .query_row(
                    "SELECT offset FROM events WHERE event_id = ?1",
                    params![env.event_id.as_bytes().as_slice()],
                    |r| r.get(0),
                )
                .optional()?;
            if exists.is_some() {
                present += 1;
                continue;
            }
            let (current, previous_hash) = {
                let row: Option<(i64, String)> = tx
                    .query_row(
                        "SELECT sequence, integrity_hash FROM events WHERE aggregate_id = ?1 ORDER BY sequence DESC LIMIT 1",
                        params![env.aggregate_id.as_slice()],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                row.map(|(s, h)| (s as u64, h))
                    .unwrap_or((0, String::new()))
            };
            if env.sequence != current + 1 {
                return Err(Error::SequenceConflict {
                    aggregate: hex::encode(env.aggregate_id),
                    expected: current + 1,
                    actual: env.sequence,
                });
            }
            let recomputed = chain_hash(&previous_hash, &env);
            if recomputed != env.integrity_hash {
                return Err(Error::Integrity {
                    aggregate: hex::encode(env.aggregate_id),
                    sequence: env.sequence,
                    detail: format!(
                        "imported event {} does not continue its aggregate's chain",
                        env.event_id
                    ),
                });
            }
            // The payload: inline as recorded, or into this store's objects.
            match &env.payload {
                PayloadRef::Object { object_hash, .. } => {
                    let bytes = payload.to_string();
                    let hash = self.objects.put(bytes.as_bytes())?;
                    if &hash != object_hash {
                        return Err(Error::Integrity {
                            aggregate: hex::encode(env.aggregate_id),
                            sequence: env.sequence,
                            detail: format!(
                                "imported payload of {} does not match its object hash",
                                env.event_id
                            ),
                        });
                    }
                }
                PayloadRef::Inline { .. } => {}
            }
            let (actor_type, actor_id) = actor_columns(&env.actor);
            let (inline, object_hash, byte_length) = match &env.payload {
                PayloadRef::Inline { payload } => (Some(payload.to_string()), None, None),
                PayloadRef::Object {
                    object_hash,
                    byte_length,
                } => (None, Some(object_hash.clone()), Some(*byte_length as i64)),
            };
            tx.execute(
                "INSERT INTO events (event_id, tenant_id, session_id, task_id, run_id, turn_id, step_id, aggregate_type, aggregate_id, sequence, event_type, schema_version, occurred_at, actor_type, actor_id, causation_id, correlation_id, payload_inline, payload_object_hash, payload_byte_length, integrity_hash)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)",
                params![
                    env.event_id.as_bytes().as_slice(),
                    env.tenant_id.as_bytes().as_slice(),
                    env.session_id.as_bytes().as_slice(),
                    opt_blob(env.task_id.map(|x| *x.as_bytes())),
                    opt_blob(env.run_id.map(|x| *x.as_bytes())),
                    opt_blob(env.turn_id.map(|x| *x.as_bytes())),
                    opt_blob(env.step_id.map(|x| *x.as_bytes())),
                    env.aggregate_type.as_str(),
                    env.aggregate_id.as_slice(),
                    env.sequence as i64,
                    &env.event_type,
                    env.schema_version,
                    env.occurred_at.millis(),
                    actor_type,
                    actor_id,
                    opt_blob(env.causation_id.map(|x| *x.as_bytes())),
                    opt_blob(env.correlation_id.map(|x| *x.as_bytes())),
                    inline,
                    object_hash,
                    byte_length,
                    &env.integrity_hash,
                ],
            )?;
            let offset = tx.last_insert_rowid() as u64;
            last = offset;
            let stored = StoredEvent {
                offset,
                envelope: env,
            };
            crate::projections::apply(&tx, &stored, &self.objects)?;
            out.push(stored);
            imported += 1;
        }
        self.fault.before_commit(&out);
        tx.commit()?;
        self.fault.after_commit(&out);
        Ok((imported, present, last))
    }

    /// Append several requests — different aggregates — in one transaction
    /// (docs/19: "Core commits event + critical projection changes in one
    /// transaction"; M4.6): a tool call's outcome and the file changes it
    /// made land together or not at all, so a kill between them cannot leave
    /// an effect without its record. Requests are applied in order.
    pub fn append_all(
        &mut self,
        reqs: Vec<AppendRequest>,
        lease_generation: Option<u64>,
    ) -> Result<Vec<StoredEvent>> {
        self.append_all_inner(reqs, lease_generation, None)
    }

    /// [`Self::append_all`] for a batch that carries protected-effect
    /// receipts (FIX-08): inside the one `IMMEDIATE` transaction that writes
    /// the batch, every `EffectReceiptAppended` is linked to the chain's tail
    /// *at that moment* (`previous_receipt_hash` is overwritten with it) and
    /// sealed with `seal`, in batch order, so concurrent writers cannot fork
    /// the chain: the transaction lock serializes them and each receipt is
    /// sealed over the receipt that committed before it. The store does not
    /// own the hash function (the ledger in `modbit-policy` does); it only
    /// guarantees the tail is read where it cannot move.
    pub fn append_all_chained(
        &mut self,
        reqs: Vec<AppendRequest>,
        lease_generation: Option<u64>,
        seal: ReceiptSealer,
    ) -> Result<Vec<StoredEvent>> {
        self.append_all_inner(reqs, lease_generation, Some(seal))
    }

    fn append_all_inner(
        &mut self,
        mut reqs: Vec<AppendRequest>,
        lease_generation: Option<u64>,
        seal: Option<ReceiptSealer>,
    ) -> Result<Vec<StoredEvent>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let (Some(g), Some(first)) = (lease_generation, reqs.first()) {
            let current: Option<i64> = tx
                .query_row(
                    "SELECT lease_generation FROM sessions WHERE session_id = ?1",
                    params![first.session_id.as_bytes().as_slice()],
                    |r| r.get(0),
                )
                .optional()?;
            let current = current.map_or(0, |c| c as u64);
            if current != g {
                return Err(Error::StaleLease {
                    session: first.session_id.to_string(),
                    presented: g,
                    current,
                });
            }
        }
        if let Some(seal) = seal {
            let mut tail = crate::projections::last_receipt_hash(&tx)?;
            for req in &mut reqs {
                for ev in &mut req.events {
                    if ev.event_type != RECEIPT_EVENT {
                        continue;
                    }
                    let mut e: modbit_domain::toolcall::ToolCallEvent =
                        serde_json::from_value(ev.payload.clone())?;
                    if let modbit_domain::toolcall::ToolCallEvent::EffectReceiptAppended {
                        receipt,
                    } = &mut e
                    {
                        receipt.previous_receipt_hash = tail.clone();
                        let sealed = seal(receipt.clone());
                        tail = Some(sealed.receipt_hash.clone());
                        *receipt = sealed;
                    }
                    ev.payload = serde_json::to_value(&e)?;
                }
            }
        }
        let mut out = Vec::new();
        for req in reqs {
            let req = Self::filtered(self.filter.as_ref(), req);
            out.extend(append_in(&tx, &self.objects, req)?);
        }
        self.fault.before_commit(&out);
        tx.commit()?;
        self.fault.after_commit(&out);
        Ok(out)
    }

    /// Append under the session kernel lease (docs/13 "Fencing and epochs",
    /// docs/33 "Session kernel lease", M4.4): the events land only if the
    /// session's lease generation is exactly `lease_generation` at commit
    /// time, checked inside the same transaction. A writer whose lease was
    /// superseded gets [`Error::StaleLease`] and nothing is written — it may
    /// still record audit events through [`Self::append`], but it cannot
    /// advance state.
    pub fn append_fenced(
        &mut self,
        req: AppendRequest,
        lease_generation: u64,
    ) -> Result<Vec<StoredEvent>> {
        self.append_fenced_with(req, lease_generation, Durability::Full)
    }

    fn append_fenced_committed(
        &mut self,
        req: AppendRequest,
        lease_generation: u64,
    ) -> Result<Vec<StoredEvent>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current: Option<i64> = tx
            .query_row(
                "SELECT lease_generation FROM sessions WHERE session_id = ?1",
                params![req.session_id.as_bytes().as_slice()],
                |r| r.get(0),
            )
            .optional()?;
        let current = current.map_or(0, |g| g as u64);
        if current != lease_generation {
            return Err(Error::StaleLease {
                session: req.session_id.to_string(),
                presented: lease_generation,
                current,
            });
        }
        let req = Self::filtered(self.filter.as_ref(), req);
        let out = append_in(&tx, &self.objects, req)?;
        self.fault.before_commit(&out);
        tx.commit()?;
        self.fault.after_commit(&out);
        Ok(out)
    }

    /// Execute a mutating command idempotently (docs/30: "Mutating commands are
    /// idempotent by `command_id`"). A retry with the same `command_id` and
    /// `request_hash` returns the recorded outcome without appending; the same
    /// id with a different hash is a conflict.
    pub fn execute_command(
        &mut self,
        cmd: CommandRecord,
        req: AppendRequest,
    ) -> Result<CommandOutcome> {
        self.execute_command_all(cmd, vec![req])
    }

    /// What an earlier execution of this command appended, when there was
    /// one: the outcome a retry replays. For a command whose effect is not
    /// only events (PX-005: a file write), the caller asks this before
    /// acting, so a retry re-does nothing. The same id with a different
    /// request is a conflict.
    pub fn prior_command(&self, cmd: &CommandRecord) -> Result<Option<CommandOutcome>> {
        prior_outcome(&self.conn, cmd)
    }

    /// [`Self::execute_command`] over several aggregates in one transaction
    /// (docs/19 "one transaction"): the requests land together under the
    /// one command record, or not at all.
    pub fn execute_command_all(
        &mut self,
        cmd: CommandRecord,
        reqs: Vec<AppendRequest>,
    ) -> Result<CommandOutcome> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(replayed) = prior_outcome(&tx, &cmd)? {
            return Ok(replayed);
        }
        let mut events = Vec::new();
        for req in reqs {
            events.extend(append_in(&tx, &self.objects, req)?);
        }
        tx.execute(
            "INSERT INTO commands (command_id, tenant_id, command_type, request_hash, first_event_offset, last_event_offset, accepted_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                cmd.command_id.as_bytes().as_slice(),
                cmd.tenant_id.as_bytes().as_slice(),
                &cmd.command_type,
                &cmd.request_hash,
                events.first().map(|e| e.offset as i64),
                events.last().map(|e| e.offset as i64),
                Timestamp::now().millis(),
            ],
        )?;
        self.fault.before_commit(&events);
        tx.commit()?;
        self.fault.after_commit(&events);
        Ok(CommandOutcome::Applied(events))
    }

    /// Whether `projects` and `project_members` are exactly the fold of the
    /// log's `Project` events. Nothing is changed (the check runs in a
    /// transaction that is dropped).
    pub fn project_tables_agree_with_log(&mut self) -> Result<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        crate::projections::project_tables_agree_with_log(&tx, &self.objects)
    }

    /// Rebuild every projection row from the event log (idempotent).
    pub fn rebuild_projections(&mut self) -> Result<u64> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let n = crate::projections::rebuild(&tx, &self.objects)?;
        tx.commit()?;
        Ok(n)
    }

    /// The rebuild that follows a schema migration. A store from before
    /// memory mutations were events (PX-113) may still hold rows that are on
    /// no log: the Core puts them on the log once, at its next start
    /// ([`EventStore::backfill_legacy_memory`]). A migration rebuilds before
    /// the Core has had that turn, so this rebuild carries those rows over
    /// (REQ-PX-236: a migration keeps every existing item). Once the import
    /// has happened a row that is not on the log is not memory, here as in
    /// every other rebuild.
    fn rebuild_after_migration(&mut self) -> Result<u64> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let adopted: Option<String> = tx
            .query_row(
                "SELECT value FROM schema_meta WHERE key = 'memory_log_adopted'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let unadopted: Vec<MemoryRow> = if adopted.is_some() {
            Vec::new()
        } else {
            let mut stmt = tx.prepare(
                "SELECT id, scope_key, record_type, topic, status, sensitivity, created_at_ms, expires_at_ms, updated_at_ms, doc FROM memory_items",
            )?;
            stmt.query_map([], memory_row_from)?
                .collect::<std::result::Result<Vec<_>, _>>()?
        };
        let n = crate::projections::rebuild(&tx, &self.objects)?;
        for row in &unadopted {
            let on_log: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM events WHERE aggregate_type = 'memory' AND aggregate_id = ?1)",
                params![memory_aggregate_id(&row.id).as_slice()],
                |r| r.get(0),
            )?;
            if on_log {
                continue;
            }
            tx.execute(
                "INSERT OR IGNORE INTO memory_items (id, scope_key, record_type, topic, status, sensitivity, created_at_ms, expires_at_ms, updated_at_ms, doc) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    row.id,
                    row.scope_key,
                    row.record_type,
                    row.topic,
                    row.status,
                    row.sensitivity,
                    row.created_at_ms,
                    row.expires_at_ms,
                    row.updated_at_ms,
                    row.doc,
                ],
            )?;
        }
        tx.commit()?;
        Ok(n)
    }

    /// Startup recovery (docs/19 resume steps 2 and 3 for M1, docs/33 step 11):
    /// SQLite integrity check, hash-chain verification of every aggregate,
    /// projection catch-up from the log when the cursor lags, and a persisted,
    /// monotonically increasing boot generation. Returns what was done.
    pub fn recover_on_start(&mut self) -> Result<RecoveryOutcome> {
        let started = std::time::Instant::now();
        self.integrity_check()?;
        let mut notes = Vec::new();
        let aggregate_ids: Vec<Vec<u8>> = {
            let mut stmt = self
                .conn
                .prepare("SELECT DISTINCT aggregate_id FROM events")?;
            let rows = stmt.query_map([], |r| r.get::<_, Vec<u8>>(0))?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        let mut events_verified = 0u64;
        for id in &aggregate_ids {
            let arr: [u8; 16] = id.as_slice().try_into().map_err(|_| Error::Integrity {
                aggregate: hex::encode(id),
                sequence: 0,
                detail: "aggregate id is not 16 bytes".into(),
            })?;
            events_verified += self.verify_aggregate(&arr)?;
        }
        let last_offset = self.last_offset()?;
        let projection_offset = self.projection_offset()?;
        let mut projections_rebuilt = false;
        if projection_offset != last_offset {
            notes.push(format!("projection cursor {projection_offset} lagged the log at {last_offset}; rebuilt from the log"));
            self.rebuild_projections()?;
            projections_rebuilt = true;
        }
        if !projections_rebuilt && !self.project_tables_agree_with_log()? {
            // The membership map is a projection of the log and never its
            // authority (PX-063): a map that disagrees is rebuilt from the
            // log and the disagreement is reported, not trusted.
            notes.push("project records or membership disagreed with the Project events of the log; rebuilt from the log".to_owned());
            self.rebuild_projections()?;
            projections_rebuilt = true;
        }
        let boot_generation: u64 = {
            let prev: Option<String> = self
                .conn
                .query_row(
                    "SELECT value FROM schema_meta WHERE key = 'boot_generation'",
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            let next = prev.and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) + 1;
            self.conn.execute(
                "INSERT OR REPLACE INTO schema_meta (key, value) VALUES ('boot_generation', ?1)",
                params![next.to_string()],
            )?;
            next
        };
        let sessions: i64 = self
            .conn
            .query_row("SELECT count(*) FROM sessions", [], |r| r.get(0))?;
        let tasks: i64 = self
            .conn
            .query_row("SELECT count(*) FROM tasks", [], |r| r.get(0))?;
        Ok(RecoveryOutcome {
            boot_generation,
            last_offset,
            events_verified,
            aggregates_verified: aggregate_ids.len() as u64,
            projections_rebuilt,
            sessions: sessions as u64,
            tasks: tasks as u64,
            notes,
            recovery_ms: started.elapsed().as_millis() as u64,
        })
    }

    /// Offset the projections are caught up to.
    pub fn projection_offset(&self) -> Result<u64> {
        let v: Option<i64> = self
            .conn
            .query_row(
                "SELECT last_offset FROM projection_state WHERE name = ?1",
                params![crate::projections::PROJECTION_NAME],
                |r| r.get(0),
            )
            .optional()?;
        Ok(v.unwrap_or(0) as u64)
    }

    /// Load a task projection.
    pub fn task(&self, id: &TaskId) -> Result<Option<modbit_domain::task::Task>> {
        crate::projections::load_task(&self.conn, id)
    }

    /// Load a session projection.
    pub fn session(&self, id: &SessionId) -> Result<Option<modbit_domain::session::Session>> {
        crate::projections::load_session(&self.conn, id)
    }

    /// Load a run projection.
    pub fn run(&self, id: &RunId) -> Result<Option<modbit_domain::run::Run>> {
        crate::projections::load_run(&self.conn, id)
    }

    /// Load a turn projection.
    pub fn turn(&self, id: &TurnId) -> Result<Option<modbit_domain::turn::Turn>> {
        crate::projections::load_turn(&self.conn, id)
    }

    /// Load a tool-call projection.
    pub fn tool_call(
        &self,
        id: &modbit_domain::ToolCallId,
    ) -> Result<Option<modbit_domain::toolcall::ToolCall>> {
        crate::projections::load_tool_call(&self.conn, id)
    }

    /// The task's outstanding tool calls (not succeeded, failed or cancelled:
    /// proposed, validated, awaiting approval, dispatched, streaming or of
    /// unknown outcome), oldest first.
    pub fn open_tool_calls(&self, task: &TaskId) -> Result<Vec<modbit_domain::toolcall::ToolCall>> {
        crate::projections::load_open_tool_calls(&self.conn, task)
    }

    /// Every tool call of a task, oldest first.
    pub fn tool_calls_for_task(
        &self,
        task: &TaskId,
    ) -> Result<Vec<modbit_domain::toolcall::ToolCall>> {
        crate::projections::load_tool_calls_for_task(&self.conn, task)
    }

    /// Load an approval projection.
    pub fn approval(
        &self,
        id: &modbit_domain::ApprovalId,
    ) -> Result<Option<modbit_domain::approval::Approval>> {
        crate::projections::load_approval(&self.conn, id)
    }

    /// The latest approval bound to a tool call.
    pub fn approval_for_call(
        &self,
        id: &modbit_domain::ToolCallId,
    ) -> Result<Option<modbit_domain::approval::Approval>> {
        crate::projections::load_approval_for_call(&self.conn, id)
    }

    /// Approvals across a session's tasks (pending first).
    pub fn approvals_for_session(
        &self,
        id: &SessionId,
    ) -> Result<Vec<modbit_domain::approval::Approval>> {
        crate::projections::load_approvals_for_session(&self.conn, id)
    }

    /// Every approval still waiting for a decision, oldest first.
    pub fn requested_approvals(&self) -> Result<Vec<modbit_domain::approval::Approval>> {
        crate::projections::load_requested_approvals(&self.conn)
    }

    /// The checkpoints of a task (docs/31 `checkpoints`), by epoch.
    pub fn checkpoints(&self, task: &TaskId) -> Result<Vec<crate::projections::CheckpointRow>> {
        crate::projections::load_checkpoints(&self.conn, task)
    }

    /// Every committed, not collected checkpoint of every task, by task and
    /// epoch (what the retention collector must keep blobs for, REQ-PX-102).
    pub fn all_live_checkpoints(&self) -> Result<Vec<(TaskId, crate::projections::CheckpointRow)>> {
        crate::projections::load_all_live_checkpoints(&self.conn)
    }

    /// The tasks of one session, oldest first.
    pub fn tasks_for_session(&self, id: &SessionId) -> Result<Vec<modbit_domain::task::Task>> {
        crate::projections::load_tasks_for_session(&self.conn, id)
    }

    /// Events of one aggregate with `sequence > after` whose type is one of
    /// `types`, ascending. The ledgers derived from a task's log (the
    /// checkpoint ledger of REQ-PX-061) read only their own event types.
    pub fn read_aggregate_of_types(
        &self,
        aggregate_id: &[u8; 16],
        types: &[&str],
        after: u64,
    ) -> Result<Vec<StoredEvent>> {
        if types.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; types.len()].join(",");
        let sql = format!(
            "SELECT {COLUMNS} FROM events WHERE aggregate_id = ? AND sequence > ? AND event_type IN ({marks}) ORDER BY sequence ASC"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let mut args: Vec<rusqlite::types::Value> = vec![
            rusqlite::types::Value::Blob(aggregate_id.to_vec()),
            rusqlite::types::Value::Integer(after as i64),
        ];
        args.extend(
            types
                .iter()
                .map(|t| rusqlite::types::Value::Text((*t).to_owned())),
        );
        let rows = stmt.query_map(rusqlite::params_from_iter(args), row_to_event)?;
        rows.map(|r| r.map_err(Error::from)).collect()
    }

    /// The agent nodes of a task (docs/31 `agent_nodes`, M6.1), in creation order.
    pub fn agent_nodes(&self, task: &TaskId) -> Result<Vec<crate::projections::AgentNodeRow>> {
        crate::projections::load_agent_nodes(&self.conn, task)
    }

    /// The work nodes of a task (docs/31 `work_nodes`, M6.1), in creation order.
    pub fn work_nodes(&self, task: &TaskId) -> Result<Vec<modbit_domain::agent::WorkNode>> {
        crate::projections::load_work_nodes(&self.conn, task)
    }

    /// The compaction requests of a task (docs/31 `compaction_epochs`),
    /// oldest first: pending, committed as an epoch, or rejected.
    pub fn compaction_epochs(
        &self,
        task: &TaskId,
    ) -> Result<Vec<crate::projections::CompactionEpochRow>> {
        crate::projections::load_compaction_epochs(&self.conn, task)
    }

    /// The materialized protocol state of a task (docs/31 `protocol_state`,
    /// docs/19 layer 2), written in the transaction of every event that
    /// touched its calls, approvals, leases, question or reconciliations.
    pub fn protocol_state(
        &self,
        session: &SessionId,
        task: &TaskId,
    ) -> Result<Option<modbit_protocol_state::ProtocolState>> {
        crate::projections::load_protocol_state(&self.conn, session, task)
    }

    /// The approvals of a task, oldest first.
    pub fn approvals_for_task(
        &self,
        task: &TaskId,
    ) -> Result<Vec<modbit_domain::approval::Approval>> {
        crate::projections::load_approvals_for_task(&self.conn, task)
    }

    /// Load a capability lease projection.
    pub fn lease(
        &self,
        id: &modbit_domain::CapabilityLeaseId,
    ) -> Result<Option<modbit_domain::lease::CapabilityLease>> {
        crate::projections::load_lease(&self.conn, id)
    }

    /// Leases of a task, newest first.
    pub fn leases_for_task(
        &self,
        id: &TaskId,
    ) -> Result<Vec<modbit_domain::lease::CapabilityLease>> {
        crate::projections::load_leases_for_task(&self.conn, id)
    }

    /// Active leases across a session's tasks.
    pub fn active_leases_for_session(
        &self,
        id: &SessionId,
    ) -> Result<Vec<modbit_domain::lease::CapabilityLease>> {
        crate::projections::load_active_leases_for_session(&self.conn, id)
    }

    /// Newest receipt hash in the protected-effect chain.
    pub fn last_receipt_hash(&self) -> Result<Option<String>> {
        crate::projections::last_receipt_hash(&self.conn)
    }

    /// The receipt chain (all, or one task's).
    pub fn receipts(
        &self,
        task: Option<&TaskId>,
    ) -> Result<Vec<modbit_domain::toolcall::EffectReceipt>> {
        crate::projections::load_receipts(&self.conn, task)
    }

    /// Verification runs of an agent run.
    pub fn verification_runs(
        &self,
        run: &RunId,
    ) -> Result<Vec<crate::projections::VerificationRunRow>> {
        crate::projections::load_verification_runs(&self.conn, run)
    }

    /// Routing plans compiled for an agent run, with their slots (REQ-EPR-001).
    pub fn routing_plans(&self, run: &RunId) -> Result<Vec<crate::projections::RoutingPlanRow>> {
        crate::projections::load_routing_plans(&self.conn, run)
    }

    /// Attempts recorded against a routing plan, including the ones that
    /// failed and the ones whose cost the provider never reported.
    pub fn routing_attempts(
        &self,
        run: &RunId,
        plan_id: &str,
    ) -> Result<Vec<crate::projections::RoutingAttemptRow>> {
        crate::projections::load_routing_attempts(&self.conn, run, plan_id)
    }

    /// What admission decided about a run's plan (REQ-EPR-014).
    pub fn routing_admission(
        &self,
        run: &RunId,
        plan_id: &str,
    ) -> Result<Option<crate::projections::RoutingAdmissionRow>> {
        crate::projections::load_routing_admission(&self.conn, run, plan_id)
    }

    /// The activations recorded against a run's plan: what bounds a slot,
    /// and what a restart must recover rather than repeat.
    pub fn routing_activations(
        &self,
        run: &RunId,
        plan_id: &str,
    ) -> Result<Vec<crate::projections::RoutingActivationRow>> {
        crate::projections::load_routing_activations(&self.conn, run, plan_id)
    }

    /// Quarantined checks of an agent run: (check_id, first_run_id, rerun_id).
    pub fn flaky_checks(&self, run: &RunId) -> Result<Vec<(String, String, String)>> {
        crate::projections::load_flaky_checks(&self.conn, run)
    }

    /// Tasks in `Running` state.
    pub fn running_tasks(&self) -> Result<Vec<modbit_domain::task::Task>> {
        crate::projections::load_running_tasks(&self.conn)
    }

    /// Tasks that are running or waiting, oldest first.
    pub fn live_tasks(&self) -> Result<Vec<modbit_domain::task::Task>> {
        crate::projections::load_live_tasks(&self.conn)
    }

    /// Tasks that are queued, running or waiting, oldest first.
    pub fn open_tasks(&self) -> Result<Vec<modbit_domain::task::Task>> {
        crate::projections::load_open_tasks(&self.conn)
    }

    /// Tasks that are not terminal (queued, running, waiting, ready for
    /// review), oldest first.
    pub fn unfinished_tasks(&self) -> Result<Vec<modbit_domain::task::Task>> {
        crate::projections::load_unfinished_tasks(&self.conn)
    }

    /// Runs of a task, newest attempt first.
    pub fn runs_for_task(&self, id: &TaskId) -> Result<Vec<modbit_domain::run::Run>> {
        crate::projections::load_runs_for_task(&self.conn, id)
    }

    // ---- engineering memory (M9.1, docs/19; PX-113) ----------------------
    //
    // Low-level rows only: the whole item is the `doc` JSON, the columns
    // index it for scoped query and conflict grouping. The Core owns the
    // schema and the promotion/query/conflict logic (`modbit-memory`). Since
    // PX-113 the table is a PROJECTION of the `Memory` aggregate's events
    // (`projections::apply` keeps it in the transaction that appends them and
    // `rebuild_projections` replays it): nothing in the product writes it any
    // other way, so a row that is not on the log does not survive a rebuild.

    /// Insert or replace a memory row by id. Projection plumbing: the Core
    /// never calls this (a mutation is an event); the store's own tests use
    /// it to seed rows.
    #[doc(hidden)]
    pub fn memory_upsert(&self, row: &MemoryRow) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO memory_items (id, scope_key, record_type, topic, status, sensitivity, created_at_ms, expires_at_ms, updated_at_ms, doc) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            rusqlite::params![
                row.id,
                row.scope_key,
                row.record_type,
                row.topic,
                row.status,
                row.sensitivity,
                row.created_at_ms,
                row.expires_at_ms,
                row.updated_at_ms,
                row.doc,
            ],
        )?;
        Ok(())
    }

    /// One memory row by id, whatever tenant it belongs to. Store plumbing:
    /// a product read names its tenant ([`EventStore::memory_get_for`]).
    #[doc(hidden)]
    pub fn memory_get(&self, id: &str) -> Result<Option<MemoryRow>> {
        self.conn
            .query_row(
                "SELECT id, scope_key, record_type, topic, status, sensitivity, created_at_ms, expires_at_ms, updated_at_ms, doc FROM memory_items WHERE id = ?1",
                [id],
                memory_row_from,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Memory rows of every tenant in any of the given scope keys. Store
    /// plumbing: a product read names its tenant
    /// ([`EventStore::memory_in_scopes_for`]).
    #[doc(hidden)]
    pub fn memory_in_scopes(&self, scope_keys: &[String]) -> Result<Vec<MemoryRow>> {
        if scope_keys.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = (1..=scope_keys.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT id, scope_key, record_type, topic, status, sensitivity, created_at_ms, expires_at_ms, updated_at_ms, doc \
             FROM memory_items WHERE scope_key IN ({placeholders}) ORDER BY created_at_ms DESC, id ASC"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let params = rusqlite::params_from_iter(scope_keys.iter());
        let rows = stmt
            .query_map(params, memory_row_from)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// One memory row by id, where it belongs to `tenant` (REQ-PX-236). An
    /// item of another tenant, or one that is not on the log under a tenant
    /// yet, is no item to this caller.
    pub fn memory_get_for(&self, tenant: TenantId, id: &str) -> Result<Option<MemoryRow>> {
        self.conn
            .query_row(
                "SELECT id, scope_key, record_type, topic, status, sensitivity, created_at_ms, expires_at_ms, updated_at_ms, doc FROM memory_items WHERE id = ?1 AND tenant_id = ?2",
                params![id, tenant.as_bytes().as_slice()],
                memory_row_from,
            )
            .optional()
            .map_err(Into::into)
    }

    /// `tenant`'s memory rows in any of the given scope keys (any status),
    /// newest first (REQ-PX-236). A scope key two tenants share — the same
    /// person id, the same agent profile, the same repository — still reads
    /// only the caller's rows. An empty `scope_keys` returns nothing.
    pub fn memory_in_scopes_for(
        &self,
        tenant: TenantId,
        scope_keys: &[String],
    ) -> Result<Vec<MemoryRow>> {
        if scope_keys.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = (2..=scope_keys.len() + 1)
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT id, scope_key, record_type, topic, status, sensitivity, created_at_ms, expires_at_ms, updated_at_ms, doc \
             FROM memory_items WHERE tenant_id = ?1 AND scope_key IN ({placeholders}) ORDER BY created_at_ms DESC, id ASC"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let tenant = tenant.as_bytes().to_vec();
        let mut values: Vec<&dyn rusqlite::ToSql> = vec![&tenant];
        values.extend(scope_keys.iter().map(|k| k as &dyn rusqlite::ToSql));
        let rows = stmt
            .query_map(values.as_slice(), memory_row_from)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Every memory row of `tenant`, newest first (REQ-PX-236).
    pub fn memory_all_for(&self, tenant: TenantId) -> Result<Vec<MemoryRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, scope_key, record_type, topic, status, sensitivity, created_at_ms, expires_at_ms, updated_at_ms, doc \
             FROM memory_items WHERE tenant_id = ?1 ORDER BY created_at_ms DESC, id ASC",
        )?;
        let rows = stmt
            .query_map(params![tenant.as_bytes().as_slice()], memory_row_from)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// The tenant and the learning scope a memory row is bound to
    /// (REQ-PX-236); `None` when there is no such row. A row with no tenant
    /// is one that is not on the log yet.
    pub fn memory_binding(&self, id: &str) -> Result<Option<(Option<TenantId>, String)>> {
        self.conn
            .query_row(
                "SELECT tenant_id, learning_scope FROM memory_items WHERE id = ?1",
                [id],
                |r| {
                    let t: Option<Vec<u8>> = r.get(0)?;
                    Ok((
                        t.and_then(|b| <[u8; 16]>::try_from(b.as_slice()).ok())
                            .map(TenantId::from_bytes),
                        r.get(1)?,
                    ))
                },
            )
            .optional()
            .map_err(Into::into)
    }

    /// The kind of claim and the trust tier beside a memory row, and its
    /// subjects as `(path, symbol, digest)` (REQ-PX-223); `None` when there
    /// is no such row.
    #[allow(clippy::type_complexity)]
    pub fn memory_knowledge(
        &self,
        id: &str,
    ) -> Result<Option<(String, String, Vec<(String, String, String)>)>> {
        let Some((epistemic, trust)) = self
            .conn
            .query_row(
                "SELECT epistemic, trust_tier FROM memory_items WHERE id = ?1",
                [id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        else {
            return Ok(None);
        };
        let mut stmt = self.conn.prepare(
            "SELECT path, symbol, digest FROM memory_subjects WHERE memory_id = ?1 ORDER BY path, symbol",
        )?;
        let subjects = stmt
            .query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(Some((epistemic, trust, subjects)))
    }

    /// The ids of `tenant`'s memory items bound to a subject in `path`
    /// (REQ-PX-223), in id order: the file itself or a definition in it.
    pub fn memory_about_path(&self, tenant: TenantId, path: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT memory_id FROM memory_subjects WHERE tenant_id = ?1 AND path = ?2 ORDER BY memory_id",
        )?;
        let ids = stmt
            .query_map(params![tenant.as_bytes().as_slice(), path], |r| r.get(0))?
            .collect::<std::result::Result<Vec<String>, _>>()?;
        Ok(ids)
    }

    /// Every memory row of every tenant, newest first. Store plumbing (the
    /// legacy import, the store's own tests): a product read names its
    /// tenant ([`EventStore::memory_all_for`]).
    #[doc(hidden)]
    pub fn memory_all(&self) -> Result<Vec<MemoryRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, scope_key, record_type, topic, status, sensitivity, created_at_ms, expires_at_ms, updated_at_ms, doc \
             FROM memory_items ORDER BY created_at_ms DESC, id ASC",
        )?;
        let rows = stmt
            .query_map([], memory_row_from)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Every `Memory` event on the log, oldest first, across sessions (the
    /// memory ledger the `memory_items` projection replays; PX-113).
    pub fn read_memory_events(&self, after_offset: u64, limit: usize) -> Result<Vec<StoredEvent>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM events WHERE aggregate_type = 'memory' AND offset > ?1 ORDER BY offset ASC LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![after_offset as i64, limit as i64], row_to_event)?;
        rows.map(|r| r.map_err(Error::from)).collect()
    }

    /// Put legacy memory rows on the log (PX-113). Before this milestone the
    /// table was written directly; a row with no `Memory` event would be
    /// lost the first time the projections rebuild. Each such row is appended
    /// once as a `MemoryImported` event on `session_id` (the Core's memory
    /// ledger session), so the table is from then on a pure projection.
    /// Returns how many rows were imported.
    ///
    /// The import happens once per database: it is marked in `schema_meta`
    /// (`memory_log_adopted`), and from then on a row that is not on the log
    /// is not memory — a rebuild drops it, which is what makes the table a
    /// projection and a direct write to it worthless.
    pub fn backfill_legacy_memory(
        &mut self,
        tenant_id: TenantId,
        session_id: SessionId,
    ) -> Result<usize> {
        let adopted: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM schema_meta WHERE key = 'memory_log_adopted'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if adopted.is_some() {
            return Ok(0);
        }
        let mut imported = 0;
        let lagged = self.projection_offset()? != self.last_offset()?;
        for row in self.memory_all()? {
            let aggregate_id = memory_aggregate_id(&row.id);
            let has_events: bool = self.conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM events WHERE aggregate_type = 'memory' AND aggregate_id = ?1)",
                params![aggregate_id.as_slice()],
                |r| r.get(0),
            )?;
            if has_events {
                continue;
            }
            self.append(AppendRequest {
                tenant_id,
                session_id,
                task_id: None,
                run_id: None,
                turn_id: None,
                step_id: None,
                aggregate_type: AggregateType::Memory,
                aggregate_id,
                expected_sequence: Some(0),
                events: vec![NewEvent::new(
                    "MemoryImported",
                    serde_json::json!({
                        "event_type": "MemoryImported",
                        "memory_id": row.id,
                        "row": row,
                        "note": "a row written before memory mutations were events",
                    }),
                    Actor::Core("memory-backfill".into()),
                )],
            })?;
            imported += 1;
        }
        // An append moves the projection cursor to the new event; if the
        // projections were behind the log before it, that would hide the lag
        // from startup recovery, so replay everything now (the imported rows
        // are on the log, so the replay keeps them).
        if imported > 0 && lagged {
            self.rebuild_projections()?;
        }
        self.conn.execute(
            "INSERT OR REPLACE INTO schema_meta (key, value) VALUES ('memory_log_adopted', '1')",
            [],
        )?;
        Ok(imported)
    }

    // ---- projects (PX-063) ----------------------------------------------
    //
    // Read-only: `projects` and `project_members` are projections of the
    // `Project` aggregate's events and change only when `projections::apply`
    // folds one.

    /// Every project, newest first, archived ones included.
    pub fn projects(&self) -> Result<Vec<ProjectRow>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {PROJECT_COLUMNS} FROM projects ORDER BY created_offset DESC"
        ))?;
        let rows = stmt
            .query_map([], project_row_from)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// One project.
    pub fn project(&self, id: &modbit_domain::ProjectId) -> Result<Option<ProjectRow>> {
        self.conn
            .query_row(
                &format!("SELECT {PROJECT_COLUMNS} FROM projects WHERE project_id = ?1"),
                params![id.as_bytes().as_slice()],
                project_row_from,
            )
            .optional()
            .map_err(Into::into)
    }

    /// The tasks a project holds, oldest member first.
    pub fn project_members(&self, id: &modbit_domain::ProjectId) -> Result<Vec<ProjectMemberRow>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT task_id, project_id, added_at_ms, added_offset FROM project_members WHERE project_id = ?1 ORDER BY added_offset ASC, task_id ASC",
        )?;
        let rows = stmt
            .query_map(params![id.as_bytes().as_slice()], member_row_from)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// The project holding a task, if any.
    pub fn project_of_task(&self, task: &TaskId) -> Result<Option<ProjectMemberRow>> {
        self.conn
            .query_row(
                "SELECT task_id, project_id, added_at_ms, added_offset FROM project_members WHERE task_id = ?1",
                params![task.as_bytes().as_slice()],
                member_row_from,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Every membership, for the headers of a session's tasks.
    pub fn project_memberships(&self) -> Result<Vec<ProjectMemberRow>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT task_id, project_id, added_at_ms, added_offset FROM project_members ORDER BY added_offset ASC",
        )?;
        let rows = stmt
            .query_map([], member_row_from)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Load a run-step projection.
    pub fn step(&self, id: &RunStepId) -> Result<Option<modbit_domain::step::RunStep>> {
        crate::projections::load_step(&self.conn, id)
    }

    /// Events of one aggregate with `sequence > after`, ascending.
    pub fn read_aggregate(
        &self,
        aggregate_id: &[u8; 16],
        after: u64,
        limit: usize,
    ) -> Result<Vec<StoredEvent>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM events WHERE aggregate_id = ?1 AND sequence > ?2 ORDER BY sequence ASC LIMIT ?3"
        ))?;
        let rows = stmt.query_map(
            params![aggregate_id.as_slice(), after as i64, limit as i64],
            row_to_event,
        )?;
        self.counted(rows.map(|r| r.map_err(Error::from)).collect())
    }

    fn counted(&self, events: Result<Vec<StoredEvent>>) -> Result<Vec<StoredEvent>> {
        if let Ok(e) = &events {
            self.events_read
                .fetch_add(e.len() as u64, std::sync::atomic::Ordering::Relaxed);
        }
        events
    }

    /// How many events the read methods have loaded since this store opened.
    #[must_use]
    pub fn events_read(&self) -> u64 {
        self.events_read.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The log of one task up to `until_offset`, ascending: every event of
    /// the task's lineage, except that a stream of assistant text is
    /// represented by its first delta (the rest are read by the caller from
    /// the stream's own aggregate, only when it needs them).
    pub fn read_task_log(
        &self,
        session_id: &SessionId,
        task_id: &TaskId,
        until_offset: u64,
    ) -> Result<Vec<StoredEvent>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM events WHERE session_id = ?1 AND task_id = ?2 AND offset <= ?3 AND (event_type <> 'AssistantTextDelta' OR sequence = 1) ORDER BY offset ASC"
        ))?;
        let rows = stmt.query_map(
            params![
                session_id.as_bytes().as_slice(),
                task_id.as_bytes().as_slice(),
                until_offset as i64
            ],
            row_to_event,
        )?;
        self.counted(rows.map(|r| r.map_err(Error::from)).collect())
    }

    /// Whether `tenant` recorded anything for a task at an offset in
    /// `(after, until]` (REQ-PX-139: what may be exported is decided by when,
    /// and by whom, a request's events were recorded).
    pub fn task_recorded_in(
        &self,
        session_id: &SessionId,
        task_id: &TaskId,
        tenant: &TenantId,
        (after, until): (u64, u64),
    ) -> Result<bool> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM events WHERE session_id = ?1 AND offset > ?2 AND offset <= ?3 AND task_id = ?4 AND tenant_id = ?5)",
        )?;
        let clamp = |o: u64| i64::try_from(o).unwrap_or(i64::MAX);
        Ok(stmt.query_row(
            params![
                session_id.as_bytes().as_slice(),
                clamp(after),
                clamp(until),
                task_id.as_bytes().as_slice(),
                tenant.as_bytes().as_slice(),
            ],
            |r| r.get(0),
        )?)
    }

    /// Every task of a session, oldest first, from the task projection.
    pub fn session_tasks(&self, session_id: &SessionId) -> Result<Vec<modbit_domain::task::Task>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT task_id FROM tasks WHERE session_id = ?1 ORDER BY created_at ASC, task_id ASC",
        )?;
        let ids: Vec<[u8; 16]> = stmt
            .query_map(params![session_id.as_bytes().as_slice()], |r| {
                blob16(r.get::<_, Vec<u8>>(0)?)
            })?
            .collect::<std::result::Result<_, _>>()?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(t) = crate::projections::load_task(&self.conn, &TaskId::from_bytes(id))? {
                out.push(t);
            }
        }
        Ok(out)
    }

    /// Per-task digests of a session's log, computed by the database in a
    /// few grouped passes without loading any event (PX-042).
    pub fn task_digests(&self, session_id: &SessionId) -> Result<Vec<crate::digest::TaskDigest>> {
        crate::digest::task_digests(&self.conn, session_id)
    }

    /// The sessions where a task opened a pull request (PX-211): the only
    /// sessions the Core's scheduled refresh has anything to read for.
    pub fn sessions_with_pull_requests(&self) -> Result<Vec<SessionId>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT DISTINCT session_id FROM events
             WHERE event_type = 'ForgePullRequestOpened' AND session_id IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(SessionId::from_bytes(
                r.get::<_, Vec<u8>>(0)?
                    .try_into()
                    .map_err(|_| rusqlite::Error::InvalidQuery)?,
            ))
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Assistant streams (PX-041) that have deltas and no closing record:
    /// the streams a dead process left open, oldest first.
    pub fn open_streams(&self) -> Result<Vec<[u8; 16]>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT aggregate_id FROM events WHERE aggregate_type = 'assistant_stream'
             GROUP BY aggregate_id
             HAVING SUM(event_type IN ('AssistantMessageCompleted', 'AssistantMessageAborted')) = 0
             ORDER BY MIN(offset) ASC",
        )?;
        let rows = stmt.query_map([], |r| blob16(r.get::<_, Vec<u8>>(0)?))?;
        rows.map(|r| r.map_err(Error::from)).collect()
    }

    /// The latest `TaskNeedsAttention` payload of one task, if any
    /// (REQ-EV-0073: the status surface names the failure class, not a guess).
    pub fn latest_attention(&self, task: &TaskId) -> Result<Option<serde_json::Value>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM events WHERE aggregate_id = ?1 AND event_type = 'TaskNeedsAttention' ORDER BY sequence DESC LIMIT 1"
        ))?;
        let rows = stmt.query_map(params![task.as_bytes().as_slice()], row_to_event)?;
        let Some(e) = rows.map(|r| r.map_err(Error::from)).next().transpose()? else {
            return Ok(None);
        };
        self.payload(&e.envelope).map(Some)
    }

    /// Events of one session with `offset > after`, ascending by offset
    /// (the resume cursor of REQ-EV-0010).
    pub fn read_session(
        &self,
        session_id: &SessionId,
        after_offset: u64,
        limit: usize,
    ) -> Result<Vec<StoredEvent>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM events WHERE session_id = ?1 AND offset > ?2 ORDER BY offset ASC LIMIT ?3"
        ))?;
        let rows = stmt.query_map(
            params![
                session_id.as_bytes().as_slice(),
                after_offset as i64,
                limit as i64
            ],
            row_to_event,
        )?;
        self.counted(rows.map(|r| r.map_err(Error::from)).collect())
    }

    /// Events of one session with `offset > after_offset` whose type is one
    /// of `types`, ascending by offset (the fork edges of a session, the
    /// retention collector's view of what still names a checkpoint).
    pub fn read_session_of_types(
        &self,
        session_id: &SessionId,
        types: &[&str],
        after_offset: u64,
    ) -> Result<Vec<StoredEvent>> {
        if types.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; types.len()].join(",");
        let sql = format!(
            "SELECT {COLUMNS} FROM events WHERE session_id = ? AND offset > ? AND event_type IN ({marks}) ORDER BY offset ASC"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let mut args: Vec<rusqlite::types::Value> = vec![
            rusqlite::types::Value::Blob(session_id.as_bytes().to_vec()),
            rusqlite::types::Value::Integer(after_offset as i64),
        ];
        args.extend(
            types
                .iter()
                .map(|t| rusqlite::types::Value::Text((*t).to_owned())),
        );
        let rows = stmt.query_map(rusqlite::params_from_iter(args), row_to_event)?;
        rows.map(|r| r.map_err(Error::from)).collect()
    }

    /// Every event of every session with `offset > after_offset` whose type is
    /// one of `types`, ascending: the ledgers that span sessions (the worktree
    /// registry of PX-065 and the merge transactions of PX-119) fold their own
    /// event types from the start, not the whole log, and must not stop at a
    /// page boundary.
    pub fn read_all_of_types_to_end(
        &self,
        types: &[&str],
        after_offset: u64,
    ) -> Result<Vec<StoredEvent>> {
        let mut out = Vec::new();
        let mut cursor = after_offset;
        loop {
            let page = self.read_all_of_types(types, cursor, 1000)?;
            let Some(last) = page.last() else {
                return Ok(out);
            };
            cursor = last.offset;
            out.extend(page);
        }
    }

    /// Events of every session with `offset > after_offset` whose type is one
    /// of `types`, ascending by offset, up to `limit`. The policy records that
    /// outlive their task (run modes and allowlist rules, PX-057) are folded
    /// from exactly these types, from a cursor, so a refresh reads only what
    /// is new.
    pub fn read_all_of_types(
        &self,
        types: &[&str],
        after_offset: u64,
        limit: usize,
    ) -> Result<Vec<StoredEvent>> {
        if types.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; types.len()].join(",");
        let sql = format!(
            "SELECT {COLUMNS} FROM events WHERE offset > ? AND event_type IN ({marks}) ORDER BY offset ASC LIMIT ?"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let mut args: Vec<rusqlite::types::Value> =
            vec![rusqlite::types::Value::Integer(after_offset as i64)];
        args.extend(
            types
                .iter()
                .map(|t| rusqlite::types::Value::Text((*t).to_owned())),
        );
        args.push(rusqlite::types::Value::Integer(limit as i64));
        let rows = stmt.query_map(rusqlite::params_from_iter(args), row_to_event)?;
        self.counted(rows.map(|r| r.map_err(Error::from)).collect())
    }

    /// Up to `limit` events of every session with `offset > after_offset`,
    /// ascending (a whole-log pass: the collector's reachability mark).
    pub fn read_all_after(&self, after_offset: u64, limit: usize) -> Result<Vec<StoredEvent>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM events WHERE offset > ?1 ORDER BY offset ASC LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![after_offset as i64, limit as i64], row_to_event)?;
        rows.map(|r| r.map_err(Error::from)).collect()
    }

    /// Search the tenant's evidence — event types and payloads (inline or
    /// small objects), tool calls, run steps and verification checks — for
    /// the query's words within `scope` (REQ-EV-0132). Never crosses the
    /// tenant: the scope ids are only honoured for events the tenant owns.
    pub fn search_evidence(
        &self,
        tenant_id: &TenantId,
        scope: &EvidenceScope,
        query: &str,
        kinds: &[String],
        limit: usize,
    ) -> Result<Vec<EvidenceHit>> {
        let words: Vec<String> = query
            .split_whitespace()
            .map(str::to_ascii_lowercase)
            .filter(|w| !w.is_empty())
            .collect();
        if words.is_empty() {
            return Ok(vec![]);
        }
        let limit = limit.clamp(1, 500);
        let wants = |k: &str| kinds.is_empty() || kinds.iter().any(|x| x == k);
        let mut sql = format!("SELECT {COLUMNS} FROM events WHERE tenant_id = ?1");
        let mut args: Vec<rusqlite::types::Value> =
            vec![rusqlite::types::Value::Blob(tenant_id.as_bytes().to_vec())];
        if let Some(sid) = &scope.session_id {
            args.push(rusqlite::types::Value::Blob(sid.as_bytes().to_vec()));
            sql.push_str(&format!(" AND session_id = ?{}", args.len()));
        }
        if let Some(t) = &scope.task_id {
            args.push(rusqlite::types::Value::Blob(t.as_bytes().to_vec()));
            sql.push_str(&format!(" AND task_id = ?{}", args.len()));
        }
        if let Some(r) = &scope.run_id {
            args.push(rusqlite::types::Value::Blob(r.as_bytes().to_vec()));
            sql.push_str(&format!(" AND run_id = ?{}", args.len()));
        }
        if let Some(st) = &scope.step_id {
            args.push(rusqlite::types::Value::Blob(st.as_bytes().to_vec()));
            sql.push_str(&format!(" AND step_id = ?{}", args.len()));
        }
        sql.push_str(" ORDER BY offset DESC LIMIT 4000");
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), row_to_event)?;
        let matches = |text: &str| -> Option<usize> {
            let lower = text.to_ascii_lowercase();
            words.iter().filter_map(|w| lower.find(w.as_str())).min()
        };
        let snippet = |text: &str, at: usize| -> String {
            let start = text[..at]
                .char_indices()
                .rev()
                .nth(80)
                .map_or(0, |(i, _)| i);
            let end = text[at..]
                .char_indices()
                .nth(160)
                .map_or(text.len(), |(i, _)| at + i);
            text[start..end].replace('\n', " ")
        };
        let mut out: Vec<EvidenceHit> = Vec::new();
        let mut task_ids: Vec<TaskId> = Vec::new();
        for ev in rows {
            let ev = ev?;
            let env = &ev.envelope;
            if let Some(t) = env.task_id
                && !task_ids.contains(&t)
            {
                task_ids.push(t);
            }
            let kind = match env.event_type.as_str() {
                t if t.contains("Failed")
                    || t.contains("Regression")
                    || t.contains("Invariant")
                    || t.contains("Exhausted") =>
                {
                    "error"
                }
                t if t.starts_with("ToolCall") => "tool",
                t if t.starts_with("Step") => "step",
                t if t.contains("Checkpoint") => "checkpoint",
                t if t.starts_with("Model") || t.contains("Input") || t.contains("Question") => {
                    "message"
                }
                "FileChanged" => "file",
                _ => "event",
            };
            if !wants(kind) {
                continue;
            }
            let payload = self.payload(&ev.envelope).unwrap_or_default();
            // Referenced objects (tool results, step outputs, transcript
            // messages) are part of the evidence: small ones are searched too.
            let mut text = format!("{} {}", env.event_type, payload);
            if let Some(obj) = payload.as_object() {
                for (k, v) in obj.iter().filter(|(k, _)| k.ends_with("_ref")).take(3) {
                    if let Some(h) = v.as_str()
                        && h.len() == 64
                        && let Ok(bytes) = self.objects().get(h)
                        && bytes.len() <= 64 * 1024
                    {
                        text.push_str(&format!(" [{k}] {}", String::from_utf8_lossy(&bytes)));
                    }
                }
            }
            if let Some(at) = matches(&text) {
                out.push(EvidenceHit {
                    kind: kind.into(),
                    offset: ev.offset,
                    event_type: env.event_type.clone(),
                    task_id: env.task_id.map(|t| t.to_string()),
                    run_id: env.run_id.map(|r| r.to_string()),
                    step_id: env.step_id.map(|s| s.to_string()),
                    tool_call_id: (env.aggregate_type == AggregateType::ToolCall)
                        .then(|| ToolCallId::from_bytes(env.aggregate_id).to_string()),
                    snippet: snippet(&text, at),
                    occurred_at: Some(env.occurred_at.millis()),
                });
                if out.len() >= limit {
                    return Ok(out);
                }
            }
        }
        // Tool-call and check rows of the tenant's tasks in scope.
        if wants("tool") {
            for t in &task_ids {
                let mut st = self.conn.prepare_cached(
                    "SELECT tool_call_id, tool_name, status, policy_decision, step_id, completed_at FROM tool_calls WHERE task_id = ?1 ORDER BY completed_at DESC LIMIT 500",
                )?;
                let rows = st.query_map(params![t.as_bytes().as_slice()], |r| {
                    Ok((
                        r.get::<_, Vec<u8>>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<Vec<u8>>>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                    ))
                })?;
                for row in rows {
                    let (id, name, status, decision, step, at) = row?;
                    let text =
                        format!("tool_call {name} {status} {}", decision.unwrap_or_default());
                    if let Some(atm) = matches(&text) {
                        let arr = |b: &[u8]| <[u8; 16]>::try_from(b).ok();
                        out.push(EvidenceHit {
                            kind: "tool".into(),
                            offset: 0,
                            event_type: "tool_call".into(),
                            task_id: Some(t.to_string()),
                            run_id: None,
                            step_id: step
                                .as_deref()
                                .and_then(arr)
                                .map(|a| RunStepId::from_bytes(a).to_string()),
                            tool_call_id: arr(&id).map(|a| ToolCallId::from_bytes(a).to_string()),
                            snippet: snippet(&text, atm),
                            occurred_at: at,
                        });
                        if out.len() >= limit {
                            return Ok(out);
                        }
                    }
                }
            }
        }
        if wants("check") {
            for t in &task_ids {
                for run in self.runs_for_task(t).unwrap_or_default() {
                    if scope.run_id.is_some_and(|r| r != run.run_id) {
                        continue;
                    }
                    for vr in self.verification_runs(&run.run_id).unwrap_or_default() {
                        for (check_id, status) in &vr.checks {
                            let text = format!("check {check_id} {status} stage {}", vr.stage);
                            if let Some(atm) = matches(&text) {
                                out.push(EvidenceHit {
                                    kind: "check".into(),
                                    offset: 0,
                                    event_type: "check_result".into(),
                                    task_id: Some(t.to_string()),
                                    run_id: Some(run.run_id.to_string()),
                                    step_id: None,
                                    tool_call_id: None,
                                    snippet: snippet(&text, atm),
                                    occurred_at: None,
                                });
                                if out.len() >= limit {
                                    return Ok(out);
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    /// Highest offset in the store (`0` when empty).
    pub fn last_offset(&self) -> Result<u64> {
        let v: Option<i64> = self
            .conn
            .query_row("SELECT MAX(offset) FROM events", [], |r| r.get(0))?;
        Ok(v.unwrap_or(0) as u64)
    }

    /// Resolve a payload, fetching and verifying the object when stored by reference.
    pub fn payload(&self, e: &EventEnvelope) -> Result<serde_json::Value> {
        match &e.payload {
            PayloadRef::Inline { payload } => Ok(payload.clone()),
            PayloadRef::Object { object_hash, .. } => {
                Ok(serde_json::from_slice(&self.objects.get(object_hash)?)?)
            }
        }
    }

    /// Recompute the hash chain of one aggregate and check sequences are
    /// contiguous from 1; returns the number of verified events.
    pub fn verify_aggregate(&self, aggregate_id: &[u8; 16]) -> Result<u64> {
        let events = self.read_aggregate(aggregate_id, 0, usize::MAX)?;
        let mut previous = String::new();
        for (expected_seq, e) in (1u64..).zip(&events) {
            let env = &e.envelope;
            let agg = hex::encode(aggregate_id);
            if env.sequence != expected_seq {
                return Err(Error::Integrity {
                    aggregate: agg,
                    sequence: env.sequence,
                    detail: format!("expected sequence {expected_seq}"),
                });
            }
            let recomputed = chain_hash(&previous, env);
            if recomputed != env.integrity_hash {
                return Err(Error::Integrity {
                    aggregate: agg,
                    sequence: env.sequence,
                    detail: "integrity hash mismatch".into(),
                });
            }
            if let PayloadRef::Object { object_hash, .. } = &env.payload {
                self.objects.get(object_hash)?;
            }
            previous = env.integrity_hash.clone();
        }
        Ok(events.len() as u64)
    }

    /// Run SQLite's integrity check (docs/31 "periodic integrity check").
    pub fn integrity_check(&self) -> Result<()> {
        let v: String = self
            .conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        if v == "ok" {
            Ok(())
        } else {
            Err(Error::Integrity {
                aggregate: "<database>".into(),
                sequence: 0,
                detail: v,
            })
        }
    }
}

/// What startup recovery did (M1.5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryOutcome {
    /// Monotonic per-store Core start counter.
    pub boot_generation: u64,
    /// Highest offset in the log.
    pub last_offset: u64,
    /// Events whose hash chain was re-verified.
    pub events_verified: u64,
    /// Aggregates verified.
    pub aggregates_verified: u64,
    /// Whether projections had to be rebuilt from the log.
    pub projections_rebuilt: bool,
    /// Session rows.
    pub sessions: u64,
    /// Task rows.
    pub tasks: u64,
    /// Human-readable notes about what recovery had to repair.
    pub notes: Vec<String>,
    /// Wall time spent.
    pub recovery_ms: u64,
}

/// A command's identity for the idempotency ledger.
#[derive(Clone, Debug)]
pub struct CommandRecord {
    /// Stable command id chosen by the client.
    pub command_id: EventId,
    /// Tenant scope.
    pub tenant_id: TenantId,
    /// Command type name.
    pub command_type: String,
    /// Hash of the full request (payload + target), so a reused id with a
    /// different request is detected.
    pub request_hash: String,
}

/// Result of an idempotent command execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandOutcome {
    /// Executed now; these events were appended.
    Applied(Vec<StoredEvent>),
    /// Already executed earlier; these are the events it appended then.
    Replayed(Vec<StoredEvent>),
}

/// The recorded outcome of `cmd` when it already ran: `Replayed` with the
/// events it appended, or a conflict when the id was used for another
/// request.
fn prior_outcome(conn: &Connection, cmd: &CommandRecord) -> Result<Option<CommandOutcome>> {
    let prior: Option<(String, Option<i64>, Option<i64>)> = conn
        .query_row(
            "SELECT request_hash, first_event_offset, last_event_offset FROM commands WHERE command_id = ?1",
            params![cmd.command_id.as_bytes().as_slice()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((hash, first, last)) = prior else {
        return Ok(None);
    };
    if hash != cmd.request_hash {
        return Err(Error::IdempotencyConflict {
            command_id: hex::encode(cmd.command_id.as_bytes()),
        });
    }
    let events = match (first, last) {
        (Some(f), Some(l)) => read_range(conn, f as u64, l as u64)?,
        _ => Vec::new(),
    };
    Ok(Some(CommandOutcome::Replayed(events)))
}

fn self_last_offset(conn: &Connection) -> Result<u64> {
    let v: Option<i64> = conn.query_row("SELECT MAX(offset) FROM events", [], |r| r.get(0))?;
    Ok(v.unwrap_or(0) as u64)
}

/// Events with `offset` in `[first, last]`.
fn read_range(conn: &Connection, first: u64, last: u64) -> Result<Vec<StoredEvent>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM events WHERE offset >= ?1 AND offset <= ?2 ORDER BY offset ASC"
    ))?;
    let rows = stmt.query_map(params![first as i64, last as i64], row_to_event)?;
    rows.map(|r| r.map_err(Error::from)).collect()
}

/// Every event with `offset > after`, ascending.
pub(crate) fn read_all_from(conn: &Connection, after: u64) -> Result<Vec<StoredEvent>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM events WHERE offset > ?1 ORDER BY offset ASC"
    ))?;
    let rows = stmt.query_map(params![after as i64], row_to_event)?;
    rows.map(|r| r.map_err(Error::from)).collect()
}

fn append_in(
    tx: &rusqlite::Transaction<'_>,
    objects: &ObjectStore,
    req: AppendRequest,
) -> Result<Vec<StoredEvent>> {
    let (current, mut previous_hash) = {
        let row: Option<(i64, String)> = tx
                .query_row(
                    "SELECT sequence, integrity_hash FROM events WHERE aggregate_id = ?1 ORDER BY sequence DESC LIMIT 1",
                    params![req.aggregate_id.as_slice()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
        row.map(|(s, h)| (s as u64, h))
            .unwrap_or((0, String::new()))
    };
    if let Some(expected) = req.expected_sequence
        && expected != current
    {
        return Err(Error::SequenceConflict {
            aggregate: hex::encode(req.aggregate_id),
            expected,
            actual: current,
        });
    }
    let mut out = Vec::with_capacity(req.events.len());
    for (sequence, ev) in (current + 1..).zip(req.events) {
        if ev.event_type == RECEIPT_EVENT {
            // FIX-08: a receipt links to the tail as it is at commit time or
            // it does not land — whatever path appended it.
            let presented = ev.payload["receipt"]["previous_receipt_hash"]
                .as_str()
                .map(str::to_owned);
            let tail = crate::projections::last_receipt_hash(tx)?;
            if presented != tail {
                return Err(Error::ReceiptChainStale { presented, tail });
            }
        }
        let payload_text = ev.payload.to_string();
        let payload = if payload_text.len() > INLINE_PAYLOAD_CEILING {
            let hash = objects.put(payload_text.as_bytes())?;
            PayloadRef::Object {
                object_hash: hash,
                byte_length: payload_text.len() as u64,
            }
        } else {
            PayloadRef::Inline {
                payload: ev.payload,
            }
        };
        let mut env = EventEnvelope {
            event_id: EventId::new(),
            tenant_id: req.tenant_id,
            session_id: req.session_id,
            task_id: req.task_id,
            run_id: req.run_id,
            turn_id: req.turn_id,
            step_id: req.step_id,
            aggregate_type: req.aggregate_type,
            aggregate_id: req.aggregate_id,
            sequence,
            event_type: ev.event_type,
            schema_version: modbit_domain::SCHEMA_VERSION,
            occurred_at: ev.occurred_at.unwrap_or_else(Timestamp::now),
            actor: ev.actor,
            causation_id: ev.causation_id,
            correlation_id: ev.correlation_id,
            payload,
            integrity_hash: String::new(),
        };
        env.integrity_hash = chain_hash(&previous_hash, &env);
        previous_hash = env.integrity_hash.clone();
        let (actor_type, actor_id) = actor_columns(&env.actor);
        let (inline, object_hash, byte_length) = match &env.payload {
            PayloadRef::Inline { payload } => (Some(payload.to_string()), None, None),
            PayloadRef::Object {
                object_hash,
                byte_length,
            } => (None, Some(object_hash.clone()), Some(*byte_length as i64)),
        };
        tx.execute(
                "INSERT INTO events (event_id, tenant_id, session_id, task_id, run_id, turn_id, step_id, aggregate_type, aggregate_id, sequence, event_type, schema_version, occurred_at, actor_type, actor_id, causation_id, correlation_id, payload_inline, payload_object_hash, payload_byte_length, integrity_hash)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)",
                params![
                    env.event_id.as_bytes().as_slice(),
                    env.tenant_id.as_bytes().as_slice(),
                    env.session_id.as_bytes().as_slice(),
                    opt_blob(env.task_id.map(|x| *x.as_bytes())),
                    opt_blob(env.run_id.map(|x| *x.as_bytes())),
                    opt_blob(env.turn_id.map(|x| *x.as_bytes())),
                    opt_blob(env.step_id.map(|x| *x.as_bytes())),
                    env.aggregate_type.as_str(),
                    env.aggregate_id.as_slice(),
                    env.sequence as i64,
                    &env.event_type,
                    env.schema_version,
                    env.occurred_at.millis(),
                    actor_type,
                    actor_id,
                    opt_blob(env.causation_id.map(|x| *x.as_bytes())),
                    opt_blob(env.correlation_id.map(|x| *x.as_bytes())),
                    inline,
                    object_hash,
                    byte_length,
                    &env.integrity_hash,
                ],
            )?;
        let offset = tx.last_insert_rowid() as u64;
        let stored = StoredEvent {
            offset,
            envelope: env,
        };
        crate::projections::apply(tx, &stored, objects)?;
        out.push(stored);
    }
    Ok(out)
}

const COLUMNS: &str = "offset, event_id, tenant_id, session_id, task_id, run_id, turn_id, step_id, aggregate_type, aggregate_id, sequence, event_type, schema_version, occurred_at, actor_type, actor_id, causation_id, correlation_id, payload_inline, payload_object_hash, payload_byte_length, integrity_hash";

fn actor_columns(a: &Actor) -> (&'static str, String) {
    match a {
        Actor::User(id) => ("user", id.to_string()),
        Actor::Core(s) => ("core", s.clone()),
        Actor::Agent(s) => ("agent", s.clone()),
        Actor::External(s) => ("external", s.clone()),
    }
}

fn actor_from(kind: &str, id: String) -> rusqlite::Result<Actor> {
    Ok(match kind {
        "user" => Actor::User(
            modbit_domain::UserId::parse(&id).map_err(|_| rusqlite::Error::InvalidQuery)?,
        ),
        "core" => Actor::Core(id),
        "agent" => Actor::Agent(id),
        "external" => Actor::External(id),
        _ => return Err(rusqlite::Error::InvalidQuery),
    })
}

fn opt_id<T: From<[u8; 16]>>(v: Option<Vec<u8>>) -> rusqlite::Result<Option<T>> {
    v.map(|b| blob16(b).map(T::from)).transpose()
}

macro_rules! id_from_bytes {
    ($($t:ty),*) => {$(
        impl From<[u8; 16]> for IdWrap<$t> {
            fn from(b: [u8; 16]) -> Self { IdWrap(<$t>::from_bytes(b)) }
        }
    )*};
}
struct IdWrap<T>(T);
id_from_bytes!(TaskId, RunId, TurnId, RunStepId, EventId);

fn row_to_event(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredEvent> {
    let offset: i64 = r.get(0)?;
    let aggregate_type =
        AggregateType::parse(&r.get::<_, String>(8)?).ok_or(rusqlite::Error::InvalidQuery)?;
    let inline: Option<String> = r.get(18)?;
    let object_hash: Option<String> = r.get(19)?;
    let byte_length: Option<i64> = r.get(20)?;
    let payload = match (inline, object_hash) {
        (Some(text), None) => PayloadRef::Inline {
            payload: serde_json::from_str(&text).map_err(|_| rusqlite::Error::InvalidQuery)?,
        },
        (None, Some(hash)) => PayloadRef::Object {
            object_hash: hash,
            byte_length: byte_length.unwrap_or(0) as u64,
        },
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    Ok(StoredEvent {
        offset: offset as u64,
        envelope: EventEnvelope {
            event_id: EventId::from_bytes(blob16(r.get(1)?)?),
            tenant_id: TenantId::from_bytes(blob16(r.get(2)?)?),
            session_id: SessionId::from_bytes(blob16(r.get(3)?)?),
            task_id: opt_id::<IdWrap<TaskId>>(r.get(4)?)?.map(|w| w.0),
            run_id: opt_id::<IdWrap<RunId>>(r.get(5)?)?.map(|w| w.0),
            turn_id: opt_id::<IdWrap<TurnId>>(r.get(6)?)?.map(|w| w.0),
            step_id: opt_id::<IdWrap<RunStepId>>(r.get(7)?)?.map(|w| w.0),
            aggregate_type,
            aggregate_id: blob16(r.get(9)?)?,
            sequence: r.get::<_, i64>(10)? as u64,
            event_type: r.get(11)?,
            schema_version: r.get(12)?,
            occurred_at: Timestamp(r.get(13)?),
            actor: actor_from(&r.get::<_, String>(14)?, r.get(15)?)?,
            causation_id: opt_id::<IdWrap<EventId>>(r.get(16)?)?.map(|w| w.0),
            correlation_id: opt_id::<IdWrap<EventId>>(r.get(17)?)?.map(|w| w.0),
            payload,
            integrity_hash: r.get(21)?,
        },
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn sha_helper_is_stable() {
        assert_eq!(
            crate::objects::sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
