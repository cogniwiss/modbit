# Task Card — PX-099 Terminal flow control (ACK, resize, bounded ring) and agent-facing shell.input and shell.attach tools

## Identity

- Task ID: PX-099 (REQ-PX-099; owner terminal); qualification QUAL-PX-099
- Evidence tier: release-critical
- Closed to COMPLETE on 2026-10-23 after the tests below ran in CI.

## Existing-code audit

- classification now: PRODUCTION-WORKING
- new in this closing: the slow-client memory bound is now measured over the 200 MiB the QUAL states (#118)

## Verification

- tests: `services/modbit-execd/tests/terminal_flow.rs::px_099_the_window_pauses_the_push_until_the_client_acknowledges`, `services/modbit-execd/tests/terminal_flow.rs::px_099_a_stalled_client_is_dropped_to_cursor_pull_and_resumes_exactly`, `services/modbit-execd/tests/terminal_flow.rs::px_099_a_slow_client_does_not_grow_the_brokers_memory`, `services/modbit-execd/tests/terminal_flow.rs::px_099_resize_changes_the_size_the_child_reads`, `services/modbit-execd/tests/terminal_flow.rs::px_099_the_input_lease_blocks_the_agent_and_ends_with_its_connection`, `services/modbit-core/tests/terminal_stream.rs::px_099_the_agent_answers_a_prompt_through_shell_input_and_attach`, `services/modbit-core/tests/terminal_stream.rs::px_099_the_user_input_lease_blocks_agent_input_and_is_journaled_without_content`
- re-run: CI run 39960289486.

## Limitations

- Unix-only PTY suites; the Windows leg is not run; no gate attested.

## Evidence

- `evidence.json` and `ci-run-39960289486.json` in this directory

## 2026-11-08: defect fixed — the input cursor is taken before the write

- found: CI run 42510436004 (ubuntu-latest) failed `px_099_the_agent_answers_a_prompt_through_shell_input_and_attach`; the broker read `output_cursor` after writing the input, so a program that answered quickly was already counted and `shell.attach after_cursor` waited past its reply
- fix: `services/modbit-execd/src/broker.rs` reads the cursor before the write, under the same stdin lock
- test: `services/modbit-execd/tests/broker.rs::an_acknowledged_writes_cursor_is_where_the_input_landed` (real broker, real PTY); the mutation that restores the old read fails it on every run (`mutation-check-2026-11-08.txt`)
- runs: `rust-tests-2026-11-08.txt` (modbit-execd 39/39, terminal_stream 15/15, clippy clean)
- state unchanged (COMPLETE); the clauses were met, this closes a race in the one that returns the reply
- landed: CI run 42545674289 green; merged as ef06f6f1 (#190)

## PX-030 compatibility regression on PR #281

Release-critical verification, revision:3dca75c1, run:49093161433, job 151015237425.
The write-side fixture was BROKEN-DRIFTED. ExecClient::write_stdin sends a
frame through MessageWriter to the connected pipe. The first missing
precondition was backpressure. Windows accepted the first 2 MiB write while
the peer was idle. Reuse commit:c658c38b from the existing branch, which
requires a stalled send within eight frames and verifies the complete ordered
sequence after cancellation. See windows-framing-2026-12-12.txt for the
original diagnosis and mutation check. Hosted Windows run:49515425630
at revision:dab0e9ac, job 152443012759, passed both cancellation tests
and an_acknowledged_writes_cursor_is_where_the_input_landed. The Windows
desktop job failed separately on terminal keyboard focus (PX-048).

## Correction landed 2026-12-16 (cogniwiss/modbit#281)

A cancelled `ExecClient::next` keeps the frame it was reading. Squash-merged to
main as 2cb8b9d1 from head 01809b93; hosted run 49646052078 passed every job
(`ci-run-49646052078.json`). Main's own run 49748448090 on that commit is red on
one other test, `qual_px_119_an_external_sigkill_while_git_holds_a_conflicted_merge_resumes_it_whole`
on Linux: the test looked for MERGE_HEAD before Git had written it. Status
unchanged (COMPLETE).
