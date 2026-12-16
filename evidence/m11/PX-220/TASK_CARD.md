# PX-220 task card - delegation outcome record

Requirement: REQ-PX-220 (DR-PX-2026-12-09-023 section 4.1). Qualification: QUAL-PX-220 / PX-E2E-220. Owner: core-runtime. Tier: release-critical (event schema, canonical persistence).

Graph status: REAL_TESTING (2026-12-16). `tools/graph.py` is the only status writer; this card records the work and claims no status. The work of 2026-12-10 was built on a stacked branch on the owner's instruction of that day and merged on 2026-12-11; the section "2026-12-16" below supersedes what it corrects.

## Audit at start

- Classification: IMPLEMENTED-PARTIAL.
- Traced: `agent.spawn` (`services/modbit-core/src/agent_tools.rs`) -> `spawn::admit` -> the child's loop -> `spawn::record_result` at the loop's end (`runtime.rs`) -> `SubagentResultRecorded` on the parent's log -> `agent.wait` / `agent.result`.
- First missing link: `record_result` built the envelope from the child's loop end and harness state and never read the child's accounting record. `proposed_follow_ups` was always empty. Nothing settled the work node the child owned: it stayed ACTIVE after the child ended. `admit` set the node ACTIVE without looking at the dependencies the spawn named.

## Built

- `crates/domain/src/agent.rs`: `DelegationOutcome` (cost, subtree cost, tokens, wall time, verification verdict, verified, first pass, final outcome, review pending, repair turns, accounting version); `SubagentResult` gains `outcome`, `work_node`, `expected_artifacts`, `expected_verification`.
- `crates/domain/src/task.rs`: `SubagentResultRecorded` gains `outcome`, `proposed_follow_ups`, `work_node`. Additive, defaulted and omitted when empty: an older log replays unchanged.
- `services/modbit-core/src/spawn.rs`:
  - `delegation_outcome` reads `accounting::derive` for the child, the derivation every other reader of the record uses.
  - `settlement`: DONE only when the record says verified with no review under way; FAILED for a failed child; BLOCKED with the reason for a child that completed unverified or was cancelled; a waiting, parked or budget-exhausted child settles nothing. The envelope (`result:<ref>`) is the node's evidence. The node change is in the same append as the envelope.
  - `open_dependencies` and step 4c of admission: a spawn that names a dependency that is not DONE is refused `WORK_DEPENDENCY_OPEN` at stage `WORK_GRAPH`, before capacity, worktree or lease are taken.
- `services/modbit-core/src/runtime.rs` and `crates/core-runtime/src/harness.rs`: `task.complete` accepts `follow_ups` (at most 8, 400 characters each); the accepted completion's follow-ups reach the envelope.
- `services/modbit-core/src/agent_tools.rs`: `agent.wait` and `agent.result` return `outcome` and `work_node`.

Expectation: the parent's `expected_artifacts` and `verification` from the spawn are copied from the node into the result object beside what was observed. The per-step prediction ledger is PX-226.

## Proof (local, macOS arm64; real Core process, socket, SQLite store, real Git worktrees, real verification commands, priced registry; scripted model)

`services/modbit-core/tests/px_220_delegation_outcome.rs`:

- `qual_px_220_a_delegation_records_its_cost_and_verdict_and_settles_the_node_it_owned`: three children. Each envelope's cost, subtree cost, tokens, verdict, first-pass flag and final outcome equal the child's `GetRequestOutcome` record. The verified child's node is DONE with the envelope as evidence and its follow-up carried. The child whose check fails does not close its node. A spawn depending on that open node is refused `WORK_DEPENDENCY_OPEN`, leaves no node and the model is told; a spawn depending on the DONE node is admitted and settled. The parent's model reads the outcome through `agent.wait`.
- `qual_px_220_a_completed_child_under_review_does_not_close_the_node_it_owned`: a child's risky change ends COMPLETED with its check PASSED while an independent review is held. The outcome says review pending and not verified; the node is BLOCKED with the envelope as evidence.
- `qual_px_220_a_child_with_no_check_to_pass_cannot_complete_and_settles_nothing`: what the Core does in a repository with no check.
- Restart: `surface_protocol::m6_7_a_background_child_survives_a_core_restart_and_hands_its_result_back` (a real SIGKILL while the child runs) now also asserts one envelope with the outcome and exactly one DONE settlement of the node.

Mutation check: `mutation-check-2026-12-10.txt`. Three mutations, all killed. The first survived the first version of the suite; the review test was added because of it.

Regression: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked` and `cargo test --workspace --locked --no-fail-fast`: 1969 passed, 6 failed, 47 ignored. The six were language-server tests in a worktree without `node_modules`; after `pnpm install` all seven of those tests pass (`modbit-diagnostics --test servers` 4 of 4, the three `surface_protocol` ones 3 of 3).

## Remaining gaps

- Closed on 2026-12-16: time is asserted equal.
- Corrected on 2026-12-16: this card said a kill between the child's end and the node update could not happen because the envelope and the node update are one append. They were; the child's END was a separate, earlier append, and a Core that died between the two left the parent waiting for ever. See below.
- **A log already stranded in that window by a Core from before 2026-12-16 is not repaired.** The child is ReadyForReview with no envelope; its parent has to cancel it with `agent.cancel`. Not tested.
- **A child whose completion was accepted but whose end was lost is asked again.** Killed right before its terminal append, the child resumes from its own log and its model proposes completion a second time. It converges to one envelope; it costs one more model turn.
- **A child that dies at an unverified end may leave more than one interim (`WAITING`) envelope**, one for each time it stopped short, as before. None of them closes its node.
- **A node left BLOCKED by a pending review is not settled when the review later passes.** The envelope is written once, at the child's run end. The parent closes it with `plan.update`. Settling on the review verdict would be the next change under this row.
- **`task.complete` gained one optional argument and nine words of description**, so every prompt's tool schema is a few bytes larger. PX-230's byte-identity baseline must be captured after this change.
- The 2026-12-16 work has no hosted CI run: it ran on macOS arm64 only. `px_220_delegation_outcome.rs` is no longer limited to Unix (its checks are `git` commands), so the hosted Windows job will run it for the first time; that it passes there is unproven. A review before CI found that one of its tests could not have passed there; see "Corrections before CI" below. No desktop surface shows the outcome.
- Outcome Statistics do not read the envelope yet (PX-221).

## 2026-12-16 - the crash window, time, failed and cancelled children

Built and reproduced on main b8240349, rebased onto e603b16f. Branch `fix/px-220-crash-window`.

### Reproduced first

`reproduction-2026-12-16.txt`: the new tests on the unchanged product, five failures, each a defect.

1. **Crash window: real.** With the Core killed right before `SubagentResultRecorded` committed, the child's log held its terminal events and the parent's held nothing. After the restart the child was not live, so reconciliation skipped it; the parent's `agent.wait` timed out, its completion was refused `CHILDREN_NOT_SETTLED`, and it stopped without progress. The same for a child that stopped unverified: its node stayed BACKGROUND, so the parent's resume did not bring it back.
2. **Time: not equal** (3638 ms in the envelope, 7496 ms in the record). The record ran on to whatever was recorded about the child later: its capacity ticket, its worktree.
3. **A child cancelled while it had no loop** (parked, or suspended by a restart) left no envelope, and its work node stayed ACTIVE.
4. **A child whose start failed after its admission** likewise: the agent's node FAILED, the work node ACTIVE under it, no envelope.

### Changed

- `runtime.rs`: the child's terminal events, its accounting record, its primary agent's transition, the parent's envelope, the settled work node and the child's node on the parent's graph are one transaction (`append_parts`, over the store's existing `append_all`). No recovery pass is needed for a child its loop ended: the log holds all of it or none. If the parent's log refuses its part, the child still ends and what stands is recorded apart, as before.
- `spawn.rs`: `result_events` builds the envelope from the record of the end being appended (`accounting::Pending`); `settle_without_loop` gives a child no loop ended the same envelope and settlement, once; `fail_node` does so for a start that failed; `resume_suspended_children` finishes a cancellation the dead Core had begun. `attempt_envelope` is `agent.wait`'s own reading, moved and shared.
- `accounting.rs`: `wall_clock_ms` ends with the request's last run (a reviewer's included) instead of with the last event about it; the terminal events, the record and the envelope carry one time. This is a change of rule, so `ACCOUNTING_VERSION` is `request-accounting/2`. For a request a person accepts later, the wait for the person is no longer in it. `docs/34` states the new rule.
- `MODBIT_FAULT_SPAWN=START`: one more stage of the existing admission fault point; unset in production. The kills use the store's existing `MODBIT_FAULT_KILL_BEFORE_EVENT` / `_AFTER_EVENT`, which abort the process; they are not an external SIGKILL.

### Proof (local, macOS arm64; same real boundaries as above)

`px_220_delegation_outcome.rs`, 7 of 7:

- `..._a_core_killed_between_the_childs_end_and_the_node_update_converges`: killed right before the envelope's append and right after the child's terminal one. One envelope, one DONE settlement carrying it, the parent reads it and completes, a second restart adds nothing.
- `..._a_core_killed_at_an_unverified_childs_end_leaves_no_closed_node`: the same two points for a child whose check fails.
- `..._a_cancelled_child_leaves_its_envelope_and_a_blocked_node`: running, parked, a Core dead before the child's end was recorded, a Core dead between a parked child's cancellation and its envelope.
- `..._a_failed_child_fails_the_node_it_owned_and_never_closes_it`.
- The first test now asserts cost, time and verdict equal field by field (also on every envelope above), and the result object's `expected_artifacts` and `expected_verification`.
- `modbit-domain`: `an_envelope_from_before_the_outcome_replays_unchanged`.

In the first test the failing child now overwrites a tracked file instead of creating one, so that the check can be a `git` command on every system; what is asserted about it is unchanged.

Mutations: `mutation-check-2026-12-16.txt`, 12 of 12 killed, the one QUAL-PX-220 names (the verdict taken from the child's summary text) among them. It is killed by the child under review; the child whose check fails cannot tell, because a refused completion leaves no summary.

Regression: `cargo fmt --all --check`, `cargo clippy --locked --workspace --all-targets -- -D warnings`, `tools/lint_policy.sh` and `python3 tools/example_runner.py` exit 0. `cargo test --locked --workspace --no-fail-fast` on main c553ea17 plus this change: 2050 passed, 1 failed, 49 ignored. The one failure, `surface_protocol::qual_px_027_language_tier_suites_run_on_real_fixtures_and_a_tier_is_only_a_recorded_pass` (its TypeScript build leg), failed again alone while this worktree's `node_modules` was a symlink into another worktree, and passed after `pnpm install --offline --frozen-lockfile` gave it its own. The branch was then rebased onto e603b16f, which changes no Rust; `px_220_delegation_outcome.rs` passed 7 of 7 there, and the mutation QUAL-PX-220 names was run again there and killed. The other 11 mutations were not repeated after the rebase.

## 2026-12-16 - corrections before CI

A review of the merged branch at 781af1aa found four defects. The first three were first shown by a failing test. The `CancelTask` cases were not reached on the old source, because an earlier case in the same test (the parked child's recorded time) failed first; their failure was shown by restoring the old handler (mutation "item 4: CancelTask does not settle the child" in `mutation-check-2026-12-16-pre-ci.txt`).

| Defect | Shown by | Now |
|---|---|---|
| When the reviewer a risky change requires could not be started (no sandbox: always on Windows; also no reviewer slot), the child's envelope said a review was pending; its record said none was, and that the child passed | `..._a_child_whose_required_review_cannot_run_does_not_close_its_node` | `review_pending` holds only when `ReviewLegActivated` is in the batch. `accounting::derive` states `review_unmet` from the gate on the log, so the record written with the end, the record derived later and the envelope agree. The envelope is not verified and the node is BLOCKED, naming the missing review |
| `..._a_completed_child_under_review_...` needs a running reviewer and could not pass on Windows | the same run with `MODBIT_REVIEW_SANDBOX_DISABLE=1`: `review_pending` false, expected true | On Windows it asserts the unmet outcome, as `surface_protocol.rs` does for its reviewer tests. The new test asserts that outcome on every system |
| The record of a suspended run that is cancelled stated the time to its suspension (1170 ms recorded, 1446 ms in the envelope) | `the_record_of_a_cancelled_suspended_run_ends_at_the_cancel` and the parked child in `..._a_cancelled_child_...` | `Pending::at` is when a run that ends now ends, and it wins. A reader of a run already over (`skills.rs`) passes `None` and reads the end from the log |
| A client's `CancelTask` on a parked child left no CANCELLED envelope; its nodes stayed PARKED and ACTIVE | two new cases in `..._a_cancelled_child_...`, failing with the old handler restored (see above) | The handler settles the child through `settle_without_loop`. Proven with the parent running, and with a Core killed between the cancel and the envelope: the repeated command settles it while the parent is not running. A child that has its result keeps it |

Owner's decision (2026-12-16, in chat: "make my own tasks strict too"): an unmet review means the same for a person's own request as for a delegated one. While `review_unmet` holds, `verified_success` and `first_pass_success` are false, and `final_outcome` is `open` when the checks passed, as for any request that waits for a person (`partial`, as before, when they did not: an ACCEPT of such a candidate is refused); `verification` still says what the checks showed. A person's ACCEPT at that revision makes it a pass, and a reviewer's decision there settles it. `open` and not `partial`, so that a host without a review sandbox adds no failure of the model to the routing statistics. The skill lab seals the run's trace when the person decides (`skills.rs`), in this Core process or a later one; before, it was sealed VERIFIED at the run's end. The specification had settled neither case; the stricter reading for a delegation was taken first.

Assertions this decision changed: `px_136_paired.rs` expected a verified success from a critique run on Windows and now expects none there (shown on macOS with `MODBIT_REVIEW_SANDBOX_DISABLE=1` and the Windows branch forced on); the unit test of the unmet review expected `verified_success` true. Shown by `a_required_review_nobody_decided_is_unmet_until_someone_does` (failed first), `px_189_a_candidate_whose_review_cannot_run_is_sealed_by_what_a_person_decides` and the px_220 test above. Eight mutations, all killed: in `mutation-check-2026-12-16-pre-ci.txt`.

An independent review of that change, before CI, found by reading that: a trace held in memory for a person was lost at a restart, and sealed FAILED past 64 of them; a finished replay owing a review read as RUNNING; a candidate with no passed check was `open` with no ACCEPT that could settle it; and the paired benchmark did not count such a run as one that needed a person. All are corrected and tested (`px_189_trace_outcome.rs` with a killed Core, `qual_epr_011_a_replay_owing_a_review_it_cannot_have_is_observed_as_it_stands`, the unit test, `px_136_paired.rs`).

Left as it is, and stated in docs/34: an escalation whose request is undecided is no sample, while a failed one is a sample at once. Where reviews cannot run and nobody decides, the measured success of an escalation is therefore too low, never too high. Counting an undecided success would count an unreviewed one. A trace is also still lost when the Core stops in the quarter second between an event that settles a run and its sealing, and when it stops while a reviewer is at work and no decision follows.

Mutations: `mutation-check-2026-12-16-pre-ci.txt`, 9 of 9 killed.

Regression: `cargo fmt --all --check`, `cargo clippy --locked --workspace --all-targets -- -D warnings` and `tools/lint_policy.sh` exit 0. `cargo test --locked -p modbit-core -p modbit-domain --no-fail-fast`: 884 passed, 3 failed, 31 ignored. The three need the language servers in `node_modules`, which this worktree did not have; after `pnpm install --offline --frozen-lockfile` they pass. `docs/34` states the two review fields.

Remaining: macOS arm64 only, so the Windows branch has not run on Windows. The refusals other than a missing sandbox (no slot, slot not admitted, brief or start failed) reach the same statement from the gate and were not each run. A child COMPLETED with its envelope and cancelled afterwards keeps its COMPLETED envelope and its node.
