# PX-223 task card - knowledge records bound to their subjects

Requirement: REQ-PX-223 (DR-PX-2026-12-09-023 section 4.2, the engineering-domain projection). Qualification: QUAL-PX-223 / PX-E2E-223. Owner: memory. Tier: release-critical (schema, persistence, what enters a prompt).

Graph status: COMPLETE, sealed 2026-12-16 (see "Closed 2026-12-16" at the end). Landed on main as c1ba1403 (cogniwiss/modbit#275, merged 2026-12-11). Schema migrations: PX-236 took 20, this takes 21.

## Audit at start

- Classification: IMPLEMENTED-PARTIAL, as the ledger says.
- Traced: `memory.propose` / `memory.query` (`crates/tools/src/direct.rs` -> `memory.rs::CoreMemory`), `PromoteMemory` / `EditMemory` (`memory_commands.rs`), the prompt path (`runtime.rs` -> `select_for_prompt` -> `MemoryStore::select` -> `pack_memory` -> `MemoryFragment::render`), the store (`memory_items`, a projection of the `Memory` events), retrieval-before-edit (`runtime.rs::unretrieved_targets`, `tools.rs` `RetrievalRecorded`) and the review decision (`review.rs`).
- First missing link: a memory item has no subject reference. `MemoryItem` had no field for what it is about, `memory.propose` refused one at its schema, and the only freshness rule was the repository revision: a curated repository fact left the prompt on any commit (`stale_revision`).
- Also absent: any statement of what kind of claim an item is, any evidence reference, and any effect of a task's outcome on an item (`confidence` was written once and never moved).
- Retrieval-before-edit already ignored memory: only `fs.read` and `lsp.*` write a retrieval record. Nothing had to be built for that leg; it is now asserted, and a mutation shows the assertion bites.
- Found in passing, in the PX-236 change this branch sits on, and exercised before it was fixed (`reproduction-2026-12-10.txt`): `memory::screen` rebuilt a redacted proposal from its words and dropped the tenant binding of its id. Two tenants proposing the same secret-bearing words in a shared scope key got one id, and the second tenant's item was silently lost.

## Built

- `crates/domain/src/knowledge.rs` (new): `EpistemicStatus` (`OBSERVED`, `DERIVED`, `PREDICTED`) and the status a record with none stored has, from its source; `TrustTier` (`USER_STATED`, `VERIFIED`, `UNVERIFIED`, `EXTERNAL`), derived from source, validation and status, never stored on its own, and never above `UNVERIFIED` for a prediction; `confidence_after` (the stated confidence as a prior worth four observations, then one observation per outcome); the evidence-reference grammar `<kind>:<value>`.
- `crates/memory`: `MemoryItem` gains `epistemic`, `evidence`, `subjects` (`Subject { path, symbol, digest }`) and `outcomes`. All four are omitted from the stored document when empty, so an item written before reads and writes byte for byte as it did. `MemoryStore::select` judges an item with subjects by the subject check alone: offered while every digest holds whatever the revision is, excluded `subject_changed:<path[#symbol]>` when one changed, excluded `subject_unchecked` when nothing compared them. An item with no subject keeps the revision rule. `promotion_check` does the same (`SUBJECT_CHANGED`). `with_outcome` moves the confidence and keeps the id.
- `crates/event-store`: schema migration 21 adds `memory_items.epistemic` and `trust_tier` and the table `memory_subjects` (one row per subject of a live item). All of it is derived by the projection from the item's document, so the rebuild that follows the migration fills it for every existing item. `memory_about_path` finds the items bound to a file; `memory_knowledge` reads the columns.
- `services/modbit-core/src/memory_subjects.rs` (new): the Core computes every digest itself, through the workspace's path policy (normalization, symlink resolution, protected patterns). A file is bound by the sha256 of its bytes; a definition by the sha256 of its own span, found with the existing tree-sitter symbol extractor (`modbit_retrieval::symbols`), named `name` or `Container::name`. Typed refusals: `SUBJECT_REFUSED`, `SUBJECT_NOT_FOUND`, `SUBJECT_AMBIGUOUS`. The content never leaves the module; binding is not a retrieval.
- `services/modbit-core/src/memory.rs`:
  - `memory.propose` takes `subjects`, `epistemic` and `evidence`. A bound item must be repository-scoped. The Core puts `task:<id>` first in the evidence and drops any `task:` reference the model wrote. Proposing the same words again with subjects re-binds a candidate (`MemoryRebound`); a curated item is re-bound only by a person's edit.
  - `memory.query` returns each item's `epistemic` and `trust_tier`, takes `path` (items bound to that file), and lists an item whose subject changed under `stale` instead of returning it.
  - prompt selection runs the subject check against the task's workspace; the Context Pack entry and the turn's record carry the status, tier, subjects and evidence.
  - `PromoteMemory` and `EditMemory` run the subject check; a person's edit re-binds the subjects to the content as it is.
  - `outcome_requests`: a review decision is an outcome for each curated item the task's prompts carried (`MemoryOutcomeRecorded`, one per item, with the confidence before and after).
  - `screen` keeps the tenant binding and the new fields of a redacted proposal (the PX-236 defect above).
- `services/modbit-core/src/review.rs`: the outcomes are appended in the same transaction as `ReviewDecisionRecorded`, so a decision and its outcomes are on the log together or not at all.
- `crates/prompt-compiler`, `crates/context`: a `PREDICTED` entry is rendered with `epistemic=PREDICTED` in its header and a line saying nobody observed it, it is not the state of the repository, and it does not count as having read a file. Every other entry renders exactly as before, so no existing prompt changes.

## Readings of the record this card made

- "No longer on any HEAD move" is applied to items that have a subject. An item with none still follows the revision: with nothing to compare, dropping that rule would leave stale facts in prompts.
- "Recorded outcomes" are review decisions (`ACCEPT`, `RETURN`). They record that an item was in the prompt of a task a person accepted or sent back, not that it caused either.
- The trust tiers are this card's: the record names "a trust tier" and no values.
- A `PREDICTED` item may be curated and may reach a prompt; it is always marked there. The record forbids presenting it as repository state, not presenting it.

## Proof (local, macOS arm64; real Core processes, their sockets, one real SQLite store, a real Git repository, the real agent loop with a scripted model)

`services/modbit-core/tests/surface_protocol.rs::qual_px_223_a_memory_item_follows_its_subject_and_a_prediction_is_never_a_retrieval`, one run on one store:

- An agent proposes, through the agent loop, a fact bound to the definition `parse`, a prediction bound to the file `src/other.rs` and an unbound repository fact. A subject outside the workspace, a definition that is not there, a subject on a user-scoped item and a malformed evidence reference are each refused with their code and leave nothing recorded. A person promotes the three.
- A commit changes another definition of the same file and another file. HEAD moved. The next task's prompt carries the bound fact and the prediction and not the unbound fact. A candidate bound to the README, which that commit changed, is refused promotion with `SUBJECT_CHANGED`.
- The prediction is in the prompt with `epistemic=PREDICTED` and its notice; the observed item carries no such mark. `memory.query` reports `PREDICTED` / `UNVERIFIED` for it, the Core's `task:` reference first in the evidence, and not the `task:forged` the model wrote.
- With the prediction read back by `memory.query` for the very path, `change.apply` on that file is refused `HARNESS_RETRIEVAL_REQUIRED`; after `fs.read` it succeeds; one file change; no retrieval record names a memory tool.
- The task is sent back, resumed and accepted: the bound fact goes 0.70 -> 0.56 -> 0.633 and the prediction 0.30 -> 0.24 -> 0.367; the fact no prompt carried stays at 0.50.
- The bound definition is edited and committed: the fact leaves the prompt, and `memory.query` names it and the prediction as stale and returns neither.
- The store holds the claim, the tier and one subject row per bound item, with the digest of the definition's own bytes as the test computes it. The Core is killed, its projections reset, the definition given its bytes back: a restarted Core lists the same ids, states and confidences, offers the bound fact again with `confidence=0.63`, and the rebuilt rows equal the ones before.

`services/modbit-core/tests/memory_graph_index.rs::qual_px_223_a_store_from_before_the_migration_keeps_every_item_as_it_was`: the fixture `tests/fixtures/px223-store-v20/core.db` was written by the Core built from the PX-236 branch at af5a8dc2 (schema 20, no such columns or table). After this build opens it: schema 21; every row's id, status and stored document byte for byte what it was; no document gained a field; each row `OBSERVED` / `USER_STATED` as its source implies; no subject row; nothing appended to the log; the same after a rebuild; a new session lists the person's items with their confidence. The PX-236 fixture test (schema 19) passes through 21 as well.

Unit tests: `crates/domain` (`knowledge::tests`, 4), `crates/memory` (`px_223_*`, 5), `memory_subjects::tests` (2: a definition keeps its digest while the rest of its file changes and lines move; refusals), `memory::tests::an_outcome_goes_to_the_items_the_decided_task_carried_and_no_others`, `memory::tests::a_redacted_proposal_keeps_its_tenant_and_its_knowledge_fields`.

Mutation check: `mutation-check-2026-12-10.txt`, 16 of 16 killed. M1 is the failure proof the qualification names (invalidating on any HEAD move fails the unrelated-commit case). M12 makes `memory.query` a retrieval of the path it names and fails the retrieval-before-edit leg.

Tests changed because the behaviour changed: the schema version pins (20 to 21) in `migrations_projections_commands.rs`, `routing_state.rs` and `real_sqlite.rs`. No assertion was weakened.

Regression:

1. `cargo fmt --all --check` clean; `cargo clippy --workspace --all-targets --locked` clean.
2. `cargo test --workspace --locked --no-fail-fast`: 1989 passed, 6 failed, 48 ignored. All six are language-server tests (`modbit-diagnostics::servers` x3; `surface_protocol` `m3_4_headless_…`, `qual_ev_0070_…`, `qual_px_027_…`) and failed with "No such file or directory": this fresh worktree had no `node_modules`, my setup omission. After `pnpm install --frozen-lockfile` all six pass (4 of 4 and 3 of 3). The rest of the suite was not rerun after the install; nothing in it changed.

## Remaining gaps

- **The desktop and the typed protocol do not show the new fields.** `MemoryItemView` is unchanged, so the Memory view shows the moved confidence and nothing of status, tier, subjects, evidence or outcomes. They are in `memory.query`, the Context Pack record and the store. A person cannot bind a subject through `ProposeMemory`; only the agent's tool can.
- **Outcomes come from review decisions only.** A task that ends without a review (a child task, a cancelled or failed run) records none. PX-220's delegation outcome is on another branch and is not wired in.
- **Attribution is by presence.** Every curated item a task's prompts carried takes the task's outcome, relevant or not.
- **A status is not part of an item's id.** The same words proposed once as an observation and once as a prediction are one item; the first proposal's status stands.
- **A curated item whose subject changed stays curated** and is simply not offered. Nothing retires it; a person's edit re-binds it. No event is written when an item goes stale.
- **Binding needs a grammar for a definition.** A file of a language without a tree-sitter grammar here can be bound as a whole file only. A definition is found by name; overloads or two same-named definitions in one container are ambiguous and refused.
- **Subject checks read files while the store lock is held** in `PromoteMemory` and `EditMemory` (not in prompt selection or `memory.query`).
- **Evidence references are checked for form, not existence**, except the Core's own `task:` reference.
- **A subject does not travel with a shared item**: sharing to a broader scope keeps the status and evidence and drops the subjects.
- **Tool schemas changed** (`memory.propose`, `memory.query`), so the tool-definition part of every prompt changed. PX-230's byte-identity baseline must be taken after this.
- **docs/19 is not edited** (as with PX-236); the as-built paragraph there still describes schema V16.
- Not run when this card was written: hosted CI, Linux, Windows. They have run since ("Closed 2026-12-16"). The mutation checks ran on macOS arm64 only.
- The PX-236 gaps on this branch stand.

## Closed 2026-12-16

- Hosted run 49646052078 (head 01809b93, which contains c1ba1403; all 19 jobs passed, `ci-run-49646052078.json`). `qual_px_223_a_memory_item_follows_its_subject_and_a_prediction_is_never_a_retrieval`, `qual_px_223_a_store_from_before_the_migration_keeps_every_item_as_it_was` and the unit tests named above report `ok` in the Rust jobs of Linux (152975564905), macOS (152975670905) and Windows (152975565833). The Core code this row touches was unchanged between that head and the main it merged into (2cb8b9d1).
- Every acceptance and QUAL clause was checked against the text by an audit and by a second reader set to refute it; neither found an open clause. The model is scripted; the row asks for no live provider.
- Reading stated with the seal: "no longer on any HEAD move" applies to an item that has a subject. An item with none still goes stale with the revision (docs/19).
- Left open, outside the clauses: a person cannot bind a subject or give evidence through `ProposeMemory`; the desktop shows none of the new fields; a copy shared to a broader scope drops its subjects, so once promoted it could outlive a change to them (read from the code, not reproduced).
- Build digest: none is recorded. The test jobs build from the head revision above and publish no binary.
