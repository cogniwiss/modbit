//! Projections of the core aggregates (docs/31 `sessions`, `tasks`, `runs`,
//! `turns`, `run_steps`). Rows are derived from events through the domain
//! reducers, updated inside the same transaction as the append, and can be
//! rebuilt from the event log at any time (consumers are idempotent, docs/13).

use modbit_domain::approval::{Approval, ApprovalEvent};
use modbit_domain::event::{AggregateType, PayloadRef};
use modbit_domain::lease::{CapabilityLease, CapabilityLeaseEvent};
use modbit_domain::run::{CheckSummary, Run, RunEvent};
use modbit_domain::session::{Session, SessionEvent};
use modbit_domain::step::{RunStep, StepEvent};
use modbit_domain::task::{Task, TaskEvent, TaskState};
use modbit_domain::toolcall::EffectReceipt;
use modbit_domain::toolcall::{ToolCall, ToolCallEvent};
use modbit_domain::turn::{Turn, TurnEvent};
use modbit_domain::{
    ApprovalId, CapabilityLeaseId, RunId, RunStepId, SessionId, TaskId, Timestamp, ToolCallId,
    TurnId,
};
use rusqlite::{OptionalExtension, Transaction, params};

use crate::store::StoredEvent;
use crate::{Error, Result};

/// Name of the projection cursor row.
pub const PROJECTION_NAME: &str = "core_aggregates";

fn invalid(e: modbit_domain::InvalidTransition, offset: u64) -> Error {
    Error::Projection {
        offset,
        detail: e.to_string(),
    }
}

fn payload_json(
    tx: &Transaction<'_>,
    ev: &StoredEvent,
    objects: &crate::ObjectStore,
) -> Result<serde_json::Value> {
    let _ = tx;
    match &ev.envelope.payload {
        PayloadRef::Inline { payload } => Ok(payload.clone()),
        PayloadRef::Object { object_hash, .. } => {
            Ok(serde_json::from_slice(&objects.get(object_hash)?)?)
        }
    }
}

/// What one event changes in a task's protocol state beyond the aggregate
/// rows it updates (docs/19 layer 2).
enum ProtocolDelta {
    Rows,
    QuestionAsked(modbit_protocol_state::PendingQuestion),
    QuestionAnswered(String),
    Reconciled(ToolCallId),
    Terminal(modbit_protocol_state::TerminalUpdate),
}

/// The `protocol_state` row of a task (docs/31): key `task:<task_id>`.
pub fn protocol_key(task: &TaskId) -> String {
    format!("task:{task}")
}

/// Load the materialized protocol state of a task, if any event touched it.
pub fn load_protocol_state(
    tx: &rusqlite::Connection,
    session: &SessionId,
    task: &TaskId,
) -> Result<Option<modbit_protocol_state::ProtocolState>> {
    let row: Option<String> = tx
        .query_row(
            "SELECT payload FROM protocol_state WHERE session_id = ?1 AND protocol_key = ?2",
            params![session.as_bytes().as_slice(), protocol_key(task)],
            |r| r.get(0),
        )
        .optional()?;
    row.map(|p| Ok(serde_json::from_str(&p)?)).transpose()
}

/// docs/19 "Core commits event + critical projection changes in one
/// transaction": after an event that touches a task's calls, approvals,
/// leases, question or reconciliations, the task's protocol state is
/// reconstructed from the rows just written and stored under its key with
/// the next generation. Replay rebuilds it the same way, event by event.
fn materialize_protocol_state(
    tx: &Transaction<'_>,
    session: SessionId,
    task: TaskId,
    at: Timestamp,
    delta: ProtocolDelta,
) -> Result<()> {
    let prior = load_protocol_state(tx, &session, &task)?;
    let generation = tx
        .query_row(
            "SELECT generation FROM protocol_state WHERE session_id = ?1 AND protocol_key = ?2",
            params![session.as_bytes().as_slice(), protocol_key(&task)],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .unwrap_or(0);
    let mut question = prior.as_ref().and_then(|p| p.question.clone());
    let mut terminals = prior
        .as_ref()
        .map(|p| p.terminals.clone())
        .unwrap_or_default();
    let mut reconciled: Vec<ToolCallId> = prior.map(|p| p.reconciled).unwrap_or_default();
    match delta {
        ProtocolDelta::Rows => {}
        ProtocolDelta::Terminal(update) => {
            modbit_protocol_state::apply_terminal(&mut terminals, update);
        }
        ProtocolDelta::QuestionAsked(q) => question = Some(q),
        ProtocolDelta::QuestionAnswered(id) => {
            if question.as_ref().is_some_and(|q| q.question_id == id) {
                question = None;
            }
        }
        ProtocolDelta::Reconciled(id) => {
            if !reconciled.contains(&id) {
                reconciled.push(id);
            }
        }
    }
    let calls = load_open_tool_calls(tx, &task)?;
    let approvals = load_approvals_for_task(tx, &task)?;
    let leases = load_leases_for_task(tx, &task)?;
    let state = modbit_protocol_state::ProtocolState::reconstruct(
        task,
        modbit_protocol_state::Input {
            tool_calls: &calls,
            approvals: &approvals,
            leases: &leases,
            question,
            reconciled: &reconciled,
            terminals: &terminals,
            now: at,
        },
    );
    tx.execute(
        "INSERT OR REPLACE INTO protocol_state (session_id, protocol_key, payload, generation, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            session.as_bytes().as_slice(),
            protocol_key(&task),
            serde_json::to_string(&state)?,
            generation + 1,
            at.millis(),
        ],
    )?;
    Ok(())
}

/// docs/31 `compaction_epochs` (M4.2): `CompactionStarted` opens a PENDING
/// row; `CompactionCommitted` commits it; `CompactionRejectedStale` closes it
/// as REJECTED with the reason. Nothing here is estimated: rows come from the
/// task's log.
fn project_compaction(
    tx: &Transaction<'_>,
    task: &Task,
    event: &TaskEvent,
    at: Timestamp,
) -> Result<()> {
    match event {
        TaskEvent::CompactionStarted {
            compaction_id,
            epoch,
            previous_epoch,
            branch_generation,
            source_head_offset,
            source_entries,
            compiler_version,
            target_tokens,
            mode,
            ..
        } => {
            let previous_id: Option<String> = previous_epoch
                .map(|p| {
                    tx.query_row(
                        "SELECT epoch_id FROM compaction_epochs WHERE task_id = ?1 AND epoch = ?2 AND status = 'COMMITTED' ORDER BY committed_at DESC LIMIT 1",
                        params![task.task_id.as_bytes().as_slice(), i64::from(p)],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
                })
                .transpose()?
                .flatten();
            let start: i64 = previous_id
                .as_ref()
                .map(|id| {
                    tx.query_row(
                        "SELECT source_event_end FROM compaction_epochs WHERE epoch_id = ?1",
                        params![id],
                        |r| r.get::<_, i64>(0),
                    )
                })
                .transpose()?
                .unwrap_or(0);
            tx.execute(
                "INSERT OR REPLACE INTO compaction_epochs (epoch_id, session_id, task_id, branch_generation, epoch, previous_epoch_id, source_event_start, source_event_end, source_entries, compiler_version, target_tokens, status, mode, result_object_hash, rejection, created_at, committed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'PENDING', ?12, NULL, NULL, ?13, NULL)",
                params![
                    compaction_id,
                    task.session_id.as_bytes().as_slice(),
                    task.task_id.as_bytes().as_slice(),
                    *branch_generation as i64,
                    i64::from(*epoch),
                    previous_id,
                    start,
                    *source_head_offset as i64,
                    i64::from(*source_entries),
                    compiler_version,
                    i64::from(*target_tokens),
                    mode,
                    at.millis(),
                ],
            )?;
        }
        TaskEvent::CompactionCommitted {
            compaction_id,
            manifest_ref,
            ..
        } => {
            tx.execute(
                "UPDATE compaction_epochs SET status = 'COMMITTED', result_object_hash = ?2, committed_at = ?3 WHERE epoch_id = ?1",
                params![compaction_id, manifest_ref, at.millis()],
            )?;
        }
        TaskEvent::CompactionRejectedStale {
            compaction_id,
            reason,
            detail,
            ..
        } => {
            tx.execute(
                "UPDATE compaction_epochs SET status = 'REJECTED', rejection = ?2, committed_at = ?3 WHERE epoch_id = ?1",
                params![compaction_id, format!("{reason}: {detail}"), at.millis()],
            )?;
        }
        _ => {}
    }
    Ok(())
}

/// docs/31 `checkpoints` (M4.3): `CheckpointStarted` claims the epoch as a
/// STARTED row; `CheckpointCommitted` makes it CURRENT and the previous
/// CURRENT one SUPERSEDED — refused (the whole append fails) when a row with
/// an epoch at least as new is already CURRENT or SUPERSEDED, so a stale
/// writer can never overwrite newer state; `CheckpointRejectedStale` records
/// the refusal; `CheckpointRestored` marks the target RESTORED_TO.
fn project_checkpoint(
    tx: &Transaction<'_>,
    task: &Task,
    event: &TaskEvent,
    at: Timestamp,
    offset: u64,
) -> Result<()> {
    match event {
        TaskEvent::CheckpointStarted {
            checkpoint_id,
            epoch,
            kind,
            base_checkpoint_id,
            reason,
        } => {
            tx.execute(
                "INSERT OR REPLACE INTO checkpoints (checkpoint_id, task_id, epoch, kind, base_checkpoint_id, created_at, status, reason)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'STARTED', ?7)",
                params![
                    checkpoint_id,
                    task.task_id.as_bytes().as_slice(),
                    i64::from(*epoch),
                    kind,
                    base_checkpoint_id,
                    at.millis(),
                    reason,
                ],
            )?;
        }
        TaskEvent::CheckpointCommitted {
            checkpoint_id,
            epoch,
            kind,
            base_checkpoint_id,
            manifest_ref,
            integrity_hash,
            workspace_revision,
            git_head,
            files,
            removed,
            event_offset,
            index_generation,
            ..
        } => {
            let newest: Option<i64> = tx
                .query_row(
                    "SELECT max(epoch) FROM checkpoints WHERE task_id = ?1 AND status IN ('CURRENT', 'SUPERSEDED')",
                    params![task.task_id.as_bytes().as_slice()],
                    |r| r.get::<_, Option<i64>>(0),
                )
                .optional()?
                .flatten();
            if let Some(n) = newest
                && i64::from(*epoch) <= n
            {
                return Err(Error::Projection {
                    offset,
                    detail: format!(
                        "CheckpointCommitted epoch {epoch} is not newer than the current checkpoint epoch {n} (docs/19: a stale epoch can never overwrite newer checkpoint state)"
                    ),
                });
            }
            tx.execute(
                "UPDATE checkpoints SET status = 'SUPERSEDED' WHERE task_id = ?1 AND status = 'CURRENT'",
                params![task.task_id.as_bytes().as_slice()],
            )?;
            let git_state = serde_json::json!({ "head": git_head }).to_string();
            let runtime_ref = format!("offset:{event_offset}");
            let created: Option<i64> = tx
                .query_row(
                    "SELECT created_at FROM checkpoints WHERE checkpoint_id = ?1",
                    params![checkpoint_id],
                    |r| r.get(0),
                )
                .optional()?;
            tx.execute(
                "INSERT OR REPLACE INTO checkpoints (checkpoint_id, task_id, epoch, kind, base_checkpoint_id, workspace_revision, manifest_object_hash, git_state_json, runtime_state_ref, index_generation, created_at, committed_at, status, integrity_hash, reason, files, removed)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'CURRENT', ?13, COALESCE((SELECT reason FROM checkpoints WHERE checkpoint_id = ?1), ''), ?14, ?15)",
                params![
                    checkpoint_id,
                    task.task_id.as_bytes().as_slice(),
                    i64::from(*epoch),
                    kind,
                    base_checkpoint_id,
                    *workspace_revision as i64,
                    manifest_ref,
                    git_state,
                    runtime_ref,
                    *index_generation as i64,
                    created.unwrap_or(at.millis()),
                    at.millis(),
                    integrity_hash,
                    i64::from(*files),
                    i64::from(*removed),
                ],
            )?;
        }
        TaskEvent::CheckpointRejectedStale {
            checkpoint_id,
            epoch,
            current_epoch,
            reason,
        } => {
            tx.execute(
                "INSERT OR REPLACE INTO checkpoints (checkpoint_id, task_id, epoch, kind, base_checkpoint_id, created_at, committed_at, status, reason)
                 VALUES (?1, ?2, ?3, COALESCE((SELECT kind FROM checkpoints WHERE checkpoint_id = ?1), 'DELTA'), (SELECT base_checkpoint_id FROM checkpoints WHERE checkpoint_id = ?1), COALESCE((SELECT created_at FROM checkpoints WHERE checkpoint_id = ?1), ?4), ?4, 'REJECTED', ?5)",
                params![
                    checkpoint_id,
                    task.task_id.as_bytes().as_slice(),
                    i64::from(*epoch),
                    at.millis(),
                    format!("stale: current epoch {current_epoch}; {reason}"),
                ],
            )?;
        }
        // REQ-PX-102: collected checkpoints leave the restorable set. The row
        // stays (the log is the history, a restore of it answers COLLECTED);
        // its manifest no longer joins any chain.
        TaskEvent::CheckpointCollected { checkpoint_ids, .. } => {
            for id in checkpoint_ids {
                tx.execute(
                    "UPDATE checkpoints SET status = 'COLLECTED' WHERE task_id = ?1 AND checkpoint_id = ?2 AND status = 'SUPERSEDED'",
                    params![task.task_id.as_bytes().as_slice(), id],
                )?;
            }
        }
        TaskEvent::CheckpointRestored { .. } => {}
        _ => {}
    }
    Ok(())
}

/// One row of `checkpoints`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointRow {
    /// Identity.
    pub checkpoint_id: String,
    /// Epoch.
    pub epoch: u32,
    /// `BASELINE` | `DELTA`.
    pub kind: String,
    /// Base.
    pub base_checkpoint_id: Option<String>,
    /// Workspace revision captured.
    pub workspace_revision: u64,
    /// Manifest object hash once committed.
    pub manifest_object_hash: Option<String>,
    /// Git state JSON.
    pub git_state_json: Option<String>,
    /// Runtime cursor reference.
    pub runtime_state_ref: Option<String>,
    /// Index generation.
    pub index_generation: u64,
    /// `STARTED` | `CURRENT` | `SUPERSEDED` | `REJECTED` | `COLLECTED`.
    pub status: String,
    /// Integrity hash once committed.
    pub integrity_hash: Option<String>,
    /// Reason.
    pub reason: String,
    /// Files named.
    pub files: u32,
    /// Paths removed (delta).
    pub removed: u32,
    /// Start time.
    pub created_at: Timestamp,
    /// Commit or rejection time.
    pub committed_at: Option<Timestamp>,
}

/// The checkpoints of a task, by epoch.
pub fn load_checkpoints(tx: &rusqlite::Connection, task: &TaskId) -> Result<Vec<CheckpointRow>> {
    let mut stmt = tx.prepare(
        "SELECT checkpoint_id, epoch, kind, base_checkpoint_id, workspace_revision, manifest_object_hash, git_state_json, runtime_state_ref, index_generation, status, integrity_hash, reason, files, removed, created_at, committed_at FROM checkpoints WHERE task_id = ?1 ORDER BY epoch",
    )?;
    let rows = stmt.query_map(params![task.as_bytes().as_slice()], |r| {
        Ok(CheckpointRow {
            checkpoint_id: r.get(0)?,
            epoch: u32::try_from(r.get::<_, i64>(1)?).unwrap_or(u32::MAX),
            kind: r.get(2)?,
            base_checkpoint_id: r.get(3)?,
            workspace_revision: r.get::<_, i64>(4)? as u64,
            manifest_object_hash: r.get(5)?,
            git_state_json: r.get(6)?,
            runtime_state_ref: r.get(7)?,
            index_generation: r.get::<_, i64>(8)? as u64,
            status: r.get(9)?,
            integrity_hash: r.get(10)?,
            reason: r.get(11)?,
            files: u32::try_from(r.get::<_, i64>(12)?).unwrap_or(u32::MAX),
            removed: u32::try_from(r.get::<_, i64>(13)?).unwrap_or(u32::MAX),
            created_at: Timestamp(r.get(14)?),
            committed_at: r.get::<_, Option<i64>>(15)?.map(Timestamp),
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Every committed, not collected checkpoint of every task (the retention
/// collector's view of what still names a content blob, REQ-PX-102).
pub fn load_all_live_checkpoints(
    tx: &rusqlite::Connection,
) -> Result<Vec<(TaskId, CheckpointRow)>> {
    let mut stmt = tx.prepare(
        "SELECT task_id, checkpoint_id, epoch, kind, base_checkpoint_id, workspace_revision, manifest_object_hash, git_state_json, runtime_state_ref, index_generation, status, integrity_hash, reason, files, removed, created_at, committed_at FROM checkpoints WHERE status IN ('CURRENT', 'SUPERSEDED') ORDER BY task_id, epoch",
    )?;
    let rows = stmt.query_map([], |r| {
        let task: Vec<u8> = r.get(0)?;
        Ok((
            task,
            CheckpointRow {
                checkpoint_id: r.get(1)?,
                epoch: u32::try_from(r.get::<_, i64>(2)?).unwrap_or(u32::MAX),
                kind: r.get(3)?,
                base_checkpoint_id: r.get(4)?,
                workspace_revision: r.get::<_, i64>(5)? as u64,
                manifest_object_hash: r.get(6)?,
                git_state_json: r.get(7)?,
                runtime_state_ref: r.get(8)?,
                index_generation: r.get::<_, i64>(9)? as u64,
                status: r.get(10)?,
                integrity_hash: r.get(11)?,
                reason: r.get(12)?,
                files: u32::try_from(r.get::<_, i64>(13)?).unwrap_or(u32::MAX),
                removed: u32::try_from(r.get::<_, i64>(14)?).unwrap_or(u32::MAX),
                created_at: Timestamp(r.get(15)?),
                committed_at: r.get::<_, Option<i64>>(16)?.map(Timestamp),
            },
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (task, cp) = row?;
        out.push((TaskId::from_bytes(blob16(task)?), cp));
    }
    Ok(out)
}

/// The tasks of a session, oldest first.
pub fn load_tasks_for_session(
    tx: &rusqlite::Connection,
    session: &modbit_domain::SessionId,
) -> Result<Vec<Task>> {
    let mut stmt =
        tx.prepare("SELECT task_id FROM tasks WHERE session_id = ?1 ORDER BY created_at")?;
    let ids: Vec<Vec<u8>> = stmt
        .query_map(params![session.as_bytes().as_slice()], |r| r.get(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut out = Vec::new();
    for id in ids {
        if let Some(t) = load_task(tx, &TaskId::from_bytes(blob16(id)?))? {
            out.push(t);
        }
    }
    Ok(out)
}

/// docs/31 `agent_nodes` / `work_nodes` (M6.1): the AgentGraph and the
/// WorkGraph as the task's log describes them. `AgentNodeCreated` inserts
/// the node, `AgentNodeTransitioned` and `AgentBindingChanged` update it,
/// `WorkNodesChanged` upserts every node it carries as it now stands.
fn project_graphs(
    tx: &Transaction<'_>,
    task: &Task,
    event: &TaskEvent,
    at: Timestamp,
    offset: u64,
) -> Result<()> {
    match event {
        TaskEvent::AgentNodeCreated { node } => {
            tx.execute(
                "INSERT OR REPLACE INTO agent_nodes (agent_id, task_id, parent_agent_id, root_agent_id, depth, kind, status, run_id, capsule_ref, endpoint, model, idempotency_key, owns_json, created_at, updated_at, last_offset, child_task_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14, ?15, ?16)",
                params![
                    node.agent_id.as_bytes().as_slice(),
                    task.task_id.as_bytes().as_slice(),
                    node.parent_agent_id.map(|p| p.as_bytes().to_vec()),
                    node.root_agent_id.as_bytes().as_slice(),
                    i64::from(node.depth),
                    serde_json::to_string(&node.kind)?.trim_matches('"'),
                    serde_json::to_string(&node.status)?.trim_matches('"'),
                    node.run_id.map(|r| r.as_bytes().to_vec()),
                    &node.capsule_ref,
                    &node.binding.endpoint,
                    &node.binding.model,
                    &node.idempotency_key,
                    serde_json::to_string(&node.owns)?,
                    at.millis(),
                    offset as i64,
                    node.child_task_id.map(|t| t.as_bytes().to_vec()),
                ],
            )?;
        }
        TaskEvent::AgentNodeTransitioned {
            agent_id,
            to,
            run_id,
            ..
        } => {
            tx.execute(
                "UPDATE agent_nodes SET status = ?2, run_id = COALESCE(?3, run_id), updated_at = ?4, last_offset = ?5 WHERE agent_id = ?1",
                params![
                    agent_id.as_bytes().as_slice(),
                    serde_json::to_string(to)?.trim_matches('"'),
                    run_id.map(|r| r.as_bytes().to_vec()),
                    at.millis(),
                    offset as i64,
                ],
            )?;
        }
        TaskEvent::AgentBindingChanged { agent_id, to, .. } => {
            tx.execute(
                "UPDATE agent_nodes SET endpoint = ?2, model = ?3, updated_at = ?4, last_offset = ?5 WHERE agent_id = ?1",
                params![
                    agent_id.as_bytes().as_slice(),
                    &to.endpoint,
                    &to.model,
                    at.millis(),
                    offset as i64,
                ],
            )?;
        }
        TaskEvent::WorkNodesChanged { changed, ready, .. } => {
            for n in changed {
                let ordinal: i64 = tx
                    .query_row(
                        "SELECT ordinal FROM work_nodes WHERE task_id = ?1 AND node_id = ?2",
                        params![task.task_id.as_bytes().as_slice(), &n.id],
                        |r| r.get(0),
                    )
                    .optional()?
                    .unwrap_or_else(|| {
                        tx.query_row(
                            "SELECT COALESCE(MAX(ordinal), 0) + 1 FROM work_nodes WHERE task_id = ?1",
                            params![task.task_id.as_bytes().as_slice()],
                            |r| r.get(0),
                        )
                        .unwrap_or(1)
                    });
                tx.execute(
                    "INSERT INTO work_nodes (task_id, node_id, title, depends_on_json, owner_agent_id, status, expected_artifacts_json, verification, evidence_refs_json, blockers_json, attempts, plan_version, ordinal, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14)
                     ON CONFLICT (task_id, node_id) DO UPDATE SET title = excluded.title, depends_on_json = excluded.depends_on_json, owner_agent_id = excluded.owner_agent_id, status = excluded.status, expected_artifacts_json = excluded.expected_artifacts_json, verification = excluded.verification, evidence_refs_json = excluded.evidence_refs_json, blockers_json = excluded.blockers_json, attempts = excluded.attempts, plan_version = excluded.plan_version, updated_at = excluded.updated_at",
                    params![
                        task.task_id.as_bytes().as_slice(),
                        &n.id,
                        &n.title,
                        serde_json::to_string(&n.depends_on)?,
                        n.owner.map(|o| o.as_bytes().to_vec()),
                        serde_json::to_string(&n.status)?.trim_matches('"'),
                        serde_json::to_string(&n.expected_artifacts)?,
                        &n.verification,
                        serde_json::to_string(&n.evidence_refs)?,
                        serde_json::to_string(&n.blockers)?,
                        i64::from(n.attempts),
                        i64::from(n.plan_version),
                        ordinal,
                        at.millis(),
                    ],
                )?;
            }
            // Nodes whose readiness followed from the change.
            for id in ready {
                tx.execute(
                    "UPDATE work_nodes SET status = CASE WHEN status IN ('PENDING', 'READY') THEN 'READY' ELSE status END, updated_at = ?3 WHERE task_id = ?1 AND node_id = ?2",
                    params![task.task_id.as_bytes().as_slice(), id, at.millis()],
                )?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// One row of `agent_nodes`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentNodeRow {
    /// Node.
    pub agent_id: modbit_domain::AgentId,
    /// Parent, when any.
    pub parent_agent_id: Option<modbit_domain::AgentId>,
    /// Root of its lineage.
    pub root_agent_id: modbit_domain::AgentId,
    /// Depth.
    pub depth: u32,
    /// Kind label.
    pub kind: String,
    /// Status label.
    pub status: String,
    /// Run, when any.
    pub run_id: Option<RunId>,
    /// Capsule object, when admitted.
    pub capsule_ref: Option<String>,
    /// Endpoint.
    pub endpoint: String,
    /// Model.
    pub model: String,
    /// Idempotency key.
    pub idempotency_key: String,
    /// Work nodes owned (ids).
    pub owns: Vec<String>,
    /// Created.
    pub created_at: Timestamp,
    /// Last change.
    pub updated_at: Timestamp,
    /// Offset of the last event that changed it.
    pub last_offset: u64,
    /// The task a subagent executes as (M6.3).
    pub child_task_id: Option<TaskId>,
}

/// The agent nodes of a task, in creation order.
pub fn load_agent_nodes(tx: &rusqlite::Connection, task: &TaskId) -> Result<Vec<AgentNodeRow>> {
    let mut stmt = tx.prepare(
        "SELECT agent_id, parent_agent_id, root_agent_id, depth, kind, status, run_id, capsule_ref, endpoint, model, idempotency_key, owns_json, created_at, updated_at, last_offset, child_task_id FROM agent_nodes WHERE task_id = ?1 ORDER BY created_at, last_offset",
    )?;
    let rows = stmt.query_map(params![task.as_bytes().as_slice()], |r| {
        let id = |v: Vec<u8>| -> modbit_domain::AgentId {
            modbit_domain::AgentId::from_bytes(v.try_into().unwrap_or([0u8; 16]))
        };
        Ok(AgentNodeRow {
            agent_id: id(r.get(0)?),
            parent_agent_id: r.get::<_, Option<Vec<u8>>>(1)?.map(id),
            root_agent_id: id(r.get(2)?),
            depth: u32::try_from(r.get::<_, i64>(3)?).unwrap_or(0),
            kind: r.get(4)?,
            status: r.get(5)?,
            run_id: r
                .get::<_, Option<Vec<u8>>>(6)?
                .map(|v| RunId::from_bytes(v.try_into().unwrap_or([0u8; 16]))),
            capsule_ref: r.get(7)?,
            endpoint: r.get(8)?,
            model: r.get(9)?,
            idempotency_key: r.get(10)?,
            owns: serde_json::from_str(&r.get::<_, String>(11)?).unwrap_or_default(),
            created_at: Timestamp(r.get(12)?),
            updated_at: Timestamp(r.get(13)?),
            last_offset: r.get::<_, i64>(14)? as u64,
            child_task_id: r
                .get::<_, Option<Vec<u8>>>(15)?
                .map(|v| TaskId::from_bytes(v.try_into().unwrap_or([0u8; 16]))),
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// The work nodes of a task, in creation order, as the domain type.
pub fn load_work_nodes(
    tx: &rusqlite::Connection,
    task: &TaskId,
) -> Result<Vec<modbit_domain::agent::WorkNode>> {
    let mut stmt = tx.prepare(
        "SELECT node_id, title, depends_on_json, owner_agent_id, status, expected_artifacts_json, verification, evidence_refs_json, blockers_json, attempts, plan_version FROM work_nodes WHERE task_id = ?1 ORDER BY ordinal",
    )?;
    let rows = stmt.query_map(params![task.as_bytes().as_slice()], |r| {
        let status: String = r.get(4)?;
        Ok(modbit_domain::agent::WorkNode {
            id: r.get(0)?,
            task_id: *task,
            title: r.get(1)?,
            depends_on: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
            owner: r
                .get::<_, Option<Vec<u8>>>(3)?
                .map(|v| modbit_domain::AgentId::from_bytes(v.try_into().unwrap_or([0u8; 16]))),
            status: serde_json::from_value(serde_json::Value::String(status))
                .unwrap_or(modbit_domain::agent::WorkStatus::Pending),
            expected_artifacts: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default(),
            verification: r.get(6)?,
            evidence_refs: serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or_default(),
            blockers: serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or_default(),
            attempts: u32::try_from(r.get::<_, i64>(9)?).unwrap_or(0),
            plan_version: u32::try_from(r.get::<_, i64>(10)?).unwrap_or(0),
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// One row of `compaction_epochs`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactionEpochRow {
    /// Request identity.
    pub epoch_id: String,
    /// Epoch number it opens.
    pub epoch: u32,
    /// Branch generation captured.
    pub branch_generation: u64,
    /// The committed previous epoch's request id, when any.
    pub previous_epoch_id: Option<String>,
    /// Source range (store offsets).
    pub source_event_start: u64,
    /// Source range end.
    pub source_event_end: u64,
    /// Entries summarised.
    pub source_entries: u32,
    /// Compiler version.
    pub compiler_version: String,
    /// Target tokens.
    pub target_tokens: u32,
    /// `PENDING` | `COMMITTED` | `REJECTED`.
    pub status: String,
    /// `ASYNC` | `SYNC_FALLBACK`.
    pub mode: String,
    /// Manifest object hash once committed.
    pub result_object_hash: Option<String>,
    /// `<reason>: <detail>` once rejected.
    pub rejection: Option<String>,
    /// Request time.
    pub created_at: Timestamp,
    /// Commit or rejection time.
    pub committed_at: Option<Timestamp>,
}

/// The compaction requests of a task, oldest first.
pub fn load_compaction_epochs(
    tx: &rusqlite::Connection,
    task: &TaskId,
) -> Result<Vec<CompactionEpochRow>> {
    let mut stmt = tx.prepare(
        "SELECT epoch_id, epoch, branch_generation, previous_epoch_id, source_event_start, source_event_end, source_entries, compiler_version, target_tokens, status, mode, result_object_hash, rejection, created_at, committed_at FROM compaction_epochs WHERE task_id = ?1 ORDER BY created_at, epoch_id",
    )?;
    let rows = stmt.query_map(params![task.as_bytes().as_slice()], |r| {
        Ok(CompactionEpochRow {
            epoch_id: r.get(0)?,
            epoch: u32::try_from(r.get::<_, i64>(1)?).unwrap_or(u32::MAX),
            branch_generation: r.get::<_, i64>(2)? as u64,
            previous_epoch_id: r.get(3)?,
            source_event_start: r.get::<_, i64>(4)? as u64,
            source_event_end: r.get::<_, i64>(5)? as u64,
            source_entries: u32::try_from(r.get::<_, i64>(6)?).unwrap_or(u32::MAX),
            compiler_version: r.get(7)?,
            target_tokens: u32::try_from(r.get::<_, i64>(8)?).unwrap_or(u32::MAX),
            status: r.get(9)?,
            mode: r.get(10)?,
            result_object_hash: r.get(11)?,
            rejection: r.get(12)?,
            created_at: Timestamp(r.get(13)?),
            committed_at: r.get::<_, Option<i64>>(14)?.map(Timestamp),
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Apply one stored event to the projection tables.
pub fn apply(tx: &Transaction<'_>, ev: &StoredEvent, objects: &crate::ObjectStore) -> Result<()> {
    let at = ev.envelope.occurred_at;
    let id = ev.envelope.aggregate_id;
    let payload = payload_json(tx, ev, objects)?;
    let offset = ev.offset;
    let session = ev.envelope.session_id;
    match ev.envelope.aggregate_type {
        AggregateType::Session => {
            let event: SessionEvent = serde_json::from_value(payload)?;
            let sid = SessionId::from_bytes(id);
            let mut s = match load_session(tx, &sid)? {
                Some(s) => s,
                None => Session::create(sid, &event, at).map_err(|e| invalid(e, offset))?,
            };
            if ev.envelope.sequence > 1 {
                s.apply(&event, at).map_err(|e| invalid(e, offset))?;
            }
            tx.execute(
                "INSERT OR REPLACE INTO sessions (session_id, tenant_id, user_id, space_id, state, generation, created_at, updated_at, current_task_id, last_event_sequence, lease_generation, lease_owner, emergency_stopped_at, branch_generation)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    s.session_id.as_bytes().as_slice(),
                    s.tenant_id.as_bytes().as_slice(),
                    s.user_id.as_bytes().as_slice(),
                    s.space_id.as_bytes().as_slice(),
                    serde_json::to_string(&s.state)?.trim_matches('"'),
                    s.generation as i64,
                    s.created_at.millis(),
                    s.updated_at.millis(),
                    s.current_task_id.map(|t| t.as_bytes().to_vec()),
                    ev.envelope.sequence as i64,
                    s.lease_generation as i64,
                    &s.lease_owner,
                    s.emergency_stopped_at.map(Timestamp::millis),
                    s.branch_generation as i64,
                ],
            )?;
        }
        AggregateType::Task => {
            let event: TaskEvent = serde_json::from_value(payload)?;
            let tid = TaskId::from_bytes(id);
            let mut t = match load_task(tx, &tid)? {
                Some(t) => t,
                None => Task::create(tid, &event, at).map_err(|e| invalid(e, offset))?,
            };
            if ev.envelope.sequence > 1 {
                t.apply(&event, at).map_err(|e| invalid(e, offset))?;
            }
            let (state, wait_reason) = match t.state {
                TaskState::Waiting(r) => (
                    "WAITING".to_owned(),
                    Some(serde_json::to_string(&r)?.trim_matches('"').to_owned()),
                ),
                other => (
                    serde_json::to_string(&other)?.trim_matches('"').to_owned(),
                    None,
                ),
            };
            tx.execute(
                "INSERT OR REPLACE INTO tasks (task_id, session_id, goal_text, workspace_id, base_revision, execution_profile, policy_profile_id, origin, state, wait_reason, generation, created_at, started_at, completed_at, failure_code, workspace_root)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                params![
                    t.task_id.as_bytes().as_slice(),
                    t.session_id.as_bytes().as_slice(),
                    &t.goal_text,
                    t.workspace_id.as_bytes().as_slice(),
                    &t.base_revision,
                    &t.execution_profile,
                    &t.policy_profile_id,
                    serde_json::to_string(&t.origin)?.trim_matches('"'),
                    state,
                    wait_reason,
                    t.generation as i64,
                    t.created_at.millis(),
                    t.started_at.map(Timestamp::millis),
                    t.completed_at.map(Timestamp::millis),
                    &t.failure_code,
                    &t.workspace_root,
                ],
            )?;
            project_compaction(tx, &t, &event, at)?;
            project_checkpoint(tx, &t, &event, at, offset)?;
            project_graphs(tx, &t, &event, at, offset)?;
            let delta = match &event {
                TaskEvent::UserQuestionAsked {
                    question_id,
                    call_id,
                    ..
                } => Some(ProtocolDelta::QuestionAsked(
                    modbit_protocol_state::PendingQuestion {
                        question_id: question_id.clone(),
                        call_id: call_id.clone(),
                    },
                )),
                TaskEvent::UserQuestionAnswered { question_id, .. } => {
                    Some(ProtocolDelta::QuestionAnswered(question_id.clone()))
                }
                TaskEvent::ToolCallReconciled { tool_call_id, .. } => {
                    ToolCallId::parse(tool_call_id)
                        .ok()
                        .map(ProtocolDelta::Reconciled)
                }
                TaskEvent::TerminalCreated {
                    handle_id,
                    request_id,
                    argv,
                    replay_generation,
                    tool_call_id,
                } => Some(ProtocolDelta::Terminal(
                    modbit_protocol_state::TerminalUpdate::Created {
                        handle_id: handle_id.clone(),
                        request_id: request_id.clone(),
                        argv: argv.clone(),
                        replay_generation: *replay_generation,
                        tool_call_id: tool_call_id.clone(),
                    },
                )),
                TaskEvent::TerminalOutputAdvanced {
                    handle_id,
                    cursor,
                    running,
                } => Some(ProtocolDelta::Terminal(
                    modbit_protocol_state::TerminalUpdate::Advanced {
                        handle_id: handle_id.clone(),
                        cursor: *cursor,
                        running: *running,
                    },
                )),
                // A background process the Core saw end (or a client killed)
                // moves the handle's cursor to exited exactly as the run's own
                // observation of the exit does (REQ-PX-043).
                TaskEvent::ProcessExited {
                    handle_id,
                    output_ref,
                    exit_code,
                    ..
                }
                | TaskEvent::BackgroundProcessEnded {
                    handle_id,
                    output_ref,
                    exit_code,
                    ..
                } => Some(ProtocolDelta::Terminal(
                    modbit_protocol_state::TerminalUpdate::Exited {
                        handle_id: handle_id.clone(),
                        output_ref: output_ref.clone(),
                        exit_code: *exit_code,
                    },
                )),
                _ => None,
            };
            if let Some(delta) = delta {
                materialize_protocol_state(tx, session, tid, at, delta)?;
            }
        }
        AggregateType::Run => {
            let event: RunEvent = serde_json::from_value(payload)?;
            let rid = RunId::from_bytes(id);
            let mut r = match load_run(tx, &rid)? {
                Some(r) => r,
                None => Run::create(rid, &event, at).map_err(|e| invalid(e, offset))?,
            };
            if ev.envelope.sequence > 1 {
                r.apply(&event, at).map_err(|e| invalid(e, offset))?;
            }
            match &event {
                RunEvent::VerificationBaselineRecorded {
                    verification_run_id,
                    plan_ref,
                    candidate_revision,
                    environment_digest,
                    status,
                    report_refs,
                    checks,
                } => {
                    insert_verification_run(
                        tx,
                        &rid,
                        verification_run_id,
                        "BASELINE",
                        plan_ref,
                        candidate_revision,
                        environment_digest,
                        status,
                        report_refs,
                        checks,
                        at,
                    )?;
                }
                RunEvent::VerificationRunRecorded {
                    verification_run_id,
                    stage,
                    plan_ref,
                    candidate_revision,
                    environment_digest,
                    status,
                    report_refs,
                    checks,
                } => {
                    insert_verification_run(
                        tx,
                        &rid,
                        verification_run_id,
                        stage,
                        plan_ref,
                        candidate_revision,
                        environment_digest,
                        status,
                        report_refs,
                        checks,
                        at,
                    )?;
                }
                // Routing state lives in the same store as everything else
                // (REQ-EPR-001): the plan, its slots and every attempt made
                // against them, written in the append transaction so a kill
                // can never leave the log and the projection disagreeing.
                RunEvent::RoutingPlanCompiled { plan, plan_ref } => {
                    let (plan_id, content_digest) = (&plan.plan_id, &plan.content_digest);
                    let (routing_epoch, lease_generation) =
                        (plan.routing_epoch, plan.lease_generation);
                    let legacy_source = plan
                        .provenance
                        .legacy_decode
                        .as_ref()
                        .map(|d| d.source_shape.clone());
                    {
                        tx.execute(
                            "INSERT OR REPLACE INTO routing_plans (plan_id, tenant_id, session_id, task_id, run_id, schema_version, routing_epoch, lease_generation, created_at, input_digest, content_digest, plan_ref, total_budget_minor, total_budget_currency, total_budget_scale, legacy_source)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                            params![
                                plan_id,
                                plan.tenant_id.as_bytes().as_slice(),
                                plan.session_id.as_bytes().as_slice(),
                                plan.task_id.as_bytes().as_slice(),
                                rid.as_bytes().as_slice(),
                                plan.schema_version,
                                routing_epoch as i64,
                                lease_generation as i64,
                                plan.created_at_ms,
                                &plan.input_digest,
                                content_digest,
                                plan_ref,
                                plan.total_budget.minor_units as i64,
                                &plan.total_budget.currency,
                                i64::from(plan.total_budget.scale),
                                legacy_source,
                            ],
                        )?;
                        for s in &plan.slots {
                            tx.execute(
                                "INSERT OR REPLACE INTO routing_slots (run_id, plan_id, slot_id, predecessor, trigger, max_activations, endpoint, model, role, timeout_ms, max_output_tokens, max_retries, reserved_minor, activations)
                                 VALUES (?13, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, (SELECT count(*) FROM routing_activations WHERE run_id = ?13 AND plan_id = ?1 AND slot_id = ?2))",
                                params![
                                    plan_id,
                                    &s.slot_id,
                                    s.predecessor.clone(),
                                    serde_json::to_string(&s.trigger)?.trim_matches('"'),
                                    s.max_activations,
                                    &s.endpoint,
                                    &s.model,
                                    &s.role,
                                    s.budget.timeout_ms as i64,
                                    s.budget.max_output_tokens,
                                    s.budget.max_retries,
                                    s.budget.reserved.minor_units as i64,
                                    rid.as_bytes().as_slice(),
                                ],
                            )?;
                        }
                    }
                }
                RunEvent::RoutingAttemptRecorded {
                    plan_id,
                    slot_id,
                    attempt,
                    outcome,
                    usage_known,
                    input_tokens,
                    output_tokens,
                    provider_request_id,
                    ..
                } => {
                    tx.execute(
                        "INSERT OR REPLACE INTO routing_attempts (run_id, plan_id, slot_id, attempt, started_at, ended_at, outcome, usage_known, input_tokens, output_tokens, provider_request_id)
                         VALUES (?10, ?1, ?2, ?3, COALESCE((SELECT started_at FROM routing_attempts WHERE run_id = ?10 AND plan_id = ?1 AND slot_id = ?2 AND attempt = ?3), ?4), ?4, ?5, ?6, ?7, ?8, ?9)",
                        params![
                            plan_id,
                            slot_id,
                            attempt,
                            at.millis(),
                            outcome,
                            i64::from(*usage_known),
                            input_tokens.map(|v| v as i64),
                            output_tokens.map(|v| v as i64),
                            provider_request_id.clone(),
                            rid.as_bytes().as_slice(),
                        ],
                    )?;
                }
                RunEvent::RoutingPlanAdmitted {
                    plan_id,
                    validation_digest,
                    reserved_minor,
                    currency,
                    scale,
                    lease_generation,
                    feasibility,
                    quality_lcb_bp,
                    stats_version,
                    thresholds_version,
                    target_met,
                } => {
                    tx.execute(
                        "INSERT OR REPLACE INTO routing_admissions (run_id, plan_id, validation_digest, reserved_minor, currency, scale, lease_generation, admitted_at, feasibility, quality_lcb_bp, stats_version, thresholds_version, target_met)
                         VALUES (?13, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                        params![
                            plan_id,
                            validation_digest,
                            *reserved_minor as i64,
                            currency,
                            i64::from(*scale),
                            *lease_generation as i64,
                            at.millis(),
                            feasibility,
                            i64::from(*quality_lcb_bp),
                            stats_version,
                            thresholds_version,
                            i64::from(*target_met),
                            rid.as_bytes().as_slice(),
                        ],
                    )?;
                }
                RunEvent::SlotActivated {
                    plan_id,
                    slot_id,
                    activation,
                    reserved_minor,
                } => {
                    tx.execute(
                        "INSERT OR REPLACE INTO routing_activations (run_id, plan_id, slot_id, activation, reserved_minor, activated_at)
                         VALUES (?6, ?1, ?2, ?3, ?4, COALESCE((SELECT activated_at FROM routing_activations WHERE run_id = ?6 AND plan_id = ?1 AND slot_id = ?2 AND activation = ?3), ?5))",
                        params![
                            plan_id,
                            slot_id,
                            activation,
                            *reserved_minor as i64,
                            at.millis(),
                            rid.as_bytes().as_slice()
                        ],
                    )?;
                    // A slot is bounded by its activations, so the count is
                    // the number of activation rows and never a running total
                    // a replay could double.
                    tx.execute(
                        "UPDATE routing_slots SET activations = (SELECT count(*) FROM routing_activations WHERE run_id = ?3 AND plan_id = ?1 AND slot_id = ?2) WHERE run_id = ?3 AND plan_id = ?1 AND slot_id = ?2",
                        params![plan_id, slot_id, rid.as_bytes().as_slice()],
                    )?;
                }
                RunEvent::FlakyCheckQuarantined {
                    check_id,
                    first_run_id,
                    rerun_id,
                    candidate_revision,
                } => {
                    tx.execute(
                        "INSERT OR IGNORE INTO flaky_checks (flaky_id, run_id, check_id, first_run_id, rerun_id, quarantined_at, scope_revision_range) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![format!("{first_run_id}:{check_id}"), rid.as_bytes().as_slice(), check_id, first_run_id, rerun_id, at.millis(), candidate_revision],
                    )?;
                }
                _ => {}
            }
            tx.execute(
                "INSERT OR REPLACE INTO runs (run_id, task_id, attempt, owner_location, kernel_lease_generation, state, generation, started_at, ended_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    r.run_id.as_bytes().as_slice(),
                    r.task_id.as_bytes().as_slice(),
                    r.attempt,
                    serde_json::to_string(&r.owner_location)?.trim_matches('"'),
                    r.kernel_lease_generation as i64,
                    serde_json::to_string(&r.state)?.trim_matches('"'),
                    r.generation as i64,
                    r.started_at.map(Timestamp::millis),
                    r.ended_at.map(Timestamp::millis),
                ],
            )?;
        }
        AggregateType::Turn => {
            let event: TurnEvent = serde_json::from_value(payload)?;
            let tid = TurnId::from_bytes(id);
            let mut t = match load_turn(tx, &tid)? {
                Some(t) => t,
                None => Turn::create(tid, &event, at).map_err(|e| invalid(e, offset))?,
            };
            if ev.envelope.sequence > 1 {
                t.apply(&event, at).map_err(|e| invalid(e, offset))?;
            }
            tx.execute(
                "INSERT OR REPLACE INTO turns (turn_id, run_id, ordinal, state, model_route_json, tool_projection_hash, context_pack_id, generation, started_at, ended_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    t.turn_id.as_bytes().as_slice(),
                    t.run_id.as_bytes().as_slice(),
                    t.ordinal,
                    serde_json::to_string(&t.state)?.trim_matches('"'),
                    t.model_route.as_ref().map(ToString::to_string),
                    &t.tool_projection_hash,
                    &t.context_pack_id,
                    t.generation as i64,
                    t.started_at.millis(),
                    t.ended_at.map(Timestamp::millis),
                ],
            )?;
        }
        AggregateType::RunStep => {
            let event: StepEvent = serde_json::from_value(payload)?;
            let sid = RunStepId::from_bytes(id);
            let mut s = match load_step(tx, &sid)? {
                Some(s) => s,
                None => RunStep::create(sid, &event, at).map_err(|e| invalid(e, offset))?,
            };
            if ev.envelope.sequence > 1 {
                s.apply(&event, at).map_err(|e| invalid(e, offset))?;
            }
            tx.execute(
                "INSERT OR REPLACE INTO run_steps (step_id, turn_id, step_type_json, state, ordinal, generation, started_at, ended_at, input_ref, output_ref, failure_code)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    s.step_id.as_bytes().as_slice(),
                    s.turn_id.as_bytes().as_slice(),
                    serde_json::to_string(&s.step_type)?,
                    serde_json::to_string(&s.state)?.trim_matches('"'),
                    s.ordinal,
                    s.generation as i64,
                    s.started_at.map(Timestamp::millis),
                    s.ended_at.map(Timestamp::millis),
                    &s.input_ref,
                    &s.output_ref,
                    &s.failure_code,
                ],
            )?;
        }
        AggregateType::ToolCall => {
            let event: ToolCallEvent = serde_json::from_value(payload)?;
            let cid = ToolCallId::from_bytes(id);
            let mut c = match load_tool_call(tx, &cid)? {
                Some(c) => c,
                None => ToolCall::create(cid, &event, at).map_err(|e| invalid(e, offset))?,
            };
            if ev.envelope.sequence > 1 {
                c.apply(&event, at).map_err(|e| invalid(e, offset))?;
            }
            if let ToolCallEvent::EffectReceiptAppended { receipt } = &event {
                insert_receipt(tx, receipt)?;
            }
            tx.execute(
                "INSERT OR REPLACE INTO tool_calls (tool_call_id, task_id, step_id, tool_name, tool_version, effect_class, capability_lease_id, status, arguments_hash, generation, dispatched_at, completed_at, result_ref, unknown_outcome_reason, policy_decision, approval_id, run_id, turn_id, call_id, arguments_ref)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
                params![
                    c.tool_call_id.as_bytes().as_slice(),
                    c.task_id.as_bytes().as_slice(),
                    c.step_id.map(|s| s.as_bytes().to_vec()),
                    &c.tool_name,
                    &c.tool_version,
                    serde_json::to_string(&c.effect_class)?.trim_matches('"'),
                    c.capability_lease_id.map(|l| l.as_bytes().to_vec()),
                    serde_json::to_string(&c.state)?.trim_matches('"'),
                    &c.arguments_hash,
                    c.generation as i64,
                    c.dispatched_at.map(Timestamp::millis),
                    c.completed_at.map(Timestamp::millis),
                    &c.result_ref,
                    &c.unknown_outcome_reason,
                    &c.policy_decision,
                    c.approval_id.map(|a| a.as_bytes().to_vec()),
                    c.run_id.map(|r| r.as_bytes().to_vec()),
                    c.turn_id.map(|t| t.as_bytes().to_vec()),
                    &c.call_id,
                    &c.arguments_ref,
                ],
            )?;
            materialize_protocol_state(tx, session, c.task_id, at, ProtocolDelta::Rows)?;
        }
        AggregateType::Approval => {
            let event: ApprovalEvent = serde_json::from_value(payload)?;
            let aid = ApprovalId::from_bytes(id);
            let mut a = match load_approval(tx, &aid)? {
                Some(a) => a,
                None => Approval::create(aid, &event, at).map_err(|e| invalid(e, offset))?,
            };
            if ev.envelope.sequence > 1 {
                a.apply(&event, at).map_err(|e| invalid(e, offset))?;
            }
            tx.execute(
                "INSERT OR REPLACE INTO approvals (approval_id, task_id, tool_call_id, tool_name, effect_class, intent_hash, scope_json, status, generation, requested_at, resolved_at, resolver_user_id, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    a.approval_id.as_bytes().as_slice(),
                    a.task_id.as_bytes().as_slice(),
                    a.tool_call_id.as_bytes().as_slice(),
                    &a.tool_name,
                    serde_json::to_string(&a.effect_class)?.trim_matches('"'),
                    &a.intent_hash,
                    &a.scope_json,
                    serde_json::to_string(&a.state)?.trim_matches('"'),
                    a.generation as i64,
                    a.requested_at.millis(),
                    a.resolved_at.map(Timestamp::millis),
                    &a.resolver,
                    a.expires_at.map(Timestamp::millis),
                ],
            )?;
            materialize_protocol_state(tx, session, a.task_id, at, ProtocolDelta::Rows)?;
        }
        AggregateType::CapabilityLease => {
            let event: CapabilityLeaseEvent = serde_json::from_value(payload)?;
            let lid = CapabilityLeaseId::from_bytes(id);
            let mut l = match load_lease(tx, &lid)? {
                Some(l) => l,
                None => CapabilityLease::create(lid, &event, at).map_err(|e| invalid(e, offset))?,
            };
            if ev.envelope.sequence > 1 {
                l.apply(&event, at).map_err(|e| invalid(e, offset))?;
            }
            tx.execute(
                "INSERT OR REPLACE INTO capability_leases (lease_id, tenant_id, task_id, agent_id, resource_json, operations_json, effect_ceiling, execution_profile, generation, status, expires_at, revoked_at, revoke_reason)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    l.lease_id.as_bytes().as_slice(),
                    l.tenant_id.as_bytes().as_slice(),
                    l.task_id.as_bytes().as_slice(),
                    &l.agent_id,
                    serde_json::to_string(&l.resources)?,
                    serde_json::to_string(&l.operations)?,
                    serde_json::to_string(&l.effect_ceiling)?.trim_matches('"'),
                    &l.execution_profile,
                    l.generation as i64,
                    serde_json::to_string(&l.state)?.trim_matches('"'),
                    l.expires_at.map(Timestamp::millis),
                    l.revoked_at.map(Timestamp::millis),
                    &l.revoke_reason,
                ],
            )?;
            materialize_protocol_state(tx, session, l.task_id, at, ProtocolDelta::Rows)?;
        }
        // PX-041: an assistant stream has no row of its own; the store
        // refuses what a stream may not hold (a delta out of sequence, over
        // the bound, or after the record that closed the stream).
        AggregateType::AssistantStream => {
            let event: modbit_domain::stream::StreamEvent = serde_json::from_value(payload)?;
            let sequence = ev.envelope.sequence;
            let previous: Option<String> = if sequence > 1 {
                tx.query_row(
                    "SELECT event_type FROM events WHERE aggregate_id = ?1 AND sequence = ?2",
                    params![id.as_slice(), (sequence - 1) as i64],
                    |r| r.get(0),
                )
                .optional()?
            } else {
                None
            };
            modbit_domain::stream::check_next(id, sequence, previous.as_deref(), &event)
                .map_err(|detail| Error::Projection { offset, detail })?;
        }
        // PX-113: a memory event carries the row its item has after it (and
        // `removed` when the item leaves the store); the projection is the
        // plain replay of those rows in log order.
        AggregateType::Memory => project_memory(tx, ev, &payload)?,
        // PX-063: a project's events fold into `projects` and
        // `project_members`; the fold is the whole definition of both.
        AggregateType::Project => project_project(tx, ev, &payload)?,
        // Aggregates whose projections belong to later milestones (checkpoints).
        _ => {}
    }
    tx.execute(
        "INSERT OR REPLACE INTO projection_state (name, last_offset) VALUES (?1, ?2)",
        params![PROJECTION_NAME, offset as i64],
    )?;
    Ok(())
}

/// Apply one `Memory` event: upsert the row it carries, or delete the item
/// when it says `removed` (a forgotten item leaves the store; the log keeps
/// the fact that it was forgotten).
fn project_memory(
    tx: &Transaction<'_>,
    ev: &StoredEvent,
    payload: &serde_json::Value,
) -> Result<()> {
    // PX-157: a use of an item in a prompt is history, not a change of the
    // item; its count is read from the log.
    if payload["event_type"] == "MemoryUsed" {
        return Ok(());
    }
    // REQ-PX-236: an item belongs to the tenant whose event wrote it. An
    // event of another tenant on the same item id changes nothing of it.
    let tenant = ev.envelope.tenant_id;
    if payload["removed"].as_bool() == Some(true) {
        let id = payload["memory_id"].as_str().unwrap_or_default();
        tx.execute(
            "DELETE FROM memory_items WHERE id = ?1 AND (tenant_id = ?2 OR tenant_id IS NULL)",
            params![id, tenant.as_bytes().as_slice()],
        )?;
        tx.execute(
            "DELETE FROM memory_subjects WHERE memory_id = ?1 AND tenant_id = ?2",
            params![id, tenant.as_bytes().as_slice()],
        )?;
        return Ok(());
    }
    let row: crate::MemoryRow = serde_json::from_value(payload["row"].clone())?;
    let foreign: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM memory_items WHERE id = ?1 AND tenant_id IS NOT NULL AND tenant_id != ?2)",
        params![row.id, tenant.as_bytes().as_slice()],
        |r| r.get(0),
    )?;
    if foreign {
        return Ok(());
    }
    // REQ-PX-223: the kind of claim, the trust tier and the subjects are
    // read from the item itself; an item written before them has none
    // stored and gets the status its source implies.
    let doc: serde_json::Value = serde_json::from_str(&row.doc).unwrap_or_default();
    let source = doc["source"].as_str().unwrap_or_default();
    let epistemic = doc["epistemic"]
        .as_str()
        .and_then(modbit_domain::knowledge::EpistemicStatus::parse)
        .unwrap_or_else(|| modbit_domain::knowledge::EpistemicStatus::of_source(source));
    let trust = modbit_domain::knowledge::TrustTier::of(
        source,
        doc["validated"].as_bool().unwrap_or(false),
        epistemic,
    );
    tx.execute(
        "DELETE FROM memory_subjects WHERE memory_id = ?1",
        params![row.id],
    )?;
    // A subject is looked up for an item that can still be offered.
    if matches!(row.status.as_str(), "proposed" | "curated") {
        for s in doc["subjects"].as_array().into_iter().flatten() {
            let (Some(path), Some(digest)) = (s["path"].as_str(), s["digest"].as_str()) else {
                continue;
            };
            tx.execute(
                "INSERT OR REPLACE INTO memory_subjects (memory_id, tenant_id, path, symbol, digest) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    row.id,
                    tenant.as_bytes().as_slice(),
                    path,
                    s["symbol"].as_str().unwrap_or_default(),
                    digest,
                ],
            )?;
        }
    }
    tx.execute(
        "INSERT OR REPLACE INTO memory_items (id, scope_key, record_type, topic, status, sensitivity, created_at_ms, expires_at_ms, updated_at_ms, doc, tenant_id, learning_scope, epistemic, trust_tier) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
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
            tenant.as_bytes().as_slice(),
            modbit_domain::learning::LearningScope::of_memory_scope_key(&row.scope_key).label(),
            epistemic.label(),
            trust.label(),
        ],
    )?;
    Ok(())
}

/// The project records and the membership map as rows, in a fixed order.
type ProjectRows = (
    Vec<(Vec<u8>, String, String, i64, i64)>,
    Vec<(Vec<u8>, Vec<u8>, i64)>,
);

fn read_project_rows(tx: &Transaction<'_>) -> Result<ProjectRows> {
    let projects = tx
        .prepare(
            "SELECT project_id, name, workspace_root, archived, last_offset FROM projects ORDER BY project_id",
        )?
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let members = tx
        .prepare("SELECT task_id, project_id, added_offset FROM project_members ORDER BY task_id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok((projects, members))
}

/// Whether `projects` and `project_members` are exactly the fold of the
/// `Project` events of the log (the invariant of PX-063: the membership map is
/// a projection and never the authority). The check replays the events into
/// the tables inside `tx` and compares; the caller drops `tx` to leave the
/// tables as they were.
pub fn project_tables_agree_with_log(
    tx: &Transaction<'_>,
    objects: &crate::ObjectStore,
) -> Result<bool> {
    let before = read_project_rows(tx)?;
    tx.execute("DELETE FROM project_members", [])?;
    tx.execute("DELETE FROM projects", [])?;
    for ev in &crate::store::read_all_from(tx, 0)? {
        if ev.envelope.aggregate_type == AggregateType::Project {
            let payload = payload_json(tx, ev, objects)?;
            project_project(tx, ev, &payload)?;
        }
    }
    Ok(read_project_rows(tx)? == before)
}

/// Apply one `Project` event to `projects` and `project_members`.
fn project_project(
    tx: &Transaction<'_>,
    ev: &StoredEvent,
    payload: &serde_json::Value,
) -> Result<()> {
    use modbit_domain::project::ProjectEvent;
    let event: ProjectEvent = serde_json::from_value(payload.clone())?;
    let at = ev.envelope.occurred_at.millis();
    let offset = ev.offset as i64;
    let pid = |p: &modbit_domain::ProjectId| p.as_bytes().to_vec();
    let bad = |detail: String| Error::Projection {
        offset: ev.offset,
        detail,
    };
    let touched = |n: usize, what: &str| {
        if n == 0 {
            Err(bad(format!("{what} names a project that does not exist")))
        } else {
            Ok(())
        }
    };
    match event {
        ProjectEvent::ProjectCreated {
            project_id,
            name,
            color,
            icon,
            workspace_root,
        } => {
            tx.execute(
                "INSERT INTO projects (project_id, name, name_key, color, icon, workspace_root, archived, created_at_ms, updated_at_ms, created_offset, last_offset) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?7, ?8, ?8)",
                params![
                    pid(&project_id),
                    name,
                    modbit_domain::project::name_key(&name),
                    color,
                    icon,
                    workspace_root,
                    at,
                    offset
                ],
            )?;
        }
        ProjectEvent::ProjectRenamed {
            project_id,
            name,
            color,
            icon,
        } => {
            let n = tx.execute(
                "UPDATE projects SET name = ?2, name_key = ?3, color = ?4, icon = ?5, updated_at_ms = ?6, last_offset = ?7 WHERE project_id = ?1",
                params![
                    pid(&project_id),
                    name,
                    modbit_domain::project::name_key(&name),
                    color,
                    icon,
                    at,
                    offset
                ],
            )?;
            touched(n, "ProjectRenamed")?;
        }
        ProjectEvent::ProjectArchived { project_id } => {
            let n = tx.execute(
                "UPDATE projects SET archived = 1, updated_at_ms = ?2, last_offset = ?3 WHERE project_id = ?1",
                params![pid(&project_id), at, offset],
            )?;
            touched(n, "ProjectArchived")?;
        }
        ProjectEvent::ProjectUnarchived { project_id } => {
            let n = tx.execute(
                "UPDATE projects SET archived = 0, updated_at_ms = ?2, last_offset = ?3 WHERE project_id = ?1",
                params![pid(&project_id), at, offset],
            )?;
            touched(n, "ProjectUnarchived")?;
        }
        ProjectEvent::ProjectMemberAdded {
            project_id,
            task_id,
        } => {
            let n = tx.execute(
                "UPDATE projects SET updated_at_ms = ?2, last_offset = ?3 WHERE project_id = ?1",
                params![pid(&project_id), at, offset],
            )?;
            touched(n, "ProjectMemberAdded")?;
            // The task id is the map's key: a second project cannot hold it.
            let held: Option<Vec<u8>> = tx
                .query_row(
                    "SELECT project_id FROM project_members WHERE task_id = ?1",
                    params![task_id.as_bytes().as_slice()],
                    |r| r.get(0),
                )
                .optional()?;
            match held {
                Some(other) if other != pid(&project_id) => {
                    return Err(bad(
                        "ProjectMemberAdded names a task another project holds".to_owned()
                    ));
                }
                Some(_) => {}
                None => {
                    tx.execute(
                        "INSERT INTO project_members (task_id, project_id, added_at_ms, added_offset) VALUES (?1, ?2, ?3, ?4)",
                        params![task_id.as_bytes().as_slice(), pid(&project_id), at, offset],
                    )?;
                }
            }
        }
        ProjectEvent::ProjectMemberRemoved {
            project_id,
            task_id,
        } => {
            tx.execute(
                "UPDATE projects SET updated_at_ms = ?2, last_offset = ?3 WHERE project_id = ?1",
                params![pid(&project_id), at, offset],
            )?;
            tx.execute(
                "DELETE FROM project_members WHERE task_id = ?1 AND project_id = ?2",
                params![task_id.as_bytes().as_slice(), pid(&project_id)],
            )?;
        }
    }
    Ok(())
}

fn q<T>(s: &str) -> Result<T>
where
    T: serde::de::DeserializeOwned,
{
    Ok(serde_json::from_value(serde_json::Value::String(
        s.to_owned(),
    ))?)
}

fn blob16(v: Vec<u8>) -> rusqlite::Result<[u8; 16]> {
    v.try_into().map_err(|_| rusqlite::Error::InvalidQuery)
}

/// Load a session projection row.
pub fn load_session(tx: &rusqlite::Connection, id: &SessionId) -> Result<Option<Session>> {
    let row = tx
        .query_row(
            "SELECT tenant_id, user_id, space_id, state, generation, created_at, updated_at, current_task_id, lease_generation, lease_owner, emergency_stopped_at, branch_generation FROM sessions WHERE session_id = ?1",
            params![id.as_bytes().as_slice()],
            |r| {
                Ok((
                    r.get::<_, Vec<u8>>(0)?,
                    r.get::<_, Vec<u8>>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, Option<Vec<u8>>>(7)?,
                    r.get::<_, i64>(8)?,
                    r.get::<_, Option<String>>(9)?,
                    r.get::<_, Option<i64>>(10)?,
                    r.get::<_, i64>(11)?,
                ))
            },
        )
        .optional()?;
    let Some((
        tenant,
        user,
        space,
        state,
        generation,
        created,
        updated,
        current,
        lease_generation,
        lease_owner,
        stopped,
        branch_generation,
    )) = row
    else {
        return Ok(None);
    };
    Ok(Some(Session {
        session_id: *id,
        tenant_id: modbit_domain::TenantId::from_bytes(blob16(tenant)?),
        user_id: modbit_domain::UserId::from_bytes(blob16(user)?),
        space_id: modbit_domain::SpaceId::from_bytes(blob16(space)?),
        state: q(&state)?,
        generation: generation as u64,
        created_at: Timestamp(created),
        updated_at: Timestamp(updated),
        current_task_id: current.map(blob16).transpose()?.map(TaskId::from_bytes),
        lease_generation: lease_generation as u64,
        lease_owner,
        emergency_stopped_at: stopped.map(Timestamp),
        branch_generation: branch_generation as u64,
    }))
}

/// Load a task projection row.
pub fn load_task(tx: &rusqlite::Connection, id: &TaskId) -> Result<Option<Task>> {
    let row = tx
        .query_row(
            "SELECT session_id, goal_text, workspace_id, base_revision, execution_profile, policy_profile_id, origin, state, wait_reason, generation, created_at, started_at, completed_at, failure_code, workspace_root FROM tasks WHERE task_id = ?1",
            params![id.as_bytes().as_slice()],
            |r| {
                Ok((
                    r.get::<_, Vec<u8>>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, Option<String>>(8)?,
                    r.get::<_, i64>(9)?,
                    r.get::<_, i64>(10)?,
                    r.get::<_, Option<i64>>(11)?,
                    r.get::<_, Option<i64>>(12)?,
                    r.get::<_, Option<String>>(13)?,
                    r.get::<_, Option<String>>(14)?,
                ))
            },
        )
        .optional()?;
    let Some((
        session,
        goal,
        ws,
        base,
        profile,
        policy,
        origin,
        state,
        wait,
        generation,
        created,
        started,
        completed,
        failure,
        workspace_root,
    )) = row
    else {
        return Ok(None);
    };
    let state = match (state.as_str(), wait) {
        ("WAITING", Some(reason)) => TaskState::Waiting(q(&reason)?),
        (s, _) => q(s)?,
    };
    Ok(Some(Task {
        task_id: *id,
        session_id: SessionId::from_bytes(blob16(session)?),
        goal_text: goal,
        workspace_id: modbit_domain::WorkspaceId::from_bytes(blob16(ws)?),
        workspace_root,
        base_revision: base,
        execution_profile: profile,
        policy_profile_id: policy,
        origin: q(&origin)?,
        state,
        generation: generation as u64,
        created_at: Timestamp(created),
        started_at: started.map(Timestamp),
        completed_at: completed.map(Timestamp),
        failure_code: failure,
    }))
}

/// Load a run projection row.
pub fn load_run(tx: &rusqlite::Connection, id: &RunId) -> Result<Option<Run>> {
    let row = tx
        .query_row(
            "SELECT task_id, attempt, owner_location, kernel_lease_generation, state, generation, started_at, ended_at FROM runs WHERE run_id = ?1",
            params![id.as_bytes().as_slice()],
            |r| {
                Ok((
                    r.get::<_, Vec<u8>>(0)?,
                    r.get::<_, u32>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                    r.get::<_, Option<i64>>(7)?,
                ))
            },
        )
        .optional()?;
    let Some((task, attempt, loc, lease, state, generation, started, ended)) = row else {
        return Ok(None);
    };
    Ok(Some(Run {
        run_id: *id,
        task_id: TaskId::from_bytes(blob16(task)?),
        attempt,
        owner_location: q(&loc)?,
        kernel_lease_generation: lease as u64,
        state: q(&state)?,
        generation: generation as u64,
        started_at: started.map(Timestamp),
        ended_at: ended.map(Timestamp),
    }))
}

/// Load a turn projection row.
pub fn load_turn(tx: &rusqlite::Connection, id: &TurnId) -> Result<Option<Turn>> {
    let row = tx
        .query_row(
            "SELECT run_id, ordinal, state, model_route_json, tool_projection_hash, context_pack_id, generation, started_at, ended_at FROM turns WHERE turn_id = ?1",
            params![id.as_bytes().as_slice()],
            |r| {
                Ok((
                    r.get::<_, Vec<u8>>(0)?,
                    r.get::<_, u32>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get::<_, Option<i64>>(8)?,
                ))
            },
        )
        .optional()?;
    let Some((run, ordinal, state, route, hash, pack, generation, started, ended)) = row else {
        return Ok(None);
    };
    Ok(Some(Turn {
        turn_id: *id,
        run_id: RunId::from_bytes(blob16(run)?),
        ordinal,
        state: q(&state)?,
        model_route: route.map(|s| serde_json::from_str(&s)).transpose()?,
        tool_projection_hash: hash,
        context_pack_id: pack,
        generation: generation as u64,
        started_at: Timestamp(started),
        ended_at: ended.map(Timestamp),
    }))
}

/// Load a run-step projection row.
pub fn load_step(tx: &rusqlite::Connection, id: &RunStepId) -> Result<Option<RunStep>> {
    let row = tx
        .query_row(
            "SELECT turn_id, step_type_json, state, ordinal, generation, started_at, ended_at, input_ref, output_ref, failure_code FROM run_steps WHERE step_id = ?1",
            params![id.as_bytes().as_slice()],
            |r| {
                Ok((
                    r.get::<_, Vec<u8>>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, u32>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<String>>(8)?,
                    r.get::<_, Option<String>>(9)?,
                ))
            },
        )
        .optional()?;
    let Some((turn, kind, state, ordinal, generation, started, ended, input, output, failure)) =
        row
    else {
        return Ok(None);
    };
    Ok(Some(RunStep {
        step_id: *id,
        turn_id: TurnId::from_bytes(blob16(turn)?),
        step_type: serde_json::from_str(&kind)?,
        ordinal,
        state: q(&state)?,
        generation: generation as u64,
        input_ref: input,
        output_ref: output,
        failure_code: failure,
        started_at: started.map(Timestamp),
        ended_at: ended.map(Timestamp),
    }))
}

const TOOL_CALL_COLS: &str = "tool_call_id, task_id, step_id, tool_name, tool_version, effect_class, capability_lease_id, status, arguments_hash, generation, dispatched_at, completed_at, result_ref, unknown_outcome_reason, policy_decision, approval_id, run_id, turn_id, call_id, arguments_ref";

fn tool_call_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ToolCall> {
    let bad = |_: crate::Error| rusqlite::Error::InvalidQuery;
    let id: Vec<u8> = r.get(0)?;
    let task: Vec<u8> = r.get(1)?;
    let step: Option<Vec<u8>> = r.get(2)?;
    let effect: String = r.get(5)?;
    let lease: Option<Vec<u8>> = r.get(6)?;
    let status: String = r.get(7)?;
    let approval: Option<Vec<u8>> = r.get(15)?;
    let run: Option<Vec<u8>> = r.get(16)?;
    let turn: Option<Vec<u8>> = r.get(17)?;
    Ok(ToolCall {
        tool_call_id: ToolCallId::from_bytes(blob16(id)?),
        task_id: TaskId::from_bytes(blob16(task)?),
        step_id: step.map(blob16).transpose()?.map(RunStepId::from_bytes),
        tool_name: r.get(3)?,
        tool_version: r.get(4)?,
        effect_class: q(&effect).map_err(bad)?,
        capability_lease_id: lease
            .map(blob16)
            .transpose()?
            .map(modbit_domain::CapabilityLeaseId::from_bytes),
        arguments_hash: r.get(8)?,
        state: q(&status).map_err(bad)?,
        generation: r.get::<_, i64>(9)? as u64,
        dispatched_at: r.get::<_, Option<i64>>(10)?.map(Timestamp),
        completed_at: r.get::<_, Option<i64>>(11)?.map(Timestamp),
        result_ref: r.get(12)?,
        unknown_outcome_reason: r.get(13)?,
        policy_decision: r.get(14)?,
        approval_id: approval
            .map(blob16)
            .transpose()?
            .map(ApprovalId::from_bytes),
        run_id: run.map(blob16).transpose()?.map(RunId::from_bytes),
        turn_id: turn
            .map(blob16)
            .transpose()?
            .map(modbit_domain::TurnId::from_bytes),
        call_id: r.get(18)?,
        arguments_ref: r.get(19)?,
    })
}

/// Load a tool-call projection row.
pub fn load_tool_call(tx: &rusqlite::Connection, id: &ToolCallId) -> Result<Option<ToolCall>> {
    Ok(tx
        .query_row(
            &format!("SELECT {TOOL_CALL_COLS} FROM tool_calls WHERE tool_call_id = ?1"),
            params![id.as_bytes().as_slice()],
            tool_call_from_row,
        )
        .optional()?)
}

/// The task's tool calls that are not finished: proposed, validated, waiting
/// on an approval, dispatched or streaming, plus those whose outcome is
/// unknown (docs/19 layer 2: the outstanding calls a resumed run re-enters
/// or reconciles). Oldest first by dispatch time, then by id.
pub fn load_open_tool_calls(tx: &rusqlite::Connection, task: &TaskId) -> Result<Vec<ToolCall>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT {TOOL_CALL_COLS} FROM tool_calls WHERE task_id = ?1 AND status NOT IN ('SUCCEEDED', 'FAILED', 'CANCELLED') ORDER BY dispatched_at, tool_call_id"
    ))?;
    let rows = stmt.query_map(params![task.as_bytes().as_slice()], tool_call_from_row)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// Every tool call of a task, oldest first (by generation of proposal order
/// is not stored; dispatch time then id).
pub fn load_tool_calls_for_task(tx: &rusqlite::Connection, task: &TaskId) -> Result<Vec<ToolCall>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT {TOOL_CALL_COLS} FROM tool_calls WHERE task_id = ?1 ORDER BY dispatched_at, tool_call_id"
    ))?;
    let rows = stmt.query_map(params![task.as_bytes().as_slice()], tool_call_from_row)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn approval_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Approval> {
    let id: Vec<u8> = r.get(0)?;
    let task: Vec<u8> = r.get(1)?;
    let call: Vec<u8> = r.get(2)?;
    let effect: String = r.get(4)?;
    let status: String = r.get(7)?;
    Ok(Approval {
        approval_id: ApprovalId::from_bytes(blob16(id)?),
        task_id: TaskId::from_bytes(blob16(task)?),
        tool_call_id: ToolCallId::from_bytes(blob16(call)?),
        tool_name: r.get(3)?,
        effect_class: q(&effect).map_err(|_| rusqlite::Error::InvalidQuery)?,
        intent_hash: r.get(5)?,
        scope_json: r.get(6)?,
        state: q(&status).map_err(|_| rusqlite::Error::InvalidQuery)?,
        generation: r.get::<_, i64>(8)? as u64,
        requested_at: Timestamp(r.get(9)?),
        resolved_at: r.get::<_, Option<i64>>(10)?.map(Timestamp),
        resolver: r.get(11)?,
        expires_at: r.get::<_, Option<i64>>(12)?.map(Timestamp),
        consumed_at: r.get::<_, Option<i64>>(13)?.map(Timestamp),
    })
}

/// The columns [`approval_from_row`] reads, qualified by the approvals alias
/// `a`. The last one is the approval's consumption (FIX-15): an approval is
/// bound to one tool call, and the call's `ToolCallDispatched` — the event
/// the write-ahead journal appends, in the same transaction, before the
/// effector runs — is the moment the approval is spent. It is read off the
/// call's projection rather than stored twice, so there is no state in which
/// an approval is spent without a dispatch or a dispatch ran without spending
/// it.
fn approval_cols() -> String {
    "approval_id, task_id, tool_call_id, tool_name, effect_class, intent_hash, scope_json, status, generation, requested_at, resolved_at, resolver_user_id, expires_at"
        .split(", ")
        .map(|c| format!("a.{c}"))
        .chain(std::iter::once(
            "(SELECT t.dispatched_at FROM tool_calls t WHERE t.tool_call_id = a.tool_call_id)"
                .to_owned(),
        ))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Load an approval.
pub fn load_approval(tx: &rusqlite::Connection, id: &ApprovalId) -> Result<Option<Approval>> {
    Ok(tx
        .query_row(
            &format!(
                "SELECT {} FROM approvals a WHERE a.approval_id = ?1",
                approval_cols()
            ),
            params![id.as_bytes().as_slice()],
            approval_from_row,
        )
        .optional()?)
}

/// The latest approval bound to a tool call, if any.
pub fn load_approval_for_call(
    tx: &rusqlite::Connection,
    id: &ToolCallId,
) -> Result<Option<Approval>> {
    Ok(tx
        .query_row(
            &format!(
                "SELECT {} FROM approvals a WHERE a.tool_call_id = ?1 ORDER BY a.requested_at DESC, a.approval_id DESC LIMIT 1",
                approval_cols()
            ),
            params![id.as_bytes().as_slice()],
            approval_from_row,
        )
        .optional()?)
}

/// The approvals of a task, oldest first.
pub fn load_approvals_for_task(tx: &rusqlite::Connection, task: &TaskId) -> Result<Vec<Approval>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT {} FROM approvals a WHERE a.task_id = ?1 ORDER BY a.requested_at, a.approval_id",
        approval_cols()
    ))?;
    let rows = stmt.query_map(params![task.as_bytes().as_slice()], approval_from_row)?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Approvals of every task in a session, pending first, oldest first.
pub fn load_approvals_for_session(
    tx: &rusqlite::Connection,
    session: &SessionId,
) -> Result<Vec<Approval>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT {} FROM approvals a JOIN tasks t ON t.task_id = a.task_id WHERE t.session_id = ?1 ORDER BY (a.status <> 'REQUESTED'), a.requested_at, a.approval_id",
        approval_cols()
    ))?;
    let rows = stmt.query_map(params![session.as_bytes().as_slice()], approval_from_row)?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Every approval still waiting for a decision, in every session, oldest
/// first (the Core's expiry sweep reads exactly these).
pub fn load_requested_approvals(tx: &rusqlite::Connection) -> Result<Vec<Approval>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT {} FROM approvals a WHERE a.status = 'REQUESTED' ORDER BY a.requested_at, a.approval_id",
        approval_cols()
    ))?;
    let rows = stmt.query_map([], approval_from_row)?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

fn lease_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<CapabilityLease> {
    let id: Vec<u8> = r.get(0)?;
    let tenant: Vec<u8> = r.get(1)?;
    let task: Vec<u8> = r.get(2)?;
    let resources: String = r.get(4)?;
    let operations: String = r.get(5)?;
    let ceiling: String = r.get(6)?;
    let status: String = r.get(9)?;
    Ok(CapabilityLease {
        lease_id: CapabilityLeaseId::from_bytes(blob16(id)?),
        tenant_id: modbit_domain::TenantId::from_bytes(blob16(tenant)?),
        task_id: TaskId::from_bytes(blob16(task)?),
        agent_id: r.get(3)?,
        resources: serde_json::from_str(&resources).map_err(|_| rusqlite::Error::InvalidQuery)?,
        operations: serde_json::from_str(&operations).map_err(|_| rusqlite::Error::InvalidQuery)?,
        effect_ceiling: q(&ceiling).map_err(|_| rusqlite::Error::InvalidQuery)?,
        execution_profile: r.get(7)?,
        generation: r.get::<_, i64>(8)? as u64,
        state: q(&status).map_err(|_| rusqlite::Error::InvalidQuery)?,
        expires_at: r.get::<_, Option<i64>>(10)?.map(Timestamp),
        revoked_at: r.get::<_, Option<i64>>(11)?.map(Timestamp),
        revoke_reason: r.get(12)?,
    })
}

const LEASE_COLS: &str = "lease_id, tenant_id, task_id, agent_id, resource_json, operations_json, effect_ceiling, execution_profile, generation, status, expires_at, revoked_at, revoke_reason";

/// Load a lease.
pub fn load_lease(
    tx: &rusqlite::Connection,
    id: &CapabilityLeaseId,
) -> Result<Option<CapabilityLease>> {
    Ok(tx
        .query_row(
            &format!("SELECT {LEASE_COLS} FROM capability_leases WHERE lease_id = ?1"),
            params![id.as_bytes().as_slice()],
            lease_from_row,
        )
        .optional()?)
}

/// Every lease of a task, newest generation first.
pub fn load_leases_for_task(
    tx: &rusqlite::Connection,
    task: &TaskId,
) -> Result<Vec<CapabilityLease>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT {LEASE_COLS} FROM capability_leases WHERE task_id = ?1 ORDER BY generation DESC, lease_id DESC"
    ))?;
    let rows = stmt.query_map(params![task.as_bytes().as_slice()], lease_from_row)?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Every active lease of every task in a session.
pub fn load_active_leases_for_session(
    tx: &rusqlite::Connection,
    session: &SessionId,
) -> Result<Vec<CapabilityLease>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT {} FROM capability_leases l JOIN tasks t ON t.task_id = l.task_id WHERE t.session_id = ?1 AND l.status = 'ACTIVE' ORDER BY l.lease_id",
        LEASE_COLS
            .split(", ")
            .map(|c| format!("l.{c}"))
            .collect::<Vec<_>>()
            .join(", ")
    ))?;
    let rows = stmt.query_map(params![session.as_bytes().as_slice()], lease_from_row)?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

fn insert_receipt(tx: &rusqlite::Connection, r: &EffectReceipt) -> Result<()> {
    let seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM effect_receipts",
        [],
        |row| row.get(0),
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO effect_receipts (effect_id, seq, previous_receipt_hash, task_id, turn_id, step_id, tool_call_id, capability_lease_id, intent_hash, policy_decision, approval_id, execution_target, evidence_ref, status, occurred_at, receipt_hash, reversibility, compensates, authorization_epoch, capability_snapshot_hash)
         VALUES (?1, ?2, ?3, ?4, NULL, NULL, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
        params![
            r.effect_id.as_bytes().as_slice(),
            seq,
            &r.previous_receipt_hash,
            r.task_id.as_bytes().as_slice(),
            r.tool_call_id.as_bytes().as_slice(),
            r.capability_lease_id.map(|l| l.as_bytes().to_vec()),
            &r.intent_hash,
            &r.policy_decision,
            r.approval_id.map(|a| a.as_bytes().to_vec()),
            &r.execution_target,
            &r.evidence_ref,
            &r.status,
            r.occurred_at.millis(),
            &r.receipt_hash,
            r.reversibility.map(|x| x.label()),
            r.compensates.map(|e| e.as_bytes().to_vec()),
            r.authorization
                .as_ref()
                .map(|a| i64::try_from(a.epoch).unwrap_or(i64::MAX)),
            r.authorization.as_ref().map(|a| a.snapshot_hash.clone()),
        ],
    )?;
    Ok(())
}

fn receipt_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<EffectReceipt> {
    let id: Vec<u8> = r.get(0)?;
    let task: Vec<u8> = r.get(2)?;
    let call: Vec<u8> = r.get(3)?;
    let lease: Option<Vec<u8>> = r.get(4)?;
    let approval: Option<Vec<u8>> = r.get(7)?;
    Ok(EffectReceipt {
        effect_id: modbit_domain::EffectId::from_bytes(blob16(id)?),
        previous_receipt_hash: r.get(1)?,
        task_id: TaskId::from_bytes(blob16(task)?),
        tool_call_id: ToolCallId::from_bytes(blob16(call)?),
        capability_lease_id: lease
            .map(blob16)
            .transpose()?
            .map(CapabilityLeaseId::from_bytes),
        intent_hash: r.get(5)?,
        policy_decision: r.get(6)?,
        approval_id: approval
            .map(blob16)
            .transpose()?
            .map(ApprovalId::from_bytes),
        execution_target: r.get(8)?,
        evidence_ref: r.get(9)?,
        status: r.get(10)?,
        occurred_at: Timestamp(r.get(11)?),
        receipt_hash: r.get(12)?,
        reversibility: r
            .get::<_, Option<String>>(13)?
            .and_then(|x| serde_json::from_value(serde_json::Value::String(x)).ok()),
        compensates: r
            .get::<_, Option<Vec<u8>>>(14)?
            .map(blob16)
            .transpose()?
            .map(modbit_domain::EffectId::from_bytes),
        authorization: match (
            r.get::<_, Option<i64>>(15)?,
            r.get::<_, Option<String>>(16)?,
        ) {
            (Some(epoch), Some(snapshot_hash)) => Some(modbit_domain::epoch::AuthorizationStamp {
                epoch: u64::try_from(epoch).unwrap_or(0),
                snapshot_hash,
            }),
            _ => None,
        },
    })
}

const RECEIPT_COLS: &str = "effect_id, previous_receipt_hash, task_id, tool_call_id, capability_lease_id, intent_hash, policy_decision, approval_id, execution_target, evidence_ref, status, occurred_at, receipt_hash, reversibility, compensates, authorization_epoch, capability_snapshot_hash";

/// The hash of the newest receipt in the chain, if any.
pub fn last_receipt_hash(tx: &rusqlite::Connection) -> Result<Option<String>> {
    Ok(tx
        .query_row(
            "SELECT receipt_hash FROM effect_receipts ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?)
}

/// The whole receipt chain in order (optionally one task's receipts).
pub fn load_receipts(
    tx: &rusqlite::Connection,
    task: Option<&TaskId>,
) -> Result<Vec<EffectReceipt>> {
    let mut out = Vec::new();
    match task {
        Some(t) => {
            let mut stmt = tx.prepare(&format!(
                "SELECT {RECEIPT_COLS} FROM effect_receipts WHERE task_id = ?1 ORDER BY seq"
            ))?;
            let rows = stmt.query_map(params![t.as_bytes().as_slice()], receipt_from_row)?;
            for r in rows {
                out.push(r?);
            }
        }
        None => {
            let mut stmt = tx.prepare(&format!(
                "SELECT {RECEIPT_COLS} FROM effect_receipts ORDER BY seq"
            ))?;
            let rows = stmt.query_map([], receipt_from_row)?;
            for r in rows {
                out.push(r?);
            }
        }
    }
    Ok(out)
}

/// Tasks currently in `Running` state (interrupted loops after a restart).
pub fn load_running_tasks(tx: &rusqlite::Connection) -> Result<Vec<Task>> {
    load_tasks_in(tx, "state = 'RUNNING'")
}

/// Tasks that are running or waiting (on an approval, an answer or
/// something external): the ones whose run may still be marked running by a
/// Core that died (docs/19 resume).
pub fn load_live_tasks(tx: &rusqlite::Connection) -> Result<Vec<Task>> {
    load_tasks_in(tx, "state IN ('RUNNING', 'WAITING')")
}

/// Tasks that are not over — queued, running or waiting — the ones a
/// person may still have to attend to (REQ-EV-0151).
pub fn load_open_tasks(tx: &rusqlite::Connection) -> Result<Vec<Task>> {
    load_tasks_in(tx, "state IN ('QUEUED', 'RUNNING', 'WAITING')")
}

/// Tasks that are not terminal — queued, running, waiting or with the
/// reviewer (EPR-007: a candidate under review is ready for review).
pub fn load_unfinished_tasks(tx: &rusqlite::Connection) -> Result<Vec<Task>> {
    load_tasks_in(
        tx,
        "state IN ('QUEUED', 'RUNNING', 'WAITING', 'READY_FOR_REVIEW')",
    )
}

fn load_tasks_in(tx: &rusqlite::Connection, filter: &str) -> Result<Vec<Task>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT task_id FROM tasks WHERE {filter} ORDER BY created_at"
    ))?;
    let ids: Vec<Vec<u8>> = stmt
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut out = Vec::new();
    for id in ids {
        if let Some(t) = load_task(tx, &TaskId::from_bytes(blob16(id)?))? {
            out.push(t);
        }
    }
    Ok(out)
}

/// Runs of a task, newest attempt first.
pub fn load_runs_for_task(tx: &rusqlite::Connection, task: &TaskId) -> Result<Vec<Run>> {
    let mut stmt =
        tx.prepare("SELECT run_id FROM runs WHERE task_id = ?1 ORDER BY attempt DESC")?;
    let ids: Vec<Vec<u8>> = stmt
        .query_map(params![task.as_bytes().as_slice()], |r| r.get(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut out = Vec::new();
    for id in ids {
        if let Some(r) = load_run(tx, &RunId::from_bytes(blob16(id)?))? {
            out.push(r);
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn insert_verification_run(
    tx: &rusqlite::Connection,
    run_id: &RunId,
    verification_run_id: &str,
    stage: &str,
    plan_ref: &str,
    candidate_revision: &str,
    environment_digest: &str,
    status: &str,
    report_refs: &[String],
    checks: &[CheckSummary],
    at: Timestamp,
) -> Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO verification_runs (verification_run_id, run_id, plan_ref, stage, candidate_revision, environment_digest, started_at, ended_at, status, report_ref) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8, ?9)",
        params![verification_run_id, run_id.as_bytes().as_slice(), plan_ref, stage, candidate_revision, environment_digest, at.millis(), status, report_refs.join(",")],
    )?;
    for c in checks {
        tx.execute(
            "INSERT OR REPLACE INTO check_results (verification_run_id, check_id, kind, status, duration_ms, location_ref, error_class, message_fingerprint, output_ref) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL)",
            params![verification_run_id, c.check_id, c.kind, c.status, c.duration_ms as i64, c.path, c.error_class, c.message_fingerprint],
        )?;
    }
    Ok(())
}

/// A verification run row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerificationRunRow {
    /// Id.
    pub verification_run_id: String,
    /// Stage.
    pub stage: String,
    /// Revision.
    pub candidate_revision: String,
    /// Status.
    pub status: String,
    /// Report refs.
    pub report_refs: Vec<String>,
    /// Started.
    pub started_at: Timestamp,
    /// Checks: (check_id, status).
    pub checks: Vec<(String, String)>,
}

/// Verification runs of an agent run, oldest first.
pub fn load_verification_runs(
    tx: &rusqlite::Connection,
    run: &RunId,
) -> Result<Vec<VerificationRunRow>> {
    let mut stmt = tx.prepare("SELECT verification_run_id, stage, candidate_revision, status, report_ref, started_at FROM verification_runs WHERE run_id = ?1 ORDER BY started_at, verification_run_id")?;
    let rows = stmt
        .query_map(params![run.as_bytes().as_slice()], |r| {
            Ok(VerificationRunRow {
                verification_run_id: r.get(0)?,
                stage: r.get(1)?,
                candidate_revision: r.get(2)?,
                status: r.get(3)?,
                report_refs: r
                    .get::<_, String>(4)?
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect(),
                started_at: Timestamp(r.get(5)?),
                checks: vec![],
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut out = Vec::new();
    for mut row in rows {
        let mut cs = tx.prepare("SELECT check_id, status FROM check_results WHERE verification_run_id = ?1 ORDER BY check_id")?;
        row.checks = cs
            .query_map(params![row.verification_run_id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        out.push(row);
    }
    Ok(out)
}

/// One row of the routing plan projection (REQ-EPR-001), with its slots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutingPlanRow {
    /// Plan id.
    pub plan_id: String,
    /// Contract version the plan was written at.
    pub schema_version: u32,
    /// Routing epoch within the run.
    pub routing_epoch: u64,
    /// Lease generation that compiled it.
    pub lease_generation: u64,
    /// Digest over the plan's content.
    pub content_digest: String,
    /// Object ref of the stored plan.
    pub plan_ref: String,
    /// Total budget as (minor units, currency, scale).
    pub total_budget: (u64, String, u8),
    /// The legacy shape it was decoded from, when it was.
    pub legacy_source: Option<String>,
    /// Slots, in slot-id order.
    pub slots: Vec<RoutingSlotRow>,
}

/// One slot of a routing plan, as the projection holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutingSlotRow {
    /// Slot id, unique within the plan.
    pub slot_id: String,
    /// The slot this one continues from, if any.
    pub predecessor: Option<String>,
    /// What activates it.
    pub trigger: String,
    /// How many times it may activate.
    pub max_activations: u32,
    /// How many times it has.
    pub activations: u32,
    /// Endpoint name (never its URL or its credential).
    pub endpoint: String,
    /// Model.
    pub model: String,
    /// Role the slot plays.
    pub role: String,
    /// Per-attempt timeout.
    pub timeout_ms: u64,
    /// Per-attempt output ceiling.
    pub max_output_tokens: u32,
    /// Per-attempt retries.
    pub max_retries: u32,
    /// Money reserved for the slot, in the plan's currency and scale.
    pub reserved_minor: u64,
}

/// One attempt recorded against a slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutingAttemptRow {
    /// Slot the attempt ran in.
    pub slot_id: String,
    /// Attempt ordinal within the slot.
    pub attempt: u32,
    /// What it did.
    pub outcome: String,
    /// Whether the provider reported usage at all.
    pub usage_known: bool,
    /// Input tokens, when reported.
    pub input_tokens: Option<u64>,
    /// Output tokens, when reported.
    pub output_tokens: Option<u64>,
    /// The provider's own request id, when it gave one.
    pub provider_request_id: Option<String>,
}

/// Routing plans compiled for an agent run, oldest epoch first. The epoch is
/// what decides which plan is current, so it orders them: a plan compiled
/// earlier in wall-clock time can still be the newer one.
pub fn load_routing_plans(tx: &rusqlite::Connection, run: &RunId) -> Result<Vec<RoutingPlanRow>> {
    let mut stmt = tx.prepare(
        "SELECT plan_id, schema_version, routing_epoch, lease_generation, content_digest, plan_ref, total_budget_minor, total_budget_currency, total_budget_scale, legacy_source
         FROM routing_plans WHERE run_id = ?1 ORDER BY routing_epoch, created_at",
    )?;
    let rows = stmt
        .query_map(params![run.as_bytes().as_slice()], |r| {
            Ok(RoutingPlanRow {
                plan_id: r.get(0)?,
                schema_version: u32::try_from(r.get::<_, i64>(1)?).unwrap_or_default(),
                routing_epoch: u64::try_from(r.get::<_, i64>(2)?).unwrap_or_default(),
                lease_generation: u64::try_from(r.get::<_, i64>(3)?).unwrap_or_default(),
                content_digest: r.get(4)?,
                plan_ref: r.get(5)?,
                total_budget: (
                    u64::try_from(r.get::<_, i64>(6)?).unwrap_or_default(),
                    r.get(7)?,
                    u8::try_from(r.get::<_, i64>(8)?).unwrap_or_default(),
                ),
                legacy_source: r.get(9)?,
                slots: vec![],
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut out = Vec::new();
    for mut row in rows {
        let mut ss = tx.prepare(
            "SELECT slot_id, predecessor, trigger, max_activations, activations, endpoint, model, role, timeout_ms, max_output_tokens, max_retries, reserved_minor
             FROM routing_slots WHERE run_id = ?2 AND plan_id = ?1 ORDER BY slot_id",
        )?;
        row.slots = ss
            .query_map(params![row.plan_id, run.as_bytes().as_slice()], |r| {
                Ok(RoutingSlotRow {
                    slot_id: r.get(0)?,
                    predecessor: r.get(1)?,
                    trigger: r.get(2)?,
                    max_activations: u32::try_from(r.get::<_, i64>(3)?).unwrap_or_default(),
                    activations: u32::try_from(r.get::<_, i64>(4)?).unwrap_or_default(),
                    endpoint: r.get(5)?,
                    model: r.get(6)?,
                    role: r.get(7)?,
                    timeout_ms: u64::try_from(r.get::<_, i64>(8)?).unwrap_or_default(),
                    max_output_tokens: u32::try_from(r.get::<_, i64>(9)?).unwrap_or_default(),
                    max_retries: u32::try_from(r.get::<_, i64>(10)?).unwrap_or_default(),
                    reserved_minor: u64::try_from(r.get::<_, i64>(11)?).unwrap_or_default(),
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        out.push(row);
    }
    Ok(out)
}

/// Attempts recorded against one plan, in slot then attempt order. Attempts
/// that failed or were cancelled are rows like any other: the record is of
/// what happened, not of what worked.
pub fn load_routing_attempts(
    tx: &rusqlite::Connection,
    run: &RunId,
    plan_id: &str,
) -> Result<Vec<RoutingAttemptRow>> {
    let mut stmt = tx.prepare(
        "SELECT slot_id, attempt, outcome, usage_known, input_tokens, output_tokens, provider_request_id
         FROM routing_attempts WHERE run_id = ?2 AND plan_id = ?1 ORDER BY slot_id, attempt",
    )?;
    Ok(stmt
        .query_map(params![plan_id, run.as_bytes().as_slice()], |r| {
            Ok(RoutingAttemptRow {
                slot_id: r.get(0)?,
                attempt: u32::try_from(r.get::<_, i64>(1)?).unwrap_or_default(),
                outcome: r.get(2)?,
                usage_known: r.get::<_, i64>(3)? == 1,
                input_tokens: r
                    .get::<_, Option<i64>>(4)?
                    .and_then(|v| u64::try_from(v).ok()),
                output_tokens: r
                    .get::<_, Option<i64>>(5)?
                    .and_then(|v| u64::try_from(v).ok()),
                provider_request_id: r.get(6)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?)
}

/// What admission decided about a plan (REQ-EPR-014).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutingAdmissionRow {
    /// Digest of exactly what was validated.
    pub validation_digest: String,
    /// Money reserved, in minor units of `currency` at `scale`.
    pub reserved_minor: u64,
    /// Currency.
    pub currency: String,
    /// Scale.
    pub scale: u8,
    /// The lease generation that admitted the plan.
    pub lease_generation: u64,
    /// What feasibility said (REQ-EPR-016).
    pub feasibility: String,
    /// The plan's quality lower bound, in basis points.
    pub quality_lcb_bp: u32,
    /// The statistics snapshot the bound came from.
    pub stats_version: String,
    /// The threshold version it was measured against.
    pub thresholds_version: String,
    /// Whether the plan may be described as meeting the target.
    pub target_met: bool,
}

/// One recorded activation of one slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutingActivationRow {
    /// Slot.
    pub slot_id: String,
    /// Ordinal within the slot.
    pub activation: u32,
    /// Money the activation reserved.
    pub reserved_minor: u64,
}

/// The admission of a plan, when it has one.
pub fn load_routing_admission(
    tx: &rusqlite::Connection,
    run: &RunId,
    plan_id: &str,
) -> Result<Option<RoutingAdmissionRow>> {
    let mut stmt = tx.prepare(
        "SELECT validation_digest, reserved_minor, currency, scale, lease_generation, feasibility, quality_lcb_bp, stats_version, thresholds_version, target_met FROM routing_admissions WHERE run_id = ?2 AND plan_id = ?1",
    )?;
    Ok(stmt
        .query_map(params![plan_id, run.as_bytes().as_slice()], |r| {
            Ok(RoutingAdmissionRow {
                validation_digest: r.get(0)?,
                reserved_minor: u64::try_from(r.get::<_, i64>(1)?).unwrap_or_default(),
                currency: r.get(2)?,
                scale: u8::try_from(r.get::<_, i64>(3)?).unwrap_or_default(),
                lease_generation: u64::try_from(r.get::<_, i64>(4)?).unwrap_or_default(),
                feasibility: r.get(5)?,
                quality_lcb_bp: u32::try_from(r.get::<_, i64>(6)?).unwrap_or_default(),
                stats_version: r.get(7)?,
                thresholds_version: r.get(8)?,
                target_met: r.get::<_, i64>(9)? == 1,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
        .into_iter()
        .next())
}

/// The activations recorded against a plan, in slot then ordinal order.
pub fn load_routing_activations(
    tx: &rusqlite::Connection,
    run: &RunId,
    plan_id: &str,
) -> Result<Vec<RoutingActivationRow>> {
    let mut stmt = tx.prepare(
        "SELECT slot_id, activation, reserved_minor FROM routing_activations WHERE run_id = ?2 AND plan_id = ?1 ORDER BY slot_id, activation",
    )?;
    Ok(stmt
        .query_map(params![plan_id, run.as_bytes().as_slice()], |r| {
            Ok(RoutingActivationRow {
                slot_id: r.get(0)?,
                activation: u32::try_from(r.get::<_, i64>(1)?).unwrap_or_default(),
                reserved_minor: u64::try_from(r.get::<_, i64>(2)?).unwrap_or_default(),
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Quarantined checks of an agent run.
pub fn load_flaky_checks(
    tx: &rusqlite::Connection,
    run: &RunId,
) -> Result<Vec<(String, String, String)>> {
    let mut stmt = tx.prepare("SELECT check_id, first_run_id, rerun_id FROM flaky_checks WHERE run_id = ?1 ORDER BY quarantined_at")?;
    let rows = stmt
        .query_map(params![run.as_bytes().as_slice()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Truncate the projection tables and replay every event from offset 0.
pub fn rebuild(tx: &Transaction<'_>, objects: &crate::ObjectStore) -> Result<u64> {
    for t in [
        "project_members",
        "projects",
        "memory_items",
        "memory_subjects",
        "checkpoints",
        "compaction_epochs",
        "protocol_state",
        "work_nodes",
        "agent_nodes",
        "routing_activations",
        "routing_admissions",
        "routing_attempts",
        "routing_slots",
        "routing_plans",
        "check_results",
        "verification_runs",
        "flaky_checks",
        "effect_receipts",
        "approvals",
        "capability_leases",
        "tool_calls",
        "run_steps",
        "turns",
        "runs",
        "tasks",
        "sessions",
    ] {
        tx.execute(&format!("DELETE FROM {t}"), [])?;
    }
    tx.execute(
        "INSERT OR REPLACE INTO projection_state (name, last_offset) VALUES (?1, 0)",
        params![PROJECTION_NAME],
    )?;
    let events = crate::store::read_all_from(tx, 0)?;
    let n = events.len() as u64;
    for ev in &events {
        apply(tx, ev, objects)?;
    }
    Ok(n)
}
