# Decision Records (ADRs) and status ledger

> Created by milestone task M0.2 (`docs/43`). The **register of record** for
> product decisions (`MOD-*`, `ADR-R-*`, `DR-*`) is `docs/02_AUTHORITY_AND_DECISIONS.md`;
> this directory holds the full Decision Record documents that doc 02's change-control
> section requires and the machine-checked ledger CI uses. It is not a second register.

## When a Decision Record is required

Any change to a **LOCKED** item (`docs/02` "Change control", `docs/46`, `AGENTS.md`)
needs a Decision Record with: trigger/evidence, current behavior, proposed
replacement, migration, compatibility, security impact, test impact, rollback and
explicit user approval. The paths that count as locked are declared as data in
`tools/architecture-lint/rules.toml` (`[[locked]]` entries) and enforced by
`architecture-lint locked` in CI (`.github/workflows/ci.yml`, job `locked-files`).

## How a commit links its Decision Record

A commit that touches a locked path must carry a Git trailer:

```text
Decision-Record: docs/decisions/DR-M0-002-locked-architecture-file-guard.md
```

The referenced file must exist in the commit's tree and carry `status: accepted`
in its front matter. Anything else (no trailer, missing file, `proposed`,
`rejected`, `superseded`) fails CI. Reseal commits that only regenerate
`MANIFEST.md`, `manifest.json`, `graph/` or `docs/98` do not touch locked paths
and need no trailer.

## Record format

```markdown
---
id: DR-M0-002
title: <short title>
status: proposed | accepted | superseded | rejected
date: YYYY-MM-DD
supersedes: <id or none>
approved_by: <who approved, and where>
---
```

followed by the nine sections listed above. Accepted records are immutable; a
change of mind is a new record that names the old one in `supersedes`.

## Status ledger

| ID | Title | Status | Date | Supersedes |
|---|---|---|---|---|
| DR-M0-002 | Locked architecture file guard and Decision Record trailer | accepted | 2026-09-08 | none |
| DR-M0-004 | Module registration metadata and the canonical single-owner system list | accepted | 2026-09-08 | none |
| DR-M0-005 | Reschedule IMP-EV-0242 to M4 and PX-030 to M10 | accepted | 2026-09-09 | none |
| DR-M1-006 | Reschedule twelve M1 tasks whose qualifications need M2–M6 runtime | accepted | 2026-09-09 | none |
| DR-M2-001 | Provider Gateway seals on the wire-faithful conformance suite; the live production-endpoint proof waits for credentials | accepted | 2026-09-09 | none |
| DR-M2-002 | Reschedule forty-three M2-labelled tasks whose qualifications need M3–M10 substrate | accepted | 2026-09-10 | none |
| DR-M3-001 | Confine the search-stack dependencies to the retrieval crate | accepted | 2026-09-10 | none |
| DR-M3-002 | The EPR direct baseline seals on the wire-faithful path; the production-endpoint run of EPR-E2E-000 waits for credentials | accepted | 2026-09-11 | none |
| DR-M3-003 | Benchmark method and conformance tasks seal on their harness halves; the live-model halves wait for credentials | accepted | 2026-09-11 | none |
| DR-M3-004 | Reschedule IMP-EV-0284 to M7 (web page text needs the web tool family the tool matrix defers to the browser milestone) | accepted | 2026-09-11 | none |
| DR-M5-001 | Reschedule IMP-EV-0187 to M9 (rich MCP media results need the external MCP gateway of M9.4) | accepted | 2026-09-12 | none |
| DR-M6-001 | The VS Code adapter seals on the real-extension-host and real-Core halves; the live-provider run of PX-E2E-002 waits for credentials | accepted | 2026-09-13 | none |
| DR-M6-002 | The forge adapter, pull requests and issue intake seal on a wire-faithful GitHub fake; the real-repository run waits for a token | accepted | 2026-09-13 | none |
| DR-M6-003 | The screen-state matrix seals on the rows the Core can force today; the rows whose substrate is M7–M9 are mapped now and forced when it exists | accepted | 2026-09-13 | none |
| DR-M7-001 | Reschedule IMP-EV-0281 to M9 (site-declared structured tools are MCP servers a site declares; the gateway that lists and calls them is M9.4) | accepted | 2026-09-17 | none |
| DR-M9-001 | Add `crates/mcp` and `tools/mcp-testserver` to the module layout (the External Tool Hub of M9.4) | accepted | 2026-09-18 | none |
| DR-M9-002 | The live-provider proofs may run against an OpenAI- or Anthropic-protocol compatible gateway (z.ai, glm-5.3-flash), recorded as such; the providers' own production endpoints stay open | accepted | 2026-09-19 | none |
| DR-M3-005 | PX-020 seals on the internal competence baseline measured through the real product with a live model; the public SWE-bench Verified slice waits for its container-image harness | accepted | 2026-09-20 | none |
| DR-PX-2026-10-03-007 | Agent-first workspace (phases 1 to 3): PX-041..068 specified clean-room by doc 65 | accepted | 2026-10-03 | none |
| DR-PX-2026-10-03-008 | Native computer control (semantic-first, per-call exact-intent approvals) and browser control hardening: PX-069..076, doc 66 | accepted | 2026-10-03 | none |
| DR-PX-2026-10-03-009 | Workspace Editor, a transactional secondary surface under the no-Monaco, no-Code-OSS constraint: PX-077..081, doc 67 | rejected | 2026-10-03 | none (rejected 2026-11-11 by DR-GOV-2026-11-11-009; the scoped supersession of MOD-IDE-002 and MOD-SURF-002 never took effect) |
| DR-PX-2026-10-03-010 | Automations through the existing Scheduler, policy and approval owners: PX-082..086, doc 68 | accepted | 2026-10-03 | none (scoped supersession of MOD-AUTO-001, in force from the 2026-10-05 acceptance) |
| DR-PX-2026-10-03-011 | Extension marketplace, hostile-input handling and the Customize surface: PX-087..093, doc 69 | proposed | 2026-10-03 | none |
| DR-PX-2026-10-03-012 | Desktop shell platform integration (the Electron main-process change): PX-094..098, doc 78 | proposed | 2026-10-03 | none |
| DR-PX-2026-10-05-013 | Audit-driven capability completion: the build tasks of the 2026-10-05 audit that no earlier row fully covers, PX-099..139, doc 79 | accepted | 2026-10-05 | none |
| DR-PX-2026-10-19-014 | Per-task harness refinement (Propose–Probe–Compose) and a lesson library as REQ-PX-140, an extension of Skill Evolution, default off: DEFERRED, POST_ZERO (option A with the measurement-only experiment of option C) | accepted | 2026-10-19 | none |
| DR-PX-2026-10-21-015 | Streamed assistant-text deltas commit without a per-delta fsync (`Durability::Relaxed`, delta events only) and every authoritative commit still hardens them; the Core-share latency budget is asserted on the reference profile and recorded on shared runners | accepted | 2026-10-21 | none |
| DR-PX-2026-10-24-016 | The desktop renderer adopts the ZCode design language (Apache-2.0): Zai Light and Zai Dark tokens, the `text-ui-*` scale, radius hierarchy, framed-panel shell and Lucide icon paths, measured against a retained reference capture, with the AFW-A12 accessibility floor unchanged and nine declared exceptions; scoped supersession of AFW-A03, A04, A05, A07 and the provenance clause of A11 | accepted | 2026-10-24 | AFW-A03, AFW-A04, AFW-A05, AFW-A07, AFW-A11 (scoped) |
| DR-PX-2026-10-25-017 | The coding task runs autonomously inside the Capability Kernel's envelope: attended tasks start Supervised, AUTONOMOUS is a durable run mode with the manifest-install carve-out, the Core verifies edits and concludes repairs itself over a derived Node/TypeScript and Go plan, turn budgets are windows, and an Autonomous task resumes after a crash (PX-144..146, DOC-PX-016) | accepted | 2026-10-25 | scoped: AFW-F06 default, AFW-F07 text, AFW-F08 network clause (doc 65); Alpha defaults of docs 14 and 28 |
| DR-PX-2026-10-26-018 | The upgrade program drawn from Codex, MAI-UI / Qwen-UI-Agent and Qwen-Planner-Agent is registered as PX-147..191: 27 ADOPT rows (hardening, robustness, hygiene, GUI screenshot window, observation, takeover, verifier and suite, planner scenario adapter, skill ranking, benchmark, retrieval ranking, memory privacy, traces) and 18 DEFERRED rows with activation text; seven proposed tasks are folded into rows the ledger already owns; twelve decisions stay open (DOC-PX-017) | accepted | 2026-10-26 | none |
| DR-GOV-2026-10-30-008 | The trajectory metrics module (`crates/core-runtime/src/trajectory.rs`) is bound to the PX-189 producer's production wiring; no row, owner or status changes | accepted | 2026-10-30 | none |
| DR-PX-2026-11-03-019 | The desktop renderer adopts the agent workspace language: the reference product's layout, geometry and density as doc 65 records them, in Modbit's own neutral tokens (three achromatic surfaces, the AFW-A11 ladder, one blue accent, chrome type 13/18), unframed panes, navigation in the agent list and density rules for the screens; the ZCode fidelity gate is retired; AFW-A12, A13, A14 and the clean-room posture are unchanged (PX-192..194, DOC-PX-018) | accepted | 2026-11-03 | DR-PX-2026-10-24-016 sections 2, 5.1 (ZDL-01..06), 5.3 and 6; AFW-A03, AFW-A04, AFW-A05, AFW-A07, AFW-A11 (scoped) |
| DR-PX-2026-11-04-020 | The desktop's screens are rebuilt to the mockup the owner approved and the Fleet board is removed: home is one composer whose send creates, starts and opens the task, a pending approval has one decision surface, every capability of the board has a home; AFW-A12, A13, A14 and the clean-room posture unchanged | accepted | 2026-11-04 | DR-PX-2026-11-03-019 section 5.5, its navigation rows and the status-row and banner rules; the board of docs 10 and 39 (scoped) |
| DR-PX-2026-11-11-021 | The desktop renderer adopts the measured workspace: geometry and density taken from measurement of the two reference products the owner named, a details rail, a pane dock, split view and the pages in one language, in Modbit's own tokens, icons and words, with rows for the capabilities that had none; AFW-A12, A13, A14 and the clean-room posture unchanged | accepted | 2026-11-11 | DR-PX-2026-11-03-019 AWL-06's numbers, its conversation surface, AWL-07's cap and AWL-08's chip and status rows; DR-PX-2026-11-04-020 AWS-01 to AWS-06 in the scope the record names (scoped) |
| DR-GOV-2026-11-11-009 | The Workspace Editor is withdrawn: DR-PX-2026-10-03-009 is rejected, REQ-PX-077..081 become withdrawn DEFERRED rows with no task card or scenario, PX-077..081 leave Release Zero, and MOD-SURF-002 and MOD-IDE-002 stand as written; no product code changes | accepted | 2026-11-11 | DR-PX-2026-10-03-009 (rejected) |
| DR-PX-2026-12-02-022 | A provider failure's typed diagnostic names the failed call's request ids (Modbit's and the provider's, the provider's checked), so a person can copy them from the error tray; re-tiers PX-060's request-id slice | accepted | 2026-12-02 | none |
| DR-PX-2026-12-09-023 | The main-agent learning program: delegation outcome records, a symbolic engineering world model as four projections over existing stores, governed skill acquisition, harness candidates in the Policy Lab and an offline training academy, as rows PX-220..239 over existing owners in a new milestone M11 and a fourth derived release RELEASE_ONE; no policy, security control, acceptance floor or verification rule is relaxed; no live spending is authorised (DOC-PX-021) | accepted | 2026-12-10 | none |
| DR-GOV-2026-12-14-010 | `main` is protected for administrators too: every job of the `ci` workflow is a required check with no bypass, a dossier seal lands by a `seal/` pull request held to seal files by `tools/seal_scope.py`, and an owner-only break-glass procedure is recorded in doc 70; no requirement, owner, gate or product code changes | accepted | 2026-12-14 | none |
| DR-PX-2026-12-17-024 | A project command is one transaction, so QUAL-PX-063 has no pending phase to report and the texts of PX-063, PX-064 and AFW-J03 say so; the imported-task clause waits for a session import to exist; the cards name the messages that were built | proposed | 2026-12-17 | none |

DR-PX-2026-10-03-007, -008 and -010 were accepted on 2026-10-05 by the owner's instruction (goal: implement `research/audit/01-TASK-LIST.md`); -011 and -012 remain proposed; -009 was rejected on 2026-11-11 by DR-GOV-2026-11-11-009 (the owner's chat instruction "drop IDE"). DR-PX-2026-10-05-013 was accepted the same day on the same instruction. DR-PX-2026-10-19-014 was accepted on 2026-10-19 on the owner's chat instruction (option A with C). DR-PX-2026-10-21-015 was accepted on 2026-10-21 on the owner's chat instruction (Decisions 1 and 2). DR-PX-2026-10-24-016 was accepted on 2026-10-24 on the owner's chat instruction (the ZCode design language, bounded by the unrelaxed AFW-A12, A13 and A14). DR-PX-2026-10-26-018 was accepted on 2026-10-26 on the owner's chat instruction for the registration of the program only (decisions D1 to D6); its twelve open decisions are not accepted. DR-PX-2026-11-03-019 was accepted on 2026-11-03 on the owner's chat instruction, after a mockup and a capture of the running app (the agent workspace language, bounded by the clean-room posture of doc 65 section 2 and the unrelaxed AFW-A12, A13 and A14). DR-PX-2026-11-11-021 was accepted on 2026-11-11 on the owner's chat instruction, after a measured comparison and sixteen boards (the measured workspace, bounded by the clean-room posture of doc 65 section 2 and the unrelaxed AFW-A12, A13 and A14). DR-PX-2026-12-09-023 was accepted on 2026-12-10 on the owner's chat instruction ("Accept as recommended"): option A of its decision 1 and its decisions 3, 4 and 5 as recommended; its decision 2 (live spending) named no recommendation and stays open.
