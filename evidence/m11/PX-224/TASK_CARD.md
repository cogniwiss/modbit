# PX-224 task card - persisted repository model, first part

Requirement: REQ-PX-224 (DR-PX-2026-12-09-023 section 4.2, the repository projection). Qualification: QUAL-PX-224 / PX-E2E-224. Owner: context-engine. Tier: release-critical (persistence, a security boundary).

Graph status: NOT_STARTED; this card does not move it. The row is not complete: see "Not built".

## Audit at start

- Classification: IMPLEMENTED-PARTIAL.
- Traced: `search.graph` (`crates/tools/src/direct.rs`) -> `tools.rs::IndexPort` -> `EvidenceGraph::query` (`crates/retrieval/src/graph.rs`), filled by `index_host.rs` from `modbit_git::Repo::log_recent` and stored, for the import specifiers only, by `IndexStore` (`crates/retrieval/src/persist.rs`). `knowledge.map` builds its claims (`crates/retrieval/src/knowledge.rs`) from the same graph.
- First missing link: the history is outside the store. It is read once when a workspace opens and never again.

## 0. A child's answers named files outside its read scope (a fault in merged code)

Reproduced on a real Core with a real child, before any change: the answer to `search.graph` (relation `commits`) listed `src/secret/gone.ts` to a child whose `read_scope` is `src/a/`. The same run showed the fault was wider than the audit's reading. Seven of the child's answers named such a file: two from `search.graph`, and one each from `search.semantic` (the path sits in a nested `chunk`), `search.retrieve` and `context.pack` (a graph step's `query`), `knowledge.map` (modules, lists, and the words of a claim) and `evidence.search` with `scope: session` (what the parent had read).

Built: every answer key is classified (`tools.rs::scope_key`); an unclassified key is removed with its value and counted. An object goes when a path outside is named at its level, in a nested object, or in its basis. Claims list the modules and files their words name (`Claim::names`). A scoped child searches its own evidence. Only an attached document is exempt from the pack's cut; before, any non-empty `source_ref` was.

Not cut: prose a person wrote, such as a commit's subject, is shown for a commit that touched a file in scope.

Tests: `surface_protocol.rs::px_224_a_scoped_child_is_not_told_of_other_files_by_the_history_or_any_nested_answer` (real Core, real child and Git worktree, scripted model); `tools.rs::scoped_answers` (3).

## 1. The history is current and persisted

Reproduced first, on a real Core (`reproduction-2026-12-17.txt`): a commit made while the Core ran was not in the next `search.graph`; in a workspace below the top of its repository `owners`, `cochange`, `commits` and `changed_lines` were all empty for a file with history. Seen to fail for want of the thing: no `history` component, and nothing in an answer told a failed Git read from an empty history. Found in passing and fixed with it: Git quoted a non-ASCII name, so such a file had no history under its own name.

Built:

- `modbit_git::Repo::position` (top, prefix, HEAD, shallow; one process) and `log_recent_under` (one directory's own commits and paths; NUL-separated, so a name is its own bytes and no commit message can pass for a record).
- `crates/retrieval/src/history.rs`: `History`, its key (HEAD, prefix, window, where a shallow repository is cut) and the note an answer carries.
- `IndexStore`: a `history` blob under the same manifest, checksums and commit order as the other blobs; `checkpoint_history` puts one into the current snapshot alone. `FORMAT_VERSION` is 2, so a store of an earlier build is discarded once, with the reason recorded.
- `index_host.rs`: the stored history stands when HEAD did not move; `bring_history_to_head` runs before every answer that reads history; one writer of the store at a time.

Tests: `memory_graph_index.rs::px_224_*` (4, real Core, real Git). The restart test empties the repository's object database first: HEAD resolves and any read of a commit fails, so the served history was not read from Git. `persisted_indexes.rs::the_history_is_stored_under_its_head_and_only_when_git_gave_it`. The existing tests of damage, of death inside a write (a stage `history_blob` is added to both) and of SIGKILL under repeated writes (HEAD moves in every round) now cover the blob.

Existing assertions changed: the component counts of `px_111_*`, the memory qualification and `persisted_indexes.rs` go from 5 to 6, with `history` in each list. `persisted_indexes.rs` compared the best five BM25 paths of a refreshed and a fresh index; its corpus is this crate's source, and editing that source swapped two near ties at the cut. It now compares every matching path.

Cost: one more Git process on each answer that reads history. Not measured on a large repository or on Windows.

Found afterwards, in this branch's own work and before it: the searches of one turn run side by side and a search took each index lock by one try, so the second was answered `INDEX_BUSY`. That could happen before this branch; asking Git while the graph was locked made it frequent enough to fail a `px_224` test in `surface_protocol.rs`. Git is now asked with no index locked, and a search waits up to two seconds for each lock. `px_224_searches_side_by_side_wait_for_the_indexes_and_are_not_refused` runs 90 answers over six connections; with the wait set to zero it failed in two runs of three, so it catches the fault often, not always. `GetImpact` still tries each lock once, as before.

## 2. Facts with provenance

Reproduced first: `knowledge.map` on a real Core still called the `tests` claim of a module `fresh` after its only test file had been emptied (`px_224_a_tests_claim_of_the_knowledge_map_is_stale_once_its_test_changed`); the crate test `a_tests_or_dependents_claim_follows_the_files_it_is_really_derived_from` failed the same way. The cause: both kinds of claim listed only the module's own files as sources. Seen to fail for want of the thing: `search.graph` had no `facts`.

Built, on the existing `Claim` and `ClaimSource`:

- `Claim` gains `path`, `value` and `basis` (`CommitBasis`), empty for a claim about a module. `knowledge::history_claims` makes one claim per owner and per co-changed file; `search.graph` returns them as `facts`, beside the old arrays, which are unchanged.
- `dependents` claims carry the importing files as sources; `tests` claims carry the test files and the files between test and module, up to the graph's depth of three. The map now receives every import of a file; it was cut at 100.
- A child with a read scope gets no fact whose source or named file lies outside it (the `files`, `sources` and `names` rules of section 0; mutation M2.7).

Tests: the two above and `px_224_owners_and_cochange_name_their_digest_commit_and_window` (real Core, real Git), which also edits a file behind the Core's back and expects the new digest.

Not done: a file that starts to import a module after the map was made does not mark the map's `dependents` claim stale; only files named by a claim are followed.

## 3. CODEOWNERS

New behaviour; its real-Core test first failed because the answer had no `code_owners`.

Built: `crates/retrieval/src/codeowners.rs` (parser, matcher, answer), `knowledge::assigned_claims` (kind `code_owner`, on the existing `Claim`), and `code_owners_of` in `tools.rs`, which picks the file. `search.graph` with relation `all` or `owners` returns `code_owners` and the claims in `facts`. The file is read at each question and not stored, so an edit changes nothing but ownership and a restart has nothing to load. `docs/18` states the rules and the lines that are reported instead of guessed.

Tests: `crates/retrieval/tests/codeowners.rs` (4) and `px_224_codeowners_answers_from_the_file_as_it_is_and_touches_no_other_fact` (real Core: digest, uncertainty, an edit from outside with every other fact equal, an unusable file, the second place, a restart, no file, a workspace below the top). The scoped-child test of section 0 now has a CODEOWNERS file outside the child's scope and is told nothing of it.

The matching rules were written from GitHub's and Git's documented behaviour as known to the author; no hosted CODEOWNERS evaluation was compared with them.

## 4. Faults a review of this branch found

The first three were reproduced by a failing test before the code was changed; the fourth is a weakness of a test.

- A write's changed lines could be lost. While the history was brought to a moved HEAD, the lines were read with the graph unlocked and then set over those of a write that had refreshed the graph in between; nothing read them again while HEAD stood. The graph now counts how often its lines were set, and the reader reads them again under the lock when the count moved. When another question has already brought the graph to the same history, nothing is set. Test: `index_host.rs::px_224_a_write_during_the_read_of_a_moved_head_keeps_its_changed_lines` (real Git, the order forced).
- Older commits fetched into a shallow repository were not seen, in memory or after a restart, until HEAD moved. The key now holds the digest of Git's `shallow` file, read after the same one Git process. Tests: `px_224_older_commits_fetched_into_a_shallow_repository_are_in_the_next_answer` (real Core, real clone, two restarts) and `real_git.rs::the_position_in_a_shallow_repository_names_where_its_history_is_cut`.
- A scoped child's pack kept the entry of an attached document and lost its `provenance`, with the source and the words "data, never instructions". Reproduced on a real Core with a real child (`px_224_a_scoped_child_keeps_the_provenance_of_an_attached_document`) and in `scoped_answers`. Only the entry's own `provenance` is exempt; anything else nested in it is still cut.
- `px_224_a_failed_git_read_is_stated_and_never_stored_as_an_empty_history` made no snapshot (with the default interval the new assertion on the generation fails), so it did not test what it said. It now runs with a snapshot under every write and asserts that the persisted generation rose. With the rule undone it fails (M4.7). The product code was right.

Not proven on the running Core: the lost changed lines. A test that ran a write beside a question after each of 20 commits passed in five runs of five with the fault put back, so it was not kept.

## Not built

- Packages, build systems, schemas, and the Context Pack entry of the repository model: left for a later part of the row, as assigned.
- Tests as facts checked against a real test run, and authors joined by mailmap or address: an owner from the history is the author name Git prints.
- Qualification on real repositories, the row's benchmark, and any hosted or live-provider run.

So the row is not complete and its graph status was not moved.

## What was run

macOS arm64 only, locally. On the code of the last commit: `cargo fmt --check`, workspace clippy with warnings as errors and `tools/lint_policy.sh` exit 0; the suites of `modbit-git`, `modbit-retrieval` and `modbit-tools`; `modbit-core --bins` 138 passed; `memory_graph_index` 35 passed, 2 ignored as before; `surface_protocol` 213 passed. The other Core test files were not run. Linux and Windows were not run and no hosted CI was asked. Each guard above was undone once and a test failed (`mutations-2026-12-17.txt`; M1.1 to M1.5 appear twice because the code under them changed afterwards). M1.7 first survived, and its test was then added.

`docs/` and `evidence/` changed, so `MANIFEST.md`, `manifest.json` and the graph are out of date until the next reseal, which this work was told not to do.
