# Context, Retrieval, and Engineering Knowledge Engine

> **Authority date:** 2026-09-05  
> **Product:** Modbit — clean-slate implementation dossier  
> **Status vocabulary:** **LOCKED**, **PROVISIONAL**, **EXPERIMENT**, **DEFERRED**, **REJECTED**  
> **Source-of-truth rule:** latest explicit Modbit decision > locked decisions > current dossier > older project documents. Older Code-OSS/Modbit Lite material is historical only when it conflicts with this dossier.


## Objective

Maximize task-relevant evidence per token. Modbit uses retrieval-before-edit and exposes provenance so users and agents can inspect why context was selected.

## Index inputs

For each immutable workspace revision:
- file paths and exact text;
- lexical token index (BM25);
- semantic chunk embeddings;
- tree-sitter AST and symbol definitions;
- headless LSP symbols/references where the language has earned Tier A (`76_LANGUAGE_AND_PLATFORM_SUPPORT_MATRIX.md`);
- import/dependency edges;
- Git ownership/change history and changed-line context;
- diagnostics;
- test mappings and recent runtime evidence;
- repository engineering memory with scope/confidence.

Generated/vendor/binary paths are policy-tagged and not indexed by default.

## Concrete local indexing stack

- **Exact/regex:** ripgrep-compatible Rust search path.
- **BM25:** Tantivy index per repository snapshot family.
- **Semantic ANN:** USearch HNSW index with versioned embeddings.
- **Syntax:** tree-sitter parsers for supported languages.
- **Semantic language services:** headless LSP processes normalized into Modbit diagnostics/symbol records.
- **Graph:** compact adjacency store in SQLite metadata + memory-mapped edge segments for hot revisions.

Embedding is an infrastructure feature, not reasoning. If semantic embedding is unavailable, exact/BM25/AST/LSP remain fully functional.

## Retrieval planner

```text
L0 Exact       known path/identifier → exact/regex/symbol
L1 Hybrid      unknown wording       → BM25 + semantic + exact fusion
L2 Structural  cross-file relation   → AST/LSP/dependency graph expansion
L3 Engineering impact/debug          → L2 + Git + diagnostics + tests + runtime evidence
```

Planner starts at the cheapest level supported by query features and escalates only when confidence/coverage is insufficient. This prevents “use every index for every query” latency regressions.

## Fusion

Candidates carry source-specific scores but are combined using rank-based fusion plus deterministic boosts for exact symbol/path match, workspace freshness, changed lines, diagnostic linkage and dependency distance. Duplicates are collapsed by code span identity. Optional LLM reranking is not required for P0 correctness and cannot be the only ranking path.

## Context Pack

```text
ContextPack {
  pack_id
  workspace_revision
  query/task fingerprint
  entries[] {source_ref, span, provenance, freshness, reason, score, token_cost}
  omitted_summary
  token_budget
  compiler_version
}
```

Packing is budget-aware: exact task constraints and critical diagnostics first, then highest marginal evidence utility. Context Ledger records every injected entry and later whether the agent actually referenced/used it.

## Index freshness

Workspace service emits revision events. Small edits update exact/BM25/AST/Git metadata incrementally. Semantic embedding is queued only for changed chunks. A query may run against an older semantic index only if its generation is declared and changed files are covered by exact/lexical overlay; otherwise escalate to fresh deterministic retrieval.

### The history an answer rests on

As built (PX-224, first part): `crates/retrieval/src/history.rs` holds the newest 200 commits that touched the workspace, read at one HEAD. `IndexStore` keeps them as a `history` blob beside the per-file records, under that HEAD, the workspace's place in its repository, the window and, for a shallow repository, the digest of Git's `shallow` file, which changes when older commits are fetched under the same HEAD. An answer that reads history (`search.graph`, `search.retrieve`, `context.pack`, `search.impact`, `GetImpact`) first asks Git where HEAD is, one process and no log. When HEAD did not move the stored commits stand, also across a restart; when it moved, the log and the worktree's changed lines are read again and the history is put into the current snapshot. Paths are relative to the workspace root, which may lie below the repository's top; a commit that touched nothing under the root is not in the window. Git runs with the graph unlocked; when a write refreshed the graph in the meantime, the changed lines are read once more under the lock, so an older read never replaces a newer one.

`search.graph` states the history it answered from in `history`: `state` (`read`, `no_repository`, `no_commits`, `failed`), the `head`, the `window`, `commits_read`, whether that is `complete`, and the `reason` when something is missing. A failed read is never stored and takes the stored history from nobody. `GetIndexStatus` lists it as the component `history`, which may also be `refreshed` or `unavailable`.

`search.graph` also returns `facts`: each owner and each co-changed file as a claim of the knowledge map's own type (`crates/retrieval/src/knowledge.rs`), kind `history_owner` or `cochange`. A claim names its `path` and `value`, its `sources` (path and digest of the bytes on disk at the moment of the answer; a file that is gone has none and stays in `names`) and its `basis`: the HEAD read, the newest commit that supports it, how many commits do of how many that touched the path, and the window. An owner here is an author name counted in commits. It is not an assignment.

A claim of `knowledge.map` that a module is imported or tested by others has those files among its sources, for tests also the files through which the test reaches the module, so editing or deleting one makes the claim `stale` or `missing`.

Whom a CODEOWNERS file assigns a path to is a third kind, `code_owner` (`crates/retrieval/src/codeowners.rs`), never merged with the history's owners. The first of `.github/CODEOWNERS`, `CODEOWNERS` and `docs/CODEOWNERS` that exists is read from disk at each question, so nothing of it is stored. The last line that matches decides, also when it names nobody. Each claim rests on that file's digest and names the line and pattern. Lines with `!`, `[` or `]`, a backslash before anything but a space, an empty, `.` or `..` part, or an owner that is neither a handle nor an address assign nothing and are listed in `code_owners.unsupported`; a claim decided before such a line is marked `uncertain`. `code_owners.state` is `read`, `absent`, `unreadable` or `outside_workspace`; the last is a workspace below the top of its repository, for which the file outside it is not read. A handle is reported as written: nothing checks that the user or team exists.

## Answers to a child that reads part of the worktree

As built (REQ-PX-116, PX-224): `services/modbit-core/src/tools.rs::scope_results` cuts every answer of the search port to the `fs.read` selectors of the child's lease. Every key an answer may carry is classified in `scope_key`; an object that names a file outside the scope, at its own level, in an object nested in it or in what it was derived from, is dropped whole. A document the person attached to the child's task is no workspace file: its pack entry stays, with the provenance that says where it came from and that it is data. A key nobody classified is removed with its value and counted in `withheld_unclassified`, so a new field that bears a path fails closed. `evidence.search` with `scope: session` is answered from the child's own task, and the answer's `scope` says so.

## Benchmark gates inherited from project research

Use the same-model, same-task methodology when comparing retrieval profiles:
- A: baseline exact/search tools;
- B: hybrid exact + BM25 + vector;
- C: Modbit structural context engine.

Target on BrowseComp-Plus-equivalent protocol: preserve ~99% answer accuracy while aiming for at least ~40% input-token reduction, ~45% tool-call reduction and ~40% agent-time reduction versus baseline. These are **targets, not claimed results** until reproduced.

For repository engineering, additionally measure relevant-file recall@K, evidence precision, changed-code impact accuracy, cold-index time and incremental-index latency. SWE-QA-style multi-hop questions are a P1 comparative gate.


## V2 Skill Evolution knowledge boundary

The evolution-lab-inspired **Skill Evolution Knowledge Store is not Engineering Memory**. It is an evaluation artifact store for patterns distilled from sealed traces. Production context does not automatically read it. An approved skill may cite PURPOSE/evidence metadata, while detailed optimization traces remain outside normal PromptEnvelope. This preserves the locked invariant that transcript/optimization history cannot silently become durable runtime memory or authority.

## Role-specific conditional routing inputs

Supply bounded intrinsic task/repository features without requiring full index build; missing features use conservative fallback. Model/price/availability/allowlist/cache/objective facts remain outside the learned profile. Compiler joins separately versioned Outcome Statistics and cache/context estimates.

Solver/reviser progressive disclosure stays governed. Reviewer context binds original task, criteria, candidate diff, relevant code and static diagnostics/tests/API/security evidence to one revision and excludes solver hidden reasoning by default. Bounded extra evidence can be gathered through the disposable review environment of EPR-018; canonical state stays read-only. Stale reviewer evidence cannot approve a new candidate. Record the context/compiler/statistics/gate/risk versions needed for exact replay; docs 27/38/61 govern.
