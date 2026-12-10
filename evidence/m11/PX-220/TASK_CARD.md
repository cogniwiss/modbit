# PX-220 task card - delegation outcome record

Requirement: REQ-PX-220 (DR-PX-2026-12-09-023 section 4.1). Qualification: QUAL-PX-220 / PX-E2E-220. Owner: core-runtime. Tier: release-critical (event schema, canonical persistence).

Graph status: NOT_STARTED and left there. PX-220's prerequisite DOC-PX-021 is not COMPLETE (its pull request 272 cannot merge while GitHub Actions cannot start jobs), and `tools/graph.py` is the only status writer. The owner asked on 2026-12-10 for wave 1 to start on stacked branches regardless ("Start wave 1 anyway"). This card records the work; it claims no status.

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

- **Time is not asserted equal.** The envelope's `wall_clock_ms` is the record's as it stood when the run ended; the test asserts it is positive and not more than the record read afterwards.
- **A SIGKILL exactly between the child's end and the node update is not exercised and cannot be by this design:** the two are one append. The restart leg kills while the child runs.
- **A node left BLOCKED by a pending review is not settled when the review later passes.** The envelope is written once, at the child's run end. The parent closes it with `plan.update`. Settling on the review verdict would be the next change under this row.
- **`task.complete` gained one optional argument and nine words of description**, so every prompt's tool schema is a few bytes larger. PX-230's byte-identity baseline must be captured after this change.
- No hosted CI run; Linux and Windows not run. No desktop surface shows the outcome.
- Outcome Statistics do not read the envelope yet (PX-221).
