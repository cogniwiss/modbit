# Task Card — PX-048 Typed apps panel (Terminal scroll-back and per-task state)

- Status set: REAL_TESTING (not COMPLETE). Merged in #132 (374abcb8).
- Tier: release-critical (touches the preload bridge, a new main-process IPC call).

## Built
- Older terminal output loads by OutputRef range through `terminal:history` (hash read from the Core's own listing, 256 KiB cap), 64 KiB ranges in cursor order.

## Proven (real Electron + real Core, PR run 40086967864)
- terminal-history.spec.ts: live stream of a paced build; scroll-back reads OutputRef ranges; pane + view equals the Core's live stream from the oldest retained cursor and the sealed object by cursor (all three OSes).
- apps-panel-state.spec.ts: per-task tab state across selection and restart. apps-browser.spec.ts: lease badge generations and takeover. Existing: apps-panel, terminal-renderer-restart, changes-app.

## Not proven (why this stays REAL_TESTING)
1. A user terminal accepting typing only with policy: the Core has only agent- and host-owned terminals; the panel cannot list a user terminal. Needs a spec/owner decision or a user-terminal feature.
2. QUAL-PX-043 wording says agent terminals are read-only to clients; the shipped lease model (PX-099) lets the person take the input lease. Tests cover the lease behaviour.
3. Windows: exact line order is not asserted; the Windows pseudo-console dropped line 18752 from the Core's own stream once (run 40072387738). Open question whether this is ConPTY or the execd Windows path.
4. History for a still-running terminal is available only after the process ends (no sealed object before exit).
5. The preload pin was re-pinned for the read-only terminalHistory call; the pin change itself has had no human review.
6. Prerequisite PX-043 is COMPLETE, but its px_043 flake (extra newline in the PTY log) was fixed by #133 and remains unproven until CI stays green.

## Fix: reading the change set no longer changes the index (2026-11-05)

Status unchanged: REAL_TESTING, for the six reasons above, none of which this touches. Tier: release-critical (the read sits behind every Changes and review view, and the fix moves what a review accept stages).

- **Bug.** `review::candidate` ran `git add -N` on untracked files in the person's checkout. `GetChangesState`, `GetReviewBundle`, `GetCodeView`, `RevertChanges` and `DecideHunk` reach it, so opening the Changes panel marked new files intent-to-add; a later `git clean -fd` reported success and left them, and a reverted new file stayed behind as ` D path` in `git status`. Found by an e2e test of PR moss101/modbit#169 (DR-PX-2026-11-04-020 section 12).
- **Classification on audit:** BROKEN-DRIFTED. First missing link: the read owned no index of its own.
- **Fix.** `Repo::diff_worktree_with_untracked` computes the same diff in a throwaway copy of the index. `Repo::status` runs with `GIT_OPTIONAL_LOCKS=0`, so a read does not refresh the real index's stat data either.
- **What depended on the old entry, now explicit.** `changes::state` reports an untracked file as `unstaged: "A"`, as before. `review::decide` no longer asks git to stage a new file whose every hunk was rejected: with no index entry `git add -A -- <path>` exits 128.
- **Behaviour that changed on purpose.** Accepting with the only new file rejected now completes without a commit; it used to delete the file and then fail on `git commit`. A failed `add -N` is an error (GIT), not a diff that silently lacks the new files; a file gone since the status is left out. `git.diff` and the retrieval changed-lines read no longer see a new file merely because a panel had opened: they now always answer plain `git diff HEAD`, as they did for a task whose panel never opened.
- **Spec assertion changed, and why.** `apps/desktop/e2e/checkpoints.spec.ts` expected Undo all to say "4 files are put back to the last commit". Three of those are new files the review read had marked intent-to-add; untracked, the Core's preview classes them `REMOVE_UNTRACKED`, so the sentence is now "1 file is put back to the last commit ...; 3 files are deleted." The restore itself is unchanged: the spec's on-disk hash checks still require the three files gone and `notes.txt` restored. The new assertion names the exact sentence. PR moss101/modbit#169 landed with the old assertion; merging main into this change corrected it, and the checkpoints, changes-app, review and approvals specs pass on the merged tree (19 passed).
- **Proven, real git and real Core** (`read-leaves-index/tests.log`): the read leaves the index byte-identical, `git status --porcelain` and `ls-files --stage` unchanged, with a stat-dirty file present; `git clean -fd` then removes the new file and directory; digests, revisions and staged columns equal those under a real `add -N`; the diff is byte-identical to a real `add -N`; linked worktree; 4000 untracked paths; the three specs in the real app, and PR #169's versions of them on this Core.
- **Faults injected:** a corrupt index fails the read and leaves the file as it was with no temporary left behind; a file vanishing between status and diff. `read-leaves-index/mutations.log` restores each old behaviour in turn and the tests fail on each.

### Not proven or not done
1. Linux and Windows: CI of this change's PR, not run locally.
2. Index entries the old read already left in a checkout stay until the person clears them: they cannot be told apart from a person's own `git add -N`, so the Core does not touch them. `git clean` skips those files until then.
3. A Core killed between copying the index and deleting the copy leaves one `modbit-diff-index-*` file in the git directory. Nothing reads it; the same holds for `modbit-snapshot-index-*`. Not cleaned up.

## Packaged leg and an explicit Leave terminal (2026-11-23)

Status unchanged: REAL_TESTING.

- `e2e/playwright.packaged.config.ts`: `apps-panel`, `changes-app`, `apps-panel-state` and `apps-browser` join `PACKAGED_SUBSET`. CI's packaged desktop job runs them against the package's own Core and execd on macOS, Linux and Windows. This was the graph note's "no packaged run".
- The Leave terminal button now releases the input lease explicitly through the mounted view (`XtermView` `releaser`), not only as a side effect of focus leaving the terminal. `apps-panel.spec.ts` now clicks the button, where before it called `.focus()`; 11 of 11 pass locally (macOS, unpackaged). A click also moves focus out, so this test does not tell the handler apart from the focus-out release; it proves the person's real gesture.
- Still open, as listed above:
  - the agent-terminal read-only versus input-lease decision (QUAL-PX-043/048 against PX-099), which is the owner's;
  - the user terminal (a new protocol message), which needs the owner or a new task;
  - Windows line order;
  - history for a still-running terminal;
  - review of the preload pin;
  - a negative that restores a tab under another task's id.

## PR #281 Windows keyboard regression

Release-critical test audit at revision:dab0e9ac, run:49515425630, Windows
desktop job 152443012459. The fixture is BROKEN-DRIFTED. Its first missing
precondition is focus in the selected xterm. TerminalApp selects the view,
then XtermView mounts the terminal and installs its key handler in an effect.
The trace clicks the outer host just after checking the selected ID. It
records no input-focus check before Escape or Shift+Escape. The final DOM
shows the intended terminal live and the Leave button inactive. Wait for
the replay, click the rendered screen and check actual input focus before
each key. Keep the toolbar focus assertion.

Local macOS arm64 with Electron 44.3.0, real Core and broker, Node 26.11.1.
test:apps-panel.spec.ts passed 11/11 before the change and 33/33 with
the new assertions across three runs. Removing only the compiled xterm
onLeave callback failed the final terminal-leave focus assertion, then
restoring the bundle passed 11/11. Desktop typecheck passed. The original
Windows failure did not reproduce locally. The trace cannot distinguish a
missed click from a subsequent loss of focus.

## Terminal ownership, the person's terminal and the remaining audited gaps (2026-12-16)

Status unchanged: REAL_TESTING. Tier: release-critical. This section replaces items 1 and 2 of "Not proven" above and the matching "Still open" lines of the sections between.

**Decision.** DR-PX-2026-10-03-007 is `status: accepted` and says terminal input is refused for agent-owned terminals. QUAL-PX-043, QUAL-PX-048, AFW-I03 and docs/32 agree. The code did the opposite, so the code was BROKEN-DRIFTED for input and NOT-FOUND for a person's terminal. First missing link: `WriteTerminal` in `services/modbit-core/src/terminal_stream.rs` checked only the input lease, never the owner.

### Built
- **Refusal in the Core.** A client's write to an agent's terminal is `AGENT_TERMINAL_READ_ONLY`, decided before the lease is looked at, so neither the lease holder nor anyone else types. Nothing reaches the PTY or the journal's contents. The app shows the refusal. PX-099's lease is kept: while a person holds it the agent's `shell.input` is still refused `INPUT_LEASED`. No gesture in the app takes that lease on an agent's terminal any more.
- **The person's terminal.** `OpenTerminal` starts the person's own shell (the Core picks it; the client names no program) through the existing execd broker under the principal `user:<user>/task:<task>`. The Capability Kernel decides the open and each write; a write then needs the input lease. Only `local_trusted` and `local_autonomous`; a workspace is required; at most eight running for a task. The event store records `UserTerminalOpened`, `UserTerminalEnded` and, for each write, the owner and the size, never the keystrokes. No `shell.*` tool of the agent sees, types into or ends it. The person may always end it.
- **An orphaned broker exits.** Found on the way: a terminal that prints nothing (a shell at its prompt) kept a closed connection's forwarder, and so the broker and the shell, alive without limit after the app quit. `modbit-execd` now ends the forwarder with the connection, and the existing orphan grace applies.
- **A view that overflowed.** xterm keeps 10,000 lines. A terminal watched while it printed more is mounted again as a sealed one when its process ends, so the lines that fell off are read as OutputRef ranges.
- **Tests that were missing.** The live stream is a real `tsc -b` build; the renderer crash compares both logs byte for byte and checks a gapless counter across the crash; a tab stored under another task's id is not restored; `terminal-history` and `terminal-renderer-restart` are in `PACKAGED_SUBSET`.

### Assertions replaced, each contradicting DR-PX-2026-10-03-007
- `terminal_stream.rs` `px_099_the_user_input_lease_...`: the lease holder's write to an agent's terminal was accepted. Now holder and intruder are both `AGENT_TERMINAL_READ_ONLY`, the journal holds only the lease's two records and the whole log holds none of the refused text. The agent's refusal while the lease is held is asserted as before.
- `apps-panel.spec.ts`: typing into the agent's terminal reached the PTY. Now it is refused, shown, and absent from the output; typing is proven on a terminal the person opened.
- `terminal-history.spec.ts` input policy: expected `LEASE_REQUIRED`, then accepted typing. Now `AGENT_TERMINAL_READ_ONLY` with and without the lease.
- `terminal-renderer-restart.spec.ts`, `px-202-pane-dock.spec.ts`, `px-203-pop-out.spec.ts`: they typed into an agent's terminal; they type into one the person opened, so their terminal counts rose by the terminals opened.
- `px-200-task-view.spec.ts` and `shell.test.ts`: the Panes menu lists Terminal once a task has started, because that is where the person opens one. The bar still shows no Terminal toggle until a terminal exists.
- `hardening-guard.test.ts`: the preload pin gained `terminalOpen`. No human has reviewed that change.

### Runs (macOS arm64; `terminal-ownership/`)
- `tests.log`: the full modbit-core and modbit-execd suites, clippy, lint policy, examples, typecheck, unit tests.
- `desktop-e2e.log`: 65 passed, 2 skipped (one needs a live model, one is Windows only). px-202, agent-workspace and apps-panel-state passed in a separate run (4 passed).
- `packaged.log`: the UNSIGNED package built from this branch, with its own Core and broker, 28 of 28, **with Chromium's mock keychain**. With this machine's real keychain, 18 passed, 3 failed and 7 did not run: `providerStatus` did not return, so the task was created and never started. `approvals.spec.ts`, which this change does not touch, fails the same way on that package. The likely cause is `safeStorage.isAsyncEncryptionAvailable` (#294) waiting on the keychain for an unsigned build; inferred from the mock keychain curing it, not traced. The flag was a local edit of the harness then; it is now `MODBIT_E2E_MOCK_KEYCHAIN=1`.
- These runs are of 175ad1f7, except where the review section below says otherwise.
- `mutations.log`: thirteen mutations (M1 to M12 and M9b), each killed. M1 and M12 restore the behaviour before this change, so they are also the failing-first runs. M6's test process hung after its tests had failed and was ended by hand.

### Not proven or not done
1. Windows and Linux: the code and tests are written for them, and nothing was run there. Hosted CI has to.
2. Windows exact line order (item 3 above) is still not asserted.
3. A running terminal's output older than the broker's replay window, or past the view's 10,000 lines, cannot be read until its process ends: the broker drops it by design and no sealed object exists before exit (item 4 above).
4. A sealed view whose 256 KiB tail averages under 26 bytes a line holds more than 10,000 lines and loses the oldest of that tail.
5. Human review of the preload pin, now including `terminalOpen`.
6. The packaged app on a Mac with its real keychain, unsigned (see Runs).
7. `qual_px_132_three_dev_servers_...` is intermittent: 1 failure in 8 runs here, 3 in 8 on unmodified origin/main. Not caused by this change and not fixed by it.

### Review of 175ad1f7: what was wrong and what changed (2026-12-16)

Status unchanged: REAL_TESTING. Tier: release-critical. Every defect was reproduced by a failing test before its fix, except where said.

- **A failed open could become a running terminal (blocker; real).** `modbit-execd` registered a session before it spawned, and kept it when the spawn failed; the same request then replayed it as started. This was there before this branch, for the agent's commands as well. Now a session is registered once its process runs; a failed start removes its files, frees the request id and is refused again on a retry. Both ends of the PTY are taken before the spawn, so nothing can fail after it. The lookup, the start and the registration are one step, so two requests with one id start one process. `OpenTerminal` takes `$SHELL` only when it is executable, and `/bin/sh` otherwise.
- **The bound of eight could be passed (real: 14 parallel opens beside one running gave 15).** Opens hold one lock from the count to the record.
- **A Core killed between the start and the record left a shell on no log (real).** The Core's watcher records such a shell (and, by reading only, one the broker started after the open had stopped waiting for it) as `UserTerminalOpened`, its decision marked `recovered`, and then its end. The command sent again answers with that terminal and is not counted as a ninth. Proven with the Core aborted at that point by `MODBIT_FAULT_TERMINAL_OPEN=AFTER_START`, which does nothing when unset.
- **M1 did not prove that the lease holder is refused (real).** M1b does: only clients without the lease are refused, and the test fails at the holder's write.
- **The live build's last assertion on Windows (likely real; not run).** Every platform now also checks that the compiler wrote each of the 150 outputs. macOS and Linux still require each project named exactly once, in order. On Windows, where the pseudo-console repaints and can drop a line, the names must come in build order and reach the last one; a repeated or a missing name is not caught there.
- **ASK under the person's own command (docs gap; real).** docs/21 says it, and a test opens a terminal under `shell.exec: ASK` and reads the decision.
- **The packaged run could not be repeated (real).** `MODBIT_E2E_MOCK_KEYCHAIN=1` gives the flag from the commit, and the package built from these fixes passed 34 of 34 that way with no local edit (the specs named in `review-fixes.log`, not the whole packaged subset). It proves nothing of the real keychain. The evidence for "on the packaged app" has to be the hosted packaged jobs.
- **The manifest is stale (real; not done here).** docs/21 and this directory changed and the reseal is left to the landing.

Evidence in `terminal-ownership/`: `review-fixes.log` (failing first, then the whole modbit-core and modbit-execd suites, clippy, lints, unit tests and the terminal, panel, dock and workers specs after the fixes) and `mutations.log` (M1b and M13 to M18, each killed). M13 restores the broker's old behaviour and is killed in the broker's suite and in the Core's.

Limits of these fixes:
1. On Unix the PTY library closes the pipe on which a failed `exec` is reported, so a program that passes the permission check and then cannot be executed (a script whose interpreter is missing) is reported as started. It is listed as running for an instant, then as ended, its end is recorded and its place is free. Tested; not a refusal.
2. A shell started by a Core that died, in a broker that was then itself replaced and whose retention dropped the session, is on no log.
3. The failed-start tests use a file its owner may not execute, so they fail if the suite is run as root.

For the owner: the requirement's "scrolling beyond the window loads OutputRef ranges" holds for ended terminals only, and the text makes no exception. The Background list of the rail and the composer's tray stop a terminal on a second click and do not say that the process ends; the Terminal app does.
