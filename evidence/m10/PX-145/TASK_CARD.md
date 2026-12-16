# PX-145 task card — Core-run verification after edits, repair conclusion, derived Node/TypeScript and Go plan

Record: docs/decisions/DR-PX-2026-10-25-017-autonomous-coding-engine.md (section 1 finding 7; decision D5). Rows: docs/62 PX-145. Evidence tier: release-critical.

Classification at start: IMPLEMENTED-PARTIAL. verify.run and repair conclusion existed but only ran when the model called them; the derived Node plan had no build or type check. First missing link: the run loop never verified an edit by itself.

Built: services/modbit-core/src/auto_verify.rs (+ run_loop and rebuild wiring in runtime.rs), HarnessState.{unverified_write,written_paths,auto_verifications}, crates/verification/src/plan.rs (Node, Go), per-task repair bound 12.

Proof: real-Core tests qual_px_145_* in services/modbit-core/tests/run_control.rs (real tsc, real npm run build, real git, SIGKILL resume); live runs 3-5 in this directory (real Electron, real z.ai glm-5.3-flash model, "Fix my broken application."): 3/3 verified fixes, 0 approvals, test file untouched.

## 2026-12-16: a defect in the negative clause, found by audit and fixed

The clause "a path outside the workspace, under node_modules or reached through a link quoted in a notice" did not hold. `snippet()` checked only the last component of a path, so a file behind a symlinked directory was quoted to the model. Reproduced on the real Core first (linked-directory-red.txt); the path now goes through the workspace `PathPolicy` and any linked hop is refused.

The same flaw was in four sibling readers, each reproduced before its fix (linked-siblings-red.txt): the workspace index (search, retrieval and the first turn's context pack), a trusted repository's `.modbit/rules` files, the copy and brief prepared for the isolated reviewer (which could also write the candidate's bytes through a link to a file outside the repository), and the change set the invariants judge.

Tests: services/modbit-core/tests/px_145_linked_paths.rs (runs on Windows with junctions), review_return_race.rs (Unix), crates/retrieval/tests/index.rs, and unit tests in auto_verify.rs and verify.rs.

Also closed: the second notice's quoted source and the killed Core's word-for-word identical notice are now asserted; a missing `tsc` fails in CI instead of passing as a skip.

Mutations: mutation-check.txt (automatic verification off fails all three Core tests; each link check removed; the second notice without source; the placeholder test script as a check).

## Not proven

- The three `tsc` tests run on macOS and Linux only (`run_control.rs` is cfg(unix)). On Windows the plan derivation, the notice and its link refusal are tested, not a real `npm run build`. The broker starts `argv[0]` directly and Rust's `Command` adds only `.exe`, so `npm` (a `.cmd` there) may not start at all; this is read off the code and has not been reproduced on a Windows host.
- The path check and the read are two steps: a directory swapped for a link between them is not caught. The workspace policy has the same limit for `fs.read`.
- Agent profiles and skills under `.modbit` still follow links. They load only if the file parses as one, so arbitrary text does not reach the model that way.
- The review bundle a person sees (`review.rs`, `hunks.rs`) still reads a changed link's target. It stays on the machine and is not sent to the model.
- Other models, larger repositories; a cost cap on the live run (an unpriced binding is stopped as unmetered).

Status ceiling claimed: E2E_PROVEN. COMPLETE needs a hosted run of this commit green on the three platforms; whether the owner reviews the live evidence first is the owner's call (the row does not ask for it).

## Windows, 2026-12-17

Hosted run 49907871780 (head 18a03c94) passed 1,964 Rust tests on Windows and failed three, all of this row: `a_snippet_is_quoted_only_from_a_regular_file_inside_the_workspace`, `qual_px_145_a_notice_never_quotes_a_file_reached_through_a_linked_directory` and `qual_px_145_a_repository_rule_that_links_out_of_the_repository_is_not_loaded`. They stopped while making their junction: `mklink` read the `/` in its path as a switch. The helper now gives it backslashes. What they assert about a junction had therefore not run there, except in the search test and the index test, whose link has no `/` in its path and which passed. The next run is the first to show it.
