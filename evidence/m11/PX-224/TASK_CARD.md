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
