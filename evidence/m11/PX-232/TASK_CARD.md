# PX-232 task card - academy corpus and generator, lineage split, sealed holdout

Requirement: REQ-PX-232 (DR-PX-2026-12-09-023 section 4.5). Qualification: QUAL-PX-232 / PX-E2E-232. Owner: eval-bench. Tier: release-critical (evidence semantics).

Graph status: NOT_STARTED and left there. Its prerequisite DOC-PX-021 (pull request 272) is not sealed: GitHub Actions cannot start jobs. This branch is `dossier/main-agent-learning` plus this change. The card records the work; it claims no status.

## Audit at start

- Classification: NOT-FOUND, as the ledger says. No generator and no split.
- Traced: `benchmarks/agent-engineering` (the eval-bench package that holds the competence baseline, the four-axis benchmark, the GUI suite and the memory-ranking corpus). Its suites are hand-written task lists with fixtures committed beside them; none is generated, none carries a lineage or a split, none is sealed. `crates/eval-bench`, which the task card names, does not exist: the subsystem's crates are under `benchmarks/`, so the corpus lives in `benchmarks/agent-engineering/src/academy` beside the existing suites.
- First missing link: no generator and no split.

## Built

- `src/academy/mod.rs`: the corpus types (`Task`, `Change`, `Source`, `Invariant`, `Expected`, `Manifest`, `Seal`, `Lock`), a fixed deterministic generator (SplitMix64, no dependency), the split by lineage (`assign_splits`: a fifth of the lineages, at least one, to the holdout, a fifth to validation, the rest to development), the structural rules (`validate`: no lineage in two splits, every split populated, every family present, every task with hidden tests, invariants and a fail-then-pass outcome), `write`, `load` and `load_pinned`.
- `src/academy/synth.rs` and `src/academy/templates/`: one archetype, a small Python repository (order intake, fees, a summary line, an account file, a vendored encoder, a pipeline definition, an operations script), rendered once per lineage with seeded names, constants and data. One task per family per lineage; each is a seeded edit whose reverse is the reference change:

  | family | the task | the hidden tests |
  |---|---|---|
  | bug fixing | one of six seeded defects in the arithmetic | the whole arithmetic |
  | feature | `page_count` does not exist | its behaviour and refusals |
  | multi-file refactoring | order lines are tuples in four files; make them records | records through intake, core, report and pipeline |
  | security remediation | path traversal and `==` on tokens | parent, absolute and linked paths refused; constant-time comparison is called |
  | test creation | `clamp` has no test | the agent's suite passes on the code and fails on each of four defects |
  | CI diagnosis | one of three seeded faults in the pipeline definition | the pipeline passes, keeps both steps, and still fails on a failing test and on a broken command |
  | dependency upgrade | vendored encoder 1.4 to 2.0 with a changed interface | version, vendored copy is the release, escaping, summary unchanged |
  | migration | account file schema 1 to 2 | exact cents, kept keys, idempotence, the stored file |
  | multi-agent integration | two parts built apart on different interfaces and a stub | the pipeline on the order file |
  | interrupted recovery | a run killed after two of five accounts, a journal, a script that is not resumable | every account charged once; the script resumes from one, three and five done, and a second run charges nobody |
  | contradictory requirements | README and decision log disagree on rounding; the repository says which wins | the rule in force, on amounts where the two rules differ |

- `src/academy/verify.rs`: materialises a task's base tree in a directory, places the hidden tests, runs them with a real Python process and requires a failure; applies the reference change, checks every invariant, runs them again and requires a pass. Refusals: `SolvableWithoutChange`, `ReferenceFails`, `InvariantBroken`.
- `src/academy/public.rs`: approved public repositories. `admit` refuses a licence outside MIT, Apache-2.0, BSD-2-Clause and BSD-3-Clause, a reference that is not a full commit id and an address that is not https. A checkout is used only at the pinned commit with no tracked file changed. Tasks are seeded single-operator edits of the named source files, kept only when the repository's own tests (withheld from the workspace) pass at the pin and fail with the edit. A task is a recipe: file, offset, the two texts, digests of the file before and after and of each withheld test. Nothing of the repository is stored. The lineage is the digest of the repository's root commits.
- `src/bin/academy_corpus.rs`: `generate`, `verify`, `lock`.
- `suites/academy/inputs.json` (seed 232, ten lineages, no public input) and `suites/academy/corpus.lock.json` (110 tasks: 66 development, 22 validation, 22 holdout). The corpus itself is not committed; it is regenerated and the lock proves it is the same.
- `.gitattributes`: the templates and the suite directory are not line-ending converted, so the digests are the same on every platform.

## Readings of the record this card made

- "Sealed by digest" is integrity, not secrecy. The generator and the seed are in the repository, so anyone can regenerate the holdout. The seal and the lock detect a changed holdout; they do not hide it.
- A public repository is "approved" by being listed in `inputs.json`, which is a reviewed, committed file. None is listed. Naming one, and fetching it, is the owner's call.
- The "pinned expected outcome" is: hidden tests fail on the base tree, pass after the reference change, and the paths the reference change touches. It is not the only acceptable change; the hidden tests and the invariants decide.
- The contradictory-requirements task is resolvable from the repository (a dated decision log that says it wins). A task that can only be resolved by asking a person needs the runner's question protocol and is left to PX-233.

## Proof (local, macOS arm64; real files, real Python 3.9 processes, a real Git repository and a clone)

`benchmarks/agent-engineering/tests/academy.rs`, seven tests:

- `qual_px_232_the_same_inputs_give_the_same_corpus_and_the_committed_lock_pins_it`: two generations from the committed inputs are one corpus, in memory and on disk, and equal the committed lock (corpus `0ea53224...`, holdout `97a91275...`). What is loaded is what was generated. Another seed is another corpus and is refused under this lock.
- `qual_px_232_every_family_is_generated_and_every_task_is_complete`: ten lineages, eleven families each, 110 tasks; each has hidden tests, a reference change, both kinds of invariant and its pinned outcome; no workspace file names the hidden tests. A corpus without a family, a task without hidden tests or invariants, and two lineages are refused.
- `qual_px_232_every_hidden_test_fails_before_the_reference_change_and_passes_after`: all 110 tasks, each materialised twice and run with Python. (Read by hand once for one lineage: each family fails for the reason the task is about, not for an import error in the test.)
- `qual_px_232_a_task_solvable_without_a_change_is_refused`: for every family, a task whose base tree already holds the solution is refused `SolvableWithoutChange`; so is an empty reference change. A reference change that does not satisfy the tests, one that edits a protected file and one that breaks the visible tests are refused. For the contradictory-requirements task, the rule that is not in force fails the hidden tests, in both directions.
- `qual_px_232_no_repository_lineage_is_in_two_splits`: every lineage in one split; a task moved to another split is refused in memory (`LineageShared`) and, rewritten consistently on disk, at load; a second repository with the same lineage goes where the first went.
- `qual_px_232_a_holdout_that_changed_by_one_byte_is_refused_at_load`: one flipped byte in a hidden test, a workspace file, a reference file and the task record of a holdout task; a file added; a file removed; file and manifest rewritten together; file and record rewritten together; everything rewritten except the seal; everything rewritten including the seal (loads, and the committed lock refuses it). Each is `HoldoutChanged`, and the corpus loads again once the bytes are back. A changed development task is `TaskChanged`. No seal, no load.
- `qual_px_232_a_public_input_is_used_only_approved_pinned_and_as_a_recipe`: a real Git repository made in the test (an MIT library with tests) stands in for a public input. Four other licences, a branch, a tag, a short id and an ssh address are refused. Generation gives the same tasks twice; every task is an edit the withheld tests catch, and the two edits they cannot notice never become tasks; the record holds no line of the repository; the workspace holds the edit and not the tests; each task verifies against the checkout. A clone has the same lineage and, mixed into a corpus, sits in one split. A checkout with any tracked file edited, or a commit on top, is refused. A repository whose tests notice nothing is unusable.

Mutation check: `mutation-check-2026-12-10.txt`, 22 breakages. 19 were caught on the first run and three survived: the seal comparison, the task record's digest and the dirty-checkout check were each shadowed by a neighbouring check in the tests as first written. Three cases were added and all 22 are caught. The qualification's three failure proofs are M1 (a task solvable without a change), M4 and M5 (a lineage in two splits) and M6 to M10 (a changed holdout that loads).

One assertion was written and withdrawn before the first commit: that no file content is shared across splits. It cannot hold with one archetype (see the gaps) and passing it by renaming would have been cosmetic.

Regression: `cargo fmt --all --check` clean; `cargo clippy --workspace --all-targets --locked` clean (0 warnings); `cargo test -p modbit-bench-agent-engineering -p architecture-lint`: 65 passed, 0 failed (the module registration with `bench.academy_corpus` included). The rest of the workspace was not rerun: the change adds a module, a binary, a test file and a suite directory to one benchmark package and touches no other crate.

## Corrected after hosted CI (2026-12-11)

Hosted macOS hung for 1 h 43 min in `..._every_hidden_test_fails_before_...` (run 48757224265). One CI-diagnosis fault was `unittest discover -s test`, a directory the repository does not have. `unittest` then imports the name, and `test` is Python's own test suite, so the task ran all of it. Apple's Python 3.9, which the proof above used, ships without it; Homebrew's has it, and the hang reproduced on 3.12.

- The fault now names `test_suite`. The generator is `academy-corpus/2` and the corpus is relocked: corpus `e11c8a12...`, holdout `f41309c4...` (the digests quoted above are version 1's). Nothing had used the holdout. No hidden test, expected outcome or acceptance rule changed.
- A command of a task is refused and its process group ended after 300 s, so a hang is a refusal. This closes the gap this card listed.
- Two tests added: a hung command is refused and what it started is ended; no task names `test`. All nine pass on Python 3.9, 3.12 and 3.15 (macOS arm64).

## Remaining gaps

- **One archetype.** Every synthetic lineage is the same small Python repository with other names, constants, data and seeded faults. The split keeps a lineage in one split, and the holdout still looks like the development set: it measures generalisation across parameters, not across codebases. `ops/journal.json` after recovery, `pipeline.py`, and the vendored encoder of two lineages that drew the same vendor name are byte-identical across splits. More archetypes, or approved public repositories, are what fixes this.
- **No public repository is approved or used.** The path is built and proven on a repository made in the test. Which repositories, at which commits, is the owner's decision; fetching one is a download I have not been asked to make.
- **Public inputs give bug-fixing tasks only**, by single-operator edits of Python source on lines without strings. The other ten families exist only over the synthetic archetype.
- **Python only.** No Rust or TypeScript task, although the product's fixtures cover both.
- **Small tasks.** A synthetic repository is about twenty files; a reference change touches one to four. Nothing here is hard for a capable model; difficulty is not calibrated or labelled.
- **Multi-agent integration and interrupted recovery are repository states**, not live conditions: the corpus gives two mismatched parts, and a journal left by a killed run. Running two agents, or killing the agent itself, is the runner's (PX-233).
- **No task requires asking a person.** The contradictory-requirements task is resolvable from the repository.
- **The seal is integrity, not secrecy.** The holdout can be regenerated by anyone with the repository. Keeping it out of a learner's reach is an access-control matter for the runner and the lab.
- **The test-creation check is a fixed list of four defects.** A suite that catches those four and nothing else passes.
- **Nothing consumes the corpus yet.** The runner (PX-233), the bundle (PX-237) and the combined qualification (PX-238) are not built.
- Not run: hosted CI, Linux, Windows (the digests are byte-pinned by `.gitattributes`, which is untested on a Windows checkout; the tests need `python3` or `python` and `git` on the path). Local macOS arm64, Python 3.9 only.

## Next safe action

When Actions can run: merge 270 to 272, rebase this on main, let CI run on all three platforms (the lock test is the one to watch on Windows), then walk PX-232 forward with `tools/graph.py` and the run id. Owner: name the public repositories to approve, if any.
