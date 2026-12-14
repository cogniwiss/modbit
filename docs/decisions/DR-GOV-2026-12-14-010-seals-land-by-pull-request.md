---
id: DR-GOV-2026-12-14-010
title: Main is protected for administrators too; a dossier seal lands by pull request, held to seal files, with an owner-only break-glass procedure
status: accepted
date: 2026-12-14
supersedes: none
approved_by: owner, chat instruction of 2026-12-14 ("Decision: APPROVED — administrator enforcement is mandatory, subject to successful migration of the dossier-sealing workflow.")
---

# DR-GOV-2026-12-14-010 — seals land by pull request

> **Accepted 2026-12-14** by the owner's chat instruction. Dossier and repository-process work only (DOC-GOV-010). The change record and the change-control table are in `../97_DOSSIER_MAINTENANCE_LOG.md`. No product code changes.

## 1. Trigger and evidence

- Between 2026-12-09 and 2026-12-11 hosted CI gave no job a runner, and seven pull requests were merged without a hosted run. `main` then stayed red for about 44 hours. Nothing in the repository's settings stood in the way: `main` had no branch protection.
- On 2026-12-14 the owner asked for protection on `main` "so a merge needs the required checks to pass". It was set with all 19 jobs of the `ci` workflow required and administrators not bound, because every seal was a direct push to `main` (60 `chore(dossier)` commits, none through a pull request) and binding administrators would have refused them.
- Asked whether administrators should be bound, the owner decided they must be, once sealing no longer needs a direct push, and set ten conditions. Section 3 is the decision they amount to.

## 2. Current behavior

- Product and governance changes land by squash from a pull request. The seal that follows (graph status, evidence, regenerated manifest) is committed on `main` and pushed. `77_RELEASE_ZERO_EXECUTION_GOAL.md` section 6 step 5 says "a seal commit on `main`"; no other text names the mechanism.
- The owner and the build agents use one administrator account, so with administrators unbound every required check can be passed over by a direct push or an administrator merge.
- Four of the 60 seals changed files that are not a record of landed work: two edited a status pin in `tools/test_dossier.py`, two edited `97_DOSSIER_MAINTENANCE_LOG.md`, and one of those edited an accepted Decision Record.

## 3. Decision

1. **The 19 required checks stay**, each matched by its exact job name. None is removed, made optional or skipped for a seal.
2. **A seal is a pull request** from a branch named `seal/…`, opened ready for review, merged by squash after its required checks pass.
3. **No sealing identity with extra rights.** A seal is opened with a contributor's rights. No account, token, application or workflow is given a bypass or write permission for sealing, and no permanent bypass exists.
4. **A seal pull request changes only seal files.** `tools/seal_scope.py` runs in the dossier integrity job on every pull request from a `seal/` branch and fails unless the change set is modifications of the two graph files, the two manifest files and `98_BUILD_MANIFEST.md`, and regular files added or changed under `evidence/`. The copy that runs is `main`'s. It is a guard against a mistaken seal, not a boundary against its author (section 6).
5. **No circular evidence, no invalidation by merge, no loop.** A seal cites only facts that exist before it is opened; it is not itself sealed and its `main` run is read, not recorded. The one exception is the proof of item 6, which is a fact about a seal: the seal after it carries that record and is not itself recorded. Manifest hashes are of file contents, so the squash changes no hash. No workflow writes to the repository, so a merge triggers nothing but the `ci` run on `main`.
6. **Proof before enforcement.** One seal is taken through the whole path (generated, opened as a pull request, checked by hosted CI, merged, verified on `main`) before administrator enforcement is turned on. That seal is DOC-GOV-010's own, to E2E_PROVEN.
7. **Administrator enforcement is then turned on**, together with the requirement of a pull request before merging (no approving review), and a direct push to `main` by the administrator account is shown to be refused, both for a new commit and for a commit that already carries green checks. A second seal, the first under enforcement, retains that record and completes DOC-GOV-010.
8. **Break-glass.** The owner-only procedure of `70_CI_CD_RELEASE_AND_SUPPLY_CHAIN.md`: lift administrator enforcement alone, make one change, restore within the hour, retain the settings before and after, the commits and the audit-log entries as evidence.
9. **The dossier says so.** Docs 70, 72, 74 and 77 and `SKILLS.md` are brought in line; this record and DOC-GOV-010 carry the authority and the evidence.

## 4. Options rejected

- **Keep administrators unbound.** It leaves every check optional for the one account that does all the work.
- **A bot or application that pushes seals with a bypass.** It is a permanent bypass account, which the owner ruled out, and a seal needs a judgement about evidence that a workflow cannot make.
- **Let a seal-only pull request skip the platform suites.** It would cut the cost of a seal to the cheap gates, and it is a weakening of the required checks. It needs its own Decision Record and is not part of this one.
- **Require up-to-date branches.** It would close the stale-manifest case of section 5 mechanically, and it would make every landing re-run every open pull request, the pattern that cost the most in the December overrun. Left as an open decision in doc 72 together with a merge queue.
- **Allow `tools/test_dossier.py` in a seal.** A seal that may edit the tests that judge it is not held to anything. The status pin moves with the product pull request that first moves its row.

## 5. Migration and compatibility

- Sessions that hold an unsealed landing open a `seal/` pull request instead of pushing. Nothing already on `main` changes; the 60 earlier seals stay as history.
- A seal now waits for a hosted run and costs one on its pull request and one on `main`. One seal may record several landed tasks.
- Two pull requests that both change `manifest.json` and merge cleanly without either containing the other can leave the manifest's totals wrong on `main` (check M1). This was already possible between a product pull request and a pushed seal. Doc 70 gives the rule for it; `main`'s dossier integrity job detects it; the repair is the next landing.
- A change that renames, adds or removes a job of the `ci` workflow must update the required list in the same landing, or every pull request waits on a check that never reports.
- Graph schema, requirement rows, dispositions, owners, gates and every pinned count are unchanged.

## 6. Security impact

Tightening only. The checks become binding on the administrator account; force pushes to `main` and its deletion stay refused. Residuals, both carried in doc 72 as open owner decisions. The same account can lift enforcement, which is what the break-glass procedure governs and what the public branch record shows; a separate lower-privilege account for build agents would remove it. And the required checks are defined by the workflow file of the pull request under test, so a pull request that rewrites `.github/workflows/ci.yml` chooses its own checks, the seal scope step among them; only review stops that today.

## 7. Test impact

- `tools/seal_scope.py --self-test` (four permitted and twenty-five refused change sets, among them a symbolic link, a gitlink and an executable file under `evidence/`) runs in the dossier integrity job, and so does the check itself on a `seal/` pull request.
- Replayed over the 60 earlier seals it passes 56 and refuses the four named in section 2.
- `tools/test_dossier.py`: the governance chain test covers DOC-GOV-010 and its specifying docs, and a new test runs the scope check inside the copied package, both ways.
- No assertion is removed or loosened.

## 8. Rollback

Turn administrator enforcement off (the break-glass step, without the urgency), then revert the change commit by pull request and rerun the reseal. The protection itself and its 19 required checks were set before this record and are not part of its rollback; the requirement of a pull request before merging is, and is removed with enforcement.

## 9. What the approval does not cover

A bypass account of any kind, a change to any required check, a merge queue or up-to-date requirement, skipping suites for seal-only changes, any product code, and the attestation of any release gate.
