# PX-236 task card - learning scopes, tenant binding, repository identity

Requirement: REQ-PX-236 (DR-PX-2026-12-09-023 section 4.6). Qualification: QUAL-PX-236 / PX-E2E-236. Owner: memory. Tier: release-critical (a security boundary, schema).

Status: the first part merged as a6479ef4 (#274) and passed hosted CI on Ubuntu, macOS and Windows (run 49646052078 at 01809b93); both prerequisites, PX-188 and DOC-PX-021, are COMPLETE. The second part (below, 2026-12-16) is on the local branch fix/px-230-236-gaps and has no hosted run. `graph/project-graph.json` is the status.

## Audit at start

- Classification: IMPLEMENTED-PARTIAL.
- Traced: `ProposeMemory`/`PromoteMemory`/`ForgetMemory`/`EditMemory`/`ShareMemory`/`ListMemory` (`memory_commands.rs`) and the agent's `memory.*` tools (`memory.rs::CoreMemory`) -> `ScopeChain` -> `EventStore::memory_in_scopes` / `memory_get` -> `memory_items`, a projection of the `Memory` events; and the prompt path `runtime.rs` -> `select_for_prompt`.
- First missing link, exercised before any change (`reproduction-2026-12-10.txt`): one store, a second Core started with `--tenant-id`. Its task listed all four of the first tenant's items. `memory_items` had no tenant column; the scope keys `user:<id>`, `agent_profile:<name>` and `repository:<path>` are the same for two tenants; reads were by scope key alone.
- Found while designing the fix:
  - `promote` read its conflict set by scope key alone, so one tenant's promotion could supersede another tenant's curated item on the same topic.
  - An item id was a hash of scope, type, topic and content. Two tenants writing the same words in a shared scope key had one id, one row and one event aggregate.
  - The repository scope key was the workspace path: a worktree or a second clone of a repository had no access to its memory, and whatever sat at a reused path inherited it.
  - A rebuild after a schema migration deleted `memory_items` rows that were on no log yet (a store older than PX-113), before the Core's import could put them on the log.

## Built

- `crates/domain/src/learning.rs`: `LearningScope` (`GLOBAL_PUBLIC`, `TENANT`, `REPOSITORY`, `WORKSPACE`, `AGENT`) and the one mapping from a memory scope kind: organization and space are TENANT, repository is REPOSITORY, agent profile is AGENT, user, session and run are WORKSPACE. No memory scope maps to GLOBAL_PUBLIC. (The mapping of user memory to WORKSPACE is this card's reading of the record, which does not spell it out.)
- `crates/event-store`: schema migration 20 adds `memory_items.tenant_id` and `learning_scope` and an index. The projection takes the tenant from the event's envelope; an event of another tenant on an item id neither replaces nor removes the row. `memory_get_for`, `memory_in_scopes_for`, `memory_all_for` and `memory_binding` are the tenant-bound reads; the old unbound reads stay as hidden store plumbing. The rebuild that follows a migration carries over rows that are on no log until the Core has imported them.
- `crates/memory`: `Scope::learning_scope`; `MemoryItem::content_id` and `bound_to` put the tenant into a new item's id; an item written before keeps its id.
- `services/modbit-core/src/memory.rs`:
  - every read names the chain's tenant (`list`, prompt selection, the tools' query, `load`, the promotion conflict set, history and use counts);
  - `repository_identity`: `git:<digest of HEAD's root commits>` for a repository, `path:<digest of the canonical path>` for a directory with no commit; the chain's repository scope is that identity;
  - `adopt_repository_identities`, run at start after the legacy import: each item still keyed by a path gets one `MemoryRescoped` event that moves it to the identity of the repository at that path (its path digest when the path is gone); id, content, status and history are kept;
  - a proposal that says what a live item in the same scope already says is that item (ids derived before the binding still deduplicate);
  - `global`, `public` and `global_public` as a scope name are refused `PRIVATE_TO_GLOBAL_REFUSED` by `ProposeMemory`, `ShareMemory` and the tool port. No `Scope` variant is global, so a stored item cannot be in that scope.
- `crates/skills/src/evolution.rs` and `services/modbit-core/src/skills.rs`: a lab trace carries its tenant, learning scope and repository identity; `Lab::seal` refuses a trace of a tenant or a repository in GLOBAL_PUBLIC, a private scope with no tenant and an unknown label; `Lab::traces_of(tenant)`.
- Audited and left as they are: outcome statistics already join on the tenant (`statistics.rs`, `for_tenant`). **This was wrong**: the join was on the label of the snapshot, not on what it was derived from; see 2026-12-16 below.

## Proof (local, macOS arm64; real Core processes, their sockets, one real SQLite store, real Git repositories and a clone)

`services/modbit-core/tests/memory_graph_index.rs`:

- `qual_px_236_one_tenants_memory_is_not_listed_selected_or_changed_from_another_tenant`: two Cores, two tenants, one store, the same person id, agent profile and repository. The second tenant lists nothing, its model request holds none of the first tenant's memory, and forget, supersede, edit, share and promote by full id change nothing. The same words in the same scope key are a second item with another id; none of the second tenant's events is on an aggregate of the first. The first tenant then finds every item as it left it and its prompt carries its convention.
- `qual_px_236_a_store_from_before_the_migration_keeps_every_item_bound_to_its_tenant`: the fixture `tests/fixtures/px236-store-v19/core.db` was written by the Core built from this branch before the change (schema 19, no tenant column; written by the ignored test `px_236_write_the_pre_migration_fixture`). After this build opens it: all five items with their ids, statuses and words, bound to their tenant with the right learning scope; the two repository items keyed by a path digest; the forgotten item still gone; the earlier events untouched and exactly two `MemoryRescoped` after them; the same rows after a rebuild from the log and nothing more appended on a second start; a new session lists the person's, agent's and organization's items; another tenant lists nothing.
- `qual_px_236_a_row_on_no_log_survives_the_migration_and_follows_its_repository`: the same fixture with a pre-PX-113 row inserted and the import flag cleared. The row survives the migration, is imported under the tenant and re-keyed to `git:`; a clone of the repository lists it and writes memory the first checkout reads; another repository neither lists it nor can forget it by id.
- `qual_px_236_no_command_or_tool_puts_memory_in_the_global_public_scope`: `ProposeMemory` and `ShareMemory` (a repository item and a private one) under five spellings are refused `PRIVATE_TO_GLOBAL_REFUSED`; `memory.propose` has no such scope in its schema; nothing is appended; every row is private and bound.
- `px_188_a_memory_outside_the_tasks_scopes_cannot_be_changed_by_its_full_id` (merged in from the PX-188 branch) still passes.

Also: `crates/event-store/tests/memory_projection.rs::a_memory_row_is_bound_to_its_events_tenant_and_another_tenants_event_does_not_touch_it`; `crates/skills/tests/evolution.rs::px_236_a_tenants_trace_is_never_sealed_into_the_global_public_scope`; the PX-189 real-Core trace test now asserts the trace's tenant, scope and `git:` identity, that another tenant reads no trace, and that the same trace offered to GLOBAL_PUBLIC is refused; Core unit tests for the identity, the refusal and the chain.

Mutation check: `mutation-check-2026-12-10.txt`.

Tests changed because the behaviour changed: the schema version pins (19 to 20) in `migrations_projections_commands.rs`, `routing_state.rs` and `real_sqlite.rs`; `routing_state.rs`'s older-database helper drops `memory_items`; `memory_projection.rs` appended each event under a fresh random tenant and now uses one.

Regression, in order:

1. `cargo fmt --all --check` and `cargo clippy --workspace --all-targets --locked`: clean.
2. `cargo test --workspace --locked --no-fail-fast`: 1978 passed, 2 failed, 48 ignored. Both failures were this change's:
   - `architecture-lint::this_repository_spawns_git_only_in_the_runner`: the identity ran `git` with `std::process::Command`. It now goes through the hardened runner (`modbit_git::output`), which also keeps a hostile repository's configured programs out of the call.
   - `modbit-bench-agent-engineering::qual_px_186_…`: the memory-ranking benchmark re-creates its fixture repository for every pass and relied on the path to make item ids equal across passes. With the repository named by its root commit, each pass was a new repository and ties broke differently. The harness now commits at a fixed time, so the same files are the same repository. Scoring, corpus, expected output and the retained comparison are untouched.
3. After those two fixes: clippy clean; `architecture-lint`, the whole `modbit-bench-agent-engineering` package (30 tests) and the whole `modbit-core` package rerun. Core: 754 passed, 1 failed, 28 ignored. The one failure, `run_control::qual_px_050_send_now_cancels_a_long_shell_command_through_the_broker`, is a timing race in a test this change does not touch (the interrupt landed before the shell command started: `RECOVERED` where it expects `TOOL_CANCELLED`); it passed in run 2 and passes 3 of 3 alone.

The other workspace packages were not rerun after step 2's fixes; neither fix touches them.

## Second part, 2026-12-16: patterns, statistics and candidates

Reproduced first, on the real Core (`reproduction-2026-12-16.txt`; `services/modbit-core/tests/px_236_learning_tenants.rs` at the commit before the change):

1. A tenant that takes the lease of another tenant's session on a shared store materialized a statistics snapshot, under its own name, from the other tenant's baseline. Baselines, the snapshot lookup behind routing and the policy search read the session without asking whose events they were.
2. A Core that admitted another tenant's session as a handoff sealed the origin tenant's run — arguments and responses of its tool calls included — into its own lab as its own trace.
3. The lab's maintainer merged two tenants' traces with one observation into one pattern. Patterns, the index and candidates said nothing of whose they were.

Built:

- `modbit_domain::learning::LearningBinding` (tenant, learning scope, repository; the names a trace already had) with the two rules everything uses: `check` (nothing of a tenant's or a repository's in GLOBAL_PUBLIC; a private scope names its tenant) and `may_be_read_by`.
- `crates/skills/src/evolution.rs`: the binding is on `EvolutionPattern`, `IndexEntry`, `SkillCandidate` and `ImpactRecord`, left out when empty, so ids written before hold. The maintainer groups by it, supersedes only within it and puts it into the pattern id; a trace private to a working context or an agent gives no pattern, because it does not name the context. `Lab::open_for(root, reader)` lists, hydrates, corrects, proposes from and promotes only what is that reader's or public. A candidate takes the narrowest binding of its evidence. What it rests on is read back from the lab, down to the sealed traces, whose ids are their digests: a changed label on a trace, a pattern or a candidate is refused, in memory and on disk. Skill versions are in a directory per reader, so a rollback cannot take another tenant's version of a skill with the same name. `Lab::open` is the operator's: it lists everything and learns only from what is public or names nobody.
- `services/modbit-core`: baselines, published bundles, the snapshot lookup (routing, policy search, the surface, the promotion gate) and the trace producer read only events of the Core's tenant.
- `benchmarks/outcome-statistics`: a snapshot carries the scope `TENANT`, under its digest; `Snapshot::verifies`; `for_tenant` refuses a snapshot of nobody's or with another scope.
- docs/19 and docs/26 say so.

Proof (real Core processes, one store and one lab directory opened by two tenants' Cores in turn; a handoff through `ReadMirrorEvents`, `ImportObjects` and `ImportMirroredEvents`; the model is scripted):

- `qual_px_236_one_tenants_statistics_teach_another_tenant_nothing`: another tenant's read, policy search and materialization over the session are refused; its run there is routed on no statistics; its baseline counts its own task alone; the first tenant still reads its own snapshot.
- `qual_px_236_two_tenants_in_one_lab_learn_apart`: traces sealed by two Cores of one repository give a pattern to each tenant; listing, hydrating, consolidating and proposing across is refused, with evidence assembled by hand too.
- `qual_px_236_an_admitted_handoff_brings_no_learning_across`: not admitted, the import is `TENANT_MISMATCH`; admitted, with every object it names, the receiver lists and selects none of the origin's memory, seals only its own run and counts only its own task.
- `crates/skills/tests/evolution.rs`: `px_236_patterns_candidates_and_versions_stay_under_their_tenant_and_repository` and `px_236_a_lab_from_before_the_binding_keeps_its_ids_and_teaches_no_tenant` (a lab written by the build before: every id holds, its unbound pattern and candidate are rebuilt identical, the pattern it merged from two tenants is kept and refused as evidence).
- `benchmarks/outcome-statistics/tests/statistics.rs::px_236_a_snapshot_carries_its_scope_and_an_older_one_still_verifies` (a snapshot written by the build before).
- No existing assertion was changed. One existing test (`qual_px_189_…` in `surface_protocol.rs`) now opens the lab as the tenant and repository of its trace before it proposes.

Mutation check: `mutation-check-2026-12-16.txt`, 29 mutations with the QUAL's own (forget without the scope chain) first; two survived the first run and are caught in the second, recorded there.

## Remaining gaps

- **No hosted run of the second part**; Linux and Windows have not run it.
- **The derived retrieval, symbol and knowledge indexes** under the data directory are still keyed by the canonical workspace path with no tenant (caches rebuilt from the workspace, which section 4.6 does not list). Residual.
- **Reading a session is not bound to a tenant.** A Core can read and lease any session in its own store, which a handoff needs; what is bound is what is learned from it. Two tenants on one data directory is a test arrangement, not a product one.
- **Whoever can write files in the lab directory** can replace a trace and everything above it; the checks catch a changed label, not a forged chain. The lab's lease is PX-235's.
- **Whether a handoff should carry memory across tenants** needs the governance record section 4.6 names. Today it does not, and a test holds that.
- **The Model Registry** of a data directory is one for every tenant that opens it. It holds no observation; a promotion into it rests on the promoting tenant's statistics.
- **Repository identity is the root commits of `HEAD`.** A shallow clone has a different "root" than a full one and changes identity when unshallowed; two repositories that share a root commit (a fork) are one identity inside a tenant; a directory with no commit is named by its path digest and gets a new identity at its first commit (items written before stay under the path digest). Old items whose path is gone stay under their path digest: kept, but read by no repository.
- **The first chain for a repository in a Core's life runs one `git rev-list` (hardened runner) while the store lock is held**; it is remembered afterwards. Not measured.
- **Item ids changed shape for new items** (the tenant is in the hash); the retained memory-ranking comparison was measured with the old ids and is not re-measured.
- **The fixture's repository path is a macOS temp path that no longer exists**, so the committed-fixture test exercises the path-digest branch; the `git:` branch of the re-keying is exercised by the second migration test with a row inserted in the old shape.
- The memory tool's refusal of the global scope is its argument schema's (`SCHEMA_VIOLATION`), not `PRIVATE_TO_GLOBAL_REFUSED`; the port's own refusal is covered by a unit test only.
- No packaged leg and no desktop surface was checked: the Memory view shows the scope key, which is now `repository:git:…`.

## Next safe action

Run the branch in hosted CI on the three systems, retain the run as `evidence.json`, then move the status through `graph.py`.
