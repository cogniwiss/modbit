# Authority, Decision Register, and Conflict Resolution

> **Authority date:** 2026-09-05  
> **Product:** Modbit — clean-slate implementation dossier  
> **Status vocabulary:** **LOCKED**, **PROVISIONAL**, **EXPERIMENT**, **DEFERRED**, **REJECTED**  
> **Source-of-truth rule:** latest explicit Modbit decision > locked decisions > current dossier > older project documents. Older Code-OSS/Modbit Lite material is historical only when it conflicts with this dossier.


## Current authority

This dossier supersedes older Modbit plans wherever those plans assume Code-OSS as the primary shell, an IDE-first product, or a separate Modbit Lite. Older v5-era PRDs and scope locks are historical provenance only.

## Decision register

| ID | Decision | Status | Implementation consequence |
|---|---|---|---|
| MOD-PROD-001 | Single Modbit product: agent-first Work + Code workspace | **LOCKED** | No Modbit Lite branch or duplicated product runtime |
| MOD-SURF-001 | No Code-OSS foundation | **LOCKED** | No VS Code workbench/extension host dependency in product path |
| MOD-SURF-002 | No built-in full IDE / Monaco architecture | **LOCKED** | Code shown through revision-bound trusted review surfaces; editing is not the primary UI |
| MOD-CORE-001 | One Modbit-owned canonical runtime | **LOCKED** | Same domain/event contracts for desktop local tasks and remote cloud tasks |
| MOD-STATE-001 | Memory is not recovery | **LOCKED** | Seven separated durability layers; no transcript reconstruction as resume mechanism |
| MOD-STATE-002 | compaction epochs + protocol persistence | **LOCKED** | Versioned compaction, stale result rejection, fork/revert cancellation, bounded sync fallback |
| MOD-STATE-003 | checkpoint epochs + delta recovery | **LOCKED** | Monotonic fencing generation, baseline+delta checkpoints, cursor replay and full rehydrate fallback |
| MOD-TOOL-001 | Dynamic task-scoped tool projection | **LOCKED** | Model sees only capabilities required by current step/task |
| MOD-TOOL-002 | Procedural Tool Runtime | **LOCKED** | Minimal model-visible composition interface backed by governed `tools.*` bindings |
| MOD-EXEC-001 | Command failure is not turn failure | **LOCKED** | Exit status becomes typed tool result and can feed repair loops |
| MOD-EXEC-002 | Durable terminal + replay window | **LOCKED** | Terminal broker survives UI detachment; offset/cursor replay required |
| MOD-AGENT-001 | Transactional subagent admission + capacity tickets | **LOCKED** | No worker starts until capacity, worktree/write-set and capability admission commits atomically |
| MOD-EFFECT-001 | Protected-effect receipt chain | **LOCKED** | High-risk writes/external effects produce hash-linked immutable receipts |
| MOD-BROWSE-001 | Live embedded browser as platform primitive | **LOCKED** | Structural CDP/AX/network control; screenshot only fallback; user observe/takeover in same session |
| MOD-SBX-001 | Hardened MicroVM-class cloud sandbox substrate | **LOCKED** | Sandbox policy remains Modbit-owned; no secrets in guest image or static env |
| MOD-CTX-001 | Retrieval-before-edit and evidence-backed Context Packs | **LOCKED** | Exact/BM25/vector/AST/graph/Git/diagnostics/runtime evidence; never vector-only |
| MOD-CTX-002 | Prompt-cache-aware compaction | **LOCKED** | Stable prompt prefix and cache key accounting are part of context economics |
| MOD-UX-001 | Attention-first fleet UX | **LOCKED** | Needs Attention / Ready for Review / Running / Waiting / Completed / Failed are first-class views |
| MOD-VERIFY-001 | Real-system evidence required for completion | **LOCKED** | Status ladder ends at COMPLETE only after release-gate E2E proof |
| MOD-DESK-001 | Electron + React/TypeScript native shell for v1 | **PROVISIONAL** | Chosen for mature Chromium embedding and desktop integration; SurfaceProtocol prevents architectural lock-in |
| MOD-EMB-001 | Local non-generative embedding model for semantic retrieval | **PROVISIONAL** | Embedding is infrastructure, not reasoning; exact/BM25/AST remains correctness fallback |
| MOD-AUTH-001 | OIDC-compatible hosted identity for cloud account plane | **PROVISIONAL** | Desktop uses authorization-code + PKCE; enterprise SSO can attach behind same identity interface |
| MOD-MOBILE-001 | Mobile/simulator control | **DEFERRED** | Architecture keeps tool namespace available; no P0 implementation |
| MOD-AUTO-001 | Broad consumer automations/scheduling | **DEFERRED** | Only task queue/remote continuation in P0; recurring automation product comes later |
| MOD-IDE-001 | Code-OSS / VS Code workbench as fallback product surface | **REJECTED** | May exist only in a separate future adapter repo, never as a dependency of Core |
| MOD-IDE-002 | Build a new general-purpose code editor | **REJECTED** | Not strategic; review/inspection surface only |
| MOD-ORCH-001 | Hidden fixed planner→builder→reviewer hierarchy copied from external references | **REJECTED** | Orchestration is explicit, typed and task-dependent; no unsupported claims about external reference internals |
| MOD-CTX-003 | Vector retrieval as sole context mechanism | **REJECTED** | Hybrid and structural retrieval required |
| MOD-CLOUD-001 | Cloud-only brain | **REJECTED** | Local Core is first-class; remote Core uses same domain/runtime contracts |

## Conflicts with older material

### Code-OSS
Older Modbit dossiers treated Code-OSS as the desktop substrate. The latest decision removes IDE scope and Code-OSS entirely from the product foundation. **Resolution: replace.** Retain only mechanism knowledge—workspace lifecycle, Git/worktrees, diagnostics/LSP, diff UX, secure IPC patterns—implemented independently.

### Monaco / editor buffer ownership
Some intermediate plans introduced a native React workspace with Monaco. Earlier and later agent-first decisions remove the full editor architecture. **Resolution: retain the no-IDE direction.** Filesystem + Git revision are canonical; code review is revision-bound and read-oriented.

### Modbit Lite
Older cross-product documents still name Modbit Lite. Latest product strategy consolidates it into Modbit. **Resolution: retire.** Shared state/sandbox lessons survive as Modbit architecture.

### External reference parity
External reference behavior is used as evidence for mechanisms only. No proprietary service, binary or implementation becomes an architectural dependency. **Resolution: retain mechanism-level inspiration; reject dependency or cloning.**

## Change control

Any future change to a **LOCKED** item requires a Decision Record containing: trigger/evidence, current behavior, proposed replacement, migration, compatibility, security impact, test impact, rollback and explicit user approval. A PR that silently changes a locked invariant fails architecture CI.


## V2 decisions added after source reconciliation

| ID | Decision | Status | Consequence |
|---|---|---|---|
| MOD-COV-001 | Mechanism-level requirement coverage is a build authority gate | **LOCKED** | No accepted requirement may disappear through summarization |
| MOD-MEDIA-001 | Typed `MediaEnvelope` and provider-neutral multimodal tool results | **LOCKED** | Images/PDF/audio/video are first-class artifacts/results with budgets and provenance |
| MOD-MEDIA-002 | Bounded PDF text→vision fallback with explicit lossy/untrusted label | **LOCKED** | No silent full-document claim or unbounded rasterization |
| MOD-INPUT-001 | Typed `STEER / COLLECT / FOLLOW_UP` input dispatch | **LOCKED** | Concurrency semantics live in Core, not clients |
| MOD-SKILL-001 | evolution-lab-style trace/wiki/skill separation inside Skill Evolution Lab | **EXPERIMENT** | No second general memory; no production self-modification; status label normalized from the compound "PROVISIONAL / EXPERIMENT-GATED" by DR-GOV-2026-09-05 with unchanged meaning |
| MOD-SKILL-002 | Skill promotion requires real qualification + rollback | **LOCKED** | Active skill head changes atomically only after gates pass |
| MOD-MM-001 | Multimodal/media requirements extend existing Modbit owners; no second runtime | **LOCKED** | Multimodal/subagent/daemon lessons map to existing owners |
| MOD-TOOL-003 | External-tool compatibility is capability parity, not name parity | **LOCKED** | Exact private tool names are never invented; canonical Modbit intent/effect schemas prevail |
| MOD-JIT-001 | Task-conditioned adaptive harness/profile generation stays shadow/eval | **EXPERIMENT** | Cannot replace Core or control production before measured gates |

## Execution policy decisions adopted 2026-09-05

Approved by DR-EPR-2026-09-05 in `05_EXECUTION_POLICY_ROUTER_ADOPTION_DECISION.md`. These extend existing Core/Gateway/policy/eval ownership. The historical frontier-only reasoning premise is **SUPERSEDED BY ADR-R-039..048** and frontier-token-only efficiency is **SUPERSEDED BY ADR-R-045**; those historical rows are not present as IDs in this edition. Product qualification remains required. Active specification: docs 27/38; tasks and gates: docs 49/61.

| ID | Decision | Status | Implementation consequence |
|---|---|---|---|
| ADR-R-039 | Provider-neutral routing binds eligible models/Skills in one ConditionalExecutionPlan; DIRECT/CASCADE/CRITIQUE classify executed paths only. No fixed model name is normative. | **LOCKED** | Template clause superseded by ADR-R-049/054; provider neutrality survives |
| ADR-R-040 | The Request Profiler predicts task/capability requirements and floor-success probability independent of model price, availability, cache residency and organization policy. | **LOCKED** | Intrinsic task features exclude catalog/economics/policy inputs |
| ADR-R-041 | The conditional compiler is deterministic over versioned intrinsic profile, policy, model/Skill registries, Outcome Statistics, cache/session, economics/health and budgets. | **LOCKED** | Refined by ADR-R-050/051: confidence-feasible then cheapest; full input replay |
| ADR-R-042 | All initial, escalation and independent-review/revision legs execute through the canonical Agent Runtime. | **LOCKED** | Refined by ADR-R-049/054; one executor, prevalidated slots only |
| ADR-R-043 | Independent review follows the Isolated Non-Committing Reviewer contract: canonical tracked state read-only, bounded disposable execution and ephemeral scratch writes, no canonical/persistent/external effects. | **LOCKED** | Absolute effect-less/read-only tool clause superseded by ADR-R-053 |
| ADR-R-044 | Routing and workflow changes are evaluation-gated. Production promotion requires holdout evidence and, when production traffic exists, shadow/canary/A-B evidence or an explicitly approved equivalent. | **LOCKED** | Named holdout and controlled rollout; previous-good rollback |
| ADR-R-045 | The primary economic metric is total inference cost plus human intervention and wall-clock per verified successful task, subject to a quality floor. | **LOCKED** | Quality floor constrains complete task economics; token detail remains |
| ADR-R-046 | Risk remains policy-owned: PolicyEnvelope minima and factual RealizedRisk determine required assurance; separate Acceptance Gate evaluates evidence sufficiency. | **LOCKED** | Refined by ADR-R-052; no learned weakening or risk/correctness conflation |
| ADR-R-047 | Multi-turn routing is cache-aware; a confidence-feasible alternative must remain better after lost cache, refill/cache write, switching latency and hysteresis. | **LOCKED** | Soft utility clause superseded by ADR-R-050; valid boundaries do not grant runtime branch synthesis |
| ADR-R-048 | Every compound request is completely accounted: all solver, critic, revision, escalation, retry and fallback legs are included in cost and telemetry. | **LOCKED** | Include failed/cancelled/retried legs and uncertain charges |

## EPR v1.1 amendments and new decisions

Approved by DR-EPR-2026-09-05-v1.1 in `06_EPR_V1_1_SUPERSESSION_DECISION.md`. Existing ADR-R-039/041/042/043/046/047 rows above carry current amended language; their conflicting original clauses are retained as immutable v1.0 source provenance. No ID collision occurred. Non-conflicting decisions remain locked.

| ID | Decision | Status | Implementation consequence |
|---|---|---|---|
| ADR-R-049 | DIRECT, CASCADE and CRITIQUE are execution-path classifications, not separate orchestration engines. The canonical runtime object is a bounded conditional transaction with prevalidated continuation slots. | **LOCKED** | One conditional transaction; derived path labels |
| ADR-R-050 | Plan eligibility uses a confidence-adjusted verified-quality floor. Cheap plans are not eligible solely because their point-estimate quality exceeds the floor. | **LOCKED** | Conservative feasibility precedes cost ranking; explicit infeasible fallback |
| ADR-R-051 | Empirical solver success, escalation probability, reviewer value and revision success live in a separately versioned Outcome Statistics Store rather than the Model Registry. | **LOCKED** | Existing eval-bench owns separate versioned derived data, no duplicate state authority |
| ADR-R-052 | Realized risk determines required assurance; the Acceptance Gate determines whether available evidence satisfies that assurance. Risk and correctness are not one classifier. | **LOCKED** | Factual assurance versus evidence sufficiency |
| ADR-R-053 | Independent review executes as an Isolated Non-Committing Reviewer: read-only on canonical tracked state, ephemeral writes and bounded execution only in a throwaway review environment, no persistent or external effects. | **LOCKED** | Disposable bounded review execution; canonical/external effects denied |
| ADR-R-054 | Runtime escalation/review/human branches may activate only precompiled, prevalidated continuation slots whose worst-case budget and policy eligibility were checked before execution. | **LOCKED** | All slots validated/reserved before initial dispatch |
| ADR-R-055 | Request, leg and gate outcomes are logged separately so successful escalation does not misattribute success to a failed earlier leg. | **LOCKED** | Exact request/leg/gate attribution with versioned provenance |
| ADR-R-056 | Gate calibration is release-critical and evaluated independently of router quality. Router improvements cannot excuse an unacceptable false-accept or critical-risk-miss rate. | **LOCKED** | Independent gate/risk/critical-surface thresholds block unsafe rollout |

| Superseding decision | Earlier decision | Scope |
|---|---|---|
| `ADR-R-049` | `ADR-R-039` | Primary template selection replaced; model neutrality retained |
| `ADR-R-049` | `ADR-R-042` | Conditional slots refine shared executor |
| `ADR-R-050` | `ADR-R-041` | Confidence-feasibility and cost ordering refine deterministic compiler |
| `ADR-R-050` | `ADR-R-047` | Feasible switch economics replace soft utility |
| `ADR-R-051` | `ADR-R-041` | Separately versioned statistics added to compiler inputs |
| `ADR-R-052` | `ADR-R-046` | Required assurance separated from evidence acceptance |
| `ADR-R-053` | `ADR-R-043` | Disposable review writes/exec replace absolute effect-less tool restriction |
| `ADR-R-054` | `ADR-R-042` | Continuation graph prevalidated before transaction |
| `ADR-R-055` | `ADR-R-048` | Request/leg/gate attribution refines complete accounting |
| `ADR-R-056` | `ADR-R-044` | Independent gate/risk calibration strengthens promotion |

## Governance maintenance record (DR-GOV-2026-09-05)

Approved in `96_DOSSIER_GOVERNANCE_MAINTENANCE_TASK_AND_HANDOFF.md`. It changes no requirement, owner, ADR or EPR clause. It normalizes the MOD-SKILL-001 status label to the single value `EXPERIMENT` (the decision was already experiment-gated; its consequence is unchanged), defines the evidence-reference grammar in `93_STATUS_VOCABULARY_AND_LIFECYCLE.md`, aligns `AGENTS.md`, `README.md` and `SKILLS.md` with the sealed package and reseal sequence, and records the pinned tool constants in `74_PACKAGE_INTEGRITY_AND_BUILD_COVERAGE.md`. Decision statuses are now validated against the doc 93 ladder by `tools/build_graph.py` and `tools/check_dossier.py`.

## Parity-push decisions (2026-10-03; 007, 008 and 010 accepted 2026-10-05, 009 rejected 2026-11-11, 011 and 012 proposed)

Six Decision Records of 2026-10-03 (`decisions/DR-PX-2026-10-03-007` to `-012`) were drafted. On 2026-10-05 the owner's instruction (goal: implement research/audit/01-TASK-LIST.md, `approved_by` in each record) accepted three of them: -007 (agent-first workspace), -008 (native computer control) and -010 (automations). Their decisions MOD-COMP-001 and MOD-AUTO-002 are in force and their scoped supersessions listed after the table take effect from that date. -009 (Workspace Editor) was rejected on 2026-11-11 by DR-GOV-2026-11-11-009 ("drop IDE"), so it never took effect and MOD-SURF-002 and MOD-IDE-002 stand as written; -011 (extension marketplace and Customize) and -012 (desktop shell platform integration) are still proposed and await the owner: until a record is accepted its decision has no effect and every LOCKED, REJECTED or DEFERRED row it names keeps its status, and no ratified row may depend on a row of a proposed record. The rows below are PROVISIONAL; on acceptance the scoped supersessions of a record take effect and only in the scope stated; no other part of any earlier row changes. The sealed REQ-EV, EPR and ADR-R rows and their counts are untouched (additive PX rows only).

| ID | Decision | Status | Implementation consequence |
|---|---|---|---|
| MOD-COMP-001 | Native computer control is a semantic-first Computer Runtime under the existing Browser and Computer Runtime owner, with per-call exact-intent approvals that can never be allowlisted | **PROVISIONAL** | **Accepted 2026-10-05, in force.** DR-PX-2026-10-03-008, doc 66; local trusted tasks on macOS first; actuator is a separate signed helper; unknown-outcome latch; host-owned Stop; browser hardening (CDP deny list, per-call origin gate). |
| MOD-EDIT-001 | A scoped Workspace Editor is admitted as a secondary, transactional surface; no Monaco, no Code-OSS, no IDE | **REJECTED** | **Rejected 2026-11-11, never in force.** DR-PX-2026-10-03-009 (doc 67, withdrawn) was rejected by DR-GOV-2026-11-11-009; Modbit builds no editor, and MOD-SURF-002 and MOD-IDE-002 stand as written. |
| MOD-AUTO-002 | Software-engineering automations run through the existing Scheduler, policy kernel, approval aggregate and effect ledger under a principal, a ceiling and a budget; unattended runs fail closed | **PROVISIONAL** | **Accepted 2026-10-05, in force.** DR-PX-2026-10-03-010, doc 68; definitions are the only new record; a model never creates or schedules one. |
| MOD-EXT-001 | A marketplace is a client-side catalog over the existing extension system; every third-party artifact is hostile input; Customize is the single management surface | **PROVISIONAL** | **Proposed, no effect until accepted.** DR-PX-2026-10-03-011, doc 69; digest-pinned signed installs, updates never widen silently, trust by configuration hash. |
| MOD-SHELL-001 | The Electron shell gains window chrome, native integration, proven hardening, an update-apply flow and a version policy; Electron stays | **PROVISIONAL** | **Proposed, no effect until accepted.** DR-PX-2026-10-03-012, doc 78; renderer isolation, CSP and preload allow-list are unchanged. |

| Superseding decision | Earlier decision, row or text | Kind | Scope and effect |
|---|---|---|---|
| `MOD-COMP-001` | doc 10 non-goal: pixel-only computer-use product | CLARIFIED, NOT SUPERSEDED | Native control is semantic-first (accessibility tree, then coordinates against a fresh observation, then raw input). A pixel-only product stays a non-goal. |
| `MOD-COMP-001` | REQ-EV-0083 to REQ-EV-0090 (ADOPT, Computer Runtime) | FULFILLED, NOT CHANGED | The rows already require exact application identity, a single controller lock, a watchdog, human preemption and a typed failure taxonomy; PX-069 to PX-076 implement them for native applications. |
| `MOD-COMP-001` | doc 17 `computer.observe` and `computer.action` rows | IMPLEMENTED BY | The tool family of PX-069 registers under the existing Computer Runtime owner (the `browser` subsystem). |
| `MOD-EDIT-001` | MOD-IDE-002 (REJECTED): build a new general-purpose code editor | NOT SUPERSEDED (record rejected) | DR-PX-2026-10-03-009 was rejected on 2026-11-11 (DR-GOV-2026-11-11-009); the earlier row or text stands as written. |
| `MOD-EDIT-001` | MOD-SURF-002 (LOCKED): no built-in full IDE or Monaco architecture; code shown through trusted review surfaces; editing is not the primary UI | NOT SUPERSEDED (record rejected) | DR-PX-2026-10-03-009 was rejected on 2026-11-11 (DR-GOV-2026-11-11-009); the earlier row or text stands as written. |
| `MOD-EDIT-001` | doc 20: UI buffers are never canonical; the surface does not own unsaved editor buffers; P0 does not build a general editor | NOT SUPERSEDED (record rejected) | DR-PX-2026-10-03-009 was rejected on 2026-11-11 (DR-GOV-2026-11-11-009); the earlier row or text stands as written. |
| `MOD-EDIT-001` | doc 29: an embedded editor remains a non-goal | NOT SUPERSEDED (record rejected) | DR-PX-2026-10-03-009 was rejected on 2026-11-11 (DR-GOV-2026-11-11-009); the earlier row or text stands as written. |
| `MOD-EDIT-001` | doc 32: no Monaco, Code-OSS or editor-buffer architecture | NOT SUPERSEDED (record rejected) | DR-PX-2026-10-03-009 was rejected on 2026-11-11 (DR-GOV-2026-11-11-009); the earlier row or text stands as written. |
| `MOD-EDIT-001` | PX-005 qualification: no client keeps an unsaved buffer | NOT SUPERSEDED (record rejected) | DR-PX-2026-10-03-009 was rejected on 2026-11-11 (DR-GOV-2026-11-11-009); the earlier row or text stands as written. |
| `MOD-EDIT-001` | MOD-SURF-001 (LOCKED, no Code-OSS foundation) and MOD-IDE-001 (REJECTED, Code-OSS fallback) | UNCHANGED | Unchanged by the rejected record and by its rejection. |
| `MOD-AUTO-002` | MOD-AUTO-001 (DEFERRED): broad consumer automations and scheduling | SUPERSEDED IN SCOPE | Software-engineering automations (schedule, forge events, signed webhooks, manual) are adopted through the existing Scheduler. Broad consumer automations stay out. |
| `MOD-AUTO-002` | REQ-EV-0149 (DEFERRED, cron, event and webhook triggers) and REQ-EV-0264 (DEFERRED, recurring goals and watch) | ADOPTED BY ADDITIVE ROWS | The sealed base rows stay byte-identical and DEFERRED; REQ-PX-082 to REQ-PX-086 are the additive adoption and carry the same constraints (explicit principal, budget and policy; the model never self-grants scheduling authority). |
| `MOD-AUTO-002` | `automation` subsystem (DEFERRED, no crate, no milestone) | ACTIVATED IN SCOPE | It owns definitions only. The Scheduler, policy kernel, approval aggregate and effect ledger keep their owners. |
| `MOD-EXT-001` | doc 10 non-goal: a marketplace-driven architecture in P0 | CLARIFIED | The non-goal's intent holds: the Core and every task run with no catalog reachable. A marketplace is a client-side feature on the existing extension system, added after P0. |
| `MOD-EXT-001` | REQ-EV-0225 (ADOPT, marketplace trust surfaced) and REQ-EV-0138 (ADAPT, unified plugins) | EXTENDED, NOT CHANGED | PX-087 to PX-093 extend the existing package, trust and quarantine model. |
| `MOD-EXT-001` | REQ-EV-0216 (REJECT, adopting an external skill-packaging framework) | UNCHANGED | Only formats are imported; no external plugin runtime is adopted. |
| `MOD-SHELL-001` | MOD-DESK-001 (PROVISIONAL): Electron plus React and TypeScript native shell for v1 | RETAINED, SCOPE CLARIFIED | Main-process platform integration is specified; Electron is not replaced. SurfaceProtocol keeps architectural lock-in away. |
| `MOD-SHELL-001` | PX-049 invariant: webPreferences, CSP and preload byte-identical | RETAINED | PX-094 keeps the same invariant; PX-095 and PX-096 add main-process code (menus, protocol handler, fuses, session denials) under their own gates and pinned inventories. |

## Audit-driven completion (DR-PX-2026-10-05-013, accepted 2026-10-05)

The owner's instruction of 2026-10-05 (goal: implement research/audit/01-TASK-LIST.md) also accepted `decisions/DR-PX-2026-10-05-013`, which appends REQ-PX-099..139 (doc 62) specified by doc 79: the build tasks of that list that no earlier row fully covers, over existing owners only. It adds no MOD decision, supersedes no row and changes no pinned count, EPR row, gate or algorithm. It records, without adopting them, the items that would change EPR-pinned behaviour (reviewer family enforcement, a correlated feasibility bound, a no-checks cascade and critique policy) for an EPR Decision Record, and it depends on no row of the proposed records DR-PX-2026-10-03-009, -011 and -012.

## Per-task harness refinement (DR-PX-2026-10-19-014, accepted 2026-10-19)

The owner's chat instruction of 2026-10-19 accepted `decisions/DR-PX-2026-10-19-014` as option A with option C: REQ-PX-140 (doc 62) is a DEFERRED, POST_ZERO row with a qualification and no task, specifying per-task Propose-Probe-Compose harness refinement and a lesson library as an extension of Skill Evolution (doc 26), default off, derived from Harness² (arXiv 2610.14224) and re-specified clean-room. It adds no MOD decision, supersedes no row and changes no pinned count of the sealed surface, EPR row, gate or algorithm. The editable surface it allows is a closed list and excludes guardrails, policy, capability ceilings, verification contracts, reviewer isolation and routing. Activation needs a later record that changes the disposition and a paired benchmark on doc 63. Option C (a lab-only replay experiment under the M5.7 tooling) is accepted as a direction, not built and not a ledger item.

## Streamed-delta durability (DR-PX-2026-10-21-015, accepted 2026-10-21)

The owner's chat instruction of 2026-10-21 accepted `decisions/DR-PX-2026-10-21-015`, Decisions 1 and 2. Streamed assistant-text deltas (PX-041) commit with `synchronous=NORMAL` through `Durability::Relaxed`, which the event store accepts only for `AssistantTextDelta` events of an `AssistantStream` aggregate and which returns the connection to `synchronous=FULL` before every call returns; every authoritative commit (the completion record, tool results, approvals, receipts) stays FULL and so hardens every relaxed commit before it in the WAL. The only loss a power failure can cause is the tail of preview deltas after the last full commit, which recovery already closes as aborted-by-recovery. The Core-share latency budget (QUAL-PX-041, AFW-K01) is asserted on the reference profile and recorded, with a verdict, on shared CI runners, the rule the desktop perf spec already follows. It adds no MOD decision, supersedes no row, and changes no pinned count, EPR row, gate or algorithm; docs/31 "Local storage" is clarified to say that deltas are not authoritative commits. Decision 3 (taking the WAL autocheckpoint off the delta path) is deferred.

## ZCode design language for the desktop renderer (DR-PX-2026-10-24-016, accepted 2026-10-24)

The owner's chat instruction of 2026-10-24 accepted `decisions/DR-PX-2026-10-24-016`: the desktop renderer adopts the design language of ZCode (https://github.com/zai-org/ZCode, Apache-2.0, revision `3c5b2276`): the Zai Light and Zai Dark semantic tokens as Modbit's light and dark themes, the `text-ui-*` scale driven by one `--ui-font-size`, the radius hierarchy and control sizes, the independent framed-panel shell and the Lucide icon paths, as a presentation change that keeps Modbit's information architecture, behaviour, test ids and accessibility floor. The record specifies the goal and its exit criteria, nine declared exceptions where ZCode's own values would breach AFW-A12 (each with its measured ratio), the scoped supersession of AFW-A03, A04, A05, A07 and the provenance clause of AFW-A11 in doc 65 (the clean-room posture of doc 65 section 2 concerns the Cursor reference product and is unchanged), the licence and attribution duties, and the fidelity gate that measures the result against a retained capture of ZCode's real components. It adds rows PX-141..143 (doc 62, owner `desktop`, M10, RELEASE_ZERO, iteration tier) and the dossier task DOC-PX-015, and relaxes none of AFW-A12, A13 or A14. Not adopted: ZCode's name, logo and brand, accounts, billing, marketing, remote control, its workflow timeline and its information architecture.

## Autonomous coding inside the Capability Kernel's envelope (DR-PX-2026-10-25-017, accepted 2026-10-25)

The owner's chat instruction of 2026-10-25 accepted `decisions/DR-PX-2026-10-25-017`: the coding task is carried to a verified result by Modbit itself inside the envelope. Seven decisions: attended tasks start in Allowlist (shown as Supervised; with no rule it asks exactly as Ask does, and a rule a person made now takes effect); a fifth, durable run mode AUTONOMOUS that approves what Run everything approves and, additionally, the install of the project's own declared dependencies, a fact the shell classifier states and the acknowledged mode acts on; the classifier knows the toolchains a project installs; the Core verifies the model's edits itself, concludes the repair attempt the failure belongs to and delivers a durable notice with the quoted source, over a derived plan that names a Node/TypeScript project's type check, build, lint and tests and a Go module's build, vet and tests; turn and tool-call budgets are windows with new defaults (200 and 1000), ceilings (1000 and 5000) and bounded continuation; and an AUTONOMOUS task a crash cut short is offered for resumption. It scopes the supersession of AFW-F06 (the default), AFW-F07 (the acknowledgement text) and AFW-F08 (the network clause, for AUTONOMOUS and manifest installs only) in doc 65, and the Alpha defaults of docs 14 and 28. It adds rows PX-144..146 (doc 62, M10, RELEASE_ZERO, release-critical) and the dossier task DOC-PX-016, relaxes none of the other always-ask classes, the envelope, the leases or the emergency stop, and does not authorize a live-provider run, which needs its own instruction naming the provider and a cost cap.

## The upgrade program from Codex, MAI-UI and Qwen-Planner-Agent (DR-PX-2026-10-26-018, accepted 2026-10-26)

The owner's chat instruction of 2026-10-26 accepted `decisions/DR-PX-2026-10-26-018` for the registration of the upgrade program: 45 rows, REQ-PX-147..191, of which 27 are ADOPT (hardening, robustness, hygiene, the GUI agent's screenshot window, observation, human takeover, verifier and regression suite, and the planner harness's scenario adapter, skill ranking, benchmark, retrieval ranking, memory privacy and trace schema) and 18 are DEFERRED with activation text and the decision each waits for; seven proposed tasks that the ledger already owns are bound to PX-069..076, PX-087, PX-088, PX-090, PX-092, PX-097, PX-098, PX-117 and PX-140 as deltas. The source projects are reference only and clean-room; no code, prompt text, dataset or weight is copied, bundled or downloaded. The approval covers decisions D1 to D6 and nothing else: it does not accept the twelve open decisions of section 11 of the record, does not change a LOCKED row or ADR, and authorizes no spending on a live provider. The dossier task is DOC-PX-017.

## Agent workspace language for the desktop renderer (DR-PX-2026-11-03-019, accepted 2026-11-03)

The owner's chat instruction of 2026-11-03 accepted `decisions/DR-PX-2026-11-03-019` after seeing a mockup and a capture of the running app: the desktop renderer follows the reference product's layout, geometry and density as doc 65 records them (agent list 260, top bars 40, rows 30 with radius 8, unframed panes, the composer cap 840, chrome type 13/18), in Modbit's own neutral tokens (three achromatic surfaces from one base, the AFW-A11 alpha ladder, one blue accent), with the navigation entries in the agent list, quiet default buttons, and density rules for the conversation, composer, status row, banners and apps panel. It supersedes DR-PX-2026-10-24-016 in the scope its front matter names (the ZDL goal, ZDL-01..06, the geometry table and the fidelity gate; the Lucide icon table and the accessibility exceptions carry over), restores AFW-A03, A04, A05, A07 and the provenance clause of AFW-A11 in doc 65, and adds rows PX-192..194 (doc 62, owner `desktop`, M10, RELEASE_ZERO, iteration tier) and the dossier task DOC-PX-018. "Exactly like" is bounded by the clean-room posture of doc 65 section 2: no colour, icon, font, logo, theme file or string of the reference product is used. It relaxes none of AFW-A12, A13 or A14.

## Agent workspace screens (DR-PX-2026-11-04-020, accepted 2026-11-04)

The owner's chat instruction of 2026-11-04 accepted `decisions/DR-PX-2026-11-04-020` after finding the app merged under DR-PX-2026-11-03-019 did not match the mockup they approved ("there is no parity with cursor frontend - seems like old app is not deleted"; "Yes, remove it"): the desktop's screens are rebuilt to that mockup and the Fleet board is removed, with each of its capabilities given a home (the record's section 5.6). Send creates, starts and opens a task; a pending approval has one decision surface. REQ-EV-0037 and REQ-EV-0143 stay and are met by the agent list and the Approvals page. The clean-room posture, AFW-A12, A13 and A14 are unchanged; rows PX-195..197 are release-critical.

## The measured workspace (DR-PX-2026-11-11-021, accepted 2026-11-11)

The owner's chat instruction of 2026-11-11 accepted `decisions/DR-PX-2026-11-11-021` after rejecting a first draft drawn from memory ("the design would be not same"), choosing measurement of the two installed reference products ("capture screenshots and read app bundle"), approving the structure of the boards that followed ("Structure is right") and asking for the build and for the gaps to be closed. The desktop takes its geometry, density and structure from that measurement in Modbit's own tokens, icons and words: a 288 px task list of one-line rows, 45 px bars, a 768 px column, a one-line composer, a details rail, a pane dock and split view. Rows PX-198..218 are adopted for RELEASE_ZERO, PX-198 at iteration tier and the others release-critical; eight of them add protocol; REQ-PX-219 is deferred. The record supersedes DR-PX-2026-11-03-019 and DR-PX-2026-11-04-020 in the scope it names; AWS-07 to AWS-10, the clean-room posture, AFW-A12, A13 and A14 are unchanged.

## Request ids on a provider failure (DR-PX-2026-12-02-022, accepted 2026-12-02)

The owner's chat instruction of 2026-12-02 ("Accept it") accepted `decisions/DR-PX-2026-12-02-022` after reading the proposed text.

- **What changes.** A provider failure's typed diagnostic names the failed call's request ids in its existing `evidence_refs`:
  - `request:<task id>:<ordinal>`, Modbit's own id and the `x-modbit-request-id` the provider was sent;
  - `provider-request:<id>`, the provider's id, kept only when it is 1 to 128 printable ASCII characters.
- **Where they show.** The desktop's failure block shows them with Copy, and `modbit task status` prints them.
- **What does not change.** No protocol schema, persistence schema, main-process, policy or capability change; no class, code, retry flag or feature reads them.
- **Tier.** The Core part is release-critical, re-tiering PX-060's request-id slice; the rest of PX-060 stays iteration tier.

## The main-agent learning program (DR-PX-2026-12-09-023, accepted 2026-12-10)

The owner's chat instruction of 2026-12-10 ("Accept as recommended") accepted `decisions/DR-PX-2026-12-09-023`, drafted on the owner's instruction of 2026-12-09 and put to them with the question whether to accept it with the recommended choices of its section 10.

- **What changes.** Rows REQ-PX-220..239 join doc 62. PX-220..238 are tasks under the existing owners `core-runtime`, `eval-bench`, `memory`, `context-engine`, `skills` and `automation`; REQ-PX-239 is deferred. Learning changes four things only: orchestration parameters, symbolic knowledge, procedural skills and the harness configuration. Model weights are frozen.
- **Where it lives.** A new milestone M11 (after M5, M6 and M9) and a fourth derived release RELEASE_ONE that nests RELEASE_ZERO and requires the same gates. RELEASE_ZERO keeps the work items it had and its goal; doc 75 and `tools/check_dossier.py` G8 hold that.
- **What does not change.** The Policy Envelope, capability ceilings, approval and protected-effect rules, the secret broker and path policy, verification contracts, acceptance floors, gate and risk thresholds, reviewer isolation, EPR routing, benchmark scoring and the holdout are never editable by a candidate. No subsystem, canonical owner or pinned count of the sealed surface changes. MOD-JIT-001 and MOD-SKILL-001 stay EXPERIMENT.
- **What is not authorised.** Live spending: the record's decision 2 carried no recommendation, so no provider, model or cap is approved by it. Cross-customer learning from private code. Any target: PX-021's own record sets them after arm A.
- **Also accepted.** Academy inputs are synthetic fixtures and public repositories under MIT, Apache-2.0 or BSD licences, pinned by commit and not redistributed. A pinned trigger may roll a skill head, a harness configuration or the bundle back to its previous-good version without a person; promotion is never automatic.
