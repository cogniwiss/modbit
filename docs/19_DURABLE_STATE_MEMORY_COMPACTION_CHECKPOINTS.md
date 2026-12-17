# Durable State, Memory, Compaction, and Checkpoints

> **Authority date:** 2026-09-05  
> **Product:** Modbit — clean-slate implementation dossier  
> **Status vocabulary:** **LOCKED**, **PROVISIONAL**, **EXPERIMENT**, **DEFERRED**, **REJECTED**  
> **Source-of-truth rule:** latest explicit Modbit decision > locked decisions > current dossier > older project documents. Older Code-OSS/Modbit Lite material is historical only when it conflicts with this dossier.


## Seven-layer durability invariant

1. **Canonical Event / Session Store** — authoritative state transitions.
2. **Protocol State** — tool calls, approvals, questions, terminal/browser/control/subagent lifecycle needed for exact resume.
3. **Context Projection** — bounded model-visible working state for each turn.
4. **Compaction Epochs** — versioned compressed conversation/context history.
5. **Workspace Checkpoints** — recoverable files/worktrees/runtime metadata using baseline + deltas.
6. **Engineering / Semantic Memory** — durable learned knowledge.
7. **Evidence Archive / Effect Ledger** — immutable proof and side-effect provenance.

No layer may silently substitute for another.

## Local persistence

SQLite WAL databases are used for event/projection/protocol/memory metadata with strict migrations and foreign keys. Large immutable payloads, terminal output, browser captures and checkpoint blobs use a content-addressed object store on disk. Core commits event + critical projection changes in one transaction.

## Compaction epochs

Each compaction request captures:
- session/branch generation;
- source event range;
- previous epoch ID;
- prompt/compiler version;
- target token budget.

Async compaction result is accepted only if the source branch/generation is still current. Fork/revert/cancel invalidates incompatible pending compactions. If context reaches hard pressure before async result arrives, Core executes bounded synchronous compaction. The compacted text is context material, **not semantic memory**.

### Compaction epochs as built (M4.2)

The session carries a `branch_generation` (`SessionBranched`; a fork or revert moves it forward only). At each turn boundary the runtime: harvests a finished worker and installs its manifest only if `accept_async` holds — the branch generation it captured is current, the transcript prefix it summarised still has the same `source_digest`, and its epoch is the successor of the installed one — otherwise it appends `CompactionRejectedStale` with the reason and the stale projection never enters the context; under hard pressure (transcript over `MODBIT_COMPACTION_TOKEN_BUDGET`) it runs the bounded synchronous compaction now (`mode` `SYNC_FALLBACK`); under soft pressure (three quarters of the budget) with no worker in flight it logs `CompactionStarted` and starts a worker off the loop (`mode` `ASYNC`). Every request ends on the log — committed by `CompactionCommitted` beside the `ContextEpochOpened` that names it, or rejected — and doc 31's `compaction_epochs` is projected from those events (doc 30 "Durability": `CompactionStarted`, `CompactionCommitted`, `CompactionRejectedStale`); the Context Inspector lists them. A request left pending by a run or process that ended is closed `RUN_ENDED` when the task resumes. `MODBIT_COMPACTION_WORKER_DELAY_MS` is the docs/54 fault-10 hook that holds a worker's result so a test can move the history first: the hold ends when the result can no longer install — an epoch opened without it, or the run ended — and the value only bounds a release that never comes. The hold waits on that state and not on a duration, because a duration races the turn rate rather than the history: too short against a slow host and the worker is harvested before hard pressure, installing an epoch instead of returning to a history that moved on; too long and the run ends first and the request is closed `RUN_ENDED` rather than refused as stale.

## Checkpoint epochs

Checkpoint metadata includes monotonic epoch, base revision, delta object refs, Git HEAD/worktree state, index generation, terminal/browser/sandbox reattachment metadata and integrity hash. A stale epoch can never overwrite newer checkpoint state.

Use periodic full baseline + intermediate deltas. Restore validates every object hash before making the checkpoint current.

### Checkpoints as built (M4.3)

`crates/checkpoint` owns the manifest (`CheckpointManifest`: epoch, kind, base, path → object hash with a tracked deletion as an empty hash, Git HEAD, workspace revision, the runtime cursor, an integrity hash), the fence (`accept_commit`: strictly newer epoch, intact integrity hash), the chain (`chain_to`, `materialize`: baseline then deltas, links and epoch order checked) and the validation (`validate`: every object read back and digest-checked before a byte is written). The Core captures the worktree's dirty state into content-addressed objects, claims the epoch on the log (`CheckpointStarted`) before capturing, commits (`CheckpointCommitted`) only while newer than the current checkpoint — the projection refuses anything else — and records a loser as `CheckpointRejectedStale` (docs/54 fault 9; `MODBIT_FAULT_CHECKPOINT_DELAY=<epoch>:<ms>` is the injection hook). A baseline is taken first and after every eight deltas. Restore (`RestoreCheckpoint`) writes the validated state in one workspace transaction — files the checkpoint has from their objects, dirty paths it does not have back to HEAD or away — records `CheckpointRestored` with the runtime cursor, and refuses the whole restore on the first object that does not match. The agent loop checkpoints before its COMPLETION run and before reverting a WORSENED attempt (doc 14 §8).

### Session branching as built (REQ-EV-0077 / 0122 / 0123)

A fork (`ForkTask`) is a new task in the same session with its own git worktree — a branch (`modbit/fork-<task id>`) at the checkpoint's HEAD, checked out under the profile (`worktrees/<task id>`, never inside the source repository), with the checkpoint's dirty state materialized through the workspace service so the fork's revision lineage starts on its own log (`FileChanged` under `fork:`). Every object is validated before a byte is written, as for a restore. What the fork carries from the source is one content-addressed `BranchCarryoverCapsule` (`crates/checkpoint`): the plan (re-recorded as `PlanRecorded` on the fork), the answered questions (in the fork's `harness_state.carried`, so the model reads the user's decisions instead of asking again), the retrieval records whose bytes the fork's worktree still has (re-recorded as `RetrievalRecorded`; a record the source's later write made stale is not carried), and the source's latest Context Pack and compaction manifest. Pending approvals and unfinished tool calls are bound to the source's intents: the capsule lists them as dropped and the fork starts with none. `TaskForked` on the fork names the source, the checkpoint, the epoch, the cursor, the capsule and the counts; `SessionBranched(kind = fork)` moves the session's branch generation, which stales every compaction computed under the old one. The source is untouched: its protocol state, approvals and log are as they were.

`PreviewRewind` plans a restore against the worktree as it is now (`modbit_checkpoint::plan_rewind`: `WRITE`, `DELETE`, `REVERT_TO_HEAD`, `REMOVE_UNTRACKED`, `UNCHANGED`, each with the content hash now and after) and applies nothing: no event, no write, no revision change. `RestoreCheckpoint` takes the preview's hashes as optimistic preconditions (`expected`): one path whose content moved refuses the whole restore (`HASH_MISMATCH`) before anything is written, and every op of the restore transaction carries the content it was planned against, so a write landing between plan and apply refuses the transaction rather than being overwritten; `CheckpointRestored` records `preconditions_checked`. `GetSessionTree` is the session's run DAG off the log: every task with its origin, fork edge (source, checkpoint, epoch, cursor, capsule, generation), runs, checkpoints and restores, plus the branch events.

### Named checkpoints, retention and collection as built (PX-102)

`services/modbit-core/src/checkpoint_gc.rs` and the gate in `checkpoint.rs`. `NameCheckpoint { task_id, checkpoint_id, name }` → `CheckpointNamed` labels a checkpoint (1–64 characters, no control characters, unique per task: `NAME_TAKEN`); a restore can name its target by label. `RunCheckpointGc { session_id, task_id?, reason, policy { keep_recent, min_age_ms, max_bytes }, dry_run }` → `CheckpointGcReport { gc_id, owner, scanned, removed, blobs_removed, bytes_freed, blobs_retained, removed_ids, kept: [{checkpoint_id, why}], dry_run, tasks, offset }` (`session.control`, a session lease). The defaults keep the 10 newest checkpoints of a task and any younger than 7 days; `max_bytes` bounds a task's checkpoints, newest first.

A live task keeps every checkpoint. For a finished task the kept set is the labelled checkpoints, fork parents, the latest, every pre-restore checkpoint (a redo needs it), the target of a restore in doubt, the policy's recent and young ones, and, transitively, the baseline and deltas any kept checkpoint is relative to. A retired task, one that is archived (its latest `ConversationArchived` has no later unarchive) and whose result is in the person's checkout (it ran in place, or its latest worktree apply-back is in force, PX-066), loses every checkpoint once it has been archived for the policy's age floor (7 days by default), except fork parents, pre-restore checkpoints, the targets of a restore in doubt and their chains; its names, its latest and its recent checkpoints no longer keep anything. A worktree result that was only merged or discarded follows the ordinary policy. A run takes the collector's lease (`GC_LEASE_HELD` for a second one), records `CheckpointGcStarted`, removes the checkpoints from the restorable set in one `CheckpointCollected` event (from then on a restore or fork of one answers `COLLECTED`), deletes the content blobs nothing on the log still names, and records `CheckpointGcCompleted` with the report. A Core killed anywhere in that sequence leaves every remaining chain restorable, and the next run finishes the sweep. A collection never runs under a restore (`RESTORE_IN_FLIGHT`), a restore never starts under a collection (`GC_IN_FLIGHT`), and captures wait while it sweeps. The collection is recorded by these events rather than an `EffectReceipt`, because a receipt binds a tool call and its kernel decision (docs/23) and a collection has neither.

## Protocol state examples

- outstanding ToolCall and unknown outcome reconciliation;
- pending Approval with bound intent hash;
- pending user question;
- subagent admission/running state;
- terminal session ID + last acknowledged output cursor;
- browser session/control lease;
- sandbox lease + generation;
- model stream attempt and safe resume boundary;
- active ConditionalExecutionPlan slot activation, budget reservation and the `review_isolated` worktree/process lease of an in-flight review leg.

### Protocol state as built (M4.1)

`crates/protocol-state` is the typed reconstruction: `ProtocolState { calls, approvals, question, leases, reconciled }` with each outstanding call in a phase (`PROPOSED`, `AWAITING_APPROVAL { approval_id }`, `IN_FLIGHT`, `UNKNOWN_OUTCOME { reason }`) and a `ResumeBoundary` derived from it — `RECONCILING` before `AWAITING_APPROVAL` before `AWAITING_ANSWER` before `EXECUTING` before `TURN_START`. The store materializes it under `protocol_state` key `task:<task_id>` (doc 31) in the same transaction as the event that changed it; `GetProtocolState` shows it over the wire with a digest.

Write-ahead: a tool call is `ToolCallProposed` (bound to run, turn, the model's call id and an `arguments_ref`) before validation, and `Validated`/`PolicyDecision`/`Dispatched` are appended by the pipeline's dispatch journal before the effector runs; a dispatch that is not on the log does not run (`JOURNAL_FAILED`).

Restart: a call the dead Core had dispatched becomes `ToolCallUnknownOutcome` (read-only calls are cancelled); the task keeps the wait reason its boundary names and is marked for attention with that boundary. Resume: the run re-enters the outstanding calls of its last assistant message by their recorded ids (`ProtocolStateResumed`), so an approval-gated call finds the same `ApprovalId` bound to the same intent and approving once yields one effect; a call of unknown outcome is reconciled — receipt lookup for protected/external/destructive effects, target inspection for reversible writes — and the observation goes to the model as the call's result (`ToolCallReconciled`); nothing is replayed by the Core.

### Cursor metadata interfaces (M4.5)

`ProtocolState` carries `terminals: Vec<TerminalCursor>` (handle id, request id, argv, replay generation, last acknowledged cursor, running, OutputRef and exit once known), built from `TerminalCreated` / `TerminalOutputAdvanced` / `ProcessExited` in the same materialization as the rest of the state, and the typed interfaces the later milestones record into: `BrowserCursor` (session id, control lease generation, state cursor; M7) and `SandboxCursor` (lease id, generation; M8). `GetProtocolState` lists the terminals. Reattachment by lease and cursor (resume step 5) is proven for terminals in doc 51 E2E-008: the broker outlives the Core (doc 21), the restarted Core attaches under its boot generation, and reads continue from the acknowledged cursor.

## Engineering Memory

Scopes: Run, Session, User, Agent Profile, Repository, Space, Organization. Record types: decision, convention, fact, procedure, failure pattern, dependency knowledge, user preference. Every item stores source provenance, author/actor, confidence, TTL/expiry, scope, sensitivity, supersedes/conflicts links and last validation revision.

Promotion rules:
- transcript summary alone cannot promote;
- web/tool/peer content is untrusted until validated;
- repository facts bind to revision and can stale;
- sensitive memory requires policy-permitted scope;
- user can inspect/delete/supersede where allowed.

As built (M9.1, REQ-EV-0162; `crates/memory` the pure domain, `services/modbit-core/src/memory.rs` the Core port, `crates/event-store` schema V16): engineering memory is its own durable, mutable store (`memory_items`), not a projection of the per-session event log — it is cross-session (user/repository/organization scope) and governed (edit/delete/supersede). An item carries the schema above (scope, record type, topic, content, source, author, confidence, TTL, sensitivity, supersedes/conflicts, last validation revision, validated, status) and a content-addressed id. The agent's tools are `memory.propose` (record a candidate, `status=proposed`, default scope the session; a repository-scoped proposal binds to the workspace's current git HEAD) and `memory.query` (read curated, in-scope, unexpired items — never a proposal — with the conflict groups). Promotion is a **separate governed command** (`PromoteMemory`; a person or policy, never the agent's tool): the gate refuses a transcript summary that carries no independent validation (`TRANSCRIPT_NOT_VALIDATED`), untrusted web/tool/peer/agent-observed content until validated (`UNTRUSTED_SOURCE_NOT_VALIDATED`), a repository fact not bound to the current revision (`REPOSITORY_REVISION_STALE`), sensitive memory without a permitted scope (`SENSITIVE_SCOPE_NOT_PERMITTED`), and an expired or empty proposal — otherwise it curates the item and supersedes the ids it names. `ListMemory` shows the whole scope chain (proposals included) and the conflict groups (two curated items on one scope+type+topic where neither supersedes the other), which the product surfaces rather than resolving silently; `ForgetMemory` deletes or supersedes an item an allowed actor names. The scope chain a task reads and defaults into is run < session < user < repository (its identity, REQ-PX-236: a digest of the root commits of its `HEAD`, so a worktree or another clone reads the same memory, or of the canonical path for a directory with no commit; never the path itself) < organization (its tenant). Every item, its id and every read and change of it are bound to the tenant. Proven by `qual_ev_0162_…` (`services/modbit-core/tests/surface_protocol.rs`): a run proposes a user preference, a transcript-summarized fact and two conventions on one topic and reads nothing (proposals are not curated); `PromoteMemory` refuses the transcript fact and curates the rest; a later task's `memory.query` reads the curated preference and both conventions but never the still-proposed fact; the two conventions are an inspectable conflict; `ForgetMemory` supersedes one and the conflict clears. The Skill Evolution Knowledge Store remains distinct (docs/18 §V2); a compaction summary is context material, never memory (above).

## Resume algorithm

1. Acquire session kernel lease with new fencing generation.
2. Load latest projection + event tail and validate hashes.
3. Reconstruct protocol state.
4. Validate latest checkpoint chain against workspace/Git.
5. Reattach terminal/browser/sandbox resources by lease and cursor.
6. Reconcile any `UnknownOutcome` tool calls with Effect Ledger/target state.
7. Reject stale compaction/checkpoint workers.
8. Build fresh Context Projection from current state.
9. Continue from the exact waiting/executing/review boundary.

This flow is release-tested by process kill at every major state.

As built (M4.6): the store carries a kill-point fault plan (`MODBIT_FAULT_KILL_BEFORE_EVENT` / `MODBIT_FAULT_KILL_AFTER_EVENT` = `<EventType>:<n>`; unset in production) that aborts the process right before or right after committing the n-th event of a type, and the kill-point suite runs the reference coding task against every recovery boundary — task start, run, turn, context, model call, tool proposal, dispatch, outcome, file change, plan, checkpoint start and commit, the completion run, the terminal task events — restarting and resuming after each: the same end state and worktree as the unkilled run, one effect, nothing invented, every unknown outcome reconciled. What the suite made atomic: a tool call's outcome lands in one transaction with the retrieval records, the approval it opened and the files it changed; a run's end lands in one transaction with the task transition it implies; a call that already finished is replayed from its recorded result when a resumed run re-enters it. `ReconcileToolCall` lets the user resolve an unknown outcome the Core holds (`EFFECT_CONFIRMED` is never repeated; `EFFECT_ABSENT` may be called again).

## Routing state in the existing durability layers

The conditional plan, its slot table and activation counts, leg/attempt, budget reservation, route epoch and the exact registry, statistics, compiler, gate and realized-risk versions it was compiled with belong to canonical events/protocol projections and checkpoint payloads, not Engineering Memory or transcript reconstruction. Compaction transitions may trigger a recorded re-route only after pending effects reconcile. Preserve active configuration, cache ref, prior profile, route epoch, candidate revision and reservation refs across local/cloud handoff and actual Core kill/restart. Reject old route/compaction/lease generations. Source algorithms: doc 38; proof: EPR-001/008/009 in doc 61.
