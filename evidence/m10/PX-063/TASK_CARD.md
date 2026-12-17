# Task Card: PX-063 project records and membership (guards, limits and missing proofs)

## Identity

- Task ID: PX-063 (REQ-PX-063, owner core-runtime); qualification QUAL-PX-063 / PX-E2E-063; milestone M10, RELEASE_ZERO
- Evidence tier: release-critical
- Status: REAL_TESTING before and after. This work does not move the graph.
- Branch: `fix/px-063-project-guards` from 45878651, 2026-12-17
- Read for this card: docs 13, 30, 62 (PX-063, PX-064), 65 (AFW-J01, J03, J04), 83, DR-PX-2026-10-03-007

## Existing-code audit

IMPLEMENTED-PARTIAL. Commands, projection, recovery, CLI and desktop were wired and proven. Five faults and four missing proofs were open. Production path: `server.rs` dispatch → `services/modbit-core/src/projects.rs` → `crates/domain/src/project.rs` (rules) → `EventStore::execute_command`.

## The faults

Each failed on the real Core over its real socket before any product change (`reproduced-before-the-fix.txt`).

| Fault | Fix |
|---|---|
| A draft whose conversation was archived, and that was never started, joined a project | `is_draft` reads the task's state only |
| A project could come back from the archive past 50 live projects | `check_room` is asked on a create and on a return |
| Adding a task that a full project already holds was refused PROJECT_FULL | `check_add` answers a current member before any rule about joining |
| A finished task whose worktree was cleaned up was refused WORKSPACE_MISMATCH by its own repository's project | `recorded_checkouts_of` reads the checkout from the log, removed worktrees included. Trust still uses `origin_of`, which forgets them |
| A membership map that could not be read showed as "no project", and unreadable member tasks, headers or pull-request events dropped out of the view | The reads are refused with STORE_ERROR |

`is_top_level` is now an exhaustive match over `TaskOrigin`. The answers are the same as before.

## Review of the branch (after 2dc0a7a1)

A review found three problems. Each was confirmed; the first two failed on the real Core before the fix (`reproduced-before-the-fix.txt`).

| Problem | Fix |
|---|---|
| The fix for the cleaned-up worktree had a side effect: a project made at the worktree's path refused the task that works there. The desktop offers that path. While the worktree was there the refusal was older than this branch | `CreateProject` binds to the recorded checkout, and `ListProjects` narrows to it. A project already stored at a worktree's path takes the tasks that work there. The dialog puts the selected task's checkout first |
| Approvals, attention items and worktree events that could not be read were counted as none | `GetAgentHeaders`, `ListProjects`, `GetProject` and `GetAttention` answer STORE_ERROR. docs/30 says what this covers and what it does not |
| The proposed record missed AFW-J03 in docs/65, which also asks for two phases | The record names it and proposes its text. It also covers the action line of PX-E2E-063 |

The origin is now followed through a worktree made from a worktree, and read from every session's worktree events. It still grants no trust.

## Proofs added

| Clause | Test |
|---|---|
| All five mutations need the lease: LEASE_REQUIRED without one, STALE_LEASE with an old one, nothing changed | `projects_px.rs::qual_px_063_every_project_mutation_without_the_lease_…` |
| Archiving a project leaves an executing member running to ReadyForReview, with no restart and no cancel | `projects_px.rs::qual_px_063_archiving_a_project_leaves_an_executing_member_…` |
| PROJECT_LIMIT at 50 live projects, counted per workspace | `projects_px.rs::qual_px_063_the_live_project_limit_…` |
| PROJECT_FULL at 200 tasks | `projects_px.rs::qual_px_063_a_full_project_refuses_one_more_…` |
| The CLI and the desktop change and read one Core and agree on every record and six refusal codes | `apps/desktop/e2e/projects-cli.spec.ts` |
| A project made at a worktree's path, with the worktree there and removed | `projects_px.rs::qual_px_063_a_project_made_at_a_worktrees_path_…`; on the desktop, the third test of `projects.spec.ts` |
| A project stored at a worktree's path, and a worktree made from a worktree | `projects_px.rs::qual_px_063_a_stored_project_at_a_worktrees_path_…` |
| Approvals, attention and worktrees that cannot be read | `projects_px.rs::qual_px_063_approvals_attention_and_worktrees_…` |
| The answer for each task origin | `crates/domain/src/project.rs::every_origin_is_top_level_or_part_of_another_tasks_work` |

`projects.spec.ts` joins the packaged subset. `projects-cli.spec.ts` stays out of it, because a package carries no CLI.

The second test of `projects.spec.ts` was titled as if it sent a lease-less command. It never did. The title now says what the test does; its assertions are unchanged.

## What was run

All on macOS arm64, 2026-12-17.

After the review fixes:

- `cargo fmt --all --check`, clippy as below and `tools/lint_policy.sh`: exit 0.
- `modbit-core` unit tests (134) and the test files `projects_px` (20), `worktrees_px` (42), `stream_transcript` (18), `surface_protocol` (211), `run_control` (30), `task_modes` (11), `px_048_changes` (10), `px_210`, `px_211`, `px_212` and `px_213`: pass. `modbit-cli --test projects` and the `architecture-lint` tests: pass.
- Desktop: typecheck, 506 unit tests, and the specs `projects` (3), `projects-cli`, `gallery-projects`, `worktrees` and `px-209-search` on the checkout build: pass.
- Mutation checks: 11 more, all caught.
- `tools/check_dossier.py`: one finding, [G6], as in Open item 2. `--manifest`: the manifest is stale for the documents and evidence changed here, and nothing else.
- Not run again: the packaged subset, `live_core`, `workers` and the scratch-copy reseal. The new desktop test has not run on a package.

Before the review fixes:

- `cargo fmt --all --check`, `cargo clippy --locked --workspace --all-targets -- -D warnings` and `tools/lint_policy.sh`: exit 0.
- `modbit-domain` and `modbit-event-store` suites, `modbit-core` unit tests (134), `architecture-lint` tests, `modbit-cli --test projects`: pass.
- Core test files `projects_px` (17), `worktrees_px` (42), `stream_transcript` (18), `task_modes` (11), `px_048_changes` (10), `px_210`, `px_211`, `px_212`, `px_213`, and `live_core` (18 passed, 17 live legs ignored): pass.
- Desktop: typecheck, 505 unit tests, and the specs `projects`, `projects-cli`, `gallery-projects`, `worktrees` and `workers` on the checkout build: pass.
- Packaged: `projects.spec.ts`, 2 tests, pass on an UNSIGNED `--dir` package with the release Core and execd. It was made from the Electron already installed here (`-c.electronDist`), and run with `MODBIT_E2E_MOCK_KEYCHAIN=1`. That release Core was built before the last edit, which put one line of `GetProject` back to its original text and changes no answer.
- Mutation checks: 16 of 16 caught (`mutation-checks.txt`, which also holds the later 11).
- Dossier: adding the proposed record leaves `tools/check_dossier.py` at OK, and `--manifest` reports only the manifest. In a scratch copy with all the document changes, the reseal steps and `test_dossier.py` (93 tests) pass.

## Not run, and not proven

- Linux and Windows. No hosted CI run exists for this branch.
- The whole Core integration suite, the whole desktop suite, and the rest of the packaged subset.
- No live provider. The model is the repository's scripted stand-in.
- The unreadable store is made by renaming a table under the running Core. No damaged file was used.
- A review task and a replay task are refused by the rule's unit test only. The real-Core refusal covers a subagent's task.
- The kill tests abort the Core at injected points. They are not an external SIGKILL at any instant.

## Open

1. **Owner decision.** QUAL-PX-063 asks for a pending phase that is reported once, and for an imported task to be refused. The product has neither a pending phase nor an import. `docs/decisions/DR-PX-2026-12-17-024-…` proposes how to read both. It is proposed, not accepted, and docs/62 is unchanged.
2. **Reseal.** The manifest and graph are stale against the edited documents: `check_dossier.py` reports [G6] until `build_graph.py` runs.
3. **A command that records nothing keeps no command record**, so a later retry of its id is judged afresh. Read from the code, not tested. docs/30 says so.
4. **The header's `checkout_root` is still empty once a worktree is removed.** A window opened after the cleanup offers the removed path in the New project dialog, and groups the task under that path. A project made there is bound to the repository and takes the task. The field is left empty because the details rail says "own worktree" when it is set.
5. **Three things behind the headers still come out empty when they cannot be read**: an event whose body is a separate object that is gone, the last line, and the auto-fix and merge-when-ready details. Read from the code, not reproduced. docs/30 names them.

Next safe action: review and land the branch with a reseal, run CI on the three systems, and put the proposed record to the owner.
