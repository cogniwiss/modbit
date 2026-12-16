# Task Card — PX-189 A trace schema for execution evidence and a Core producer that feeds the Skill Evolution Lab

## Identity

- Task ID: PX-189 (REQ-PX-189; owner skills); qualification QUAL-PX-189; prerequisites DOC-PX-017 (#156) and, for the configuration link, PX-182 (#155): this branch is stacked on #155.
- Evidence tier: release-critical (data leaving a run; must be redacted and read-only)

## Existing-code audit (main 5b17f473)

- Classification: IMPLEMENTED-PARTIAL. `crates/skills/src/evolution.rs` (M5.7) had sealed traces, patterns, proposer and promotion, fed only by benchmark harnesses and hand-built traces; no Core producer existed, and the trace held no tool steps, memory or skill configuration.
- Owners kept: the lab (`crates/skills::evolution`), the Core's skills module for the producer; no write to the log, the registry, memory or policy.

## Built

- `evolution.rs`: `TraceStep {tool, arguments, response, error}`; `EvolutionTrace` gains `skill_configuration_id`, `memory`, `steps` (serde-default and skipped when empty, so the ids of traces sealed before are unchanged).
- `services/modbit-core/src/skills.rs` `spawn_trace_producer` (started in `server.rs`): off unless `MODBIT_SKILL_LAB_DIR`; on each `RunCompleted | RunFailed | RunCancelled` it reads the run's records and seals one trace: the compiled configuration (PX-182), injected memory ids, each tool call with its arguments and response passed through the Core's redactor and cut to 2,000 characters, the failure code, the capability snapshot hash, the verification status, observations (`read-before-edit`, `tests-before-complete`, `uses:<tool>`), tokens, tool calls and wall time.

## Proof (local, macOS arm64)

- `services/modbit-core/tests/surface_protocol.rs::qual_px_189_a_finished_run_becomes_a_sealed_redacted_trace_the_lab_proposes_from`: a real Core with a lab directory, a trusted skill and a scripted model that reads a file holding a planted provider key; the run (waiting on the acceptance gate's review, then cancelled) yields exactly one sealed trace naming the run's `SkillConfigurationCompiled` id, with both reads as steps and the key's step response `[redacted]`; the key is absent from the trace file; the log did not move after the producer ran; the real `Maintainer` and `Proposer` turn it into a candidate and the skill file is byte-identical; a Core given no lab writes none.
- Re-run: the skill-lab tests of `surface_protocol` (`wsk_*`), `qual_px_182`, the skills crate and the skill-evolution benchmark tests; workspace `cargo check`; clippy.
- Mutation check: `mutation-check.txt`.

## Limitations

- Harness steps (`plan.update`, `task.complete`) are not tool calls and are not trace steps. A run that suspends is not traced until it ends. Graph status cannot move until #156 lands on main (and #155 first).

## Correction 2026-12-10: the trace's outcome is the accounting record's

- Finding (reconciliation for the proposed DR-PX-2026-12-09-023): `trace_of_run` held its own definition of a verified run, the status of the last `VerificationRunRecorded` of any stage read the moment the run ended. A candidate whose completion verification passed and whose acceptance gate required an independent review was sealed `VERIFIED` while the review was pending and stayed `VERIFIED` after the reviewer returned it. The lab's maintainer counts a `VERIFIED` trace as support for a pattern.
- Classification before: IMPLEMENTED-PARTIAL (evidence semantics). First missing link: the producer did not read `accounting::derive`, the one definition of verified success (EPR-010, docs/27 §11.3).
- Evidence tier: release-critical (evidence semantics). Owner unchanged: `skills`; no second definition, store or scheduler.

### Built

- `services/modbit-core/src/skills.rs` `trace_of_run`: `outcome` is `VERIFIED` only for a `RunCompleted` whose request record says `verified_success` and `final_outcome == "pass"`; `verification_result` is the record's (`PASSED | FAILED | NO_CHECKS | NOT_RUN`). It also returns whether the request is still open for review.
- `spawn_trace_producer`: a completed run whose request is open for review is held in memory (at most 64) and looked at again whenever the log moves; it is sealed when the record settles. Beyond the bound a run is sealed as it stands, which is not verified. The producer still only reads.

### Proof (local, macOS arm64; real Core, real socket, real git repositories, real verification engine, real isolated review, real lab; scripted model)

- `services/modbit-core/tests/px_189_trace_outcome.rs::px_189_a_trace_is_verified_only_when_the_accounting_record_says_the_request_was`: a run that completes in a repository with no checks is sealed `FAILED` with the record's `NO_CHECKS`; a run whose completion check passed is sealed `VERIFIED` / `PASSED`; in both the trace agrees with `GetRequestOutcome`.
- `…::px_189_a_reviewed_candidate_is_sealed_once_by_what_its_review_decided` (unix): a risky change makes the gate require an independent review; nothing is sealed while the reviewer is held; after `BLOCK` the one trace is `FAILED`, after `PASS` the one trace is `VERIFIED`; each agrees with the record.
- Mutation check: `mutation-check-2026-12-10.txt` (the producer as it was on main fails both tests; the second with `nothing is sealed while the review is pending: ["VERIFIED"]`).
- Re-run: `qual_px_189_…` in `surface_protocol`, `px_214_reviewer_findings`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked`.

### Not reproduced

- The reading that a run with no verification run at all is sealed `VERIFIED` through the old `verified = true` default: `task.complete` always records a COMPLETION run (`UNKNOWN` when there is nothing to check), and in the reviewed scenario the reviewer's own run left no run-end event, so it never became a trace.

### Remaining gaps

- A trace held for a pending review is lost if the Core restarts before the review ends (the producer starts at the log's tip, as before). A review that never ends keeps its run held.
- A decision by a person after the trace is sealed does not change the sealed trace.
- `task_class` is still the constant `agent-run`; `repository_revision` and `environment_revision` are still empty (docs/26).
- Scripted provider transport; no live-provider leg.

## Correction 2026-12-11: a returned run's trace is that run's

- Finding: a run held for its review was judged by `accounting::derive` of the whole request. When a person returned the candidate and the run after it passed, the returned run was sealed `VERIFIED` on the later run's result. Evidence tier: release-critical (evidence semantics). Owner unchanged: `skills`.
- Built: `trace_of_run` ends a run's trace at the `TaskReturnedToWork` that follows the run's end and takes the record as of that event (`accounting::derive_until`), where no candidate of the run stands. Such a run is sealed `FAILED` when its candidate is sent back, instead of waiting for the review. A run whose candidate was not sent back is judged as before.
- Proof: `services/modbit-core/tests/review_return_race.rs::a_returned_runs_trace_does_not_take_the_next_runs_result`, on the real Core; `mutation-check-2026-12-11.txt` (M7). The same file covers the review path's two corrections, on the EPR-007 card.
- Landed 2026-12-14: merged to main as 569f79e6 (cogniwiss/modbit#285) from head 4180c7ba; hosted run 49093696205 passed all 19 jobs, `CI_COMPATIBLE summary` included. Status unchanged (COMPLETE).

## Correction 2026-12-12: a reviewer's report is not its decision

- Finding: `px_189_a_reviewed_candidate_is_sealed_once_by_what_its_review_decided` was intermittent: main CI run 48757224265 (rust CI_COMPATIBLE, ubuntu-latest, base 87650cd7) and about 1 run in 3 locally on macOS. It failed at the final assertion with `BLOCK: the trace says what the record says`, trace `VERIFIED`, record `verified_success:false, review_pending:false`.
- Cause: a race in the product, not in the test. `review.report` appends `ReviewerResultRecorded` on the candidate while the reviewer is still running. The decision it leads to (`ReviewDecisionRecorded` ACCEPT or RETURN, a revision) is appended later, by `critique::conclude_review` once the review task has ended and its environment has been disposed. `accounting::derive` counted a reported leg as no longer pending. With no RETURN on the log yet, the request read `verified_success:true, final_outcome:"pass"`. If the trace producer ticked in that window, it sealed the BLOCKed candidate `VERIFIED`. The record then settled to FAILED, but the sealed trace stayed `VERIFIED`. Any other reader of the record in that window saw the same false pass.
- Classification before: BROKEN-DRIFTED (evidence semantics). First missing link: `derive` treated a reviewer result as the review's conclusion.
- Evidence tier: release-critical (evidence semantics). Canonical owner: `accounting::derive`, the one definition of a request's outcome (EPR-010).

### Correction landed in #277 (28e462fa, merged as ab5b1db1)

- Two corrections were made independently: PR #280 (aeba25a4) and #277. #277's is the one kept. In `accounting::derive`, `review_pending` also holds while the reviewer's report on the candidate's current revision has no review decision after it (the reviewer's own or a person's), unless the request is terminal. #277 adds the unit test `a_reported_review_is_pending_until_its_decision_is_recorded`. #280 merged main and dropped its own condition. It now carries only this real-Core proof.
- No test assertion was changed. The producer and the reviewer are unchanged.

### Proof (local, macOS arm64; real Core, real socket, real git repositories, real verification engine through `modbit-execd`, real isolated review, real lab; scripted model)

All of it is in `flake-2026-12-12.txt`:
- BEFORE: a temporary 1.5 s sleep in `conclude_review` before the decision is appended widens the window. The base code (87650cd7) then fails every run with the CI message.
- The independent correction (aeba25a4), with the same delay: both `px_189_trace_outcome` tests pass, as do `px_214_reviewer_findings`, `px_220_delegation_outcome` (3) and `qual_epr_010_…`. Its mutation check (condition neutralised, delay kept) fails with `left: "VERIFIED"`. With the delay removed, 20 consecutive runs pass.
- #277's correction (PR head 775f92ca), with the same delay: both `px_189_trace_outcome` tests pass. Its mutation check (`|| (!rec.request.terminal` → `|| (false && !rec.request.terminal`, delay kept) fails with `left: "VERIFIED" right: "FAILED"`, the CI symptom. So #277's version kills the race.
- The probe delay and diagnostics were never committed.

### Remaining gaps

- If the Core stops between a reviewer's report and its decision, the request stays open until a person decides. `on_review_end` is not re-driven on restart (as before).
- Local-run setup note: `cargo test -p modbit-core` alone does not build `modbit-execd`. Without it every verification command reads `exit=None no terminal broker attached`, and the reviewed test stalls before its review. CI builds the workspace, so CI is unaffected.
