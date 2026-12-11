# PX-188 task card - memory privacy

Classification at start: IMPLEMENTED-PARTIAL (scopes, delete, promote existed; no scope-widening share, no redaction before sharing, no person-facing view).
First missing link: nothing widened a private item into a shared scope; the desktop had no memory surface.

Built: crates/memory redact_personal + MemoryItem::shared_as; services/modbit-core memory::share and the ShareMemory command (author-only, widening-only, redacted, shared_from link on the log); TS client + desktop IPC/preload/Customize "Memory" section (list with scope/source/status, remember, keep, share, delete).
Real proof: services/modbit-core/tests/memory_graph_index.rs qual_px_188 (real Core process, restart rebuild) and apps/desktop/e2e/px-188-memory.spec.ts (packaged Electron, real Core, recorded model requests, relaunch).
Existing proof reused: px_113_a_promoted_memory... covers delete -> next request/inspector/rebuild.
Not covered: accessibility (axe) pass on the new section; another human principal (the Core has one local user, so "another user's private item" is covered at the store level in memory.rs tests, not end to end).

## Correction 2026-12-10: a memory item is changed only from inside its scope

- Finding (reconciliation for the proposed DR-PX-2026-12-09-023, reproduced on the real Core): `memory_commands::resolve_id` passed an id it could not find in the task's scope chain through unchanged, and `memory::promote`, `edit`, `share` and `forget` loaded the item by id alone. A task in repository B that named a curated item of repository A by its full id deleted it (`MemoryForgotten { changed: true, status: "deleted" }`).
- Classification before: IMPLEMENTED-PARTIAL (scope boundary on mutation). First missing link: the four mutations never compared the item's scope with the acting task's chain; only listing and id-prefix resolution did.
- Evidence tier: release-critical (permissions, canonical persistence). Owner unchanged: `memory`; no second store or policy path.
- Reach today: one Core serves one tenant and one local user, so the caller that could do this was the same person working in another repository, or a client holding an id. It is the boundary any later tenant, repository, workspace or agent learning scope depends on.

### Built

- `services/modbit-core/src/memory.rs`: `MemoryCtx.scopes`, the scope keys of the acting task's chain (required, no default); `load_in` returns an item only when its scope is one of them; `promote`, `edit`, `share` and `forget` use it after their command-replay check, so a replayed command still answers as recorded. An id outside the chain gets each command's existing unknown answer and appends nothing.
- `services/modbit-core/src/memory_commands.rs` `ctx_of` and `services/modbit-core/src/tools.rs` (the model-facing memory port) fill `scopes` from the task's chain.

### Proof (local, macOS arm64; real Core process, real socket, real SQLite store, two real git repositories)

- `services/modbit-core/tests/memory_graph_index.rs::px_188_a_memory_outside_the_tasks_scopes_cannot_be_changed_by_its_full_id`: from repository B's task, forget, supersede, edit, promote and share of repository A's items by full id change nothing (`UNKNOWN_MEMORY` or `changed: false`), no memory event is appended, and A's list is as it was; from A's own task promote, edit, share and forget still work.
- Mutation check: `mutation-check-2026-12-10.txt` (the sources as on main 4425c73d fail the test at the first cross-scope forget).
- Re-run: the whole `memory_graph_index` file, the Core's unit tests (108), the `modbit-memory` and `modbit-cli` crates, fmt and workspace clippy.

### Remaining gaps

- Tenant binding of scope keys and learning scopes beyond the existing chain are not part of this correction (proposed PX-236).
- User-scope items stay changeable from any task of the same user, by design of the chain.
- No desktop E2E was added: the desktop sends these commands for the task whose list it shows.
