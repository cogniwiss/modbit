# PX-230 task card - harness configuration as one versioned surface

Requirement: REQ-PX-230 (DR-PX-2026-12-09-023 section 4.4). Qualification: QUAL-PX-230 / PX-E2E-230. Owner: skills. Tier: release-critical (affects every prompt).

## Audit at start

- Classification: NOT-FOUND, as the ledger says. The prompt templates, the delegation rule, the packing and compaction numbers, the repair bounds and the specialist profile were Rust constants in eight files; nothing named the set of them and no run recorded which set it ran under.
- First missing link: no loadable configuration.

## Built

- `crates/skills/src/harness.rs`: `HarnessConfiguration`, the closed surface (29 entries, listed one by one in `the_surface_is_exactly_the_closed_list`), its defaults, its bounds and its strict reader. A document is the entries it has, over the defaults; an unknown entry at any depth, or a value outside its bounds, refuses the whole document. `Harness` is a configuration in force: resolved per-model profiles, one canonical byte form, and its sha256.
- `crates/prompt-compiler`: `compile_with(input, templates)`. Segments, their order, provenance and the labels that mark text as data stay the compiler's. The runtime's numbered rules are a fixed constant the system template must place through `{runtime_rules}`.
- `crates/context`: `pack_memory_within(candidates, limits)`.
- `services/modbit-core/src/harness_config.rs`: read once at start from the file `MODBIT_HARNESS_CONFIG` names; absent, the built-in one. A refused or unreadable file stops the start with the reason. It is read before the data directory is opened or a broker started, and never from a repository, a task or a model.
- Wired: system, task turn, state heading, delegation rule; tool descriptions (the effect tag stays the Core's) and the projection default; memory ranking and packing; pre-turn pack bounds; skill budget; compaction tail and thresholds; repair bounds; the computer-use specialist's guidance and budget; per-model profiles for all of these.
- On the record: `harness_digest` on `RunCreated`, on `RunResumed` (a Core with another configuration resumes a run under its own, and says so) and on each context-pack record; the canonical form is in the object store under that digest. A reviewer's run names the built-in one.
- Outcomes: solver statistics are keyed on the configuration. `baseline::assemble` keys each task on the digests its own runs named, not on the Core that publishes; a task two configurations had a part in is neither's. For the built-in one the key is unchanged. The escalation and reviewer keys carry no harness, as before.

A configuration file, for example:

    {"schema_version": 1, "version": "short-heading-1",
     "prompt": {"state_heading": "State now:"},
     "models": {"gpt-5-mini": {"repair": {"max_attempts_per_task": 4}}}}

## Readings of the record this card made

- "Alters policy, a ceiling or a verification contract" is refused by having no field for any of them, not by reading the words of a template. A template may say anything; the Capability Kernel, approvals and verification do not read prompts.
- Where a listed entry stands next to a fixed one, the fixed part stays out of the surface: the runtime rules in the system segment, the labels that mark memory, retrieved text, hooks and repository instructions as data, the prediction notice, and a tool's effect tag.
- "Approved bounds" of the repair policy: docs/28 section 5 approves values, not ranges. The approved values are read as ceilings: a configuration may stop a task sooner, never let it try longer. `reproduction_required` is a verification contract, so it is not a parameter.
- A specialist profile may add guidance beside the built-in instructions and lower its own budget. It may not change the instructions (they carry the rules for credentials and confirmations) or the tools.
- Reviewer isolation: a review task runs under the built-in configuration whatever the Core's is.
- After the provider refuses a request as too long, the transcript is compacted at least as far as the built-in configuration would; the configured tail holds otherwise.
- Operator environment variables and a task's or a model's own setting still win over the configuration where they exist today.
- Tools whose description states facts of the turn (`plan.update`, `tool.search`, `context.fast`, `proc.*`) and a connected server's tools are not describable. Nor is one whose built-in description says that what it reads is untrusted, or that the model never handles a secret (the browser, computer, forge and external tools, `memory.query`, `skill.load`, `handover.request`, `agent.result`).

## Proof (local, macOS arm64; real Core binary, real socket, real SQLite store, real Git repositories and verification commands; the model is scripted)

The baseline, `services/modbit-core/tests/fixtures/px_230/baseline.json`, is every request body a scripted provider received from the build at `87650cd7`, before any product change: four scenarios, five tasks (coding in a trusted repository with instructions, rules, curated memory and retrieved context; a failed check and its repair; the program-only tool surface; compaction epochs, opened at the turn boundary so no worker's timing decides). It was recorded three times on that build and the three recordings are identical. Ids, clocks, elapsed time and the repository's directory are replaced by placeholders that keep identity across the run's requests; nothing else is normalised. The stand-in reports a fixed token count, because the prompt carries the provider's count of the previous request and a count of bytes would carry path lengths.

`services/modbit-core/tests/px_230_harness_configuration.rs`:

- `..._the_default_configuration_sends_what_the_build_before_it_sent`: every request equals the baseline, with no file and with a file that says nothing but its name; every run names one digest, and the store holds the configuration under it.
- `..._a_changed_configuration_changes_exactly_the_segment_it_names`: delegation rule, system, task turn, two tool descriptions (in the tool list and in what `tool.search` says), a repair bound, the profile of the model that runs (applies) and of another model (does not). Each expected capture is the baseline with that one segment rewritten, compared in full. The projection default reproduces the baseline the environment variable gave. A shorter memory entry changes only the task turn that has memory. A longer compaction tail keeps more transcript and leaves the requests before the epoch alone.
- `..._context_and_repair_parameters_reach_the_run`: the pre-turn pack's recorded budget and the run's no-progress bound.
- `..._a_configuration_outside_the_surface_is_refused_whole`: thirteen documents (policy, a ceiling, approvals, verification, `reproduction_required`, a widened repair bound, a template without the runtime rules, `plan.update`, a stated effect, a holdout entry inside a model profile, an unknown ranking, an unknown schema, a trust label rewritten), each beside an entry that would be fine. The Core does not start and names the entry. It leaves nothing in the data directory. A file that is absent does not start either.
- `..._an_outcome_is_keyed_on_the_configuration_that_earned_it`: one task under the built-in configuration, one that a Core with another one resumes, one under that other; the published baseline gives three different keys.

Unit: `crates/skills` (surface list, 31 entries outside it at the top and inside a profile, 32 values out of bounds, digest), Core (defaults agree with their owners, a reviewer is never tuned, the statistics key, a specialist only narrower).

Mutation check: 57 deliberate breakages, all caught (`mutation-check-2026-12-11.txt`).

Review: two adversarial multi-agent rounds (12 agents); every confirmed finding is fixed or listed below.

Regression: hosted CI run 48987642602 on the pull request's head fd46b3f3 passed all 19 checks, the Rust suites on Ubuntu, macOS and Windows and the desktop E2E on all three (the Windows desktop job on a rerun of an unrelated palette Escape race, fixed separately in #283). Merged to main as ab5b1db1 (#277).

## Gap closure, 2026-12-16 (branch fix/px-230-236-gaps, local, macOS arm64)

- **Raw bytes.** The stand-in now keeps each request body as it arrived. `fixtures/px_230/baseline_raw.json` is the text of the same requests from the build at `87650cd7`, recorded three times with one digest (`raw-baseline-2026-12-16.txt`); the default configuration's bodies are compared with it as strings, so key order, number form and white space count. The parsed recording made again at the same time is the committed one byte for byte.
- **A defect, reproduced and fixed** (`reproduction-2026-12-16.txt`): a configuration's computer-use guidance was appended to the profile's instructions, which the state's 400-character string cap cuts long before their end, so no child's model ever read it. It is now an entry of its own in the child's capsule (`profile_guidance`, absent when there is none) shown in pieces the cap never cuts. Without guidance the capsule and the prompt are what they were.
- `..._the_skill_budget_changes_only_the_skill_index`: 24 trusted skills; a lower budget gives exactly the index the skill crate builds for it, in the rules segment, and every other byte of every request is the same.
- `..._the_compaction_percentages_decide_when_an_epoch_opens`: a 200 000-token window; the built-in percentages leave the transcript alone, a lower hard one compacts at the boundary on a smaller budget, a lower soft one starts a worker and leaves the hard budget; the requests before are the same.
- `px_computer.rs::qual_px_230_a_tuned_specialist_reaches_the_child_that_runs` (fixture actuator): the whole guidance in every request of the child and in none of the parent's; a spawn that asks for 30 turns and 150 calls is admitted with the configured 4 and 9, and the child gets 4 turns.
- `px_214_reviewer_findings.rs::qual_px_230_a_reviewer_runs_under_the_built_in_configuration`: a real isolated review on a Core with a configuration of its own, one entry of it for the reviewer's model; the solver's run and prompts are the configured ones, the reviewer's run names the built-in digest and its prompts are the built-in ones.
- `apps/desktop/e2e/packaged-harness.spec.ts` (in the packaged suite): the Core the package carries, under the built-in harness, under one changed segment and refused under an entry outside the surface. Passed on an unsigned local macOS package.
- The test file runs on Windows: the comparison with the recordings is ignored there (they hold the tool list of macOS and Linux), and the segment test compares with a run of the same build. **Not yet run on Windows**; the Windows path was exercised on macOS by forcing that branch once.
- Mutations: 11 more, all caught (`mutation-check-2026-12-16.txt`), the QUAL's own (a widened surface) and two that change only the bytes of the body among them.

## Remaining gaps

- **No hosted run of the closure above yet**, on any system; Windows has never run this file's tests.
- **No Windows recording of the build before.** It needs that build on a Windows machine; until then byte identity on Windows rests on the shared compiler code.
- **The built-in computer-use instructions are themselves clipped** at 400 of about 1 550 characters in the child's prompt, as they were before this row; the rules for credentials, hand-over and confirmations stand after the cut. The runtime enforces approvals regardless. Showing them whole changes a default prompt, so it belongs to PX-075, not here.
- **Memory ranking has one version**, so that entry has one legal value today. The model's own `memory.query` tool does not read it.
- **Some paths still set their own no-progress bound**: an automation and the cloud worker send 6.
- **Not proven by a test of their own**: the deeper compaction after an overflow; the context specialist's and the program catalog's tool descriptions (the catalog's one-line summaries are fixed text).
- Nothing writes a configuration yet: proposing, qualifying and publishing one is PX-231.
- The reviewer case is in a Unix-only file (its checks run `sh`).

## Next safe action

PX-230 is at REAL_TESTING. Run the branch in hosted CI (Windows included, and the packaged job for PX-E2E-230), retain the run as `evidence.json`, then move the status through `graph.py`; the next build step is PX-231.
