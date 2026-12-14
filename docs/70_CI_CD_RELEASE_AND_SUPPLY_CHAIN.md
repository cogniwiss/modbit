# CI/CD, Release Engineering, and Supply Chain

> **Authority date:** 2026-09-05  
> **Product:** Modbit — clean-slate implementation dossier  
> **Completion rule:** code is not “done” until it is wired through the real runtime and passes the release-gate real-system test with evidence.  
> **No-placeholder rule:** production code paths may not contain fake implementations, TODO return values, hard-coded success, disabled security checks, or UI-only simulations of unavailable behavior.


## Branch policy

Protected `main`; short-lived PR branches; required signed CI status. Architecture-impact PRs include ADR link. Generated protocol code must match schema source.

## Landing on `main` (DR-GOV-2026-12-14-010)

`main` is a protected branch and the protection binds everyone, the repository's administrators included. Nothing reaches `main` except by a pull request whose required checks have passed. The settings are the hosting service's, not files of this package; the public branch record shows them, and what the package itself enforces is said below.

- **Required checks.** Every job of the `ci` workflow is a required status check, matched by its exact job name: the three cheap gates (dossier integrity, locked files, supply chain), node on three platforms, the protocol round trip, rust on three platforms, cloud, desktop E2E on three platforms, the packaged desktop on three platforms, the release supply chain and the `CI_COMPATIBLE` summary. The summary alone is not enough: a required check whose job is skipped by its condition counts as passed, so each job is required by name and none stands in for another. A change that renames, adds or removes a job of that workflow updates the required list in the same landing.
- **No bypass.** Administrator enforcement is required: it is turned on once DOC-GOV-010's own seal has landed by pull request, and it stays on. A pull request is required before merging (no approving review is required), so a commit that already carries green checks cannot be pushed to `main` either. Force pushes to `main` and deletion of `main` are refused. No account, token, application or workflow holds a bypass, and none is to be created. No workflow in this repository has write permission to its contents.
- **What this does not stop.** The required checks are defined by the workflow file in the pull request under test, so a pull request that rewrites `.github/workflows/ci.yml` chooses its own checks. Nothing mechanical prevents that today; the change is visible in the pull request and in history, and `72_RISK_REGISTER_AND_OPEN_DECISIONS.md` carries it as an open decision.
- **Not required: an up-to-date branch.** A pull request does not have to contain the tip of `main` to merge. Requiring it would make every landing re-run every open pull request.
- **A seal is a pull request.** The record that follows a landing (graph status and evidence refs, retained evidence, the regenerated manifest and, when a milestone rolls up, its `98_BUILD_MANIFEST.md` row) is opened from a branch named `seal/<what it seals>`, never as a draft, passes the same required checks, and is merged by squash (a convention: the hosting settings also allow the other merge methods). The branch name is what invokes the seal rule below. It needs no special identity: whoever opens it has the rights of any contributor and no more.
- **What a seal may change.** `tools/seal_scope.py`, a step of the dossier integrity job on every pull request whose branch starts with `seal/`, fails unless the change set is only: modifications of `graph/project-graph.json`, `graph/PROJECT_GRAPH.md`, `MANIFEST.md`, `manifest.json` and `98_BUILD_MANIFEST.md`, and regular files added or changed under `evidence/` (none removed, renamed, linked or made executable). The copy of the check that runs is `main`'s, not the pull request's. It guards against a mistaken seal, not against its author (see "What this does not stop"). Anything else belongs to an ordinary pull request under the ordinary rules: a test pin in `tools/test_dossier.py`, or a product test that reads a status from the graph, moves with the product pull request that first moves its row; a maintenance-log entry or a Decision Record is a governance pull request with its trailer.
- **A seal cites only what already exists.** Its evidence names the landing commit of the work it seals, that pull request's hosted run and `main`'s run on the landing commit. It never names its own pull request, its own runs or its own landing commit, and no seal is opened only to record another seal's run; either would never end. Where a task's acceptance is itself a fact about a seal (DOC-GOV-010's is: its seal must go through this path), the next seal carries that record and is not itself recorded. The manifest hashes file contents only (`74_PACKAGE_INTEGRITY_AND_BUILD_COVERAGE.md`), so the squash that lands a seal changes a commit id and no hash.
- **One landing at a time when the manifest is involved.** Two pull requests that each change `manifest.json` normally conflict, and the later one is rebuilt on the new `main` and resealed. Git can merge them cleanly when their rows are far apart, which leaves the manifest's totals wrong on `main`. Before merging a pull request that changes `manifest.json`, take the time of `main`'s last change to it (`git log -1 --format=%cI origin/main -- manifest.json`, after a fetch) and the time the pull request's newest run was created; if `main`'s change is the later, merge `main` into the branch, rerun the five-step reseal and let the checks run again. The pull request's recorded base does not answer this: it is not updated when `main` moves. `main`'s own dossier integrity job is the check after the fact: if it fails, the next landing is the reseal that repairs it and nothing else lands first.
- **After the merge.** The run on `main` for the seal's landing commit is the post-merge integrity check. It is read, not recorded by another seal.

## Emergency break-glass (DR-GOV-2026-12-14-010)

For the case where `main` cannot be repaired through a pull request at all: the required checks cannot run (hosted CI is unavailable or refused, as on 2026-12-09 to 2026-12-11 when no job was given a runner) and a change cannot wait for them, or they cannot pass for a reason only a change on `main` removes. A slow or expensive run is not such a case, and neither is a failing test.

1. **Who.** The owner, in person. A build agent never lifts a protection and never asks another session to; it stops and reports.
2. **Record the state before.** Save the full protection settings of `main` as returned by the hosting API, the time and the reason, in a new folder `evidence/break-glass/<date>-<n>/`.
3. **Lift one thing.** Turn off administrator enforcement only. The required checks, the refusal of force pushes and the refusal of deletion stay as they are; the protection is never deleted and no check is removed from the list.
4. **Make the one change.** The change that cannot wait, or the smallest commit that lets pull requests pass again, pushed to `main`. Nothing else rides with it.
5. **Restore at once.** Turn administrator enforcement back on in the same sitting, within the hour, whether or not the change worked. Read the settings back and save them beside the first copy. The public branch record must again report the required checks as enforced for everyone.
6. **Evidence.** A `seal/` pull request adds the folder: the settings before and after, the reason, the ids of every commit pushed while enforcement was off, the `main` run for each, and the organization audit-log entries for the two changes to the protected branch and for every push that overrode it. Until that pull request has merged, no other landing is made.
7. **Review.** The next governance entry in `97_DOSSIER_MAINTENANCE_LOG.md` says what made the pull-request path unusable and what now prevents it.

## PR pipeline

1. formatting/lint;
2. Rust/TypeScript compile with warnings policy;
3. unit/property tests;
4. architecture dependency lint;
5. SQLite migration tests;
6. real local component integration (Git/SQLite/PTy/index);
7. protocol compatibility tests;
8. SAST/dependency/license/secret scans;
9. packaged desktop smoke against real local Core.

No live paid model call is required on every PR, but adapter changes trigger provider conformance in protected environment before merge where feasible.

## Nightly pipeline

- live OpenAI/Anthropic provider conformance;
- local agent E2E trials;
- real Chromium browser suite;
- restart/kill recovery matrix;
- retrieval/context benchmarks;
- cloud staging E2E with real MicroVM;
- security attack suite;
- performance trend collection.

## Release-candidate pipeline

Runs every required E2E scenario in `51_E2E_ACCEPTANCE_TEST_CATALOG.md` on signed candidate binaries and records evidence bundle. No skipped mandatory scenario allowed. Flaky tests are failures until root-caused; they are not silently retried to green without recording all attempts.

## Build reproducibility

- exact dependency lockfiles;
- Rust toolchain pinned in `rust-toolchain.toml`;
- Node/pnpm version pinned;
- Electron builder inputs pinned;
- sandbox guest image built from declarative Docker/VM image recipe and pinned by digest;
- SBOM for desktop, services and guest image;
- artifact checksums and signatures.

## Desktop update

Signed update manifests; staged rollout; rollback to previous compatible version. Core DB migration compatibility is checked before update install. Critical schema migration takes backup/checkpoint first.

## Cloud deploy

Blue/green or canary service rollout. DB migrations are expand→migrate→contract, never destructive in same release as code dependency. Cloud workers support current and previous protocol major/minor during rollout window.

## Supply-chain policy

New dependency requires owner, license, security/maintenance check, strategic justification and exit plan. GitHub/source URL is recorded in dependency inventory. Native binary dependencies require checksum/signature and reproducible provenance.

## Execution policy change pipeline

Dossier CI regenerates graph/manifest and runs `python3 tools/check_dossier.py --manifest` plus `python3 tools/test_dossier.py`. Product PR tests cover schemas/compiler hard exclusions/budget/fencing; nightly/RC runs doc 61's live provider, real Git/database, failure and holdout suites. Registry/profiler/Skill/gate/reward/policy bundles are immutable versioned artifacts with provenance and compatibility metadata. Privileged promotion requires named quality and controlled rollout evidence, tested rollback and no security regression. Client releases cannot silently publish routing policy.
