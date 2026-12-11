//! The Core's governed engineering memory (M9.1, REQ-EV-0162; PX-113;
//! docs/19).
//!
//! Every mutation of memory is an event. A proposal, a promotion, an edit, a
//! supersession and a forget each append to the `Memory` aggregate of the item
//! they concern, on the acting session's log, in one transaction (under the
//! command record when a person issued it, so a retry replays and appends
//! nothing); the `memory_items` table is the projection of those events
//! (`modbit_event_store::projections`), kept in the same transaction and rebuilt
//! from the log with the rest. Nothing here writes the table. Memory is
//! cross-session governed state, so its events live on whichever session's log
//! the acting task belongs to and are read back across sessions by aggregate
//! type; it is prompt context and never recovery state (MOD-STATE-001), so a
//! rebuild replays it but a run's recovery never needs it.
//!
//! `CoreMemory` implements `modbit_tools::pipeline::MemoryPort` for the
//! agent's tools: it resolves the task's scope chain (run, session, user,
//! agent profile, repository, space, organization), records a proposal and
//! reads curated memory. It never promotes — promotion is a separate governed
//! command ([`promote`]), so a proposal from a transcript summary never
//! becomes durable memory on its own (the M9.1 invariant). Selection for the
//! prompt ([`select_for_prompt`]) is by scope and relevance and goes through
//! the Context Pack compiler's memory segment.

use std::sync::Arc;

use modbit_context::memory::{MemoryCandidate, MemoryPack, pack_memory_within};
use modbit_domain::event::{Actor, AggregateType};
use modbit_domain::task::Task;
use modbit_domain::{SessionId, TaskId, TenantId, Timestamp};
use modbit_event_store::{
    AppendRequest, CommandOutcome, CommandRecord, EventStore, MemoryRow, NewEvent,
    memory_aggregate_id,
};
use modbit_memory::{
    EditRefusal, MemoryEdit, MemoryItem, MemoryStore, PromotionContext, PromotionRefusal, Ranking,
    RecordType, Scope, Selection, SelectionInput, Sensitivity, Source, Status, Subject,
    promotion_check,
};
use modbit_prompt_compiler::MemoryFragment;
use modbit_skills::harness::ContextParameters;
use modbit_tools::registry::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::Mutex;

/// The environment variable that names the selection ranking (PX-186) by its
/// version label ([`Ranking::version`]): how a ranking comparison runs the
/// same Core under a candidate and the current ranking.
pub const MEMORY_RANKING_ENV: &str = "MODBIT_MEMORY_RANKING";

/// The ranking this Core selects memory with: the one
/// [`MEMORY_RANKING_ENV`] names, or [`Ranking::default`] when it is unset or
/// names no ranking. Every selection records the version and weights that
/// ran, so a prompt's memory is always traceable to its rule.
#[must_use]
pub fn configured_ranking(harness: &ContextParameters) -> Ranking {
    std::env::var(MEMORY_RANKING_ENV)
        .ok()
        .and_then(|v| Ranking::from_version(&v))
        .or_else(|| Ranking::from_version(&harness.memory_ranking))
        .unwrap_or_default()
}

/// The longest topic and content a memory item may carry.
const MAX_TOPIC_CHARS: usize = 200;
const MAX_CONTENT_BYTES: usize = 16 * 1024;

/// The session the legacy-row import is recorded on: a fixed identity that no
/// real session shares.
pub const MEMORY_LEDGER_SESSION: [u8; 16] = [0x4D; 16];

/// The scope chain a task's memory query reads and a proposal defaults into.
/// Narrowest first: the run, the session, the user, the agent profile, the
/// repository (the canonical workspace root), the space and the organization
/// (the tenant) — the order of [`Scope::rank`], which is also the order of
/// precedence when two scopes hold the same topic.
#[derive(Clone, Debug)]
pub struct ScopeChain {
    /// The scopes, narrowest first.
    pub scopes: Vec<Scope>,
    /// The tenant every read and write through this chain is bound to
    /// (REQ-PX-236): a scope key two tenants share reads only this one's
    /// items.
    pub tenant: TenantId,
}

impl ScopeChain {
    /// Build the chain from the task's identity. The repository scope is the
    /// repository's identity ([`repository_identity`] of the workspace root,
    /// REQ-PX-236), not where a checkout of it is; a task with no root has
    /// no repository scope, and one with no run, user, space or agent
    /// profile has none of those.
    #[must_use]
    pub fn for_task(
        tenant: TenantId,
        session: SessionId,
        run: Option<&str>,
        user: &str,
        workspace_root: Option<&str>,
        space: Option<&str>,
        agent_profile: Option<&str>,
    ) -> Self {
        let mut scopes = Vec::new();
        if let Some(r) = run {
            scopes.push(Scope::Run { id: r.to_owned() });
        }
        scopes.push(Scope::Session {
            id: session.to_string(),
        });
        if !user.is_empty() {
            scopes.push(Scope::User {
                id: user.to_owned(),
            });
        }
        if let Some(a) = agent_profile.filter(|a| !a.is_empty()) {
            scopes.push(Scope::AgentProfile { id: a.to_owned() });
        }
        if let Some(root) = workspace_root {
            scopes.push(Scope::Repository {
                id: repository_identity(root),
            });
        }
        if let Some(s) = space.filter(|s| !s.is_empty()) {
            scopes.push(Scope::Space { id: s.to_owned() });
        }
        scopes.push(Scope::Organization {
            id: tenant.to_string(),
        });
        debug_assert!(scopes.windows(2).all(|w| w[0].rank() <= w[1].rank()));
        ScopeChain { scopes, tenant }
    }

    /// The scope keys of the chain.
    #[must_use]
    pub fn keys(&self) -> Vec<String> {
        self.scopes.iter().map(Scope::key).collect()
    }

    /// The scope named by a `scope` argument, resolved against the chain (so
    /// a proposal at, say, `user` scope binds to this task's user). Defaults
    /// to the session. A name that is no scope, or a scope this task does not
    /// have (`repository` with no workspace), is refused — never quietly
    /// replaced by another scope.
    pub fn resolve(&self, named: Option<&str>) -> Result<Scope, String> {
        // REQ-PX-236: what a task learns is private to its tenant. The
        // global public scope holds public and synthetic training material
        // only, and no command or tool writes into it.
        if named.is_some_and(modbit_domain::learning::LearningScope::names_global_public) {
            return Err(GLOBAL_PUBLIC_REFUSAL.to_owned());
        }
        let want = match named {
            None => "session",
            Some(n) => Scope::canonical_kind(n).ok_or_else(|| {
                format!(
                    "unknown memory scope `{n}`; use run, session, user, agent_profile, repository, space or organization"
                )
            })?,
        };
        self.scopes
            .iter()
            .find(|s| s.kind() == want)
            .cloned()
            .ok_or_else(|| format!("the memory scope `{want}` is not available to this task"))
    }
}

/// What a caller is told when it names the global public learning scope for
/// memory (REQ-PX-236). The text starts with the refusal's code.
pub const GLOBAL_PUBLIC_REFUSAL: &str = "PRIVATE_TO_GLOBAL_REFUSED: memory is private to its tenant; the global public scope holds public and synthetic training material only and nothing is moved into it";

/// The refusal a scope that did not resolve is answered with: the global
/// public scope by its own code, anything else by the caller's.
#[must_use]
pub fn scope_refusal(code: &str, detail: String) -> (String, String) {
    match detail.strip_prefix("PRIVATE_TO_GLOBAL_REFUSED: ") {
        Some(rest) => ("PRIVATE_TO_GLOBAL_REFUSED".to_owned(), rest.to_owned()),
        None => (code.to_owned(), detail),
    }
}

/// The identity of the repository checked out at `root` (REQ-PX-236): the
/// key of its repository memory scope. For a Git repository it is a digest
/// of the root commits of `HEAD` (`git:<32 hex>`), so every checkout, clone
/// and worktree of one repository is the same repository and a directory
/// that merely sits at the same path is not. A directory with no commit to
/// name it — not a repository, or one with no commit yet — is named by a
/// digest of its canonical path (`path:<32 hex>`). Never a filesystem path.
///
/// A Git identity is remembered for the life of the process (a repository's
/// root commits do not change); a path identity is derived each time, so a
/// directory that becomes a repository gets its Git identity.
#[must_use]
pub fn repository_identity(root: &str) -> String {
    use sha2::{Digest, Sha256};
    static KNOWN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, String>>> =
        std::sync::OnceLock::new();
    let known = KNOWN.get_or_init(Default::default);
    if let Some(id) = known.lock().ok().and_then(|k| k.get(root).cloned()) {
        return id;
    }
    let roots = modbit_git::output(
        std::path::Path::new(root),
        &["rev-list", "--max-parents=0", "HEAD"],
    )
    .ok()
    .filter(|o| o.status.success())
    .map(|o| {
        let mut v: Vec<String> = String::from_utf8_lossy(&o.stdout)
            .lines()
            .map(|l| l.trim().to_owned())
            .filter(|l| !l.is_empty())
            .collect();
        v.sort();
        v
    })
    .filter(|v| !v.is_empty());
    match roots {
        Some(v) => {
            let id = format!("git:{}", &hex::encode(Sha256::digest(v.join("\n")))[..32]);
            if let Ok(mut k) = known.lock() {
                k.insert(root.to_owned(), id.clone());
            }
            id
        }
        None => {
            let canonical = std::path::Path::new(root)
                .canonicalize()
                .map(|p| crate::worktrees::plain_path(&p))
                .unwrap_or_else(|_| root.trim_start_matches(r"\\?\").to_owned());
            format!("path:{}", &hex::encode(Sha256::digest(canonical))[..32])
        }
    }
}

/// Whether a repository scope id is an identity ([`repository_identity`])
/// and not a path written before REQ-PX-236.
fn is_repository_identity(id: &str) -> bool {
    let hex32 = |h: &str| h.len() == 32 && h.bytes().all(|b| b.is_ascii_hexdigit());
    id.strip_prefix("git:").is_some_and(hex32) || id.strip_prefix("path:").is_some_and(hex32)
}

/// Re-key the repository memory written before REQ-PX-236, once: each item
/// of `tenant` whose repository scope is still a filesystem path is moved,
/// by a `MemoryRescoped` event on its own aggregate, to the identity of the
/// repository at that path. The item keeps its id, its content, its status
/// and its history; only its scope changes. A path that is gone is named by
/// its path digest, so the item is kept and no other repository reads it.
/// Returns how many items moved.
pub fn adopt_repository_identities(
    store: &mut EventStore,
    tenant: TenantId,
) -> Result<usize, String> {
    let rows = store.memory_all_for(tenant).map_err(|e| e.to_string())?;
    let mut moved = 0;
    for row in rows {
        let Some(mut item) = item_of(&row) else {
            continue;
        };
        let Scope::Repository { id: old } = &item.scope else {
            continue;
        };
        if is_repository_identity(old) {
            continue;
        }
        let from = item.scope.key();
        item.scope = Scope::Repository {
            id: repository_identity(old),
        };
        let new_row = row_of(&item);
        let ev = memory_event(
            "MemoryRescoped",
            &item.id,
            Some(&new_row),
            json!({"from": from, "scope": item.scope.key(), "cause": "repository-identity"}),
            &Actor::Core("memory-repository-identity".into()),
        );
        store
            .append(AppendRequest {
                tenant_id: tenant,
                session_id: SessionId::from_bytes(MEMORY_LEDGER_SESSION),
                task_id: None,
                run_id: None,
                turn_id: None,
                step_id: None,
                aggregate_type: AggregateType::Memory,
                aggregate_id: memory_aggregate_id(&item.id),
                expected_sequence: None,
                events: vec![ev],
            })
            .map_err(|e| e.to_string())?;
        moved += 1;
    }
    Ok(moved)
}

/// The agent profile of the agent that works a task: the profile named in a
/// subagent's capsule, and `primary` for any other task.
fn agent_profile_of(store: &EventStore, task_id: &TaskId) -> String {
    let events = store
        .read_aggregate(task_id.as_bytes(), 0, 64)
        .unwrap_or_default();
    for e in &events {
        if e.envelope.event_type != "SubagentCapsuleBound" {
            continue;
        }
        let Ok(p) = store.payload(&e.envelope) else {
            continue;
        };
        if let Some(r) = p["capsule_ref"].as_str()
            && let Ok(bytes) = store.objects().get(r)
            && let Ok(c) =
                serde_json::from_slice::<modbit_domain::agent::AgentExecutionCapsule>(&bytes)
            && !c.profile.trim().is_empty()
        {
            return c.profile;
        }
    }
    "primary".to_owned()
}

/// The scope chain of a task, from the Core's records of it: the session's
/// user and space, the task's workspace root and agent profile.
pub async fn chain_of(
    store: &Arc<Mutex<EventStore>>,
    tenant: TenantId,
    task: &Task,
    run: Option<&str>,
) -> ScopeChain {
    let st = store.lock().await;
    chain_in(&st, tenant, task, run)
}

/// [`chain_of`] over a store the caller already holds.
pub fn chain_in(
    store: &EventStore,
    tenant: TenantId,
    task: &Task,
    run: Option<&str>,
) -> ScopeChain {
    let (user, space) = store
        .session(&task.session_id)
        .ok()
        .flatten()
        .map(|s| (s.user_id.to_string(), s.space_id.to_string()))
        .unwrap_or_default();
    ScopeChain::for_task(
        tenant,
        task.session_id,
        run,
        &user,
        task.workspace_root.as_deref(),
        Some(space.as_str()),
        Some(agent_profile_of(store, &task.task_id).as_str()),
    )
}

/// Who acts and on which log: the session and task the events are written
/// under, the tenant, and the actor they are attributed to.
#[derive(Clone, Debug)]
pub struct MemoryCtx {
    /// Tenant.
    pub tenant: TenantId,
    /// The acting session (the log the events go on).
    pub session: SessionId,
    /// The acting task.
    pub task: Option<TaskId>,
    /// The actor the events are attributed to.
    pub actor: Actor,
    /// The one redactor over what this Core holds and every credential
    /// shape (PX-157): a proposal passes it before it is stored.
    pub redactor: modbit_secrets::Redactor,
    /// The scope keys of the acting task's chain. An item is promoted,
    /// edited, shared or forgotten only where it lives in one of them: an id
    /// from outside the chain is an unknown id, whoever holds it.
    pub scopes: Vec<String>,
}

/// The refusal code of a proposal that is wholly a secret (PX-157).
pub const MEMORY_SECRET: &str = "MEMORY_SECRET";

/// A proposal as it may be stored (PX-157): its topic and content through the
/// redactor (values this Core holds and every credential shape). Ordinary
/// text is untouched and keeps its id; a redacted proposal is a different
/// item, content-addressed over what is stored. A proposal that is nothing
/// but a secret is refused with [`MEMORY_SECRET`]; the value is never echoed.
pub fn screen(
    item: MemoryItem,
    redactor: &modbit_secrets::Redactor,
) -> Result<MemoryItem, (String, String)> {
    let topic = redactor.error(&item.topic);
    let content = redactor.error(&item.content);
    if !topic.changed() && !content.changed() {
        return Ok(item);
    }
    let left = content.text.replace(modbit_secrets::REDACTED, "");
    if !left.chars().any(char::is_alphanumeric) {
        return Err((
            MEMORY_SECRET.to_owned(),
            "the proposal is a credential and nothing else; memory holds no secret value (use a credential handle the broker resolves)".to_owned(),
        ));
    }
    let mut out = MemoryItem::propose(
        item.scope.clone(),
        item.record_type,
        topic.text,
        content.text,
        item.source,
        item.author.clone(),
        item.confidence,
        item.created_at_ms,
    );
    // Redaction rewrites the words and nothing else: the item is still
    // its tenant's (REQ-PX-236: the id is re-derived with the tenant over
    // the redacted words), and it keeps what it rests on and is about.
    if let Some(t) = &item.tenant {
        out = out.bound_to(t);
    }
    out.expires_at_ms = item.expires_at_ms;
    out.sensitivity = item.sensitivity;
    out.last_validation_revision = item.last_validation_revision;
    out.epistemic = item.epistemic;
    out.evidence = item.evidence;
    out.subjects = item.subjects;
    Ok(out)
}

/// How often and when an item was put into a prompt (PX-157): one count per
/// turn that injected it, read from its `MemoryUsed` events, so a restart
/// and a replay give the same numbers.
pub fn usage(store: &EventStore, tenant: TenantId, memory_id: &str) -> (u64, i64) {
    let mut events = store
        .read_aggregate_of_types(&memory_aggregate_id(memory_id), &["MemoryUsed"], 0)
        .unwrap_or_default();
    events.retain(|e| e.envelope.tenant_id == tenant);
    let mut turns = std::collections::HashSet::new();
    let mut last = 0;
    for e in &events {
        let p = store.payload(&e.envelope).unwrap_or_default();
        let key = p["turn_id"].as_str().unwrap_or_default().to_owned();
        if turns.insert(key) {
            last = last.max(e.envelope.occurred_at.0);
        }
    }
    (turns.len() as u64, last)
}

/// The `MemoryUsed` events of one prompt: one per injected item, on the
/// item's own aggregate, naming the turn and the pack that carried it.
pub fn used_events(
    injected: &[String],
    turn_id: &str,
    context_pack_id: &str,
    actor: &Actor,
) -> Vec<(AggregateType, [u8; 16], Vec<NewEvent>)> {
    injected
        .iter()
        .map(|id| {
            (
                AggregateType::Memory,
                memory_aggregate_id(id),
                vec![memory_event(
                    "MemoryUsed",
                    id,
                    None,
                    json!({"turn_id": turn_id, "context_pack_id": context_pack_id}),
                    actor,
                )],
            )
        })
        .collect()
}

/// The outcome of a reviewed task, recorded against each curated item its
/// prompts carried (REQ-PX-223): one `MemoryOutcomeRecorded` per item, on
/// the item's own aggregate, whose row carries the moved confidence
/// ([`MemoryItem::with_outcome`]). The caller appends these in the same
/// transaction as the review decision, and `decision` — the task and the
/// ordinal of that decision on it — names the outcome, so one decision is
/// one outcome per item whatever is retried or restarted. An item that was
/// forgotten or superseded since gets none: there is nothing left to
/// offer. What is recorded is that the item was in the prompt of a task a
/// person accepted or sent back, not that it caused either.
pub fn outcome_requests(
    store: &EventStore,
    tenant: TenantId,
    session: SessionId,
    task: TaskId,
    accepted: bool,
) -> Vec<AppendRequest> {
    let used = store
        .read_session_of_types(&session, &["MemoryUsed"], 0)
        .unwrap_or_default();
    let mut ids: Vec<String> = Vec::new();
    for e in &used {
        if e.envelope.task_id != Some(task) || e.envelope.tenant_id != tenant {
            continue;
        }
        if let Some(id) = store
            .payload(&e.envelope)
            .ok()
            .and_then(|p| p["memory_id"].as_str().map(str::to_owned))
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    if ids.is_empty() {
        return Vec::new();
    }
    let ordinal = store
        .read_aggregate_of_types(task.as_bytes(), &["ReviewDecisionRecorded"], 0)
        .map_or(0, |e| e.len())
        + 1;
    let decision = format!("{task}:{ordinal}");
    let actor = Actor::Core("memory-outcome".into());
    let mut reqs = Vec::new();
    for id in ids {
        let Ok(Some(item)) = load(store, tenant, &id) else {
            continue;
        };
        if item.status != Status::Curated {
            continue;
        }
        let next = item.with_outcome(accepted);
        let row = row_of(&next);
        reqs.push(AppendRequest {
            tenant_id: tenant,
            session_id: session,
            task_id: Some(task),
            run_id: None,
            turn_id: None,
            step_id: None,
            aggregate_type: AggregateType::Memory,
            aggregate_id: memory_aggregate_id(&id),
            expected_sequence: None,
            events: vec![memory_event(
                "MemoryOutcomeRecorded",
                &id,
                Some(&row),
                json!({
                    "task_id": task.to_string(),
                    "decision": decision,
                    "outcome": if accepted { "accepted" } else { "returned" },
                    "confidence_before": item.confidence,
                    "confidence_after": next.confidence,
                    "successes": next.outcomes.successes,
                    "failures": next.outcomes.failures,
                }),
                &actor,
            )],
        });
    }
    reqs
}

/// The git HEAD of `root`, if it is a repository with a commit.
pub async fn git_head(root: String) -> Option<String> {
    tokio::task::spawn_blocking(move || {
        let out = modbit_git::output(std::path::Path::new(&root), &["rev-parse", "HEAD"]).ok()?;
        if !out.status.success() {
            return None;
        }
        let rev = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        (!rev.is_empty()).then_some(rev)
    })
    .await
    .ok()
    .flatten()
}

fn label<T: serde::Serialize>(v: T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// Serialize an item to a store row.
fn row_of(item: &MemoryItem) -> MemoryRow {
    MemoryRow {
        id: item.id.clone(),
        scope_key: item.scope.key(),
        record_type: label(item.record_type),
        topic: item.topic.clone(),
        status: label(item.status),
        sensitivity: label(item.sensitivity),
        created_at_ms: item.created_at_ms,
        expires_at_ms: item.expires_at_ms,
        updated_at_ms: Timestamp::now().0,
        doc: serde_json::to_string(item).unwrap_or_default(),
    }
}

/// Parse a store row back into an item (the whole item is the `doc`).
fn item_of(row: &MemoryRow) -> Option<MemoryItem> {
    serde_json::from_str(&row.doc).ok()
}

/// Whether a bound item's subjects still have their digests in
/// `workspace_root` (REQ-PX-223), in the shape the promotion gate reads:
/// `Some(None)` when they hold (or the item has none), the first that
/// changed, or `None` when there is no workspace to compare with.
fn subject_verdict(item: &MemoryItem, workspace_root: Option<&str>) -> Option<Option<String>> {
    if item.subjects.is_empty() {
        return Some(None);
    }
    workspace_root.map(|root| crate::memory_subjects::first_changed(root, &item.subjects))
}

/// The most evidence references one item carries.
const MAX_EVIDENCE: usize = 16;

/// The public view of an item (no internal-only fields beyond what the
/// product shows).
pub fn view(item: &MemoryItem) -> Value {
    let mut v = view_base(item);
    // REQ-PX-223: the kind of claim and the trust tier of every item; what
    // it rests on, what it is about and its outcomes where it has any.
    v["epistemic"] = json!(item.epistemic_status());
    v["trust_tier"] = json!(item.trust_tier());
    if !item.evidence.is_empty() {
        v["evidence"] = json!(item.evidence);
    }
    if !item.subjects.is_empty() {
        v["subjects"] = json!(item.subjects);
    }
    if !item.outcomes.is_empty() {
        v["outcomes"] = json!(item.outcomes);
    }
    v
}

fn view_base(item: &MemoryItem) -> Value {
    json!({
        "id": item.id,
        "scope": item.scope.key(),
        "record_type": item.record_type,
        "topic": item.topic,
        "content": item.content,
        "source": item.source,
        "author": item.author,
        "confidence": item.confidence,
        "created_at_ms": item.created_at_ms,
        "expires_at_ms": item.expires_at_ms,
        "sensitivity": item.sensitivity,
        "status": item.status,
        "supersedes": item.supersedes,
        "conflicts": item.conflicts,
        "last_validation_revision": item.last_validation_revision,
        "validated": item.validated,
    })
}

fn parse_record_type(s: &str) -> Option<RecordType> {
    serde_json::from_value(Value::String(s.to_owned())).ok()
}

fn parse_source(s: &str) -> Option<Source> {
    serde_json::from_value(Value::String(s.to_owned())).ok()
}

/// Memory events as the actor wrote them: the payload names the event, the
/// item, and (for anything that leaves a row in the store) the row it leaves.
fn memory_event(
    kind: &str,
    id: &str,
    row: Option<&MemoryRow>,
    extra: Value,
    actor: &Actor,
) -> NewEvent {
    let mut payload = json!({"event_type": kind, "memory_id": id});
    if let Some(row) = row {
        payload["row"] = serde_json::to_value(row).unwrap_or_default();
    }
    if let (Some(dst), Some(src)) = (payload.as_object_mut(), extra.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    NewEvent::new(kind, payload, actor.clone())
}

fn request(ctx: &MemoryCtx, id: &str, events: Vec<NewEvent>) -> AppendRequest {
    AppendRequest {
        tenant_id: ctx.tenant,
        session_id: ctx.session,
        task_id: ctx.task,
        run_id: None,
        turn_id: None,
        step_id: None,
        aggregate_type: AggregateType::Memory,
        aggregate_id: memory_aggregate_id(id),
        expected_sequence: None,
        events,
    }
}

/// Append the requests, under the command record when a person issued the
/// command: a retry of the same command id replays what the first one
/// appended and writes nothing. Returns the events and whether they were
/// replayed.
fn commit(
    store: &mut EventStore,
    command: Option<CommandRecord>,
    reqs: Vec<AppendRequest>,
) -> Result<(Vec<modbit_event_store::StoredEvent>, bool), String> {
    match command {
        Some(cmd) => match store
            .execute_command_all(cmd, reqs)
            .map_err(|e| e.to_string())?
        {
            CommandOutcome::Applied(e) => Ok((e, false)),
            CommandOutcome::Replayed(e) => Ok((e, true)),
        },
        None => store
            .append_all(reqs, None)
            .map(|e| (e, false))
            .map_err(|e| e.to_string()),
    }
}

/// What an earlier execution of this command appended, when there was one: a
/// retry replays it and appends nothing, whatever state the item is in now.
fn replayed(
    store: &EventStore,
    command: Option<&CommandRecord>,
) -> Result<Option<Vec<modbit_event_store::StoredEvent>>, String> {
    let Some(cmd) = command else {
        return Ok(None);
    };
    match store.prior_command(cmd).map_err(|e| e.to_string())? {
        Some(CommandOutcome::Replayed(events) | CommandOutcome::Applied(events)) => {
            Ok(Some(events))
        }
        None => Ok(None),
    }
}

/// The item `id` names, where it belongs to `tenant` (REQ-PX-236).
fn load(store: &EventStore, tenant: TenantId, id: &str) -> Result<Option<MemoryItem>, String> {
    Ok(store
        .memory_get_for(tenant, id)
        .map_err(|e| e.to_string())?
        .and_then(|r| item_of(&r)))
}

/// The item `id` names where the acting task may change it: its tenant's,
/// and in one of the scopes of its chain. Anything else is no item at all
/// to the caller.
fn load_in(store: &EventStore, ctx: &MemoryCtx, id: &str) -> Result<Option<MemoryItem>, String> {
    Ok(load(store, ctx.tenant, id)?.filter(|item| ctx.scopes.contains(&item.scope.key())))
}

/// The ids an unambiguous prefix of at least eight characters names, among
/// the items in `rows`. `Ok(None)` when none, `Err` when several.
pub fn resolve_prefix(rows: &[MemoryRow], prefix: &str) -> Result<Option<String>, String> {
    if let Some(r) = rows.iter().find(|r| r.id == prefix) {
        return Ok(Some(r.id.clone()));
    }
    if prefix.len() < 8 {
        return Ok(None);
    }
    let hits: Vec<&MemoryRow> = rows.iter().filter(|r| r.id.starts_with(prefix)).collect();
    match hits.len() {
        0 => Ok(None),
        1 => Ok(Some(hits[0].id.clone())),
        _ => Err(format!(
            "`{prefix}` names {} memory items; use more characters",
            hits.len()
        )),
    }
}

/// The filters of [`list_scoped`].
#[derive(Clone, Debug, Default)]
pub struct ListFilter {
    /// Only these statuses (empty = all).
    pub statuses: Vec<String>,
    /// Only these scope kinds (empty = all).
    pub scope_kinds: Vec<String>,
    /// Case-insensitive substring of topic or content.
    pub text: String,
    /// Only this item (an id or an unambiguous prefix).
    pub memory_id: String,
}

/// Every memory item in a scope chain, for inspection: each item's view and
/// the conflict groups among the curated ones (nothing is resolved here).
pub async fn list_scoped(
    store: &Arc<Mutex<EventStore>>,
    chain: &ScopeChain,
    filter: &ListFilter,
) -> Result<(Vec<Value>, Vec<String>, Vec<Vec<String>>), String> {
    let keys = chain.keys();
    let rows = {
        let st = store.lock().await;
        st.memory_in_scopes_for(chain.tenant, &keys)
            .map_err(|e| e.to_string())?
    };
    let only = if filter.memory_id.is_empty() {
        None
    } else {
        Some(resolve_prefix(&rows, &filter.memory_id)?.ok_or_else(|| {
            format!(
                "no memory item `{}` in this task's scopes",
                filter.memory_id
            )
        })?)
    };
    let needle = filter.text.trim().to_lowercase();
    let mut mem = MemoryStore::new();
    let mut views = Vec::new();
    for r in &rows {
        let Some(item) = item_of(r) else { continue };
        mem.upsert(item.clone());
        if only.as_ref().is_some_and(|id| id != &item.id) {
            continue;
        }
        if !filter.statuses.is_empty() && !filter.statuses.iter().any(|s| *s == label(item.status))
        {
            continue;
        }
        if !filter.scope_kinds.is_empty()
            && !filter
                .scope_kinds
                .iter()
                .filter_map(|k| Scope::canonical_kind(k))
                .any(|k| k == item.scope.kind())
        {
            continue;
        }
        if !needle.is_empty()
            && !item.topic.to_lowercase().contains(&needle)
            && !item.content.to_lowercase().contains(&needle)
        {
            continue;
        }
        views.push(view(&item));
    }
    {
        let st = store.lock().await;
        for v in &mut views {
            let (uses, last) = usage(&st, chain.tenant, v["id"].as_str().unwrap_or_default());
            v["uses"] = json!(uses);
            v["last_used_at_ms"] = json!(last);
        }
    }
    let now = Timestamp::now().0;
    Ok((views, keys, mem.conflicts(now)))
}

/// The events of one item, oldest first: `(offset, type, actor, at_ms,
/// session, detail)`.
pub async fn history_of(
    store: &Arc<Mutex<EventStore>>,
    tenant: TenantId,
    memory_id: &str,
) -> Result<Vec<(u64, String, String, i64, String, String)>, String> {
    let st = store.lock().await;
    let mut events = st
        .read_aggregate(&memory_aggregate_id(memory_id), 0, 1000)
        .map_err(|e| e.to_string())?;
    // REQ-PX-236: an item's history is its tenant's.
    events.retain(|e| e.envelope.tenant_id == tenant);
    let mut out = Vec::new();
    for e in &events {
        let p = st.payload(&e.envelope).unwrap_or_default();
        let actor = match &e.envelope.actor {
            Actor::User(u) => format!("user:{u}"),
            Actor::Core(c) => format!("core:{c}"),
            Actor::Agent(a) => format!("agent:{a}"),
            Actor::External(x) => format!("external:{x}"),
        };
        let detail = match e.envelope.event_type.as_str() {
            "MemoryPromoted" => format!("superseded {}", p["superseded"]),
            "MemoryEdited" => format!("now {}", p["new_memory_id"].as_str().unwrap_or_default()),
            "MemorySuperseded" => format!(
                "by {} ({})",
                p["by"].as_str().unwrap_or_default(),
                p["cause"].as_str().unwrap_or_default()
            ),
            "MemoryForgotten" => p["mode"].as_str().unwrap_or_default().to_owned(),
            "MemoryOutcomeRecorded" => format!(
                "{} by task {}: confidence {:.2} -> {:.2}",
                p["outcome"].as_str().unwrap_or_default(),
                p["task_id"].as_str().unwrap_or_default(),
                p["confidence_before"].as_f64().unwrap_or_default(),
                p["confidence_after"].as_f64().unwrap_or_default()
            ),
            "MemoryRebound" => format!("subjects {}", p["subjects"]),
            _ => String::new(),
        };
        out.push((
            e.offset,
            e.envelope.event_type.clone(),
            actor,
            e.envelope.occurred_at.0,
            e.envelope.session_id.to_string(),
            detail,
        ));
    }
    Ok(out)
}

/// What [`propose`] did.
#[derive(Debug)]
pub struct Proposed {
    /// The item's id.
    pub id: String,
    /// Its status after the call.
    pub status: Status,
    /// The scope key.
    pub scope: String,
    /// The same content was already on record; nothing was appended.
    pub existed: bool,
    /// The offset of the last event appended (0 when nothing was).
    pub offset: u64,
    /// The command was a retry that replayed.
    pub replayed: bool,
}

/// Record a proposal. Content-addressed ids make this idempotent by nature:
/// an item already on record (in any state but forgotten) is returned as it
/// stands — a re-proposal never turns a curated item back into a candidate.
/// A repository-scoped proposal binds to the repository's current revision.
pub async fn propose(
    store: &Arc<Mutex<EventStore>>,
    ctx: &MemoryCtx,
    item: MemoryItem,
    command: Option<CommandRecord>,
) -> Result<Proposed, (String, String)> {
    let store_err = |e: String| ("MEMORY_STORE".to_owned(), e);
    if item.topic.trim().is_empty() || item.content.trim().is_empty() {
        return Err(store_err("topic and content required".to_owned()));
    }
    if item.topic.chars().count() > MAX_TOPIC_CHARS || item.content.len() > MAX_CONTENT_BYTES {
        return Err(store_err(format!(
            "a memory item's topic is at most {MAX_TOPIC_CHARS} characters and its content at most {MAX_CONTENT_BYTES} bytes"
        )));
    }
    // REQ-PX-236: the item's id is bound to the tenant, so the same words
    // in a scope key two tenants share are two items.
    let mut item = screen(item.bound_to(&ctx.tenant.to_string()), &ctx.redactor)?;
    item.status = Status::Proposed;
    let mut st = store.lock().await;
    if let Some(events) = replayed(&st, command.as_ref()).map_err(store_err)? {
        let id = events
            .first()
            .and_then(|e| st.payload(&e.envelope).ok())
            .and_then(|p| p["memory_id"].as_str().map(str::to_owned))
            .unwrap_or_else(|| item.id.clone());
        return Ok(Proposed {
            id,
            status: Status::Proposed,
            scope: item.scope.key(),
            existed: false,
            offset: events.last().map_or(0, |e| e.offset),
            replayed: true,
        });
    }
    // The same proposal made twice is one item: by id, and — for an item
    // whose id was derived before ids were bound to a tenant or before its
    // repository was named by identity — by what it says.
    let existing = match load(&st, ctx.tenant, &item.id).map_err(store_err)? {
        Some(e) => Some(e),
        None => st
            .memory_in_scopes_for(ctx.tenant, &[item.scope.key()])
            .map_err(|e| store_err(e.to_string()))?
            .iter()
            .filter_map(item_of)
            .find(|e| {
                matches!(e.status, Status::Proposed | Status::Curated)
                    && e.record_type == item.record_type
                    && e.topic == item.topic
                    && e.content == item.content
            }),
    };
    if let Some(existing) = existing {
        // REQ-PX-223: proposing the same words again with subjects binds
        // the candidate to their content as it is now. Only a candidate:
        // a curated item is re-bound by a person's edit, never by a
        // proposal.
        if existing.status == Status::Proposed
            && !item.subjects.is_empty()
            && existing.subjects != item.subjects
        {
            let mut rebound = existing.clone();
            rebound.subjects = item.subjects.clone();
            for e in &item.evidence {
                if !rebound.evidence.contains(e) {
                    rebound.evidence.push(e.clone());
                }
            }
            rebound.last_validation_revision = item
                .last_validation_revision
                .clone()
                .or(rebound.last_validation_revision);
            let row = row_of(&rebound);
            let ev = memory_event(
                "MemoryRebound",
                &rebound.id,
                Some(&row),
                json!({"subjects": rebound.subjects}),
                &ctx.actor,
            );
            let (events, replayed) =
                commit(&mut st, command, vec![request(ctx, &rebound.id, vec![ev])])
                    .map_err(store_err)?;
            return Ok(Proposed {
                id: rebound.id,
                status: rebound.status,
                scope: rebound.scope.key(),
                existed: true,
                offset: events.last().map_or(0, |e| e.offset),
                replayed,
            });
        }
        return Ok(Proposed {
            id: existing.id,
            status: existing.status,
            scope: existing.scope.key(),
            existed: true,
            offset: 0,
            replayed: false,
        });
    }
    let row = row_of(&item);
    let ev = memory_event(
        "MemoryProposed",
        &item.id,
        Some(&row),
        json!({"scope": item.scope.key(), "source": item.source}),
        &ctx.actor,
    );
    let (events, replayed) =
        commit(&mut st, command, vec![request(ctx, &item.id, vec![ev])]).map_err(store_err)?;
    Ok(Proposed {
        id: item.id.clone(),
        status: Status::Proposed,
        scope: item.scope.key(),
        existed: false,
        offset: events.last().map_or(0, |e| e.offset),
        replayed,
    })
}

/// The outcome of a promotion attempt (a governed step, not a tool).
#[derive(Debug)]
pub enum Promoted {
    /// Promoted to curated; the ids it superseded (now `Superseded`).
    Curated {
        /// Ids it superseded.
        superseded: Vec<String>,
        /// Offset of the last event appended.
        offset: u64,
        /// A retry that replayed.
        replayed: bool,
    },
    /// The proposal is gone.
    Unknown,
    /// Refused with a typed reason.
    Refused(PromotionRefusal),
}

/// Promote a proposed item to curated, applying the promotion gate against
/// the durable store: a `MemoryPromoted` event for the item and a
/// `MemorySuperseded` for each curated item it replaces, in one transaction.
/// `current_repository_revision` comes from the caller's workspace; whether
/// the item's scope may hold sensitive memory is the scope's own policy
/// ([`Scope::permits_sensitive`]). This is the only path that makes durable
/// memory; the tools never call it.
pub async fn promote(
    store: &Arc<Mutex<EventStore>>,
    ctx: &MemoryCtx,
    id: &str,
    current_repository_revision: Option<String>,
    workspace_root: Option<&str>,
    command: Option<CommandRecord>,
) -> Result<Promoted, String> {
    let mut st = store.lock().await;
    if let Some(events) = replayed(&st, command.as_ref())? {
        let superseded = events
            .iter()
            .find(|e| e.envelope.event_type == "MemoryPromoted")
            .and_then(|e| st.payload(&e.envelope).ok())
            .and_then(|p| {
                p["superseded"].as_array().map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect::<Vec<_>>()
                })
            })
            .unwrap_or_default();
        return Ok(Promoted::Curated {
            superseded,
            offset: events.last().map_or(0, |e| e.offset),
            replayed: true,
        });
    }
    let Some(item) = load_in(&st, ctx, id)? else {
        return Ok(Promoted::Unknown);
    };
    let pctx = PromotionContext {
        scope_permits_sensitive: item.scope.permits_sensitive(),
        current_repository_revision,
        now_ms: Timestamp::now().0,
        // REQ-PX-223: a bound item is promoted while its subjects are what
        // they were when it was bound.
        subject_check: subject_verdict(&item, workspace_root),
    };
    if let Err(refusal) = promotion_check(&item, &pctx) {
        return Ok(Promoted::Refused(refusal));
    }
    let rows = st
        .memory_in_scopes_for(ctx.tenant, &[item.scope.key()])
        .map_err(|e| e.to_string())?;
    let mut mem = MemoryStore::new();
    for r in &rows {
        if let Some(it) = item_of(r) {
            mem.upsert(it);
        }
    }
    let superseded = mem.promote(id);
    let mut reqs = Vec::new();
    if let Some(curated) = mem.get(id) {
        let row = row_of(curated);
        reqs.push(request(
            ctx,
            id,
            vec![memory_event(
                "MemoryPromoted",
                id,
                Some(&row),
                json!({"superseded": superseded, "scope": curated.scope.key()}),
                &ctx.actor,
            )],
        ));
    }
    for sid in &superseded {
        if let Some(prior) = mem.get(sid) {
            let row = row_of(prior);
            reqs.push(request(
                ctx,
                sid,
                vec![memory_event(
                    "MemorySuperseded",
                    sid,
                    Some(&row),
                    json!({"by": id, "cause": "promotion"}),
                    &ctx.actor,
                )],
            ));
        }
    }
    let (events, replayed) = commit(&mut st, command, reqs)?;
    // A replay reports what the first execution recorded.
    let superseded = events
        .iter()
        .find(|e| e.envelope.event_type == "MemoryPromoted")
        .and_then(|e| st.payload(&e.envelope).ok())
        .and_then(|p| {
            p["superseded"].as_array().map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect::<Vec<_>>()
            })
        })
        .unwrap_or(superseded);
    Ok(Promoted::Curated {
        superseded,
        offset: events.last().map_or(0, |e| e.offset),
        replayed,
    })
}

/// What [`forget`] did.
#[derive(Debug)]
pub struct Forgotten {
    /// Whether an item was changed.
    pub changed: bool,
    /// The status it was left in (`deleted` means it left the store).
    pub status: String,
    /// A retry that replayed.
    pub replayed: bool,
}

/// Forget an item: delete it (it leaves the store, the next prompt and every
/// projection; the log keeps that it was forgotten and by whom) or supersede
/// it (it stays inspectable, marked, and no query or prompt reads it).
pub async fn forget(
    store: &Arc<Mutex<EventStore>>,
    ctx: &MemoryCtx,
    id: &str,
    supersede: bool,
    command: Option<CommandRecord>,
) -> Result<Forgotten, String> {
    let mut st = store.lock().await;
    if let Some(events) = replayed(&st, command.as_ref())? {
        let mode = events
            .first()
            .and_then(|e| st.payload(&e.envelope).ok())
            .and_then(|p| p["mode"].as_str().map(str::to_owned))
            .unwrap_or_default();
        return Ok(Forgotten {
            changed: true,
            status: if mode == "supersede" {
                "superseded"
            } else {
                "deleted"
            }
            .to_owned(),
            replayed: true,
        });
    }
    let Some(mut item) = load_in(&st, ctx, id)? else {
        return Ok(Forgotten {
            changed: false,
            status: String::new(),
            replayed: false,
        });
    };
    let prior = label(item.status);
    let ev = if supersede {
        item.status = Status::Superseded;
        let row = row_of(&item);
        memory_event(
            "MemoryForgotten",
            id,
            Some(&row),
            json!({"mode": "supersede", "prior_status": prior, "scope": item.scope.key()}),
            &ctx.actor,
        )
    } else {
        memory_event(
            "MemoryForgotten",
            id,
            None,
            json!({"mode": "delete", "removed": true, "prior_status": prior, "scope": item.scope.key()}),
            &ctx.actor,
        )
    };
    let (_events, replayed) = commit(&mut st, command, vec![request(ctx, id, vec![ev])])?;
    Ok(Forgotten {
        changed: true,
        status: if supersede { "superseded" } else { "deleted" }.to_owned(),
        replayed,
    })
}

/// What [`share`] did.
#[derive(Debug)]
pub enum Shared {
    /// The redacted copy is on record in the wider scope (as a proposal; a
    /// shared item becomes curated only through [`promote`], like any other).
    Done {
        /// The new item's id.
        id: String,
        /// The scope key it lives in.
        scope: String,
        /// The same redacted content was already there; nothing was appended.
        existed: bool,
        /// A retry that replayed.
        replayed: bool,
    },
    /// No such item.
    Unknown,
    /// Refused, with a code and a reason.
    Refused {
        /// Code.
        code: String,
        /// Detail.
        detail: String,
    },
}

/// Share a private item into a broader scope (PX-188). An item is private to
/// its author: only that person may share it, never an agent, and only into a
/// scope wider than the item's own. What lands in the wider scope is the
/// redacted copy ([`modbit_memory::redact_personal`], then the secret
/// redactor), a proposal that names its source in the event so the link is
/// kept; the private original is untouched.
pub async fn share(
    store: &Arc<Mutex<EventStore>>,
    ctx: &MemoryCtx,
    id: &str,
    target: Scope,
    command: Option<CommandRecord>,
) -> Result<Shared, String> {
    let refused = |code: &str, detail: &str| {
        Ok(Shared::Refused {
            code: code.to_owned(),
            detail: detail.to_owned(),
        })
    };
    let Actor::User(user) = &ctx.actor else {
        return refused("SHARE_NEEDS_PERSON", "only a person shares private memory");
    };
    let author = format!("user:{user}");
    let mut st = store.lock().await;
    if let Some(events) = replayed(&st, command.as_ref())? {
        let new_id = events
            .first()
            .and_then(|e| st.payload(&e.envelope).ok())
            .and_then(|p| p["memory_id"].as_str().map(str::to_owned))
            .unwrap_or_default();
        return Ok(Shared::Done {
            id: new_id,
            scope: target.key(),
            existed: false,
            replayed: true,
        });
    }
    let Some(item) = load_in(&st, ctx, id)? else {
        return Ok(Shared::Unknown);
    };
    if item.author != author {
        return refused("SHARE_NOT_OWNER", "the item is private to its author");
    }
    if !matches!(item.status, Status::Proposed | Status::Curated) {
        return refused("SHARE_NOT_SHAREABLE", "only a live item can be shared");
    }
    let Some(shared) = item.shared_as(target, &author, Timestamp::now().0) else {
        return refused("SHARE_NOT_WIDER", "a share goes to a broader scope");
    };
    let shared = match screen(shared.bound_to(&ctx.tenant.to_string()), &ctx.redactor) {
        Ok(s) => s,
        Err((code, detail)) => return refused(&code, &detail),
    };
    if load(&st, ctx.tenant, &shared.id)?.is_some() {
        return Ok(Shared::Done {
            id: shared.id.clone(),
            scope: shared.scope.key(),
            existed: true,
            replayed: false,
        });
    }
    let row = row_of(&shared);
    let ev = memory_event(
        "MemoryProposed",
        &shared.id,
        Some(&row),
        json!({"scope": shared.scope.key(), "source": shared.source, "shared_from": id}),
        &ctx.actor,
    );
    let (_events, replayed) = commit(&mut st, command, vec![request(ctx, &shared.id, vec![ev])])?;
    Ok(Shared::Done {
        id: shared.id.clone(),
        scope: shared.scope.key(),
        existed: false,
        replayed,
    })
}

/// What [`edit`] did.
#[derive(Debug)]
pub enum Edited {
    /// The edit landed.
    Done {
        /// The item the edit started from.
        old_id: String,
        /// The item that now holds it (the same id for an in-place edit).
        new_id: String,
        /// Its status.
        status: Status,
        /// Ids the edit retired.
        retired: Vec<String>,
        /// Offset of the last event.
        offset: u64,
        /// A retry that replayed.
        replayed: bool,
    },
    /// No such item.
    Unknown,
    /// Refused, with a code and a reason.
    Refused {
        /// Code.
        code: String,
        /// Detail.
        detail: String,
    },
}

/// Edit an item as a person (the actor must be a user; the item becomes
/// `UserStated` and validated, since a person stated it). A change of topic
/// or content is a new item, content-addressed, that supersedes the edited
/// one in the same transaction; a change of confidence or time to live alone
/// replaces the item in place. A curated item must still pass the promotion
/// rules as edited (revision binding, sensitive scope, not expired); the
/// edited item takes the place of the old one only if it does.
pub async fn edit(
    store: &Arc<Mutex<EventStore>>,
    ctx: &MemoryCtx,
    id: &str,
    change: &MemoryEdit,
    current_repository_revision: Option<String>,
    workspace_root: Option<&str>,
    command: Option<CommandRecord>,
) -> Result<Edited, String> {
    let mut st = store.lock().await;
    if let Some(events) = replayed(&st, command.as_ref())? {
        let edited = events
            .iter()
            .find(|e| e.envelope.event_type == "MemoryEdited")
            .and_then(|e| st.payload(&e.envelope).ok())
            .unwrap_or_default();
        let new_id = edited["new_memory_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let old_id = edited["old_memory_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let status = edited["row"]["status"]
            .as_str()
            .and_then(|s| serde_json::from_value(Value::String(s.to_owned())).ok())
            .unwrap_or(Status::Curated);
        let retired = if new_id == old_id {
            vec![]
        } else {
            vec![old_id.clone()]
        };
        return Ok(Edited::Done {
            old_id,
            new_id,
            status,
            retired,
            offset: events.last().map_or(0, |e| e.offset),
            replayed: true,
        });
    }
    let Some(old) = load_in(&st, ctx, id)? else {
        return Ok(Edited::Unknown);
    };
    let author = match &ctx.actor {
        Actor::User(u) => format!("user:{u}"),
        Actor::Agent(a) => format!("agent:{a}"),
        Actor::Core(c) => format!("core:{c}"),
        Actor::External(x) => format!("external:{x}"),
    };
    let now = Timestamp::now().0;
    let mut next = match old.edited(change, &author, now) {
        // REQ-PX-236: an edit that makes a new item of one written before
        // ids were bound to a tenant binds the new one.
        Ok(n) if n.id != old.id && n.tenant.is_none() => n.bound_to(&ctx.tenant.to_string()),
        Ok(n) => n,
        Err(EditRefusal::NotEditable { status }) => {
            return Ok(Edited::Refused {
                code: "NOT_EDITABLE".into(),
                detail: format!("a {} item cannot be edited", label(status)),
            });
        }
        Err(EditRefusal::Empty) => {
            return Ok(Edited::Refused {
                code: "EMPTY".into(),
                detail: "topic and content must not be empty".into(),
            });
        }
    };
    if next.topic.chars().count() > MAX_TOPIC_CHARS || next.content.len() > MAX_CONTENT_BYTES {
        return Ok(Edited::Refused {
            code: "TOO_LONG".into(),
            detail: format!(
                "a memory item's topic is at most {MAX_TOPIC_CHARS} characters and its content at most {MAX_CONTENT_BYTES} bytes"
            ),
        });
    }
    // A repository-scoped edit is re-bound to the revision it was made at.
    if matches!(next.scope, Scope::Repository { .. })
        && let Some(rev) = &current_repository_revision
        && (next.id != old.id || old.last_validation_revision.is_none())
    {
        next.last_validation_revision = Some(rev.clone());
    }
    // REQ-PX-223: what a person edits is what that person states now, so
    // an edit binds the item's subjects to their content as it is. A
    // subject that is no longer there refuses the edit and names itself.
    if !next.subjects.is_empty()
        && let Some(root) = workspace_root
    {
        let wanted: Vec<(String, Option<String>)> = next
            .subjects
            .iter()
            .map(|s| (s.path.clone(), s.symbol.clone()))
            .collect();
        match crate::memory_subjects::bind(root, &wanted) {
            Ok(bound) => next.subjects = bound,
            Err((code, detail)) => return Ok(Edited::Refused { code, detail }),
        }
    }
    if old.status == Status::Curated {
        let mut as_proposed = next.clone();
        as_proposed.status = Status::Proposed;
        let pctx = PromotionContext {
            scope_permits_sensitive: next.scope.permits_sensitive(),
            current_repository_revision,
            now_ms: now,
            subject_check: subject_verdict(&next, workspace_root),
        };
        if let Err(refusal) = promotion_check(&as_proposed, &pctx) {
            let v = serde_json::to_value(&refusal).unwrap_or_default();
            return Ok(Edited::Refused {
                code: v["code"].as_str().unwrap_or("REFUSED").to_owned(),
                detail: v.to_string(),
            });
        }
    }
    let in_place = next.id == old.id;
    // The edited item must not collide with a different live item already on
    // record under that content (a person made the same statement twice).
    if !in_place
        && let Some(existing) = load(&st, ctx.tenant, &next.id)?
        && matches!(existing.status, Status::Proposed | Status::Curated)
    {
        return Ok(Edited::Refused {
            code: "DUPLICATE".into(),
            detail: format!(
                "an item with this topic and content already exists ({})",
                existing.id
            ),
        });
    }
    let mut reqs = Vec::new();
    let mut retired = Vec::new();
    let new_row = row_of(&next);
    reqs.push(request(
        ctx,
        &next.id,
        vec![memory_event(
            "MemoryEdited",
            &next.id,
            Some(&new_row),
            json!({
                "old_memory_id": old.id,
                "new_memory_id": next.id,
                "in_place": in_place,
                "scope": next.scope.key(),
            }),
            &ctx.actor,
        )],
    ));
    if !in_place {
        retired.push(old.id.clone());
        let mut gone = old.clone();
        if old.status == Status::Curated {
            // The superseded item stays on record, marked.
            gone.status = Status::Superseded;
            let row = row_of(&gone);
            reqs.push(request(
                ctx,
                &old.id,
                vec![memory_event(
                    "MemorySuperseded",
                    &old.id,
                    Some(&row),
                    json!({"by": next.id, "cause": "edit"}),
                    &ctx.actor,
                )],
            ));
        } else {
            // A proposal that was edited is replaced, not kept.
            reqs.push(request(
                ctx,
                &old.id,
                vec![memory_event(
                    "MemoryForgotten",
                    &old.id,
                    None,
                    json!({"mode": "delete", "removed": true, "prior_status": "proposed", "replaced_by": next.id}),
                    &ctx.actor,
                )],
            ));
        }
    }
    let (events, replayed) = commit(&mut st, command, reqs)?;
    Ok(Edited::Done {
        old_id: old.id,
        new_id: next.id,
        status: next.status,
        retired,
        offset: events.last().map_or(0, |e| e.offset),
        replayed,
    })
}

/// What was chosen for a task's prompt, and what the Inspector shows of it.
#[derive(Debug, Default)]
pub struct PromptMemory {
    /// The fragments for the prompt compiler, best first.
    pub fragments: Vec<MemoryFragment>,
    /// The pack the fragments came from.
    pub pack: Option<MemoryPack>,
    /// In scope, but left out, with the reason.
    pub excluded: Vec<(String, String)>,
    /// The ranking that ordered the selection (PX-186).
    pub ranking: Ranking,
}

impl PromptMemory {
    /// The record kept with the turn's ContextCompile step and read by the
    /// Inspector (no memory text: the ids and provenance, never the content).
    #[must_use]
    pub fn record(&self) -> Value {
        let Some(pack) = &self.pack else {
            return json!({
                "pack_id": "",
                "entries": [],
                "ranking": self.ranking.record(),
                "excluded": self.excluded.iter().map(|(id, why)| json!({"memory_id": id, "reason": why})).collect::<Vec<_>>(),
            });
        };
        json!({
            "pack_id": pack.pack_id,
            "token_budget": pack.token_budget,
            "token_used": pack.token_used,
            "omitted_count": pack.omitted_count,
            "compiler_version": pack.compiler_version,
            "ranking": self.ranking.record(),
            "entries": pack.entries.iter().map(|e| json!({
                "memory_id": e.memory_id,
                "scope": e.provenance.scope,
                "record_type": e.record_type,
                "topic": e.topic,
                "source": e.provenance.source,
                "author": e.provenance.author,
                "confidence": e.provenance.confidence,
                "validated": e.provenance.validated,
                "token_cost": e.token_cost,
                "reasons": e.reasons,
                "conflicts_with": e.conflicts_with,
                "clipped": e.clipped,
                "created_at_ms": e.provenance.created_at_ms,
                "expires_at_ms": e.provenance.expires_at_ms,
                "last_validation_revision": e.provenance.last_validation_revision,
                "epistemic": e.provenance.epistemic,
                "trust_tier": e.provenance.trust_tier,
                "subjects": e.provenance.subjects,
                "evidence": e.provenance.evidence,
            })).collect::<Vec<_>>(),
            "excluded": self.excluded.iter().map(|(id, why)| json!({"memory_id": id, "reason": why})).collect::<Vec<_>>(),
        })
    }
}

/// Choose the memory that goes into a task's prompt: the curated items of the
/// task's scope chain, by scope and relevance to the goal
/// ([`MemoryStore::select`]), scanned like any other untrusted text (an item
/// shaped like an instruction to the agent is left out and says why, never
/// injected), and packed under the segment's token budget by the Context Pack
/// compiler. Nothing here is authority: the result is prompt text. The
/// candidates are ordered by `ranking` (PX-186), which the record names.
pub async fn select_for_prompt(
    store: &Arc<Mutex<EventStore>>,
    chain: &ScopeChain,
    goal: &str,
    workspace_root: Option<&str>,
    ranking: Ranking,
    harness: &ContextParameters,
) -> PromptMemory {
    let keys = chain.keys();
    let rows = {
        let st = store.lock().await;
        st.memory_in_scopes_for(chain.tenant, &keys)
            .unwrap_or_default()
    };
    let mut mem = MemoryStore::new();
    let mut needs_revision = false;
    for r in &rows {
        if let Some(item) = item_of(r) {
            needs_revision |= item.status == Status::Curated
                && item.subjects.is_empty()
                && matches!(item.scope, Scope::Repository { .. })
                && (item.record_type == RecordType::Fact || item.source == Source::RepositoryScan);
            mem.upsert(item);
        }
    }
    if mem.all().next().is_none() {
        return PromptMemory {
            ranking,
            ..PromptMemory::default()
        };
    }
    let revision = match (needs_revision, workspace_root) {
        (true, Some(root)) => git_head(root.to_owned()).await,
        _ => None,
    };
    let now = Timestamp::now().0;
    // REQ-PX-223: an item bound to subjects is offered while their content
    // in this task's workspace still has the digests it was bound at.
    let subject_check = crate::memory_subjects::check(workspace_root, mem.all()).await;
    let selection: Selection<'_> = mem.select(&SelectionInput {
        scope_keys: &keys,
        goal,
        hints: &[],
        now_ms: now,
        current_revision: revision.as_deref(),
        ranking,
        subject_check: subject_check.as_ref(),
    });
    let mut excluded: Vec<(String, String)> = selection
        .excluded
        .iter()
        .map(|e| (e.id.clone(), e.reason.clone()))
        .collect();
    let mut candidates: Vec<MemoryCandidate> = Vec::new();
    for s in &selection.selected {
        let item = s.item;
        // Untrusted-origin text: the same scan every tool result gets.
        let findings =
            modbit_browser::injection::scan_all([item.topic.as_str(), item.content.as_str()]);
        if let Some(f) = findings.first() {
            excluded.push((item.id.clone(), format!("injection_suspected:{}", f.shape)));
            continue;
        }
        candidates.push(MemoryCandidate {
            memory_id: item.id.clone(),
            scope: item.scope.key(),
            scope_kind: item.scope.kind().to_owned(),
            record_type: label(item.record_type),
            topic: item.topic.clone(),
            content: item.content.clone(),
            source: label(item.source),
            author: item.author.clone(),
            confidence: item.confidence,
            created_at_ms: item.created_at_ms,
            expires_at_ms: item.expires_at_ms,
            validated: item.validated,
            last_validation_revision: item.last_validation_revision.clone(),
            epistemic: item.epistemic_status().label().to_owned(),
            trust_tier: item.trust_tier().label().to_owned(),
            subjects: item.subjects.iter().map(Subject::label).collect(),
            evidence: item.evidence.clone(),
            score: s.score,
            reasons: s.reasons.clone(),
            conflicts_with: s.conflicts_with.clone(),
        });
    }
    let pack = pack_memory_within(
        &candidates,
        modbit_context::memory::MemoryLimits {
            budget_tokens: harness.memory_budget_tokens,
            max_entries: harness.memory_max_entries as usize,
            max_entry_tokens: harness.memory_max_entry_tokens,
        },
    );
    let fragments = pack
        .entries
        .iter()
        .map(|e| MemoryFragment {
            memory_id: e.memory_id.clone(),
            scope: e.provenance.scope.clone(),
            record_type: e.record_type.clone(),
            topic: e.topic.clone(),
            source: e.provenance.source.clone(),
            author: e.provenance.author.clone(),
            confidence: e.provenance.confidence,
            validated: e.provenance.validated,
            created_at_ms: e.provenance.created_at_ms,
            expires_at_ms: e.provenance.expires_at_ms,
            text: e.text.clone(),
            conflicts_with: e.conflicts_with.clone(),
            epistemic: e.provenance.epistemic.clone(),
        })
        .collect();
    excluded.sort();
    PromptMemory {
        fragments,
        pack: Some(pack),
        excluded,
        ranking,
    }
}

/// The memory port bound to one task's invocation.
pub struct CoreMemory {
    store: Arc<Mutex<EventStore>>,
    chain: ScopeChain,
    ctx: MemoryCtx,
    workspace_root: Option<String>,
}

impl CoreMemory {
    /// A port for a task, over the Core's store and the task's scope chain.
    /// `workspace_root` lets a repository-scoped proposal bind to the
    /// repository's current revision at propose time (docs/19: repository
    /// facts bind to a revision and can stale).
    #[must_use]
    pub fn new(
        store: Arc<Mutex<EventStore>>,
        chain: ScopeChain,
        ctx: MemoryCtx,
        workspace_root: Option<String>,
    ) -> Self {
        CoreMemory {
            store,
            chain,
            ctx,
            workspace_root,
        }
    }

    fn author(&self) -> String {
        match &self.ctx.actor {
            Actor::User(u) => format!("user:{u}"),
            Actor::Agent(a) => format!("agent:{a}"),
            Actor::Core(c) => format!("core:{c}"),
            Actor::External(x) => format!("external:{x}"),
        }
    }
}

impl modbit_tools::pipeline::MemoryPort for CoreMemory {
    fn query<'a>(&'a self, args: &'a Value) -> BoxFuture<'a, Result<Value, (String, String)>> {
        Box::pin(async move {
            let keys = self.chain.keys();
            let rows = {
                let st = self.store.lock().await;
                st.memory_in_scopes_for(self.chain.tenant, &keys)
                    .map_err(|e| ("MEMORY_STORE".to_owned(), e.to_string()))?
            };
            let mut store = MemoryStore::new();
            for r in &rows {
                if let Some(item) = item_of(r) {
                    store.upsert(item);
                }
            }
            let now = Timestamp::now().0;
            let want_type = args
                .get("record_type")
                .and_then(Value::as_str)
                .and_then(parse_record_type);
            let want_topic = args
                .get("topic")
                .and_then(Value::as_str)
                .map(|t| t.trim().to_lowercase());
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|t| !t.is_empty());
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(50)
                .clamp(1, 200) as usize;
            // With `text`, the items that share words with it, best first;
            // without, every curated item in scope, newest first.
            // REQ-PX-223: an item bound to subjects is returned while
            // their content in this workspace has the digests it was bound
            // at; one that changed is named in `stale`, never returned.
            let subject_check =
                crate::memory_subjects::check(self.workspace_root.as_deref(), store.all()).await;
            let stale_reason = |i: &MemoryItem| -> Option<String> {
                if i.subjects.is_empty() {
                    return None;
                }
                match subject_check.as_ref().and_then(|c| c.get(&i.id)) {
                    Some(None) => None,
                    Some(Some(which)) => Some(format!("subject_changed:{which}")),
                    None => Some("subject_unchecked".to_owned()),
                }
            };
            // `path`: only the items bound to a subject in that file.
            let about: Option<Vec<String>> = match args.get("path").and_then(Value::as_str) {
                Some(p) => {
                    let path = p.trim().trim_start_matches("./").replace('\\', "/");
                    let st = self.store.lock().await;
                    Some(
                        st.memory_about_path(self.chain.tenant, &path)
                            .map_err(|e| ("MEMORY_STORE".to_owned(), e.to_string()))?,
                    )
                }
                None => None,
            };
            let relevant: Option<Vec<String>> = text.map(|t| {
                store
                    .select(&SelectionInput {
                        scope_keys: &keys,
                        goal: t,
                        hints: &[],
                        now_ms: now,
                        current_revision: None,
                        ranking: configured_ranking(
                            &modbit_skills::harness::Harness::built_in().base().context,
                        ),
                        subject_check: subject_check.as_ref(),
                    })
                    .selected
                    .iter()
                    .filter(|s| s.reasons.iter().any(|r| r.starts_with("relevant")))
                    .map(|s| s.item.id.clone())
                    .collect()
            });
            let mut items: Vec<&MemoryItem> = store
                .query(&keys, now)
                .into_iter()
                .filter(|i| want_type.is_none_or(|t| i.record_type == t))
                .filter(|i| {
                    want_topic
                        .as_ref()
                        .is_none_or(|t| i.topic.trim().to_lowercase() == *t)
                })
                .collect();
            if let Some(ids) = &about {
                items.retain(|i| ids.contains(&i.id));
            }
            let stale: Vec<Value> = items
                .iter()
                .filter_map(|i| {
                    stale_reason(i).map(|why| json!({"id": i.id, "topic": i.topic, "reason": why}))
                })
                .collect();
            items.retain(|i| stale_reason(i).is_none());
            if let Some(order) = &relevant {
                items.retain(|i| order.contains(&i.id));
                items.sort_by_key(|i| order.iter().position(|id| id == &i.id));
            }
            let items: Vec<Value> = items.into_iter().take(limit).map(view).collect();
            let mut out = json!({
                "items": items,
                "scopes": keys,
                "conflicts": store.conflicts(now),
            });
            if !stale.is_empty() {
                out["stale"] = json!(stale);
            }
            Ok(out)
        })
    }

    fn propose<'a>(&'a self, args: &'a Value) -> BoxFuture<'a, Result<Value, (String, String)>> {
        Box::pin(async move {
            let bad = |m: &str| Err(("BAD_ARGUMENT".to_owned(), m.to_owned()));
            let Some(record_type) = args
                .get("record_type")
                .and_then(Value::as_str)
                .and_then(parse_record_type)
            else {
                return bad("record_type required");
            };
            let topic = args
                .get("topic")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned();
            let content = args
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if topic.is_empty() || content.trim().is_empty() {
                return bad("topic and content required");
            }
            let source = args
                .get("source")
                .and_then(Value::as_str)
                .and_then(parse_source)
                .unwrap_or(Source::AgentObserved);
            let confidence = args
                .get("confidence")
                .and_then(Value::as_f64)
                .unwrap_or(0.5) as f32;
            let scope = self
                .chain
                .resolve(args.get("scope").and_then(Value::as_str))
                .map_err(|e| scope_refusal("BAD_ARGUMENT", e))?;
            let now = Timestamp::now().0;
            let mut item = MemoryItem::propose(
                scope,
                record_type,
                topic,
                content,
                source,
                self.author(),
                confidence,
                now,
            );
            if let Some(ttl) = args.get("ttl_ms").and_then(Value::as_i64) {
                item.expires_at_ms = Some(now.saturating_add(ttl));
            }
            if args.get("sensitivity").and_then(Value::as_str) == Some("sensitive") {
                item.sensitivity = Sensitivity::Sensitive;
            }
            // A repository-scoped proposal binds to the repository's current
            // revision at propose time, so a later promotion can tell it is
            // still current (docs/19: repository facts stale as the tree
            // moves on).
            if matches!(item.scope, Scope::Repository { .. })
                && let Some(root) = &self.workspace_root
            {
                item.last_validation_revision = git_head(root.clone()).await;
            }
            // REQ-PX-223: the kind of claim, as stated or as the source
            // implies; what it rests on; and what it is about.
            if let Some(e) = args.get("epistemic").and_then(Value::as_str) {
                let Some(status) = modbit_memory::EpistemicStatus::parse(e) else {
                    return bad("epistemic is one of observed, derived, predicted");
                };
                item.epistemic = Some(status);
            } else {
                item.epistemic = Some(item.epistemic_status());
            }
            let mut evidence: Vec<String> = Vec::new();
            for e in args
                .get("evidence")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let Some(r) = e
                    .as_str()
                    .filter(|r| modbit_domain::knowledge::is_evidence_reference(r))
                else {
                    return Err((
                        "BAD_EVIDENCE".to_owned(),
                        format!(
                            "an evidence reference is `<kind>:<value>` with a kind of {}: {e}",
                            modbit_domain::knowledge::EVIDENCE_KINDS.join(", ")
                        ),
                    ));
                };
                if !evidence.iter().any(|x| x == r) {
                    evidence.push(r.to_owned());
                }
            }
            // The Core's own reference: the task that recorded it. A model
            // cannot leave it out or name another task.
            evidence.retain(|r| !r.starts_with("task:"));
            if let Some(task) = self.ctx.task {
                evidence.insert(0, format!("task:{task}"));
            }
            if evidence.len() > MAX_EVIDENCE {
                return bad("an item carries at most 16 evidence references");
            }
            item.evidence = evidence;
            let wanted: Vec<(String, Option<String>)> = args
                .get("subjects")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|s| {
                    Some((
                        s.get("path")?.as_str()?.to_owned(),
                        s.get("symbol").and_then(Value::as_str).map(str::to_owned),
                    ))
                })
                .collect();
            if !wanted.is_empty() {
                // A subject is a path of a repository: the item is that
                // repository's, and the Core computes every digest.
                if !matches!(item.scope, Scope::Repository { .. }) {
                    return Err((
                        "SUBJECT_REFUSED".to_owned(),
                        "an item bound to subjects is in the `repository` scope".to_owned(),
                    ));
                }
                let Some(root) = self.workspace_root.clone() else {
                    return Err((
                        "SUBJECT_REFUSED".to_owned(),
                        "this task has no workspace to bind a subject in".to_owned(),
                    ));
                };
                item.subjects = tokio::task::spawn_blocking(move || {
                    crate::memory_subjects::bind(&root, &wanted)
                })
                .await
                .map_err(|e| ("MEMORY_STORE".to_owned(), e.to_string()))??;
            }
            let bound: Vec<String> = item.subjects.iter().map(Subject::label).collect();
            let epistemic = item.epistemic_status();
            // A proposal is a candidate on the log (status `Proposed`); it is
            // never promoted here.
            let done = propose(&self.store, &self.ctx, item, None).await?;
            Ok(json!({
                "id": done.id,
                "status": label(done.status),
                "scope": done.scope,
                "existed": done.existed,
                "epistemic": epistemic,
                "subjects": bound,
                "promotion": "separate",
                "note": if done.existed {
                    "this exact item is already on record; nothing changed"
                } else {
                    "recorded as a candidate; promotion to curated memory is a separate governed step (a person or policy)."
                },
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scope_chain_is_narrowest_first_includes_agent_and_space_and_refuses_what_it_lacks() {
        let chain = ScopeChain::for_task(
            TenantId::new(),
            SessionId::new(),
            Some("run1"),
            "user1",
            Some("/repo"),
            Some("space1"),
            Some("primary"),
        );
        let keys = chain.keys();
        assert!(keys[0].starts_with("run:"));
        let kinds: Vec<&str> = chain.scopes.iter().map(Scope::kind).collect();
        assert_eq!(
            kinds,
            [
                "run",
                "session",
                "user",
                "agent_profile",
                "repository",
                "space",
                "organization"
            ]
        );
        assert!(
            keys.iter()
                .any(|k| *k == format!("repository:{}", repository_identity("/repo")))
        );
        assert!(keys.iter().any(|k| k == "agent_profile:primary"));
        assert!(keys.iter().any(|k| k == "space:space1"));
        assert!(keys.last().unwrap().starts_with("organization:"));
        // A named scope resolves to this task's scope of that kind.
        assert_eq!(
            chain.resolve(Some("repository")).unwrap().key(),
            format!("repository:{}", repository_identity("/repo"))
        );
        // The repository is named by an identity, never by its path, and
        // the global public scope is refused by name.
        assert!(repository_identity("/repo").starts_with("path:"));
        assert!(is_repository_identity(&repository_identity("/repo")));
        assert!(!is_repository_identity("/repo") && !is_repository_identity("C:\\repo"));
        for name in ["global_public", "GLOBAL-PUBLIC", "public", "global"] {
            assert_eq!(
                scope_refusal("BAD_PAYLOAD", chain.resolve(Some(name)).unwrap_err()).0,
                "PRIVATE_TO_GLOBAL_REFUSED",
                "{name}"
            );
        }
        assert!(chain.scopes.iter().all(|s| s.learning_scope().is_private()));
        assert_eq!(
            chain.resolve(Some("agent")).unwrap().key(),
            "agent_profile:primary"
        );
        assert_eq!(chain.resolve(Some("space")).unwrap().key(), "space:space1");
        assert!(
            chain
                .resolve(Some("user"))
                .unwrap()
                .key()
                .starts_with("user:")
        );
        assert!(chain.resolve(None).unwrap().key().starts_with("session:"));
        // A name that is no scope is refused, not turned into the session.
        assert!(
            chain
                .resolve(Some("galaxy"))
                .unwrap_err()
                .contains("unknown memory scope")
        );
        // A task with no repository, run, space or agent profile still has a
        // chain (session, user, org), and asking for a scope it lacks is an
        // error rather than a quiet fallback to the session.
        let bare = ScopeChain::for_task(
            TenantId::new(),
            SessionId::new(),
            None,
            "",
            None,
            None,
            None,
        );
        assert!(
            bare.scopes
                .iter()
                .all(|s| !matches!(s, Scope::Repository { .. } | Scope::Space { .. }))
        );
        assert!(
            bare.resolve(Some("repository"))
                .unwrap_err()
                .contains("not available")
        );
        assert!(bare.resolve(Some("space")).is_err());
    }

    #[test]
    fn row_round_trips_through_item() {
        let item = MemoryItem::propose(
            Scope::User { id: "u".into() },
            RecordType::Decision,
            "topic",
            "content",
            Source::UserStated,
            "user:u",
            0.9,
            1234,
        );
        let row = row_of(&item);
        assert_eq!(row.status, "proposed");
        assert_eq!(row.scope_key, "user:u");
        assert_eq!(row.record_type, "decision");
        assert_eq!(item_of(&row).unwrap(), item);
    }

    #[test]
    fn an_id_prefix_resolves_only_when_it_is_unambiguous() {
        let row = |id: &str| MemoryRow {
            id: id.to_owned(),
            scope_key: "user:u".into(),
            record_type: "fact".into(),
            topic: "t".into(),
            status: "curated".into(),
            sensitivity: "normal".into(),
            created_at_ms: 1,
            expires_at_ms: None,
            updated_at_ms: 1,
            doc: String::new(),
        };
        let rows = vec![row("abcdef0123"), row("abcdef9999"), row("ffff000011")];
        assert_eq!(
            resolve_prefix(&rows, "ffff0000").unwrap().as_deref(),
            Some("ffff000011")
        );
        assert!(
            resolve_prefix(&rows, "abcdef").unwrap().is_none(),
            "too short"
        );
        assert!(resolve_prefix(&rows, "abcdef01").unwrap().is_some());
        assert!(resolve_prefix(&rows, "abcdef9").unwrap().is_none());
        let both = vec![row("abcdef0123"), row("abcdef0199")];
        assert!(resolve_prefix(&both, "abcdef01").is_err());
        assert_eq!(
            resolve_prefix(&both, "abcdef0123").unwrap().as_deref(),
            Some("abcdef0123")
        );
    }

    fn ctx_for(actor: Actor, session: SessionId, tenant: TenantId, scopes: &[Scope]) -> MemoryCtx {
        MemoryCtx {
            tenant,
            session,
            task: None,
            actor,
            redactor: modbit_secrets::Redactor::new(Vec::<String>::new()),
            scopes: scopes.iter().map(Scope::key).collect(),
        }
    }

    /// REQ-PX-236 / REQ-PX-223: redaction rewrites the words of a proposal
    /// and nothing else. The redacted item is still bound to its tenant —
    /// two tenants that propose the same secret-bearing words hold two
    /// items — and it keeps what it rests on and what it is about.
    #[tokio::test]
    async fn a_redacted_proposal_keeps_its_tenant_and_its_knowledge_fields() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Mutex::new(EventStore::open(dir.path()).unwrap()));
        let (a, b) = (TenantId::new(), TenantId::new());
        let scope = Scope::AgentProfile {
            id: "builder".into(),
        };
        let held = "hunter2-hunter2-hunter2";
        let item = || {
            let mut it = MemoryItem::propose(
                scope.clone(),
                RecordType::Fact,
                "deploy",
                format!("the deploy step exports TOKEN={held} before it runs"),
                Source::AgentObserved,
                "agent:a1",
                0.5,
                1,
            );
            it.epistemic = Some(modbit_memory::EpistemicStatus::Predicted);
            it.evidence = vec!["test:deploy_step".into()];
            it.subjects = vec![Subject {
                path: "deploy.sh".into(),
                symbol: None,
                digest: "d".repeat(64),
            }];
            it
        };
        let mut ids = Vec::new();
        for tenant in [a, b] {
            let mut ctx = ctx_for(
                Actor::Agent("a1".into()),
                SessionId::new(),
                tenant,
                std::slice::from_ref(&scope),
            );
            ctx.redactor = modbit_secrets::Redactor::new(vec![held.to_owned()]);
            let done = propose(&store, &ctx, item(), None).await.unwrap();
            assert!(!done.existed, "tenant {tenant} was told the item exists");
            ids.push(done.id);
        }
        assert_ne!(ids[0], ids[1], "two tenants share one redacted item");
        let st = store.lock().await;
        for (tenant, id) in [(a, &ids[0]), (b, &ids[1])] {
            let got = load(&st, tenant, id).unwrap().expect("the tenant's item");
            assert!(!got.content.contains(held));
            assert_eq!(got.tenant.as_deref(), Some(tenant.to_string().as_str()));
            assert_eq!(
                got.epistemic,
                Some(modbit_memory::EpistemicStatus::Predicted)
            );
            assert_eq!(got.evidence, vec!["test:deploy_step".to_owned()]);
            assert_eq!(got.subjects.len(), 1);
        }
    }

    /// REQ-PX-223: a decision on a task is an outcome for the curated items
    /// that task's prompts carried, and for no other task's or tenant's.
    #[tokio::test]
    async fn an_outcome_goes_to_the_items_the_decided_task_carried_and_no_others() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Mutex::new(EventStore::open(dir.path()).unwrap()));
        let (tenant, session) = (TenantId::new(), SessionId::new());
        let user = modbit_domain::UserId::new();
        let scope = Scope::User {
            id: user.to_string(),
        };
        let ctx = ctx_for(
            Actor::User(user),
            session,
            tenant,
            std::slice::from_ref(&scope),
        );
        let mut ids = Vec::new();
        for (topic, promote_it) in [("one", true), ("two", true), ("three", false)] {
            let item = MemoryItem::propose(
                scope.clone(),
                RecordType::Convention,
                topic,
                format!("convention {topic}"),
                Source::UserStated,
                format!("user:{user}"),
                0.5,
                1,
            );
            let id = propose(&store, &ctx, item, None).await.unwrap().id;
            if promote_it {
                promote(&store, &ctx, &id, None, None, None).await.unwrap();
            }
            ids.push(id);
        }
        let (mine, other) = (TaskId::new(), TaskId::new());
        let actor = Actor::Core("test".into());
        {
            let mut st = store.lock().await;
            // `mine` carried the first item (twice) and the proposal;
            // `other` carried the second.
            for (task, carried) in [
                (mine, vec![ids[0].clone(), ids[2].clone()]),
                (mine, vec![ids[0].clone()]),
                (other, vec![ids[1].clone()]),
            ] {
                for (aggregate_type, aggregate_id, events) in
                    used_events(&carried, "turn", "pack", &actor)
                {
                    st.append(AppendRequest {
                        tenant_id: tenant,
                        session_id: session,
                        task_id: Some(task),
                        run_id: None,
                        turn_id: None,
                        step_id: None,
                        aggregate_type,
                        aggregate_id,
                        expected_sequence: None,
                        events,
                    })
                    .unwrap();
                }
            }
            let reqs = outcome_requests(&st, tenant, session, mine, true);
            assert_eq!(reqs.len(), 1, "one curated item was carried by this task");
            assert_eq!(reqs[0].aggregate_id, memory_aggregate_id(&ids[0]));
            st.append_all(reqs, None).unwrap();
            let conf = |id: &str| load(&st, tenant, id).unwrap().unwrap().confidence;
            assert!((conf(&ids[0]) - 0.6).abs() < 1e-6);
            assert!((conf(&ids[1]) - 0.5).abs() < 1e-6, "another task's item");
            assert!(
                (conf(&ids[2]) - 0.5).abs() < 1e-6,
                "a proposal has no outcome"
            );
            // Another tenant deciding the same task id moves nothing.
            assert!(outcome_requests(&st, TenantId::new(), session, mine, false).is_empty());
            // A task that carried nothing has no outcome to record.
            assert!(outcome_requests(&st, tenant, session, TaskId::new(), true).is_empty());
        }
    }

    #[tokio::test]
    async fn sharing_stores_the_redacted_form_privacy_holds_and_a_delete_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (tenant, session) = (TenantId::new(), SessionId::new());
        let jane = modbit_domain::UserId::new();
        let sam = modbit_domain::UserId::new();
        let store = Arc::new(Mutex::new(EventStore::open(dir.path()).unwrap()));
        let janes = [Scope::User {
            id: jane.to_string(),
        }];
        let jane_ctx = ctx_for(Actor::User(jane), session, tenant, &janes);
        let private = MemoryItem::propose(
            Scope::User {
                id: jane.to_string(),
            },
            RecordType::UserPreference,
            "release contact",
            "Ping jane@example.com or +1 415 555 0132 for releases; checkout is /Users/jane/app",
            Source::UserStated,
            format!("user:{jane}"),
            0.9,
            1,
        );
        let pid = propose(&store, &jane_ctx, private, None).await.unwrap().id;

        // Only the author shares; an agent and another person are refused.
        let space = Scope::Space { id: "team".into() };
        for who in [Actor::User(sam), Actor::Agent("a1".into())] {
            let c = ctx_for(who, session, tenant, &janes);
            let r = share(&store, &c, &pid, space.clone(), None).await.unwrap();
            assert!(matches!(r, Shared::Refused { .. }), "{r:?}");
        }
        // A share only widens.
        let r = share(&store, &jane_ctx, &pid, Scope::Run { id: "r".into() }, None)
            .await
            .unwrap();
        assert!(matches!(r, Shared::Refused { ref code, .. } if code == "SHARE_NOT_WIDER"));

        let Shared::Done {
            id: shared_id,
            existed,
            ..
        } = share(&store, &jane_ctx, &pid, space.clone(), None)
            .await
            .unwrap()
        else {
            panic!("share refused");
        };
        assert!(!existed);
        {
            let st = store.lock().await;
            let rows = st.memory_in_scopes(&[space.key()]).unwrap();
            assert_eq!(rows.len(), 1);
            let it = item_of(&rows[0]).unwrap();
            for gone in ["jane", "example.com", "555 0132"] {
                assert!(!it.content.contains(gone), "{gone} stored: {}", it.content);
            }
            assert!(it.content.contains("/Users/[personal]/app"));
            // Another person's private view never holds Jane's private item.
            let theirs = st
                .memory_in_scopes(&[Scope::User {
                    id: sam.to_string(),
                }
                .key()])
                .unwrap();
            assert!(theirs.is_empty());
        }
        // The same share again is the same item.
        let Shared::Done { existed, .. } = share(&store, &jane_ctx, &pid, space.clone(), None)
            .await
            .unwrap()
        else {
            panic!("share refused");
        };
        assert!(existed);

        // Delete the private original: gone from the store, the shared copy
        // (a separate, redacted item) stays until its own delete.
        let f = forget(&store, &jane_ctx, &pid, false, None).await.unwrap();
        assert_eq!(f.status, "deleted");
        drop(store);
        // A restart keeps all of it.
        let st = EventStore::open(dir.path()).unwrap();
        assert!(st.memory_get(&pid).unwrap().is_none());
        assert!(st.memory_get(&shared_id).unwrap().is_some());
    }

    /// PX-186: the prompt's memory record names the ranking that ordered it
    /// and its weights; a ranking selects the same items from the same
    /// store every time, and a sensitive item is never offered.
    #[tokio::test]
    async fn the_prompt_memory_record_names_its_ranking_and_never_offers_a_sensitive_item() {
        let dir = tempfile::tempdir().unwrap();
        let (tenant, session) = (TenantId::new(), SessionId::new());
        let user = modbit_domain::UserId::new();
        let store = Arc::new(Mutex::new(EventStore::open(dir.path()).unwrap()));
        let chain =
            ScopeChain::for_task(tenant, session, None, &user.to_string(), None, None, None);
        let ctx = ctx_for(Actor::User(user), session, tenant, &chain.scopes);
        let mut ids = Vec::new();
        for (i, (topic, content, sensitive)) in [
            ("deploy steps", "deploy: tag the build, push the tag", false),
            (
                "deploy procedure",
                "deploy: tag the build and push the tag",
                false,
            ),
            (
                "deploy window",
                "a deploy during the backup times out",
                false,
            ),
            (
                "deploy account",
                "the deploy account belongs to the on-call person",
                true,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let mut it = MemoryItem::propose(
                Scope::Session {
                    id: session.to_string(),
                },
                RecordType::Procedure,
                topic,
                content,
                Source::UserStated,
                format!("user:{user}"),
                0.9,
                1 + i as i64,
            );
            if sensitive {
                it.sensitivity = Sensitivity::Sensitive;
            }
            let id = propose(&store, &ctx, it, None).await.unwrap().id;
            let p = promote(&store, &ctx, &id, None, None, None).await.unwrap();
            assert!(matches!(p, Promoted::Curated { .. }), "{p:?}");
            ids.push(id);
        }
        for ranking in Ranking::ALL {
            let pm = select_for_prompt(
                &store,
                &chain,
                "write the deploy steps",
                None,
                ranking,
                &Default::default(),
            )
            .await;
            let rec = pm.record();
            assert_eq!(rec["ranking"]["version"], ranking.version());
            assert_eq!(
                rec["ranking"]["weights"]["relevance"].as_f64().unwrap(),
                f64::from(ranking.weights().relevance)
            );
            let chosen: Vec<String> = pm.fragments.iter().map(|f| f.memory_id.clone()).collect();
            assert_eq!(chosen.len(), 3, "{chosen:?}");
            assert!(
                !chosen.contains(&ids[3]),
                "a sensitive item is never offered"
            );
            assert!(
                pm.excluded
                    .contains(&(ids[3].clone(), "sensitive".to_owned()))
            );
            let again = select_for_prompt(
                &store,
                &chain,
                "write the deploy steps",
                None,
                ranking,
                &Default::default(),
            )
            .await;
            assert_eq!(again.record(), rec, "deterministic");
        }
        // Nothing in scope still names the ranking.
        let empty = ScopeChain::for_task(tenant, SessionId::new(), None, "", None, None, None);
        let pm = select_for_prompt(
            &store,
            &empty,
            "deploy",
            None,
            Ranking::default(),
            &Default::default(),
        )
        .await;
        assert_eq!(
            pm.record()["ranking"]["version"],
            Ranking::default().version()
        );
    }
}
