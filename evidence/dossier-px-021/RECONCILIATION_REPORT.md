# Main-agent learning program: repository reconciliation report (Phase 0)

> Retained evidence of the dossier task that registers DR-PX-2026-12-09-023. Dossier-only; never product proof.
> Read at `origin/main` 4425c73d on 2026-12-09 (the audits ran at 03f66b4b and every finding that the 18 later commits touch was re-read at 4425c73d).
> Method: static reading from the production caller to the storage or effector boundary, plus the graph, the task cards and the retained evidence bundles. Nothing was built or run for this report. A line marked *not verified* was not traced to the end.

## 1. State of the package

| Check | Result |
|---|---|
| `git rev-parse HEAD` (branch `dossier/main-agent-learning`) | 4425c73d, clean tree before this task |
| `python3 tools/check_dossier.py --manifest` | OK: 97 docs, 531 requirements effective, 18 ADR-R, 7 gates, 3 releases, manifest hashes verified |
| `python3 tools/graph.py status` | M0 to M9 COMPLETE; M10 IN_PROGRESS |
| `python3 tools/graph.py releases` | ALPHA READY 114/114; BETA READY 318/318; RELEASE_ZERO NOT_READY 485/555 |
| `python3 tools/graph.py gates` | EPR-GATE-A to G all TASKS_COMPLETE, 0 of 7 SATISFIED (no owner-approved threshold profile, so nothing is attested) |
| `python3 tools/graph.py goal` | exit 1: 22 items in progress, 50 NOT_STARTED, 0 BLOCKED |
| `python3 tools/graph.py ready` | startable now: PX-112, PX-139 and the in-progress rows; PX-103, PX-118 and PX-119 sealed COMPLETE since 03f66b4b |

Release blockers that this program touches and must not move: the seven gate attestations (owner threshold profile), M10.2 signing material, the live legs behind the gateway key, DOC-PX-011 and DOC-PX-012 (proposed records).

## 2. Decisions already taken that bound this program

| Decision | Status | What it means here |
|---|---|---|
| MOD-CORE-001, doc 81 | LOCKED | One runtime. No second scheduler, policy engine, memory, orchestration graph or tool runtime. |
| MOD-STATE-001 | LOCKED | Memory is not recovery. Learned knowledge never substitutes for protocol state, checkpoints or effect reconciliation. |
| MOD-AGENT-001 | LOCKED | Every delegation goes through transactional admission and capacity tickets. |
| MOD-ORCH-001 | REJECTED | No hidden fixed planner, builder, reviewer hierarchy. Specialists are instantiated per task. |
| MOD-SKILL-001 | EXPERIMENT | The evolution lab has no production self-modification. Default-on needs a measured lift on Modbit's own benchmark (doc 26). |
| MOD-SKILL-002 | LOCKED | A skill head changes only after real qualification, atomically, with rollback. |
| MOD-JIT-001 | EXPERIMENT | Task-conditioned adaptive harness or profile generation stays in shadow and evaluation. |
| ADR-R-049, 054 | LOCKED | The ConditionalExecutionPlan is the only executable conditional routing object; no branch is synthesized at run time. |
| ADR-R-044, 056 | LOCKED | Routing and workflow changes are evaluation-gated with a named holdout; gate calibration is judged independently of router gains. |
| ADR-R-051 | LOCKED | Empirical outcomes live in the separately versioned Outcome Statistics store (eval-bench), never in the Model Registry. |
| MOD-AUTO-002 | PROVISIONAL, in force | Scheduled work runs through the existing Scheduler under a principal, a ceiling and a budget; a model never creates or schedules one. |
| DR-PX-2026-10-19-014 | accepted | REQ-PX-140 (per-task harness refinement, lesson library) is DEFERRED, POST_ZERO. |
| DR-PX-2026-10-26-018 | accepted, registration only | REQ-PX-165 (persistent goals), 185 (episodic and prospective memory), 187 (idle consolidation proposer), 190 (planner routing role) are DEFERRED; each waits for a named owner decision. |
| DR-PX-2026-10-25-017 | accepted | Budgets are windows; the Core verifies edits itself. It does not authorize live-provider spending. |
| Owner instruction 2026-11-07 | standing | Capped live runs are allowed through the `live-core` and `live-evals` workflows (ceilings 15 and 25 USD per dispatch). Gate attestation and record ratification stay the owner's. |
| `tools/dossier_px.py` | tool rule | An ADOPT row must name ALPHA, BETA or RELEASE_ZERO, and RELEASE_ZERO includes every work item. Any new ADOPT row therefore grows Release Zero. |

## 3. The tasks named for inspection

Classification vocabulary of AGENTS.md. "Scripted" means the real Core, CLI, Git and stores with a scripted HTTP model; "live" means a real provider.

| Task | Graph | Classification | What the code does, and what the evidence proves |
|---|---|---|---|
| M6.3 admission | COMPLETE | PRODUCTION-WORKING | `agent.spawn` → `services/modbit-core/src/agent_tools.rs` → `spawn.rs`: profile, idempotency, depth (default 1), parent liveness, policy and budget, write conflict, work graph, capacity ticket, checkpoint and fork, start. Rollback is by compensation and is fault-injected at three stages only. *Not verified:* what reclaims a ticket and worktree if the Core dies between the fork and the admission append. |
| M6.5 result handoff | COMPLETE | PRODUCTION-WORKING, thin | `SubagentResultRecorded` carries status, summary, artifacts, evidence refs, risks and the branch. It carries no cost, duration or verification verdict, and `proposed_follow_ups` is always empty. The bundle says "the branches merge cleanly" but the test now discards both children; merging is proven by PX-119. |
| M6.7 continuation | COMPLETE | PRODUCTION-WORKING | Boot suspends runs and nodes; the parent's resume restarts children. The test kills the real process. |
| PX-116 budgets | COMPLETE | PRODUCTION-WORKING | Clamp, `max_children`, read scope and rollup are real; live leg 31 of 31. "SIGKILL between reservation and spawn" is an in-process abort, and the live leg shows a child spending 40 against a reservation of 6 (the cap bites one call late). |
| PX-118 worktree isolation | COMPLETE (sealed 99371870) | PRODUCTION-WORKING | Live leg 20 of 20; the reaper clause is scripted only. |
| PX-119 merge integration | COMPLETE (sealed c27691a4) | PRODUCTION-WORKING | `git.merge.*` tools, persisted merge transaction, boot recovery, parent completion gated on integrated children; external SIGKILL test on main. |
| PX-038 scope policy | COMPLETE | PRODUCTION-WORKING | Enforced in the loop; three actor-binding regressions were fixed after the first seal. |
| PX-039 repair policy | COMPLETE | PRODUCTION-WORKING | Acceptance text says 2/6/1/true/3; code and doc 28 say 2/12/1/true/3 (DR-PX-2026-10-25-017). Children hard-code three no-progress turns. |
| PX-040 harness contracts | COMPLETE | PRODUCTION-WORKING | Wiring points checked, not every clause. |
| EPR-011 counterfactual replay | COMPLETE | IMPLEMENTED-PARTIAL | Real: a fresh repository fetched from the snapshot ref, credential globs deleted, an isolated lease, observed versus estimated kept apart. It replays one alternative plan of one recorded request on command; no CLI or desktop caller and nothing runs it automatically. *Not verified:* that provider credentials are absent from the replay process environment. |
| EPR-012 Policy Lab | COMPLETE | IMPLEMENTED-PARTIAL | A candidate can change one thing: the list of quality floors (`benchmarks/policy-lab/src/lib.rs`, `Spec.floors`). It is scored by compiling plans against a statistics snapshot, with no model run, then checked once on a holdout snapshot. Canary, promote and rollback exist in the signed registry. The acceptance text lists nine parameter families; one is searched. `SearchPolicy` and `PromoteCanary` have no caller outside tests. |
| EPR-013 model × Skill statistics | COMPLETE | IMPLEMENTED-PARTIAL | The Solver key carries the skill set and `model@effort`; effort never varies and qualification reads an operator-supplied file. |
| EPR-015 Outcome Statistics | COMPLETE | IMPLEMENTED-PARTIAL | Immutable snapshots, materialized per session and on command only. Solver samples come only from published baseline bundles and carry no cost. No cross-session aggregate. |
| EPR-019 gate calibration | COMPLETE | IMPLEMENTED-PARTIAL | Real engine and gate against hidden oracles on 8 + 18 Rust cases (160 + 64 widened under PX-135). No approved threshold profile, so the release check fails by design. |
| M5.7 Skill Evolution Lab | COMPLETE (EXPERIMENT) | IMPLEMENTED-PARTIAL | A real, tested library: seal, consolidate, propose, qualify, promote, rollback. Nothing outside tests calls consolidate, propose, qualify or promote. The proposer is a template that appends one line; `qualify` is arithmetic over trials the caller supplies; there is no trial runner and no holdout. Its own ablation found no lift on the fixture. |
| PX-189 trace producer | COMPLETE | IMPLEMENTED-PARTIAL, one defect | The producer seals a redacted trace per ended run when `MODBIT_SKILL_LAB_DIR` is set. Defect, section 5.1. |
| PX-020 competence baseline | COMPLETE | PRODUCTION-WORKING (internal half) | 6 tasks × 3 trials on glm-5.3-flash at the M3 product: 12 of 18 verified (0.437 to 0.837), 0.704 USD. The public SWE-bench Verified half is open under DR-M3-005; no harness exists. |
| PX-021 competence gate | NOT_STARTED | SCAFFOLDED | A `TargetRecord` type and the four-axis `compare`. No targets, no record, no gate. Waits on M10.4. |
| PX-113 memory in prompt | COMPLETE | PRODUCTION-WORKING | Event-sourced items, selected every turn under an 800-token budget. |
| PX-114 exec-only projection | REAL_TESTING | IMPLEMENTED-PARTIAL | Section 4. |
| PX-184 four-axis benchmark | COMPLETE | IMPLEMENTED-PARTIAL | 40 tasks through the real CLI and Core; the retained baseline is a scripted model (40 of 40). |
| PX-186 memory ranking | COMPLETE | PRODUCTION-WORKING | The candidate ranking lost (14 of 16 against 16 of 16) and was reverted; `keyword-v1` stays. |
| PX-188 memory privacy | COMPLETE | PRODUCTION-WORKING, one gap | Section 5.2. |
| PX-133, PX-135 | REAL_TESTING | IMPLEMENTED-PARTIAL | Live runs incomplete: 0 escalation samples; the widened gate rejected 0 of 2 incorrect candidates and newly rejected 4 of 14 correct ones. |
| PX-136 live paired benchmark | NOT_STARTED | IMPLEMENTED-PARTIAL | A 90-trial live run exists (direct 25/30, cascade 27/30, critique 26/30), but both bindings are one model on a compatible gateway, not first-party. |
| PX-075 computer-use profile | NOT_STARTED | IMPLEMENTED-PARTIAL | The only built-in agent profile; code and tests are ahead of the row. |

## 4. PX-114's negative live trial

Live-core run 46947924846 (2026-12-02, main ac245287, gemini-3.8-flash, 30 tasks × 3 arms, cap 10 USD):

| Arm | Verified | Note |
|---|---|---|
| direct | 30 of 30 | |
| procedural | 30 of 30 | against direct: INCONCLUSIVE |
| exec_only | 8 of 30 | against procedural: −0.733 [−0.867, −0.567], WORSE |

Twenty-two exec_only runs did not end cleanly (19 waiting for an approval, 3 for an answer); most used all 40 turns. These are the Core's own stops, not provider errors. The harness had read those runs as zero tokens, so the token deltas are invalid and the spend was undercounted (reported 4.11 USD; estimated 9.8 to 22 USD). The harness and the meter were fixed in #268. The accuracy verdict stands: **the default stays direct**. The row stays REAL_TESTING until a re-run reports tokens for both arms; that re-run needs a cap the owner sets, because it may exceed the workflow's 15 USD ceiling. Nothing in this program promotes a cheaper projection, and the result is a caution for it: a projection that saves schema bytes cost 73 points of accuracy on easy tasks.

## 5. Defects found while reconciling

### 5.1 A trace is sealed VERIFIED before the request's outcome is known (PX-189, owner `skills`)

`services/modbit-core/src/skills.rs`, `trace_of_run` held its own definition of a verified run: the status of the last `VerificationRunRecorded` of any stage, read the moment the run ended. The accounting record already holds the one definition (`accounting.rs`: the candidate stands, the COMPLETION run PASSED with checks, no gate reject, no reviewer return, no review pending).

Exercised on the real Core on 2026-12-10 (`services/modbit-core/tests/px_189_trace_outcome.rs`, branch `fix/px-189-trace-outcome`):

- Reproduced. A candidate whose completion verification passed and whose acceptance gate required an independent review was sealed `VERIFIED` when its run ended, while the review was still pending, and stayed `VERIFIED` after the reviewer returned it (BLOCK). The lab counts such a trace as support for "accompanies verified completion".
- Reproduced, minor. For a run that completes in a repository with no checks, the trace said `verification_result: UNKNOWN` where the record says `NO_CHECKS`.
- Not reproduced. The first reading of this section, that a run with no verification run at all is sealed `VERIFIED` through the `verified = true` default, did not hold on any path exercised: `task.complete` always records a COMPLETION run (status `UNKNOWN` when there is nothing to check), and in the reviewed scenario the reviewer's own run left no run-end event, so it was never a trace.

Correction: the trace's outcome and verification status are read from `accounting::derive`; a completed run whose request is still open for review is held (in memory, at most 64) and sealed when the record settles, `FAILED` when the reviewer returns the candidate and `VERIFIED` when it passes. Still open after the correction: the constant task class `agent-run` and the empty `repository_revision` and `environment_revision` that doc 26 requires; a trace held for a pending review is lost if the Core restarts before the review ends (the producer starts at the log's tip, as before); a decision by a person after the trace is sealed does not change it.

Consequence: "verified trajectories" are the input to skill acquisition and to harness analysis. This is a correction in place under PX-189 and needs no new row.

### 5.2 Memory mutations by id are not scope-checked (PX-188, owner `memory`)

`memory_commands.rs::resolve_id` passes an id it cannot match in the task's scope chain through unchanged, and `memory.rs::promote` and `forget` load the item by id alone. A caller that holds a full id can therefore promote or forget an item outside its task's scopes. Today one Core serves one tenant and one user, so no second principal exists to exploit it; it becomes a boundary defect as soon as learning scopes separate tenants, repositories, workspaces and agents. Exercised on the real Core on 2026-12-10 and reproduced: a task in repository B deleted a curated item of repository A by its full id. Corrected in place under PX-188 on branch `fix/px-188-memory-mutation-scope` (the four mutations load an item only inside the acting task's scope chain); tenant binding of scope keys stays with the proposed PX-236.

### 5.3 Smaller drifts

- QUAL-PX-039 names repair defaults that DR-PX-2026-10-25-017 changed.
- `evidence/m6/M6.5/evidence.json` claims a merge the test no longer performs.
- PX-075 and PX-136 have code and runs ahead of NOT_STARTED rows.
- The local checkout at `/Users/mohsin/projects/modbit` was 18 commits behind `origin/main`.

## 6. Existing versus proposed capability matrix

"Exists" is what runs in production today. "Gap" is the first missing link. "Owner" is the existing canonical owner that would hold the work; no subsystem is added anywhere.

| # | Capability asked for | Exists today | Gap | Owner | Proposed row or binding |
|---|---|---|---|---|---|
| 1 | Decompose work with dependencies | `plan.update` steps form the WorkGraph, validated whole (unknown dependency, cycle, DONE needs evidence) | A child can be spawned on a node whose dependencies are open; a child's result never closes its node; evidence refs are unchecked strings | core-runtime | PX-220 |
| 2 | Delegate under admission, scope, budget and recovery | `agent.spawn` and seven sibling tools; PX-116, PX-118, PX-119 | None in the contract. Depth is 1 by default and stays so | core-runtime | reuse as is |
| 3 | Specialist capability profiles, instantiated and disposed | `AgentProfile` files that can only narrow authority; one built-in (`computer-use`) | No profile library; the parent sees a profile name only; `agent.spawn` has no structured acceptance criteria | core-runtime | PX-234 |
| 4 | Decide direct versus delegate from evidence | The system prompt says "work alone by default" | No recorded outcome that compares them; the rule is a compiled constant | core-runtime, eval-bench | PX-220, PX-221, PX-230 |
| 5 | Delegation outcome record | Events and a result envelope; child cost rolled up; the child's own request record has verified and first-pass success | Nothing joins the child's outcome to the delegation; no aggregate by profile, model or task family | core-runtime, eval-bench | PX-220, PX-221 |
| 6 | Failure-cause classification | Thirteen operational stop classes (`FailureClass`) from one deterministic classifier | No cause taxonomy (wrong decomposition, missing context, premature completion and the rest) | eval-bench | PX-222 |
| 7 | Repository model | Persisted exact, BM25, symbol, reference and import indexes bound to content hashes | Ownership, test mapping and co-change are in memory and heuristic; no package, build-system or schema nodes; no commit key | context-engine | PX-224 |
| 8 | Engineering domain model | Engineering Memory with kinds, scopes, confidence, TTL, supersession, redaction | An item cannot cite the files or symbols it is about, so it goes stale on any HEAD move; confidence never moves with outcomes; no trust tier; agent proposals need a person's edit to promote | memory | PX-223 |
| 9 | Workforce model | Outcome Statistics keyed by solver, escalation, reviewer and revision | No specialist or task-family key; per-session snapshots; solver cost always unknown | eval-bench | PX-221, PX-225 |
| 10 | Execution model, predicted versus verified | `RepairAttempt` hypotheses; `RequestProfiled.p_floor_success_bp` | No record of an expected outcome per plan step or delegation, and nothing compares a prediction with what was observed | core-runtime | PX-226 |
| 11 | Skill acquisition lifecycle | The lab library and the trace producer | No executor that runs arms, no model-backed proposer, no holdout, no Core or CLI promote path, no monitoring; the VERIFIED defect | skills | PX-189 correction, PX-227, PX-228, PX-229 |
| 12 | Typed procedural skills | Procedures run in the QuickJS isolate through the tool pipeline and the Kernel | A procedure has declared effects but no pre- or postconditions | skills, procedural-runtime | PX-228 |
| 13 | Harness optimisation | Policy Lab over one scalar; counterfactual replay of one plan; adaptive profile experiment (IMP-EV-0244, 0246: no benefit measured) | Prompt templates, the delegation rule, tool descriptions and context parameters are Rust constants, so no candidate can express them; no candidate is ever executed on tasks | prompt-compiler, eval-bench | PX-230, PX-231 |
| 14 | Training academy | Six-task live suite; 40-task scripted four-axis suite; 30 easy Python repairs | No task generator, no development, validation and holdout split, no orchestration scoring, no public benchmark harness | eval-bench | PX-232, PX-233, PX-020 public half, PX-239 |
| 15 | Bounded learning jobs | Automation firings logged before dispatch and finished once after a restart; host timers | No learning or consolidation job kind | automation | PX-235 |
| 16 | Learning scopes and data governance | Memory scopes Run to Organization; a redactor on every event payload | No tenant column on memory, indexes or traces; the repository scope key is a filesystem path; no global public-only scope; defect 5.2 | memory, effects-security | PX-236 |
| 17 | Prequalified orchestration shipped with the product | Nothing | No versioned learning-artifact bundle | eval-bench | PX-237 |
| 18 | Paired A to E benchmark with a holdout | Paired harness in `benchmarks/context-economics`; capped spend meter with held reserves (#268) | No suite large or hard enough, section 7 | eval-bench | PX-233, PX-238 |
| 19 | Durable objectives across restart | Tasks, plans, the WorkGraph and children survive a Core kill | Goals that span several user turns are REQ-PX-165, DEFERRED | core-runtime | not in this program unless the owner activates PX-165 |

## 7. What the existing numbers can and cannot support

| Suite | Size | Model | Result | Use as a baseline for this program |
|---|---|---|---|---|
| internal competence (PX-020) | 6 tasks × 3 | glm-5.3-flash, live | 12 of 18 | Too small; measured at the M3 product |
| four-axis (PX-184) | 40 | scripted | 40 of 40 | Regression only; a scripted model cannot show an orchestration gain |
| paired Python repairs (PX-114, PX-136) | 30 | gemini-3.8-flash, live | direct 30 of 30 and 25 of 30 | Saturated or near it; no room above the direct arm |
| gate calibration, retrieval, memory ranking | 26 to 224 | mixed | see section 3 | Guard rails, not task success |

No suite has a development, validation and holdout split, and no agent suite scores delegation. A ten-point gain cannot be seen on any of them. For a paired comparison, with a net gain of 0.10 and 15 to 25 percent of tasks changing outcome between arms, roughly 120 to 200 held-out tasks are needed for 80 percent power at the 5 percent level (McNemar approximation; the discordance range is an assumption, not a measurement). The proposed targets therefore cannot be tested, in either direction, until the academy corpus of PX-232 exists, and a current baseline in the sense of the mission is arm A measured on that corpus before any behaviour change is switched on.

Spend: on gemini-3.8-flash an easy direct run cost about 0.06 USD (4.11 USD over 68 read runs) and a run that used 40 turns about 0.4 to 1.4 USD. Harder, multi-agent tasks will sit toward the upper figure. At 0.3 to 1.5 USD a run, one arm over 200 holdout tasks is roughly 60 to 300 USD and five arms 300 to 1,500 USD, before any search over candidates. These are estimates from two data points on one flash-class model; a frontier model costs a multiple. Today's workflow ceilings are 15 and 25 USD per dispatch.

## 8. Research sources

| Source | Read | Mechanism taken | What it does not show |
|---|---|---|---|
| LangChain, persistent agents | yes (truncated at 40k characters) | Scoped file memory, scheduled consolidation from traces, failures turned into regression tests, offline evaluation after each change | No performance result |
| NeoCognition, symbolic world models | yes, in full | A world model in three parts built while working: a map of the environment, knowledge of the business, and programmatic skills with pre- and postconditions; learning is compressive; prediction questions test the model | Vendor-reported; accounting, computer use and customer service. No software-engineering benchmark |
| Meta-Harness, arXiv 2603.28052 | abstract in full, body truncated | An outer loop that proposes harness code from every prior candidate's source, scores and full traces; Pareto selection on accuracy and context cost; full traces beat summaries (50.0 against 34.9 median) | Search and final evaluation share the 89 TerminalBench-2 tasks; one proposer; the TerminalBench-2 gain is 1.7 points over the prior harness |
| Mismanaged Geniuses Hypothesis | yes, in full | The scaffold is the limit; widen the space of decompositions a model can express | A position piece with no ablation |
| Video yZS9o1nhwBw | title only ("Don't Train the Model, Evolve the Harness") | none | The content could not be read and nothing is taken from it |

None of the five reports a gain on repository-scale software engineering with a frontier model. The gain on Modbit's own suite is a hypothesis that the program measures; it is not assumed.
