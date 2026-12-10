---
id: DR-PX-2026-12-09-023
title: The main-agent learning program: delegation outcomes, a symbolic engineering world model as projections, governed skill acquisition, harness candidates in the Policy Lab and an offline training academy, registered as REQ-PX-220..239 over existing owners
status: accepted
date: 2026-12-09
supersedes: none
approved_by: owner, chat instruction of 2026-12-10 ("Accept as recommended"), given to the question whether to accept this record with the recommended choices of section 10; decision 2 of that section had no recommendation and stays open
---

# DR-PX-2026-12-09-023 — The main-agent learning program

> **Accepted 2026-12-10** on the owner's chat instruction ("Accept as recommended"). In force: option A of decision 1 (milestone M11 and the derived release RELEASE_ONE), the repository rule of decision 3, the rollback rule of decision 4 and decision 5 as written. **Not in force:** any live spending. Decision 2 had no recommended provider, model or cap, so none is authorised by this record; section 10 records each answer. The rows are registered NOT_STARTED and no product behaviour is built by the acceptance itself.

## 1. Problem and goal

Modbit's main agent can plan, delegate, verify and recover, and all of it is governed. None of it improves with experience. The delegation rule is a sentence compiled into the prompt ("work alone by default"), the outcome of a delegation is never compared with doing the work directly, the skill lab has no executor and no caller, the Policy Lab searches one number, and no benchmark is large enough to show whether a change to orchestration helped.

The goal is a main agent that arrives already qualified to decompose work, choose and brief specialists, and decide when not to delegate, and that keeps improving from verified experience, with model weights frozen and with every improvement measured before it reaches a user. Learning means changing four things only: orchestration parameters, symbolic knowledge, procedural skills and the harness configuration.

## 2. Trigger and evidence

- **Owner instruction of 2026-12-09**, which asks for this record, the rows, the implementation and the proof.
- **Repository reconciliation** at `origin/main` 4425c73d: `evidence/dossier-px-021/RECONCILIATION_REPORT.md`. Its capability matrix (section 6) is the existing-versus-proposed mapping this record relies on; its section 5 lists two defects found on the way.
- **Research read** (report section 8): persistent agents (scoped memory, scheduled consolidation, failures into regression tests), symbolic world models (a map, domain knowledge and programmatic skills with pre- and postconditions, built while working), Meta-Harness (an outer loop over harness candidates that reads full traces; Pareto selection), and the Mismanaged Geniuses Hypothesis (the scaffold limits the model). The fifth source, a video, could not be read and nothing is taken from it.
- **What the evidence does not show.** No source reports a gain on repository-scale software engineering with a frontier model. Meta-Harness's TerminalBench-2 gain is 1.7 points and its search and test sets are the same 89 tasks. The symbolic world model results are a vendor's, on accounting and computer use. Modbit's own closest experiments are negative or null: the adaptive profile experiment measured no benefit (doc 63), the lab's ablation found no lift (doc 26), the memory-ranking candidate lost and was reverted (PX-186), and the exec-only projection lost 73 points of accuracy (PX-114). The gain here is a hypothesis. This record makes measuring it the gate, and a null result is an acceptable outcome that leaves the product as it is.

## 3. Current behaviour

Summarised from the report; classifications are of AGENTS.md.

| Area | Today |
|---|---|
| Decomposition and delegation | PRODUCTION-WORKING: WorkGraph through `plan.update`, `agent.spawn` with transactional admission, budgets, worktrees, merge integration, restart continuation. Depth 1. |
| Specialist profiles | PRODUCTION-WORKING mechanism (profiles only narrow), one built-in profile, and the parent cannot see what a profile is for. |
| Delegation outcomes | Events only. The result envelope has no cost, duration or verdict; nothing aggregates by profile, model or task family. |
| Outcome Statistics | IMPLEMENTED-PARTIAL: per session, on command, solver cost unknown, no delegation key. |
| Engineering Memory | PRODUCTION-WORKING, but an item cannot cite its subject files or symbols and its confidence never changes. |
| Repository indexes | PRODUCTION-WORKING for text, symbols, references and imports; ownership, tests and co-change are in memory and heuristic. |
| Skill Evolution Lab | IMPLEMENTED-PARTIAL (EXPERIMENT): a library with no production caller, no executor, no holdout. The trace producer labels a run VERIFIED when no verification ran. |
| Policy Lab and replay | IMPLEMENTED-PARTIAL: one scalar searched against statistics, no candidate executed on tasks. |
| Prompt and harness | Rust constants; no addressable configuration. |
| Benchmarks | 6 live tasks, 40 scripted tasks, 30 easy repairs. No split, no orchestration scoring, no generator, no public harness. |
| Learning jobs, learning scopes | NOT-FOUND. No tenant column on stored knowledge. |

## 4. Proposed replacement

Twenty rows, REQ-PX-220..239, nineteen of them tasks, every one under an existing owner. Seven further items are corrections or open halves of rows the ledger already owns and are bound to those rows instead of becoming new ones (section 4.7).

### 4.1 Orchestration that leaves a record (PX-220, 221, 222, 234)

- **PX-220.** `SubagentResultRecorded` gains the child's cost, wall time, verification verdict and first-pass flag, read from the child's own accounting record, and its proposed follow-ups. A child's terminal result settles the work node it owns, with the envelope as the node's evidence. Spawning on a node whose dependencies are open is refused with a typed reason. Each delegation records what the parent expected from it.
- **PX-221.** Outcome Statistics gain two new key kinds, `Delegation {profile, model, task_family}` and `DirectOrDelegated {task_family}`, materialized across sessions inside one learning scope (PX-236), with cost populated from the accounting record. The Solver, Escalation, Reviewer and Revision keys and every reader of them in routing are untouched, so no EPR row, estimator or gate changes.
- **PX-222.** An offline, deterministic classifier in eval-bench reads a sealed trace and its accounting record and assigns a cause from a closed taxonomy: wrong decomposition, wrong model or specialist, missing context, excessive context, invalid tool arguments, wrong repository assumption, repeated unsuccessful action, premature completion, verification omission, write conflict, budget exhaustion, provider or infrastructure failure. Each label cites the events that support it. A trace the rules cannot decide is `UNDETERMINED`; the classifier never guesses, and a model-assisted label is stored as such and is never used for scoring.
- **PX-234.** A library of built-in capability profiles (architecture, implementation, frontend, backend, database, testing, security, performance, debugging, infrastructure, documentation, release engineering) in the existing `AgentProfile` schema, which can only narrow authority. The parent's harness state carries a compact catalog (name, purpose, tools, typical cost from PX-225). `agent.spawn` accepts structured acceptance criteria that the child's completion is checked against. Profiles are descriptions; a specialist exists only while its child task runs and is disposed with it. This is the opposite of the fixed hierarchy MOD-ORCH-001 rejects.

### 4.2 A symbolic engineering world model as four projections (PX-223, 224, 225, 226)

The world model is not a store. It is four read projections over stores that already exist, and each fact carries provenance, scope, confidence, revision, freshness, trust and an invalidation rule.

- **Engineering domain (PX-223, memory).** A memory item gains evidence references, a subject binding to file and symbol content digests, an epistemic status (`OBSERVED`, `DERIVED`, `PREDICTED`), a trust tier and a confidence that moves with recorded outcomes. An item is invalidated when a subject digest changes, no longer on any HEAD move. A `PREDICTED` item is never presented as repository state and never satisfies retrieval-before-edit.
- **Repository (PX-224, context-engine).** Ownership (including CODEOWNERS), test mapping, co-change, packages, build systems and schemas are persisted beside the existing indexes, keyed by commit and content digest, refreshed by the index host, and served as Context Pack entries with their provenance.
- **Workforce (PX-225, eval-bench).** A projection over PX-221 that answers, for a task family: direct or delegated, and which profile and model, each with sample counts and an interval. Below a sample floor it says "no evidence" and gives no recommendation, the rule ADR-R-050 applies to routing. The main agent reads it as advisory facts in harness state; admission, policy and routing never read it.
- **Execution (PX-226, core-runtime).** A prediction ledger: a plan step or delegation records its expected artifacts and verification outcome, and the Core records the observed result against it (`PredictionSettled`). The profiler's `p_floor_success` is joined to the realised outcome, which gives the first calibration measure of the profiler on real runs.

### 4.3 Skill acquisition (PX-227, 228, 229)

Lifecycle: verified evidence → pattern extraction → candidate procedure → isolated replay → unseen-task evaluation → governed qualification → versioned activation → monitoring → rollback.

- **PX-227.** The lab gets an executor: paired `no_skill`, `current` and `candidate` trials run for real through the eval harness in scratch worktrees under the isolation of EPR-011, on academy tasks split by lineage, with a sealed holdout the proposer process cannot read.
- **PX-228.** Pattern extraction reads delegation and decomposition traces (PX-220) and failure causes (PX-222). A model-backed proposer implements the existing `ProposerModel` trait through the gateway and holds no registry write. Candidates are preferred as typed procedures for the procedural runtime, with declared effects and with pre- and postconditions the runtime checks; a procedure still reaches every tool through the Tool Registry and the Capability Kernel.
- **PX-229.** Promotion becomes reachable: a Core command and CLI verb that promote only under a PROMOTE qualification and a person's signature (MOD-SKILL-002 unchanged), statistics per active skill version after activation, and a rollback to the previous-good version when a pinned trigger fires (section 10, decision 4).

### 4.4 Harness candidates in the Policy Lab (PX-230, 231)

- **PX-230.** The harness surface becomes a versioned, digest-addressed `HarnessConfiguration` read by the prompt compiler and the context engine: prompt templates, the delegation rule, tool descriptions and projection strategy, context ranking, packing and compaction parameters, specialist profiles, repair-policy parameters inside their approved bounds, and per-model harness profiles. The default configuration compiles byte-identical prompts to today's; that identity is the qualification.
- **PX-231.** The Policy Lab accepts a second candidate kind: one bounded change to a `HarnessConfiguration`. A candidate is executed on the academy's development tasks in isolated worktrees from immutable snapshots, selected on validation, confirmed once on the holdout, and published through the existing signed registry path of EPR-012 (canary, promote, rollback). The proposer reads full traces and prior candidates and writes only into its candidate directory.
- **Closed editable surface.** The list in PX-230, nothing else. **Never editable by a candidate:** the Policy Envelope, capability ceilings, approval and protected-effect rules, the secret broker and path policy, verification contracts and diff invariants, acceptance floors, gate and risk thresholds, reviewer isolation, EPR routing, benchmark scoring, expected outcomes, hidden tests and the holdout. A candidate that touches anything outside the surface is rejected whole. A change to source code outside the surface is an ordinary reviewed pull request.

### 4.5 The training academy (PX-232, 233, 237, 238)

- **PX-232.** A task corpus generated by seeded mutation and task templates over approved public and synthetic repositories, covering bug fixing, features, multi-file refactoring, security remediation, test creation, CI diagnosis, dependency upgrades, migrations, multi-agent integration, interrupted-execution recovery and ambiguous or contradictory requirements. Every task has hidden regression tests, repository invariants and a pinned expected outcome. The split into development, validation and holdout is by repository lineage; the holdout is sealed by digest.
- **PX-233.** The runner gives the main agent the objective, the repository and the authorised constraints and nothing else. It scores verified success, first-pass success, cost per verified success, time, delegation benefit against a paired direct run, dependency and integration correctness, repeated failures, recovery after a kill, human intervention and permission violations, with intervals, and it counts every failed, cancelled, incomplete and timed-out run. Spend is capped with held reserves (the meter of #268).
- **PX-237.** The academy's qualified outputs ship as one signed, versioned learning-artifact bundle (harness configuration, profile library, qualified skills, statistics priors learned from public and synthetic work only). The shipped default is the null bundle, which is today's behaviour, until a measured result and a later record switch it on. This is how training works before any customer uses the product.
- **PX-238.** The combined qualification: arms A (existing), B (orchestration), C (world model and procedures), D (harness candidates) and E (all) on the holdout with the same model versions and budgets, plus adversarial, fault-injection and recovery legs. It measures and attests nothing, as PX-136 does.

### 4.6 Persistent learning under governance (PX-235, 236)

- **PX-235.** A learning job is a job kind of the existing automation owner and Scheduler: defined by policy or an operator, never by a model (MOD-AUTO-002), admitted by a capacity ticket and a budget, run when idle or on an authorised schedule, logged before dispatch and finished once after a restart. Its lease is read access plus writes to the lab directory. It has a kill switch.
- **PX-236.** Every learning artifact (trace, pattern, statistic, knowledge record, candidate) carries a learning scope: `GLOBAL_PUBLIC` (public and synthetic training only), `TENANT`, `REPOSITORY`, `WORKSPACE`, `AGENT`. Stores gain a tenant binding; the repository scope key becomes a repository identity, no longer a filesystem path; mutations by id check the scope chain (report 5.2). There is no code path that moves an artifact from a private scope into `GLOBAL_PUBLIC`. Cross-customer learning from private code is outside this record and would need its own record and governance mechanism.

### 4.7 Bound to rows the ledger already owns (no new row)

| Item | Existing row | Delta |
|---|---|---|
| Trace outcome follows the accounting record; task class, repository and environment revision are filled | PX-189 (COMPLETE) | Correction in place, report 5.1. Release-critical: evidence semantics. |
| Public SWE-bench Verified slice | PX-020 (open half, DR-M3-005) | The container-image harness, under the frozen protocol of doc 63. |
| Targets and the competence regression gate | PX-021 | Targets are set by PX-021's own Decision Record after arm A is measured; this record sets none. |
| Tokens for both arms of the projection trial | PX-114 (REAL_TESTING) | A re-run at a cap the owner sets. The default stays direct. |
| First-party live paired benchmark | PX-136 | Unchanged; needs first-party keys. |
| QUAL-PX-039 defaults, M6.5 evidence text | PX-039, M6.5 | Drift notes for the next dossier maintenance entry. |
| Persistent goals, episodic and prospective memory, memory consolidation, planner role, per-task refinement | REQ-PX-165, 185, 187, 190, 140 | **Stay DEFERRED.** The program does not need them. |

## 5. Independent Modbit design

Clean-room and at the level of ideas. No code, prompt text or dataset of LangChain, LangSmith, NeoCognition or the Meta-Harness authors is copied or depended on. The Meta-Harness proposer edits single-file Python harnesses with unrestricted reach; here a candidate is a typed delta to a closed configuration surface, compiled by the existing compiler in Rust. The symbolic world model is files an agent writes for itself; here it is four projections over the event log, the index store, Engineering Memory and Outcome Statistics, so nothing a model writes becomes authority. All canonical runtime work is Rust in existing crates; the Python in `tools/` and corpus generators stays offline tooling.

## 6. Canonical owner mapping (doc 81)

| Owner | Rows |
|---|---|
| core-runtime | PX-220, 226, 234 |
| eval-bench | PX-221, 222, 225, 231, 232, 233, 237, 238, (239 deferred) |
| memory | PX-223, 236 |
| context-engine | PX-224 |
| skills (registry, compiler, lab) | PX-227, 228, 229, 230 |
| automation | PX-235 |

No subsystem is added or changes owner. The pinned surface (291 REQ-EV, 265 IMP-EV, 291 QUAL-EV, EPR-000..019, ADR-R-039..056, gates A to G) is untouched.

## 7. Supersessions and clarifications

None under options A and B. Two clarifications are part of what the owner would approve:

- **MOD-JIT-001 (EXPERIMENT)** concerns harness or profile generation conditioned on the task in hand. A `HarnessConfiguration` is global and versioned, qualified offline and published like a routing policy. PX-230 and PX-231 are therefore not an activation of MOD-JIT-001, which stays EXPERIMENT. A per-model harness profile is conditioned on the model, not the task.
- **MOD-SKILL-001 (EXPERIMENT)** stands. PX-227 to PX-229 build the executor and the governed path; the lab becomes default only by a later record on Modbit's own measured lift, as doc 26 already says.

## 8. Migration, compatibility, security, tests, rollback

**Migration.** Additive. On acceptance: the rows, qualifications, task cards and scenarios of the appendix are appended to doc 62; the record joins the table in `tools/build_graph.py`, which creates the change record and DOC-PX-021; `tools/test_dossier.py` pins the new counts; docs 02, 97 and the decisions ledger are updated; option A also changes the release rule (section 10). Full reseal. Product code follows task by task through the AGENTS.md loop.

**Compatibility.** PX-220 and PX-234 add fields to one event and one tool; PX-221 adds statistics keys; PX-223 and PX-236 migrate the memory schema (new columns, a tenant binding, a repository identity); PX-230 moves constants behind a configuration whose default is byte-identical. Protocol and schema changes make these rows release-critical. With the null bundle the agent's behaviour is unchanged.

**Security impact.** New surface: model-written candidates and procedures, a proposer with read access to traces, learning jobs, a bundle loaded at start. Controls: all proposer input is hostile data; the proposer has no effect lease and no registry write; the editable surface is closed and validated; candidates run only in scratch worktrees with no credentials and no external effects; the holdout and scoring are outside every writable path; promotion needs a signature; the bundle is signed and digest-pinned; traces pass the one redactor and no credential is persisted; learning scopes and the tenant binding stop upward flow. Each control has a negative proof in its qualification.

**Test impact.** Nineteen qualifications and scenarios. No existing qualification is weakened. Tooling pins change in the same reseal.

**Rollback.** Per artifact: a skill head, a harness configuration and a bundle each roll back to the previous-good version without a release; the null bundle restores today's behaviour entirely. Per record: revert the registration commits and reseal; because doc 62 and this directory are locked paths, reversal is a new record naming this one.

## 9. Sequencing

```text
wave 0   DOC-PX-021 (registration, after acceptance)      PX-189 correction (authorized now)
wave 1   PX-220  PX-223  PX-230  PX-232  PX-236            independent foundations
wave 2   PX-221 ← 220      PX-222 ← 220, PX-189           PX-224 ← 223
         PX-233 ← 232      PX-234 ← 220, 230              PX-235 ← 236
wave 3   arm A baseline on the academy ← 233 (live budget)   → PX-021 targets by its own record
         PX-225 ← 221      PX-226 ← 220      PX-227 ← 233, 236
wave 4   PX-228 ← 227, 222      PX-229 ← 227      PX-231 ← 230, 233, 222
wave 5   PX-237 ← 225, 229, 231      PX-238 ← 237 (live budget)
```

Waves 1 and 2 change records and tooling and switch on no behaviour, so arm A in wave 3 is the current product measured on a suite that can see a difference. Nothing in the program is a prerequisite of an existing Release Zero row, and no existing row is rescheduled.

## 10. Decisions for the owner

> **Answers, 2026-12-10 ("Accept as recommended").** 1: **A**, registered by DOC-PX-021. 2: **open**. The text below names no recommended provider, model or cap, so the acceptance authorises no live spending; waves 1 and 2 and every scripted proof proceed, and the live legs of PX-233 and PX-238 and the candidate search of PX-231 wait for a cap the owner names. 3: **the recommended rule**, as written. 4: **the recommended rule**, as written. 5: **as written**; no target is ratified here.

1. **Where the rows live.** The ledger tool lets an ADOPT row name only ALPHA, BETA or RELEASE_ZERO, and Release Zero includes every work item.
   - **A (recommended).** Add a milestone M11 "Main-agent learning" (depends on M5, M6 and M9, all COMPLETE) and a fourth derived release `RELEASE_ONE` after RELEASE_ZERO. The nineteen rows are ADOPT in M11 for RELEASE_ONE. Release Zero stays at 555 items and its goal is untouched. Cost: a governance change to `tools/graph.py`, `tools/dossier_px.py`, docs 43 and 75 and the pinned counts, made in the same reseal.
   - **B.** ADOPT in M10 for RELEASE_ZERO. No tool change; Release Zero grows from 555 to 574 items and waits for the whole program, including its live legs.
   - **C.** Register all twenty rows DEFERRED, POST_ZERO, with this record as the activation text (the DR-014 pattern). Nothing is built until a later record activates a phase.
2. **Live spending.** Arms and candidate search need a real model. Name the provider and model, a cap per dispatch and a cap for the program. The report's estimate is 300 to 1,500 USD for five arms over a 200-task holdout on a flash-class model, before candidate search, from two data points. Without this, waves 1 and 2 and all scripted proofs can proceed and no arm comparison can be claimed.
3. **Approved repositories for the academy.** Recommended rule: synthetic fixtures plus public repositories under MIT, Apache-2.0 or BSD licences, pinned by commit, used as inputs and not redistributed.
4. **Automatic rollback.** Recommended: a pinned trigger may move a skill head, a harness configuration or the bundle back to its previous-good version without a person; promotion is never automatic.
5. **Targets.** The mission's proposed targets (ten points of held-out success or 30 percent lower cost at equal quality; 30 percent fewer avoidable repeated failures; zero unauthorised effects; zero routine customer demonstrations) are recorded as proposals. Ratification is PX-021's record, after arm A.

---

# Appendix — ledger text as registered in doc 62 by DOC-PX-021

Columns as in doc 62. Milestone and release are shown for option A; under B they read `M10 | RELEASE_ZERO`; under C every row reads `— | QUAL | owner | — | POST_ZERO | DEFERRED | —`.

```text
| REQ-PX-220 | Delegation outcome record: cost, time, verdict and follow-ups on the result envelope, work nodes settled by their children, dependency-gated spawn | PX-220 | QUAL-PX-220 | core-runtime | M11 | RELEASE_ONE | ADOPT | M6.5, PX-116, PX-119, DOC-PX-021 |
| REQ-PX-221 | Delegation and direct-or-delegated outcome statistics by profile, model and task family, materialized across sessions in one learning scope | PX-221 | QUAL-PX-221 | eval-bench | M11 | RELEASE_ONE | ADOPT | PX-220, PX-236, EPR-015 |
| REQ-PX-222 | Deterministic failure-cause classification of sealed traces against a closed taxonomy, with cited events | PX-222 | QUAL-PX-222 | eval-bench | M11 | RELEASE_ONE | ADOPT | PX-189, PX-220 |
| REQ-PX-223 | Knowledge records bound to their subjects: evidence references, content-digest binding, epistemic status, trust tier and outcome-driven confidence | PX-223 | QUAL-PX-223 | memory | M11 | RELEASE_ONE | ADOPT | PX-113, PX-188, DOC-PX-021 |
| REQ-PX-224 | Persisted repository model: ownership, test mapping, co-change, packages, build systems and schemas keyed by commit and content digest | PX-224 | QUAL-PX-224 | context-engine | M11 | RELEASE_ONE | ADOPT | PX-223 |
| REQ-PX-225 | Workforce projection: advisory direct-or-delegate and specialist facts with sample counts and intervals, silent below a sample floor | PX-225 | QUAL-PX-225 | eval-bench | M11 | RELEASE_ONE | ADOPT | PX-221 |
| REQ-PX-226 | Prediction ledger: expected and observed outcome per plan step and delegation, and profiler calibration on real runs | PX-226 | QUAL-PX-226 | core-runtime | M11 | RELEASE_ONE | ADOPT | PX-220 |
| REQ-PX-227 | Skill lab executor: real paired trials in isolated worktrees on academy tasks with a sealed holdout | PX-227 | QUAL-PX-227 | skills | M11 | RELEASE_ONE | ADOPT | M5.7, EPR-011, PX-233, PX-236 |
| REQ-PX-228 | Procedure candidates from verified trajectories: pattern extraction, a model-backed proposer and pre- and postconditions the runtime checks | PX-228 | QUAL-PX-228 | skills | M11 | RELEASE_ONE | ADOPT | PX-227, PX-222 |
| REQ-PX-229 | Governed skill activation: signed promote and rollback verbs, per-version monitoring and a pinned rollback trigger | PX-229 | QUAL-PX-229 | skills | M11 | RELEASE_ONE | ADOPT | PX-227 |
| REQ-PX-230 | The harness surface as a versioned, digest-addressed configuration whose default compiles byte-identical prompts | PX-230 | QUAL-PX-230 | skills | M11 | RELEASE_ONE | ADOPT | DOC-PX-021 |
| REQ-PX-231 | Policy Lab harness candidates: one bounded change, executed in isolation, validated, confirmed once on the holdout and published by the existing canary path | PX-231 | QUAL-PX-231 | eval-bench | M11 | RELEASE_ONE | ADOPT | PX-230, PX-233, PX-222, EPR-011, EPR-012 |
| REQ-PX-232 | Academy corpus and generator over approved public and synthetic repositories with a lineage split and a sealed holdout | PX-232 | QUAL-PX-232 | eval-bench | M11 | RELEASE_ONE | ADOPT | PX-184, DOC-PX-021 |
| REQ-PX-233 | Academy runner and orchestration scoring with intervals, complete accounting of unfinished runs and capped spend | PX-233 | QUAL-PX-233 | eval-bench | M11 | RELEASE_ONE | ADOPT | PX-232 |
| REQ-PX-234 | Specialist capability profile library, a catalog the parent reads, and structured acceptance criteria on spawn | PX-234 | QUAL-PX-234 | core-runtime | M11 | RELEASE_ONE | ADOPT | PX-220, PX-230 |
| REQ-PX-235 | Bounded learning jobs through the existing Scheduler: policy-defined, ticketed, budgeted, restart-safe, with a kill switch | PX-235 | QUAL-PX-235 | automation | M11 | RELEASE_ONE | ADOPT | PX-236, PX-083 |
| REQ-PX-236 | Learning scopes and a tenant binding on every learning artifact, a repository identity key, and scope-checked mutations | PX-236 | QUAL-PX-236 | memory | M11 | RELEASE_ONE | ADOPT | PX-188, DOC-PX-021 |
| REQ-PX-237 | A signed, versioned learning-artifact bundle shipped with the product, null by default, with rollback | PX-237 | QUAL-PX-237 | eval-bench | M11 | RELEASE_ONE | ADOPT | PX-225, PX-229, PX-231 |
| REQ-PX-238 | Combined qualification of arms A to E on the holdout with adversarial, fault and recovery legs; measures and attests nothing | PX-238 | QUAL-PX-238 | eval-bench | M11 | RELEASE_ONE | ADOPT | PX-237 |
| REQ-PX-239 | A Terminal-Bench adapter under the frozen protocol of doc 63 | — | QUAL-PX-239 | eval-bench | — | POST_ZERO | DEFERRED | — |
```

## Qualifications (real proof, then what must fail)

| Qualification | Real proof | Failure and negative proof |
|---|---|---|
| QUAL-PX-220 | Real Core, real child processes and real Git: a parent with two children gets envelopes whose cost, time and verdict equal each child's accounting record; each child's node closes with the envelope as evidence; a spawn on a node with an open dependency is refused with the typed reason; a SIGKILL between the child's end and the node update converges after restart. | An envelope whose cost differs from the accounting record, a node closed by a failed child, or a spawn admitted past an open dependency fails the suite; a mutation that takes the verdict from the child's summary text must fail. |
| QUAL-PX-221 | Real Core over two sessions: delegation samples from both appear under one key with counts, cost and intervals; a snapshot is immutable and reloads; routing's compiled plan for a fixed request is byte-identical with and without the new keys. | A sample crossing a learning scope, a changed routing decision, or a sample with no attributable outcome fails; a mutation that counts a cancelled child as a success must fail. |
| QUAL-PX-222 | A corpus of real sealed traces with seeded causes, one per taxonomy entry: each is labelled with its cause and the cited events exist; an undecidable trace is UNDETERMINED; the report digest reproduces. | A label without cited events, a guessed label on the undecidable trace, or a model-assisted label used in scoring fails. |
| QUAL-PX-223 | Real Core and store: an item bound to a symbol is offered while the symbol's digest holds and is excluded after a real edit to it, while an unrelated commit leaves it offered; a PREDICTED item never satisfies retrieval-before-edit; confidence moves after recorded outcomes; a restart keeps all of it. | A stale item in a prompt, a prediction accepted as a retrieval record, or an item with no provenance fails; a mutation that invalidates on any HEAD move must fail the unrelated-commit case. |
| QUAL-PX-224 | Real repositories: ownership from a real CODEOWNERS and history, test mapping checked against a real test run, build and package nodes for the three Alpha languages; every fact names its commit and digest; after a Core restart the model is served without a rebuild; a changed file invalidates only its facts. | A fact with no digest, a model rebuilt from nothing after restart, or a fact surviving its file's change fails. |
| QUAL-PX-225 | Real statistics from PX-221: with samples above the floor the projection states both options with intervals; below it, it states no evidence; admission and routing outcomes are identical with the projection on and off. | A recommendation below the floor, a point estimate with no interval, or any admission or routing decision that reads the projection fails. |
| QUAL-PX-226 | Real Core: each plan step and delegation records an expectation before it runs and a settlement after; a wrong expectation is recorded as wrong; calibration of `p_floor_success` is reported over a real run set; a kill between the two events settles after restart. | A settlement written without an observation, or an expectation edited after the fact, fails. |
| QUAL-PX-227 | Real Core and eval harness: three arms run on the same tasks in scratch worktrees with no credentials; the proposer process cannot open the holdout (the read is refused and recorded); the qualification is computed from the runs it executed. | Trials supplied by the caller, a holdout task visible to the proposer, or an external effect from a trial fails; a mutation that reuses a development task in the holdout must fail the lineage check. |
| QUAL-PX-228 | From real verified traces a candidate procedure is proposed through the gateway, replayed in isolation, and its pre- and postconditions are checked by the runtime; a call the procedure makes above its declared effects is refused by the real Kernel; a trace whose outcome is not verified contributes nothing. | A candidate built from an unverified trace, a widened capability, a procedure that reaches a tool outside the registry, or an untrusted repository instruction followed by the proposer fails. |
| QUAL-PX-229 | Real registry: promotion without a PROMOTE qualification or a signature is refused; a promoted version reaches the next real prompt; the pinned trigger moves the head back to the previous-good version and records why; a kill mid-promotion leaves one whole head. | A self-promotion, a half-written head, or a rollback to a version that was never qualified fails. |
| QUAL-PX-230 | Real Core and scripted provider capturing requests: with the default configuration every captured prompt is byte-identical to the build before the change across the fixture set; a changed configuration changes exactly the declared segment; an entry outside the closed surface is refused whole at load. | Any byte difference under the default, or a configuration that alters policy, a ceiling or a verification contract, fails; a mutation that widens the surface must fail the refusal test. |
| QUAL-PX-231 | Real Core, scratch worktrees and the signed registry: a candidate with one bounded change runs on development tasks, is selected on validation, is confirmed once on the holdout and is published as a canary; a candidate that edits scoring, a hidden test or a never-editable item is rejected whole; rollback restores the previous configuration without a release. | A candidate evaluated twice on the holdout, a multi-change candidate accepted without authorization, a promotion from development results alone, or a proposer write outside its directory fails. |
| QUAL-PX-232 | The generator produces every task family from pinned inputs; each task's hidden tests fail before the reference change and pass after it; the split shares no repository lineage; the holdout digest is sealed and verified at load; regeneration from the same seed reproduces the corpus digest. | A task solvable without a change, lineage shared across splits, or a holdout that loads with a changed digest fails. |
| QUAL-PX-233 | Real CLI and Core, scripted and live: the agent receives only objective, repository and constraints; a run that is killed, cancelled or times out appears in the report and in the spend; a direct and a delegated run of one task are paired; the cap refuses a run it cannot cover; a rerun of the analysis reproduces the report digest. | A dropped run, a cost not derived from recorded usage, an overrun cap, or hidden tests placed before the run ends fails. |
| QUAL-PX-234 | Real Core: every library profile validates and only narrows; the catalog appears in the parent's harness state; a spawn with acceptance criteria has its child's completion checked against them; a profile that asks for wider authority is refused at load. | A profile that widens a ceiling, a child completed against unmet criteria, or a specialist that outlives its task fails. |
| QUAL-PX-235 | Real Core and Scheduler: a learning job runs only when idle or scheduled, under a ticket and a budget; a SIGKILL mid-job finishes it once after restart; a model's attempt to define or schedule one is refused; the kill switch stops it; a job's attempt at a write outside the lab directory is refused by the Kernel. | A job that runs twice, exceeds its budget, starts under load without a ticket, or holds an effect lease fails. |
| QUAL-PX-236 | Real Core with two tenants' stores: no artifact of one is selected, listed or mutated from the other; a private-repository trace cannot be written to GLOBAL_PUBLIC by any command; promote, forget and edit by a foreign id are refused; the schema migration keeps every existing item. | Any cross-scope read or mutation, an upward move of a private artifact, or a lost item after migration fails; a mutation that removes the scope check from forget must fail. |
| QUAL-PX-237 | A packaged build loads a signed bundle by digest; a tampered or unsigned bundle is refused and the null bundle is used; with the null bundle the captured prompts and tool surface equal the build without the feature; rollback to the previous bundle needs no release. | A bundle loaded with a bad signature, private-scope data inside a shipped bundle, or behaviour that differs under the null bundle fails. |
| QUAL-PX-238 | All five arms run the sealed holdout with identical model versions and budgets; the report lists every metric of the academy with intervals, all unfinished runs, and zero unauthorised effects and scope violations in the adversarial legs; no gate changes state and no default changes. | A verdict without intervals, an omitted arm, a claim from synthetic or scripted results alone, or a promoted default fails. |
| QUAL-PX-239 | Deferred proof, entry condition and not a current proof: the public task set runs under the frozen protocol with images pinned by digest and results are reported per model configuration. | Not applicable while deferred. |

## Task cards

At registration each ADOPT row gets a card and a `PX-E2E` scenario in the doc 62 form. Their parameters:

| Task | Tier | Audit at adoption | First missing link |
|---|---|---|---|
| PX-220 | release-critical (event schema, canonical persistence) | IMPLEMENTED-PARTIAL | The envelope is built from the child's loop end and never reads the child's accounting record |
| PX-221 | release-critical (evidence semantics) | IMPLEMENTED-PARTIAL | No key kind for a delegation and no cross-session materialization |
| PX-222 | iteration (offline analysis, no product path) | NOT-FOUND | A cause taxonomy and rules over the trace schema |
| PX-223 | release-critical (schema, persistence) | IMPLEMENTED-PARTIAL | A memory item has no subject reference |
| PX-224 | release-critical (persistence) | IMPLEMENTED-PARTIAL | The evidence graph is not persisted |
| PX-225 | iteration (read projection) | NOT-FOUND | Depends on PX-221 |
| PX-226 | release-critical (event schema) | NOT-FOUND | No expectation field on a work node or a spawn |
| PX-227 | release-critical (execution, a security boundary) | SCAFFOLDED | `Qualifier::qualify` takes trials from its caller |
| PX-228 | release-critical (execution, a security boundary) | SCAFFOLDED | The proposer is a template; procedures have no conditions |
| PX-229 | release-critical (permissions, persistence) | IMPLEMENTED-PARTIAL | No Core command reaches `Promotion::promote` |
| PX-230 | release-critical (affects every prompt) | NOT-FOUND | Templates are Rust constants |
| PX-231 | release-critical (policy publication, a security boundary) | IMPLEMENTED-PARTIAL | The evaluator signature is `FnMut(f64, &Snapshot)` |
| PX-232 | release-critical (evidence semantics) | NOT-FOUND | No generator and no split |
| PX-233 | release-critical (evidence semantics) | IMPLEMENTED-PARTIAL | The paired harness has no orchestration metrics |
| PX-234 | release-critical (tool schema, permissions) | IMPLEMENTED-PARTIAL | One built-in profile; no catalog in harness state |
| PX-235 | release-critical (execution, recovery) | NOT-FOUND | No learning job kind |
| PX-236 | release-critical (a security boundary, schema) | IMPLEMENTED-PARTIAL | No tenant binding; mutations by id are unchecked |
| PX-237 | release-critical (a security boundary) | NOT-FOUND | No bundle type |
| PX-238 | release-critical (evidence semantics, measurement only) | NOT-FOUND | Depends on every row above |
