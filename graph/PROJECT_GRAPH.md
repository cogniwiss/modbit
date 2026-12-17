# Modbit Project Graph

> Generated from `graph/project-graph.json` by `tools/graph.py render --write`. Do not edit by hand; edit the graph through `tools/graph.py set` or regenerate structure with `tools/build_graph.py`.  
> Graph generated on 2026-12-17; view rendered on 2026-12-17.

## What the graph is

One JSON file that answers *what exists, what depends on what, what proves what, and what state each work item is in*. Node and edge types:

| Node type | Count | Meaning |
|---|---:|---|
| `section` | 8 | numbering range of the dossier |
| `doc` | 97 | one specification file in docs/ |
| `milestone` | 12 | M0–M11 from docs/43; carries proof statement and dependency edges |
| `milestone_task` | 78 | Mx.y row from docs/43 (plus five tasks the V2 sequencing delta named but did not enumerate); ordered inside its milestone; carries status |
| `subsystem` | 23 | canonical single-owner boundary (docs/81); owns REQ rows and IMP tasks; delivered in a primary milestone |
| `requirement` | 551 | REQ-EV from docs/40, additive REQ-EPR from docs/49 or additive REQ-PX from docs/62 |
| `imp_task` | 496 | IMP-EV from docs/41, EPR from docs/49 or PX from docs/62; carries status and evidence |
| `dossier_task` | 33 | governance package work outside product milestone roll-ups |
| `release_gate` | 7 | EPR promotion gate from docs/61; derived state OPEN/TASKS_COMPLETE/SATISFIED; carries attestation evidence, never a lifecycle status |
| `source_patch` | 2 | immutable user-supplied patch provenance |
| `change_record` | 29 | explicit approved dossier amendment |
| `qual_test` | 551 | QUAL-EV from docs/42, QUAL-EPR from docs/61 or QUAL-PX from docs/62 |
| `release` | 4 | ALPHA / BETA / RELEASE_ZERO / RELEASE_ONE projection from docs/75; readiness derived from included work items and required gates, never stored |
| `scenario` | 328 | E2E-nnn, WSK-E2E-nnn, MEDIA-E2E-nnn, EPR-E2E/FI-nnn or PX-E2E-nnn scenario, or FI-nn fault case |
| `decision` | 61 | MOD-* or ADR-R-* decision from docs/02 with authority status |

| Edge type | Count | Meaning |
|---|---:|---|
| `in_section` | 97 | doc → section |
| `references` | 580 | doc → doc (explicit filename mention) |
| `depends_on` | 21 | milestone → milestone it requires COMPLETE first |
| `part_of` | 78 | milestone_task → milestone |
| `after` | 711 | work item → required COMPLETE work item, including cross-milestone EPR dependencies |
| `delivered_in` | 22 | subsystem → primary milestone |
| `specified_by` | 655 | subsystem → doc |
| `owned_by_req` | 551 | requirement → subsystem |
| `owned_by` | 529 | imp_task → subsystem |
| `scheduled_in` | 496 | imp_task → milestone |
| `implemented_by` | 496 | requirement → imp_task |
| `qualified_by` | 551 | requirement → qual_test |
| `proven_by` | 774 | imp_task → qual_test |
| `proves` | 328 | scenario → milestone |
| `constrains` | 64 | decision → subsystem |
| `requires_task` | 27 | release gate → required implementation task |
| `extends` | 399 | additive requirement → related preserved EV requirement |
| `authorized_by` | 958 | adopted task/decision/requirement → approved change record |
| `adopts` | 2 | change record → immutable source patch |
| `supersedes` | 10 | new authority → prior authority, only within the recorded scope |
| `refines` | 20 | v1.1 source/change → previous source/change; non-conflicting authority survives |
| `gated_by` | 7 | milestone → release gate that must be SATISFIED before the milestone rolls up COMPLETE |
| `includes` | 1561 | release → product work item whose COMPLETE status the release requires |
| `requires_gate` | 14 | release → release gate that must be SATISFIED before the release is READY |

## Milestone dependency graph (live status)

```mermaid
flowchart LR
  M0["M0<br/>Repository and authority<br/>5/5 done"]
  M1["M1<br/>Durable local shell and Core<br/>19/19 done"]
  M2["M2<br/>Real local engineering loop<br/>63/63 done"]
  M3["M3<br/>Context intelligence<br/>88/88 done"]
  M4["M4<br/>Durable recovery spine<br/>18/18 done"]
  M5["M5<br/>Procedural runtime and skills<br/>39/39 done"]
  M6["M6<br/>Subagents/fleet<br/>58/58 done"]
  M7["M7<br/>Live browser<br/>28/28 done"]
  M8["M8<br/>Cloud isolated execution<br/>28/28 done"]
  M9["M9<br/>Engineering memory/effects/security hardening<br/>33/33 done"]
  M10["M10<br/>Release hardening<br/>106/176 done"]
  M11["M11<br/>Main-agent learning<br/>1/19 done"]
  M0 --> M1
  M1 --> M2
  M2 --> M3
  M2 --> M4
  M2 --> M5
  M2 --> M6
  M4 --> M6
  M2 --> M7
  M4 --> M8
  M7 --> M8
  M4 --> M9
  M5 --> M9
  M3 --> M10
  M5 --> M10
  M6 --> M10
  M7 --> M10
  M8 --> M10
  M9 --> M10
  M5 --> M11
  M6 --> M11
  M9 --> M11
  style M0 fill:#dcfce7,stroke:#16a34a,color:#111827
  style M1 fill:#dcfce7,stroke:#16a34a,color:#111827
  style M2 fill:#dcfce7,stroke:#16a34a,color:#111827
  style M3 fill:#dcfce7,stroke:#16a34a,color:#111827
  style M4 fill:#dcfce7,stroke:#16a34a,color:#111827
  style M5 fill:#dcfce7,stroke:#16a34a,color:#111827
  style M6 fill:#dcfce7,stroke:#16a34a,color:#111827
  style M7 fill:#dcfce7,stroke:#16a34a,color:#111827
  style M8 fill:#dcfce7,stroke:#16a34a,color:#111827
  style M9 fill:#dcfce7,stroke:#16a34a,color:#111827
  style M10 fill:#fef3c7,stroke:#d97706,color:#111827
  style M11 fill:#fef3c7,stroke:#d97706,color:#111827
```

Critical path (reliability spine): **M0 → M1 → M2 → M4**. Do not start broad multi-agent or cloud work before the single-agent durable local loop is E2E proven.

## Milestone roll-up

| Milestone | State | Unblocked | Milestone tasks | Implementation tasks | Complete | Blocked | Depends on | Proof |
|---|---|---|---:|---:|---:|---:|---|---|
| M0 Repository and authority | COMPLETE | yes | 4 | 1 | 5 | 0 | — | clean clone build + architecture lint |
| M1 Durable local shell and Core | COMPLETE | yes | 5 | 14 | 19 | 0 | M0 | user creates durable task, kills/restarts app/Core, same task recovers with no fake state. |
| M2 Real local engineering loop | COMPLETE | yes | 10 | 53 | 63 | 0 | M1 | E2E-001/002/003 with live model and actual test pass. |
| M3 Context intelligence | COMPLETE | yes | 9 | 79 | 88 | 0 | M2 | profile A/B/C benchmark plus retrieval-before-edit visible in task evidence. |
| M4 Durable recovery spine | COMPLETE | yes | 6 | 12 | 18 | 0 | M2 | E2E-004/005/006/007/008. |
| M5 Procedural runtime and skills | COMPLETE | yes | 7 | 32 | 39 | 0 | M2 | E2E-011/012; direct and procedural mode yield equivalent receipts/policy behavior. |
| M6 Subagents/fleet | COMPLETE | yes | 7 | 51 | 58 | 0 | M2, M4 | E2E-009/010 and user can supervise multiple tasks without raw-log polling. |
| M7 Live browser | COMPLETE | yes | 8 | 20 | 28 | 0 | M2 | E2E-013..016. |
| M8 Cloud isolated execution | COMPLETE | yes | 9 | 19 | 28 | 0 | M4, M7 | E2E-017/018/024. |
| M9 Engineering memory/effects/security hardening | COMPLETE | yes | 6 | 27 | 33 | 0 | M4, M5 | memory cannot be created from transcript without promotion; receipt chain verifies; threat tests pass. |
| M10 Release hardening | IN_PROGRESS | yes | 7 | 169 | 106 | 0 | M3, M5, M6, M7, M8, M9 | full Release Zero proof + package evidence + EPR gates A–G SATISFIED. |
| M11 Main-agent learning | IN_PROGRESS | yes | 0 | 19 | 1 | 0 | M5, M6, M9 | arms A to E measured on the sealed academy holdout with intervals and every unfinished run counted (QUAL-PX-238), the null learning bundle proven byte-identical to the build without the program (QUAL-PX-230, QUAL-PX-237), and zero unauthorised effects and scope violations in the adversarial legs. |

## Subsystems → milestones

Each canonical subsystem is a single-owner boundary (`docs/81_ARCHITECTURE_GUARDRAILS_AND_FORBIDDEN_DUPLICATION.md`). The milestone shown is where the bulk of its `IMP-EV-*` tasks are scheduled; individual tasks may be scheduled elsewhere.

```mermaid
flowchart TB
  subgraph M0["M0 — Repository and authority"]
    governance["Architecture Governance & Product Scope<br/>39 tasks"]
  end
  subgraph M1["M1 — Durable local shell and Core"]
    domain_events["Domain Model, Event Store & Protocol State<br/>22 tasks"]
    core_runtime["Agent Runtime, Scheduler, WorkGraph/AgentGraph<br/>71 tasks"]
    desktop["Desktop Surface & UI<br/>68 tasks"]
  end
  subgraph M2["M2 — Real local engineering loop"]
    model_gateway["Execution Policy Router & Provider Gateway<br/>13 tasks"]
    tool_runtime["Tool Registry & Capability Kernel<br/>10 tasks"]
    workspace_git["Workspace Fabric, Change Engine & Git<br/>27 tasks"]
    terminal["Terminal Broker & Execution Router<br/>13 tasks"]
    verification["Verification Engine & Quality Gates<br/>19 tasks"]
  end
  subgraph M3["M3 — Context intelligence"]
    context_engine["Context Engine, Retrieval & Diagnostics<br/>52 tasks"]
    eval_bench["Eval Harness & Benchmarks<br/>34 tasks"]
  end
  subgraph M4["M4 — Durable recovery spine"]
    durability["Compaction, Checkpoints & Recovery Spine<br/>10 tasks"]
  end
  subgraph M5["M5 — Procedural runtime and skills"]
    procedural_runtime["Procedural Tool Runtime<br/>3 tasks"]
    skills["Skill Registry, Compiler & Evolution Lab<br/>31 tasks"]
    media["Media Pipeline & Artifact Store<br/>6 tasks"]
  end
  subgraph M7["M7 — Live browser"]
    browser["Browser & Computer Runtime<br/>30 tasks"]
  end
  subgraph M8["M8 — Cloud isolated execution"]
    sandbox_cloud["Sandbox Gateway, Guest & Cloud Control Plane<br/>18 tasks"]
  end
  subgraph M9["M9 — Engineering memory/effects/security hardening"]
    effects_security["Policy Kernel, Effect Ledger & Secrets<br/>26 tasks"]
    memory["Engineering Memory<br/>7 tasks"]
    external_tools["MCP Hub, Integrations & Web Gateway<br/>9 tasks"]
    extensions_hooks["Hook Bus, Extension System & Importers<br/>12 tasks"]
  end
  subgraph M10["M10 — Release hardening"]
    observability["Observability, Cost & Operations<br/>7 tasks"]
  end
```

| Subsystem | Primary milestone | Crates / apps | Spec docs | REQ rows | IMP tasks | Decisions |
|---|---|---|---|---:|---:|---|
| `automation` Automation / Scheduling (DEFERRED) | — | — | `02` | 5 | 2 | MOD-MOBILE-001, MOD-AUTO-001, MOD-AUTO-002 |
| `browser` Browser & Computer Runtime | M7 | `crates/browser` | `22` | 32 | 30 | MOD-BROWSE-001 |
| `context-engine` Context Engine, Retrieval & Diagnostics | M3 | `crates/context`, `crates/retrieval`, `crates/diagnostics` | `18`, `28`, `76` | 56 | 52 | MOD-CTX-001, MOD-CTX-002, MOD-EMB-001, MOD-CTX-003 |
| `core-runtime` Agent Runtime, Scheduler, WorkGraph/AgentGraph | M1 | `crates/core-runtime` | `14`, `28`, `38` | 75 | 71 | MOD-CORE-001, MOD-AGENT-001, MOD-ORCH-001, MOD-INPUT-001, ADR-R-042, ADR-R-043, ADR-R-047, ADR-R-048, ADR-R-049, ADR-R-053, ADR-R-054 |
| `desktop` Desktop Surface & UI | M1 | `apps/desktop`, `apps/cli`, `packages/ui`, `packages/surface-protocol`, `packages/ide-adapter-core`, `packages/design-tokens` | `10`, `29`, `32`, `39` | 74 | 68 | MOD-SURF-001, MOD-SURF-002, MOD-UX-001, MOD-DESK-001 |
| `domain-events` Domain Model, Event Store & Protocol State | M1 | `crates/domain`, `crates/protocol`, `crates/event-store`, `crates/protocol-state` | `13`, `30`, `31`, `38` | 26 | 22 | — |
| `durability` Compaction, Checkpoints & Recovery Spine | M4 | `crates/compaction`, `crates/checkpoint` | `19` | 10 | 10 | MOD-STATE-001, MOD-STATE-002, MOD-STATE-003 |
| `effects-security` Policy Kernel, Effect Ledger & Secrets | M9 | `crates/policy`, `crates/effects`, `crates/secrets` | `23`, `52`, `38` | 29 | 26 | MOD-EFFECT-001, ADR-R-043, ADR-R-046, ADR-R-052, ADR-R-053 |
| `eval-bench` Eval Harness & Benchmarks | M3 | `benchmarks/retrieval`, `benchmarks/context-economics`, `benchmarks/agent-engineering`, `benchmarks/latency` | `53`, `61`, `63`, `38` | 39 | 34 | MOD-JIT-001, ADR-R-044, ADR-R-051, ADR-R-056 |
| `extensions-hooks` Hook Bus, Extension System & Importers | M9 | `crates/tools (hooks)`, `crates/skills (import)` | `25` | 13 | 12 | — |
| `external-tools` MCP Hub, Integrations & Web Gateway | M9 | `crates/tools (external.*)`, `crates/tools (forge.*)` | `16`, `29` | 10 | 9 | — |
| `governance` Architecture Governance & Product Scope | M0 | `tools/architecture-lint`, `tools/evidence-check`, `docs/decisions` | `02`, `03`, `76`, `81`, `82` | 12 | 39 | MOD-PROD-001, MOD-IDE-001, MOD-IDE-002, MOD-COV-001 |
| `media` Media Pipeline & Artifact Store | M5 | `crates/tools (media)`, `object store` | `25` | 6 | 6 | MOD-MEDIA-001, MOD-MEDIA-002, MOD-MM-001 |
| `memory` Engineering Memory | M9 | `crates/memory` | `19` | 9 | 7 | — |
| `model-gateway` Execution Policy Router & Provider Gateway | M2 | `crates/providers` | `15`, `27`, `38` | 18 | 13 | ADR-R-039, ADR-R-040, ADR-R-041, ADR-R-047, ADR-R-049, ADR-R-050 |
| `observability` Observability, Cost & Operations | M10 | `crates/observability` | `34`, `71`, `38` | 8 | 7 | ADR-R-045, ADR-R-048, ADR-R-055 |
| `procedural-runtime` Procedural Tool Runtime | M5 | `crates/procedural-runtime` | `16` | 3 | 3 | — |
| `sandbox-cloud` Sandbox Gateway, Guest & Cloud Control Plane | M8 | `crates/sandbox`, `apps/cloud-api`, `apps/cloud-worker`, `apps/sandbox-gateway`, `services/modbit-guest` | `21`, `24` | 20 | 18 | MOD-SBX-001, MOD-AUTH-001, MOD-CLOUD-001 |
| `skills` Skill Registry, Compiler & Evolution Lab | M5 | `crates/skills`, `crates/prompt-compiler` | `26`, `38` | 32 | 31 | MOD-SKILL-001, MOD-SKILL-002 |
| `terminal` Terminal Broker & Execution Router | M2 | `crates/terminal`, `services/modbit-execd` | `21` | 15 | 13 | MOD-EXEC-001, MOD-EXEC-002 |
| `tool-runtime` Tool Registry & Capability Kernel | M2 | `crates/tools`, `crates/policy` | `16`, `17` | 11 | 10 | MOD-TOOL-001, MOD-TOOL-002, MOD-TOOL-003 |
| `verification` Verification Engine & Quality Gates | M2 | `crates/verification`, `tools/release-gate` | `28`, `50`, `51`, `63`, `64`, `76`, `83`, `38`, `61` | 20 | 19 | MOD-VERIFY-001, ADR-R-052, ADR-R-056 |
| `workspace-git` Workspace Fabric, Change Engine & Git | M2 | `crates/workspace`, `crates/git` | `20`, `64` | 28 | 27 | — |

## Requirement → task → test chain

```mermaid
flowchart LR
  REQ["REQ-EV-nnnn<br/>291 rows<br/>docs/40"] -->|implemented_by| IMP["IMP-EV-nnnn<br/>265 tasks<br/>docs/41"]
  REQ -->|qualified_by| QUAL["QUAL-EV-nnnn<br/>291 tests<br/>docs/42"]
  IMP -->|proven_by| QUAL
  REQ -->|owned_by_req| SUB["subsystem<br/>single owner"]
  IMP -->|owned_by| SUB
  IMP -->|scheduled_in| MS["milestone"]
  E2E["E2E / WSK / MEDIA / FI scenarios"] -->|proves| MS
  SUB -->|delivered_in| MS
  SUB -->|specified_by| DOC["docs/*"]
  DEC["MOD-* and ADR-R-* decisions"] -->|constrains| SUB
  EREQ["REQ-EPR<br/>20 additive rows / docs 49"] -->|implemented_by| ETASK["EPR-000..019"]
  ETASK -->|proven_by| EQUAL["QUAL-EPR / real and fault scenarios / docs 61"]
  ETASK -->|owned_by| SUB
```

Disposition counts: ADAPT 63, ADOPT 420, ALREADY COVERED 11, DEFERRED 38, EXPERIMENT 13, REJECT 6.

## Execution policy development dependencies

EPR requirements extend the preserved EV ledger under DR-EPR-2026-09-05-v1.1; v1.0 conflicting clauses are superseded in place. All nodes use existing canonical owners. Gate nodes describe evidence required for activation; document existence is not proof.

```mermaid
flowchart LR
  EPR_000["EPR-000<br/>Preserve and measure the direct baseline<br/>COMPLETE"]
  EPR_001["EPR-001<br/>Version routing contracts and durable Run state<br/>COMPLETE"]
  EPR_002["EPR-002<br/>Extend the Model Registry with current role bindings<br/>COMPLETE"]
  EPR_003["EPR-003<br/>Bootstrap and calibrate the Request Profiler<br/>COMPLETE"]
  EPR_004["EPR-004<br/>Compile and validate one bounded conditional plan<br/>COMPLETE"]
  EPR_005["EPR-005<br/>Integrate initial execution and preserve direct baseline<br/>COMPLETE"]
  EPR_006["EPR-006<br/>Activate prevalidated escalation continuations<br/>COMPLETE"]
  EPR_007["EPR-007<br/>Integrate isolated review and bounded revision<br/>COMPLETE"]
  EPR_008["EPR-008<br/>Derive factual policy-owned assurance requirements<br/>COMPLETE"]
  EPR_009["EPR-009<br/>Persist routing epochs and switch economics<br/>COMPLETE"]
  EPR_010["EPR-010<br/>Capture request, leg and gate accounting/outcomes<br/>COMPLETE"]
  EPR_011["EPR-011<br/>Build isolated counterfactual replay<br/>COMPLETE"]
  EPR_012["EPR-012<br/>Jointly evaluate conditional parameters and promote policy<br/>COMPLETE"]
  EPR_013["EPR-013<br/>Qualify model × Skill outcome statistics<br/>COMPLETE"]
  EPR_014["EPR-014<br/>Conditional plan migration and slot admission<br/>COMPLETE"]
  EPR_015["EPR-015<br/>Versioned Outcome Statistics materialization<br/>COMPLETE"]
  EPR_016["EPR-016<br/>Confidence-adjusted feasibility and cold start<br/>COMPLETE"]
  EPR_017["EPR-017<br/>Separate assurance classification and acceptance<br/>COMPLETE"]
  EPR_018["EPR-018<br/>Isolated Non-Committing Reviewer environment<br/>COMPLETE"]
  EPR_019["EPR-019<br/>Independent gate calibration release suite<br/>COMPLETE"]
  M2_9 --> EPR_000
  EPR_000 --> EPR_001
  EPR_001 --> EPR_002
  EPR_002 --> EPR_003
  EPR_014 --> EPR_004
  EPR_016 --> EPR_004
  EPR_004 --> EPR_005
  EPR_017 --> EPR_006
  EPR_009 --> EPR_006
  M3_9 --> EPR_006
  EPR_018 --> EPR_007
  M6_5 --> EPR_007
  EPR_005 --> EPR_008
  M4_6 --> EPR_008
  EPR_005 --> EPR_009
  M4_6 --> EPR_009
  EPR_007 --> EPR_010
  EPR_009 --> EPR_010
  EPR_007 --> EPR_011
  EPR_010 --> EPR_011
  M9_3 --> EPR_011
  EPR_011 --> EPR_012
  EPR_009 --> EPR_012
  EPR_019 --> EPR_012
  M10_1 --> EPR_012
  EPR_012 --> EPR_013
  M5_7 --> EPR_013
  EPR_001 --> EPR_014
  EPR_002 --> EPR_015
  EPR_003 --> EPR_016
  EPR_015 --> EPR_016
  EPR_008 --> EPR_017
  M4_6 --> EPR_017
  EPR_006 --> EPR_018
  M6_4 --> EPR_018
  EPR_007 --> EPR_019
  EPR_017 --> EPR_019
  EPR_010 --> EPR_019
  EPR_013 --> M10_3
  EPR_019 --> M10_3
```

| Task | Milestone / phase | Status | Owner | Prerequisites | Requirement / qualification |
|---|---|---|---|---|---|
| EPR-000 | M3 / 0 | COMPLETE | model-gateway | M2.9 | REQ-EPR-000 / QUAL-EPR-000 |
| EPR-001 | M3 / 1 | COMPLETE | domain-events | EPR-000 | REQ-EPR-001 / QUAL-EPR-001 |
| EPR-002 | M3 / 1 | COMPLETE | model-gateway | EPR-001 | REQ-EPR-002 / QUAL-EPR-002 |
| EPR-003 | M3 / 1 | COMPLETE | model-gateway | EPR-002 | REQ-EPR-003 / QUAL-EPR-003 |
| EPR-004 | M3 / 1 | COMPLETE | model-gateway | EPR-014, EPR-016 | REQ-EPR-004 / QUAL-EPR-004 |
| EPR-005 | M3 / 1-2 | COMPLETE | core-runtime | EPR-004 | REQ-EPR-005 / QUAL-EPR-005 |
| EPR-006 | M5 / 3 | COMPLETE | core-runtime | EPR-017, EPR-009, M3.9 | REQ-EPR-006 / QUAL-EPR-006 |
| EPR-007 | M6 / 4 | COMPLETE | core-runtime | EPR-018, M6.5 | REQ-EPR-007 / QUAL-EPR-007 |
| EPR-008 | M4 / 2-4 | COMPLETE | effects-security | EPR-005, M4.6 | REQ-EPR-008 / QUAL-EPR-008 |
| EPR-009 | M4 / 2-4 | COMPLETE | core-runtime | EPR-005, M4.6 | REQ-EPR-009 / QUAL-EPR-009 |
| EPR-010 | M9 / 5 | COMPLETE | observability | EPR-007, EPR-009 | REQ-EPR-010 / QUAL-EPR-010 |
| EPR-011 | M9 / 5 | COMPLETE | eval-bench | EPR-007, EPR-010, M9.3 | REQ-EPR-011 / QUAL-EPR-011 |
| EPR-012 | M10 / 5 | COMPLETE | eval-bench | EPR-011, EPR-009, EPR-019, M10.1 | REQ-EPR-012 / QUAL-EPR-012 |
| EPR-013 | M10 / 6 | COMPLETE | skills | EPR-012, M5.7 | REQ-EPR-013 / QUAL-EPR-013 |
| EPR-014 | M3 / 1 | COMPLETE | core-runtime | EPR-001 | REQ-EPR-014 / QUAL-EPR-014 |
| EPR-015 | M3 / 1 | COMPLETE | eval-bench | EPR-002 | REQ-EPR-015 / QUAL-EPR-015 |
| EPR-016 | M3 / 1 | COMPLETE | model-gateway | EPR-003, EPR-015 | REQ-EPR-016 / QUAL-EPR-016 |
| EPR-017 | M4 / 2-3 | COMPLETE | verification | EPR-008, M4.6 | REQ-EPR-017 / QUAL-EPR-017 |
| EPR-018 | M6 / 4 | COMPLETE | effects-security | EPR-006, M6.4 | REQ-EPR-018 / QUAL-EPR-018 |
| EPR-019 | M9 / 5 | COMPLETE | eval-bench | EPR-007, EPR-017, EPR-010 | REQ-EPR-019 / QUAL-EPR-019 |

| Activation gate | State | Required tasks | Attestation evidence | Acceptance |
|---|---|---|---|---|
| EPR-GATE-A: Conditional correctness and assurance | TASKS_COMPLETE | EPR-001, EPR-002, EPR-004, EPR-005, EPR-008, EPR-014, EPR-017 | none | Schema-2 conditional admission, every slot prevalidated/budgeted, finite retries/termination, no generated branch, separate risk/acceptance and no partial apply |
| EPR-GATE-B: Initial-leg DIRECT baseline non-regression | TASKS_COMPLETE | EPR-000, EPR-005 | none | Actual initial-to-accept path preserves verified success, cost/latency tolerances, recovery/tool reliability and complete direct-attempt accounting |
| EPR-GATE-C: Profiler and confidence-adjusted feasibility | TASKS_COMPLETE | EPR-002, EPR-003, EPR-015, EPR-016 | none | Intrinsic profiler calibration/OOD, versioned representative statistics, LCB/posterior tau/delta, cold-start rejection, lowest-cost feasible and explicit QUALITY_FLOOR_INFEASIBLE |
| EPR-GATE-D: Escalation CASCADE path benefit | TASKS_COMPLETE | EPR-006, EPR-017, EPR-019 | none | Whole-plan conservative quality floor, lower complete expected cost on approved slice, bounded rejection/escalation latency; acceptance/risk error thresholds independently pass |
| EPR-GATE-E: Isolated review CRITIQUE path benefit | TASKS_COMPLETE | EPR-007, EPR-018, EPR-019 | none | Relational defect/critical recall and success gain; acceptable false positives/churn/inference/tool/process cost; allowed ephemeral work and denied canonical/persistent/external effects; no solver hidden reasoning |
| EPR-GATE-F: Multi-turn economics | TASKS_COMPLETE | EPR-000, EPR-009, EPR-016 | none | Confidence-feasible switch remains better after lost cache/refill/write/latency/hysteresis, no unnecessary switching regression, fenced slot/restart behavior |
| EPR-GATE-G: Independently safe gate calibration and rollout | TASKS_COMPLETE | EPR-010, EPR-011, EPR-012, EPR-013, EPR-019 | none | Separate request/leg/gate attribution, holdout acceptance false accept/reject and realized-risk false negative/positive plus critical_surface_miss_rate within approved limits; controlled promotion/propensity, safe replay, compatible previous-good rollback |

Gate state is derived (docs/93): OPEN until every required task is COMPLETE, TASKS_COMPLETE, then SATISFIED once attested with `graph.py attest`. A milestone linked by `gated_by` rolls up GATED, not COMPLETE, until all its gates are SATISFIED: M10 → EPR-GATE-A, EPR-GATE-B, EPR-GATE-C, EPR-GATE-D, EPR-GATE-E, EPR-GATE-F, EPR-GATE-G.

## Release readiness (derived)

Releases are projections over work items and gates (docs/75). Readiness is computed, never set: NOT_READY until every included item is COMPLETE and every required gate SATISFIED; BLOCKED if any included item is BLOCKED.

| Release | State | Included work items | Complete | Blocked | Required gates | Rule |
|---|---|---:|---:|---:|---|---|
| ALPHA: Local coding loop and recovery spine | READY | 114 | 114 | 0 | none | / ALPHA / Local coding loop and recovery spine / M0, M1, M2, M4 / M2.10 / EPR- / — / — / |
| BETA: Intelligence, fleet and browser | READY | 318 | 318 | 0 | none | / BETA / Intelligence, fleet and browser / M0, M1, M2, M3, M4, M5, M6, M7 / — / — / — / — / |
| RELEASE_ZERO: Full end-to-end proof | NOT_READY | 555 | 485 | 0 | EPR-GATE-A, EPR-GATE-B, EPR-GATE-C, EPR-GATE-D, EPR-GATE-E, EPR-GATE-F, EPR-GATE-G | / RELEASE_ZERO / Full end-to-end proof / M0, M1, M2, M3, M4, M5, M6, M7, M8, M9, M10 / — / — / — / EPR-GATE-A, EPR-GATE-B, EPR-GATE-C, EPR-GATE-D, EPR-GATE-E, EPR-GATE-F, EPR-GATE-G / |
| RELEASE_ONE: Main-agent learning program | NOT_READY | 574 | 486 | 0 | EPR-GATE-A, EPR-GATE-B, EPR-GATE-C, EPR-GATE-D, EPR-GATE-E, EPR-GATE-F, EPR-GATE-G | / RELEASE_ONE / Main-agent learning program / ALL / — / — / — / EPR-GATE-A, EPR-GATE-B, EPR-GATE-C, EPR-GATE-D, EPR-GATE-E, EPR-GATE-F, EPR-GATE-G / |

## Scoped v1.1 supersessions and source provenance

```mermaid
flowchart LR
  ADR_R_049["ADR-R-049"] -->|scoped supersession| ADR_R_039["ADR-R-039"]
  ADR_R_049["ADR-R-049"] -->|scoped supersession| ADR_R_042["ADR-R-042"]
  ADR_R_050["ADR-R-050"] -->|scoped supersession| ADR_R_041["ADR-R-041"]
  ADR_R_050["ADR-R-050"] -->|scoped supersession| ADR_R_047["ADR-R-047"]
  ADR_R_051["ADR-R-051"] -->|scoped supersession| ADR_R_041["ADR-R-041"]
  ADR_R_052["ADR-R-052"] -->|scoped supersession| ADR_R_046["ADR-R-046"]
  ADR_R_053["ADR-R-053"] -->|scoped supersession| ADR_R_043["ADR-R-043"]
  ADR_R_054["ADR-R-054"] -->|scoped supersession| ADR_R_042["ADR-R-042"]
  ADR_R_055["ADR-R-055"] -->|scoped supersession| ADR_R_048["ADR-R-048"]
  ADR_R_056["ADR-R-056"] -->|scoped supersession| ADR_R_044["ADR-R-044"]
```

| New decision | Earlier decision | Replaced/refined scope (other clauses survive) |
|---|---|---|
| ADR-R-049 | ADR-R-039 | Primary template selection replaced; model neutrality retained |
| ADR-R-049 | ADR-R-042 | Conditional slots refine shared executor |
| ADR-R-050 | ADR-R-041 | Confidence-feasibility and cost ordering refine deterministic compiler |
| ADR-R-050 | ADR-R-047 | Feasible switch economics replace soft utility |
| ADR-R-051 | ADR-R-041 | Separately versioned statistics added to compiler inputs |
| ADR-R-052 | ADR-R-046 | Required assurance separated from evidence acceptance |
| ADR-R-053 | ADR-R-043 | Disposable review writes/exec replace absolute effect-less tool restriction |
| ADR-R-054 | ADR-R-042 | Continuation graph prevalidated before transaction |
| ADR-R-055 | ADR-R-048 | Request/leg/gate attribution refines complete accounting |
| ADR-R-056 | ADR-R-044 | Independent gate/risk calibration strengthens promotion |

- `MODBIT-PATCH-EPR-2026-09-05`: `MODBIT-PATCH-Execution-Policy-Router-and-Verified-Multi-Model-Orchestration.md`; SHA-256 `9e0cee7d49d442033b875e250a61a212b898dd6f4bf35826cdad5ffeb71edb66`.
- `MODBIT-PATCH-EPR-2026-09-05-v1.1`: `MODBIT-PATCH-EPR-v1.1-Supersession-and-Refinement.md`; SHA-256 `30dbacdb3a37b364f535f55ed7bf4ea8fa35d70cd6f85c9a61897ac9db72f2bd`.

## Dossier work (excluded from product roll-ups)

- `DOC-EPR-001`: COMPLETE; Adopt execution policy patch into development dossier; evidence: run:dossier-epr-2026-09-05-final, artifact:evidence/dossier-epr/validation.json, artifact:evidence/dossier-epr/tests.log, revision:sha256:4eee4d2ed0a2e334ae4c903e0b7cbd872e4827d71b6b864257746806af363f51
- `DOC-EPR-002`: COMPLETE; Integrate and reseal EPR v1.1 supersession; evidence: artifact:evidence/dossier-epr-v1.1/validation.json, artifact:evidence/dossier-epr-v1.1/tests.log, revision:sha256:c5c151160d074ab8e1d5d6280c14309ef8d58f8939be07cdea3297f2913aa3a4
- `DOC-GOV-001`: COMPLETE; Reseal governing files, evidence grammar and decision statuses; evidence: run:dossier-gov-2026-09-05-final, artifact:evidence/dossier-gov/validation.json, artifact:evidence/dossier-gov/tests.log, revision:sha256:d5d9333148ba10f30634034f883c8c90af46ca1991e8a93799cc5d97859ded80
- `DOC-GOV-002`: COMPLETE; Align implementation specs and execution profiles with EPR v1.1; evidence: run:dossier-gov-002-2026-09-05-final, artifact:evidence/dossier-gov-002/validation.json, artifact:evidence/dossier-gov-002/tests.log, revision:sha256:8e9f70a42a14d6592ac53f463385a61bcdc4f5563045b9f7a5499fc13051522d, commit:e39f3a477b5234c1ca519c692cbc0b8db880d71a
- `DOC-GOV-003`: COMPLETE; Enforce release-gate attestation and one-step lifecycle transitions; evidence: run:dossier-gov-003-2026-09-05-final, artifact:evidence/dossier-gov-003/validation.json, artifact:evidence/dossier-gov-003/tests.log, revision:sha256:1072a96f9b3564a839a12ab40243fbced08e732458c5df62cabb0ab2c2ab253d, commit:d426b1be87768e28acb8c30eca0330daa0f674e9
- `DOC-GOV-004`: COMPLETE; Integrate EPR patches into product, cloud, durability and acceptance docs; add coverage map; evidence: run:dossier-gov-004-2026-09-05-final, artifact:evidence/dossier-gov-004/validation.json, artifact:evidence/dossier-gov-004/tests.log, revision:sha256:a6914e8017a318b9c3de28de5aabd553c3f6d2d7d676ebafcbf765067c2206d1, commit:f2b7250762e04f7ab68cf44530b2a3a9b1afd769
- `DOC-PX-001`: COMPLETE; Product extension stage A: authority, PX ledger tooling, phased releases, governance tiering; evidence: run:dossier-px-001-2026-09-05-final, artifact:evidence/dossier-px-001/validation.json, artifact:evidence/dossier-px-001/tests.log, revision:sha256:05c2315e268ab955cf4e36ea06d265d6ca225143bddcdc87451ca3df6e8f0928, commit:5922b8a4d7f29548db3215849a47799fb7159804
- `DOC-PX-002`: COMPLETE; Product extension stage B: client surfaces and source-control integration; evidence: run:dossier-px-002-2026-09-05-final, artifact:evidence/dossier-px-002/validation.json, artifact:evidence/dossier-px-002/tests.log, revision:sha256:ce8d988063618190ba85aa89ee6ba232b99ffb6988a1d66abdaed62c015e7bd8, commit:d3a59027b71c9b4199dddb24155b873955e96d80
- `DOC-PX-003`: COMPLETE; Product extension stage C: agent competence contracts and benchmarks; evidence: run:dossier-px-003-2026-09-05-final, artifact:evidence/dossier-px-003/validation.json, artifact:evidence/dossier-px-003/tests.log, revision:sha256:e33784d705285e73e40f6c0499cef1358c2b018bd36005739678748995dc1adb, commit:ffe242b997dc43592443d7637f16e759dc3af8b6
- `DOC-PX-004`: COMPLETE; Product extension stage D: UX flows, onboarding and interaction budgets; evidence: run:dossier-px-004-2026-09-05-final, artifact:evidence/dossier-px-004/validation.json, artifact:evidence/dossier-px-004/tests.log, revision:sha256:afd47083a105c959760a5ec04dcd4a56b777e5ccdcc143ef29945b55a2e705cb, commit:46ffd21796431c2df4805b0fe168b66c375f66e7
- `DOC-PX-005`: COMPLETE; Product extension stage E: language and platform support matrix; evidence: run:dossier-px-005-2026-09-05-final, artifact:evidence/dossier-px-005/validation.json, artifact:evidence/dossier-px-005/tests.log, revision:sha256:786117af583dca78214f2ecd17b0ccd5d07880274969bbf1cbee6b107aada985, commit:df76087d60f80f8f6192ed359254e14b321db573
- `DOC-PX-006`: COMPLETE; Product extension stage F: verification execution mechanics, scope bounds, repair policy and agent harness contracts; evidence: run:dossier-px-006-2026-09-05-final, artifact:evidence/dossier-px-006/validation.json, artifact:evidence/dossier-px-006/tests.log, revision:sha256:060860f40e2b4c8180d52047013627d38a48692bb51af19efc5a9951bcb82c4f, commit:4a3f6df023f82c03df1a8fd7051a219d885232ed
- `DOC-GOV-005`: COMPLETE; Release Zero execution goal: derived goal command and execution plan; evidence: run:dossier-gov-005-2026-09-19-final, artifact:evidence/dossier-gov-005/validation.json, artifact:evidence/dossier-gov-005/tests.log, revision:sha256:b89b79a782386ad26beeb570ea1242e53088ec1f8d3f0775198b81de99748e5d, commit:49cbc43c7336a0058fa510b2f02235b5914acecd
- `DOC-GOV-006`: COMPLETE; Correct stale Release Zero goal and IMP-EV-0245 card wording; evidence: run:gha-36111240164, commit:abc2833d7537ef91c9eb9b3de4c9091d6f2bfbf4, artifact:evidence/dossier-gov-006/validation.json, artifact:evidence/dossier-gov-006/tests.log, artifact:evidence/dossier-gov-006/tests-after-merge.log, revision:sha256:f83e0e2ff17e8272cac36f66e5ab2b6aeda5ea1171961fa82aa03c68b6fe66f4
- `DOC-GOV-007`: COMPLETE; Correct the Release Zero goal's provider-credential Unblocks cell; evidence: run:gha-36139948547, commit:1b71966161d839dc99c152dc437966a34fe02316, artifact:evidence/dossier-gov-007/validation.json, artifact:evidence/dossier-gov-007/tests.log, revision:sha256:8fd687ada06147b2435a9d063e7706a836aad0a89b483d71cdc5f91f2702c983
- `DOC-PX-007`: COMPLETE; Product extension stage: Agent-first workspace (phases 1-3), PX-041..068; evidence: artifact:evidence/dossier-px-007/validation.json, artifact:evidence/dossier-px-007/tests.log, artifact:evidence/dossier-px-007/ratification.json, artifact:evidence/dossier-px-008/tests.log, commit:9f1349d8e8897c36d31850aa3a2b49d736f9f9f4
- `DOC-PX-008`: COMPLETE; Product extension stage: Native computer control and browser control hardening, PX-069..076; evidence: artifact:evidence/dossier-px-007/validation.json, artifact:evidence/dossier-px-007/tests.log, artifact:evidence/dossier-px-008/validation.json, artifact:evidence/dossier-px-008/tests.log, commit:9f1349d8e8897c36d31850aa3a2b49d736f9f9f4
- `DOC-PX-009`: COMPLETE; Product extension stage: Workspace Editor, PX-077..081; evidence: artifact:evidence/dossier-px-007/validation.json, artifact:evidence/dossier-px-007/tests.log, artifact:evidence/dossier-gov-009/validation.json, run:gha-44444969771, commit:cc64633b94d25c401106479c08ff11d0cc3cac02
- `DOC-PX-010`: COMPLETE; Product extension stage: Automations, PX-082..086; evidence: artifact:evidence/dossier-px-007/validation.json, artifact:evidence/dossier-px-007/tests.log, artifact:evidence/dossier-px-010/validation.json, artifact:evidence/dossier-px-010/tests.log, commit:9f1349d8e8897c36d31850aa3a2b49d736f9f9f4
- `DOC-PX-011`: REAL_TESTING; Product extension stage: Extension marketplace and Customize, PX-087..093; evidence: artifact:evidence/dossier-px-007/validation.json, artifact:evidence/dossier-px-007/tests.log
- `DOC-PX-012`: REAL_TESTING; Product extension stage: Desktop shell platform integration, PX-094..098; evidence: artifact:evidence/dossier-px-007/validation.json, artifact:evidence/dossier-px-007/tests.log
- `DOC-PX-013`: COMPLETE; Product extension stage: Audit-driven capability completion, PX-099..139; evidence: artifact:evidence/dossier-px-013/validation.json, artifact:evidence/dossier-px-013/tests.log, commit:89fea27edcde3810a92acd5f033ecd80f83785e8
- `DOC-PX-014`: NOT_STARTED; Product extension stage: Per-task harness refinement and lesson library, PX-140 (deferred); evidence: none
- `DOC-PX-015`: COMPLETE; Product extension stage: ZCode design language for the desktop renderer, PX-141..143; evidence: artifact:evidence/dossier-px-015/validation.json, artifact:evidence/dossier-px-015/tests.log, commit:437419a8e81bc76a52c7ef1b72dccb48e357941f
- `DOC-PX-016`: COMPLETE; Product extension stage: Autonomous coding engine inside the Capability Kernel's envelope, PX-144..146; evidence: artifact:evidence/dossier-px-016/tests.log, artifact:evidence/dossier-px-016/validation.json, commit:6e32d883
- `DOC-PX-017`: COMPLETE; Product extension stage: Upgrade program from Codex, MAI-UI and Qwen-Planner-Agent, PX-147..191; evidence: artifact:evidence/dossier-px-017/tests.log, artifact:evidence/dossier-px-017/validation.json, commit:f337daa9
- `DOC-PX-018`: COMPLETE; Product extension stage: Agent workspace language for the desktop renderer, PX-192..194; evidence: artifact:evidence/dossier-px-018/tests.log, commit:b7ce15e88d18a1e9daaac5d27536db4d496f5f21, artifact:evidence/dossier-px-018/validation.json
- `DOC-PX-019`: COMPLETE; Product extension stage: Agent workspace screens, PX-195..197; evidence: artifact:evidence/dossier-px-019/tests.log, commit:d35b956c6f6fb5b5aa48fc062e620d0667d2033a, artifact:evidence/dossier-px-019/validation.json
- `DOC-PX-020`: COMPLETE; Product extension stage: The measured workspace, PX-198..219; evidence: artifact:evidence/dossier-px-020/tests.log, artifact:evidence/dossier-px-020/validation.json, commit:5b6ecdfe9f47103417344fa73d75e876550f6a2d
- `DOC-PX-021`: COMPLETE; Product extension stage: Main-agent learning program, PX-220..239; evidence: artifact:evidence/dossier-px-021/tests.log, artifact:evidence/dossier-px-021/validation.json, commit:56f36bd8
- `DOC-GOV-008`: COMPLETE; Bind crates/core-runtime/src/trajectory.rs to the PX-189 production wiring; evidence: artifact:evidence/dossier-gov-008/validation.json, artifact:evidence/dossier-gov-008/tests.log, run:gha-41561897083, commit:0d8e2d7c0bc32c1e6df5ac3afc98978ba2973230
- `DOC-GOV-009`: COMPLETE; Withdraw the Workspace Editor (DR-PX-2026-10-03-009 rejected, PX-077..081 withdrawn); evidence: artifact:evidence/dossier-gov-009/validation.json, artifact:evidence/dossier-gov-009/tests.log, run:gha-44444969771, commit:cc64633b94d25c401106479c08ff11d0cc3cac02
- `DOC-GOV-010`: COMPLETE; Seals land by pull request; main protected for administrators (DR-GOV-2026-12-14-010); evidence: run:gha-49218902708, commit:41f076287bf85ec0aa2b9a2d627ac01d60b0b54f, artifact:evidence/dossier-gov-010/validation.json, artifact:evidence/dossier-gov-010/tests.log, artifact:evidence/dossier-gov-010/seal-scope-replay.txt, run:gha-49529813639, artifact:evidence/dossier-gov-010/enforcement/first-seal-main-run-49529813639.txt, artifact:evidence/dossier-gov-010/enforcement/refusal-1-admin-enforcement.txt, artifact:evidence/dossier-gov-010/enforcement/refusal-2-new-commit.txt, artifact:evidence/dossier-gov-010/enforcement/refusal-3-green-commit.txt, artifact:evidence/dossier-gov-010/enforcement/protection-after.json

## Milestone tasks in execution order

### M0 — Repository and authority

| Task | Status | Title | Acceptance / note |
|---|---|---|---|
| `M0.1` | COMPLETE | Create monorepo, Rust workspace, pnpm workspace, CI, architecture-lint | fresh clone builds on macOS/Linux/Windows CI; forbidden dependency test works. CI on Windows and Linux establishes CI_COMPATIBLE only; macOS is the Alpha release platform and other platforms are promoted separately (`76_LANGUAGE_AND_PLATFORM_SUPPORT_MATRIX.md`). |
| `M0.2` | COMPLETE | Add authoritative ADRs and status ledger | CI rejects changed locked architecture file without linked ADR metadata. |
| `M0.3` | COMPLETE | Protobuf domain/protocol generation Rust↔TS | round-trip compatibility tests. |
| `M0.4` | COMPLETE | Requirement-coverage CI and REQ→IMP→QUAL traceability parser | CI fails on ADOPT/ADAPT row without owner/IMP-EV/QUAL-EV, COMPLETE task without evidence, or duplicate active owner |

### M1 — Durable local shell and Core

| Task | Status | Title | Acceptance / note |
|---|---|---|---|
| `M1.1` | COMPLETE | Implement Session/Task/Run/Turn/RunStep domain and event store |  |
| `M1.2` | COMPLETE | Implement SQLite migrations, projections, command idempotency |  |
| `M1.3` | COMPLETE | Implement local authenticated SurfaceProtocol |  |
| `M1.4` | COMPLETE | Electron shell + real Fleet/New Task UI against Core |  |
| `M1.5` | COMPLETE | Crash/restart snapshot + event replay |  |

### M2 — Real local engineering loop

| Task | Status | Title | Acceptance / note |
|---|---|---|---|
| `M2.1` | COMPLETE | Workspace File Service with safe paths/revisions |  |
| `M2.2` | COMPLETE | Git branch/worktree/diff operations |  |
| `M2.3` | COMPLETE | `modbit-execd` structured argv/PTy/replay/OutputRef |  |
| `M2.4` | COMPLETE | Tool Registry + direct `fs/git/shell/test` tools |  |
| `M2.5` | COMPLETE | Capability Kernel + basic approval flow |  |
| `M2.6` | COMPLETE | Provider Gateway OpenAI + Anthropic streaming |  |
| `M2.7` | COMPLETE | Basic Prompt Compiler and one-agent runtime |  |
| `M2.8` | COMPLETE | Verification engine build/test checks | derived plan recorded before the first run; BASELINE, TARGETED and COMPLETION stages with regression attribution; normalized `TestReport`/`CheckResult` from real runners on the Alpha fixtures; flake rerun protocol; diff invariants DI-1..DI-9 (`64_VERIFICATION_EXECUTION_CONTRACTS.md`, PX-032..034/036/037). |
| `M2.9` | COMPLETE | Trusted Code Review Surface |  |
| `M2.10` | COMPLETE | MediaEnvelope + Media Pipeline (before any multimodal provider/tool feature) | real PNG/JPEG/text-PDF read through fs.read with provenance, budgets and artifact digests |

### M3 — Context intelligence

| Task | Status | Title | Acceptance / note |
|---|---|---|---|
| `M3.1` | COMPLETE | exact/regex/path index |  |
| `M3.2` | COMPLETE | Tantivy BM25 |  |
| `M3.3` | COMPLETE | tree-sitter AST/symbol index |  |
| `M3.4` | COMPLETE | headless LSP diagnostics/symbol bridge |  |
| `M3.5` | COMPLETE | USearch embeddings + changed-chunk incremental update |  |
| `M3.6` | COMPLETE | dependency/Git/test/runtime evidence graph |  |
| `M3.7` | COMPLETE | L0-L3 retrieval planner + fusion |  |
| `M3.8` | COMPLETE | Context Pack/token budget/provenance ledger |  |
| `M3.9` | COMPLETE | retrieval benchmark harness |  |

### M4 — Durable recovery spine

| Task | Status | Title | Acceptance / note |
|---|---|---|---|
| `M4.1` | COMPLETE | Protocol State store |  |
| `M4.2` | COMPLETE | Compaction epochs + async worker + stale rejection + sync fallback |  |
| `M4.3` | COMPLETE | Workspace checkpoint baseline/delta objects + epoch fencing |  |
| `M4.4` | COMPLETE | kernel lease/session fencing |  |
| `M4.5` | COMPLETE | terminal/browser/sandbox cursor metadata interfaces |  |
| `M4.6` | COMPLETE | kill-point recovery suite |  |

### M5 — Procedural runtime and skills

| Task | Status | Title | Acceptance / note |
|---|---|---|---|
| `M5.1` | COMPLETE | Dynamic task-scoped tool projection |  |
| `M5.2` | COMPLETE | embedded QuickJS isolate with no ambient authority |  |
| `M5.3` | COMPLETE | generated `tools.*` bindings routed through normal Tool Registry |  |
| `M5.4` | COMPLETE | exec/wait/request_user_input surface |  |
| `M5.5` | COMPLETE | skill manifest/selector/compiler, provenance and signing |  |
| `M5.6` | COMPLETE | tool-schema/token-economics benchmark |  |
| `M5.7` | COMPLETE | Skill Evolution Lab as shadow/EXPERIMENT behind Skill Registry + Eval Harness | WSK-E2E-001..010; candidate cannot self-promote; production recovery independent of lab data |

### M6 — Subagents/fleet

| Task | Status | Title | Acceptance / note |
|---|---|---|---|
| `M6.1` | COMPLETE | WorkGraph/AgentGraph projections |  |
| `M6.2` | COMPLETE | capacity ticket allocator |  |
| `M6.3` | COMPLETE | transactional subagent admission |  |
| `M6.4` | COMPLETE | semantic write-conflict detector |  |
| `M6.5` | COMPLETE | subagent result/evidence handoff |  |
| `M6.6` | COMPLETE | attention-first Fleet states/UI |  |
| `M6.7` | COMPLETE | Durable subagent continuation (background child survives restart) | kill Core mid-child run; child identity, lineage, event offsets and result envelope survive |

### M7 — Live browser

| Task | Status | Title | Acceptance / note |
|---|---|---|---|
| `M7.1` | COMPLETE | local sandboxed WebContents session + CDP bridge |  |
| `M7.2` | COMPLETE | AX/DOM/layout semantic entities and stable IDs |  |
| `M7.3` | COMPLETE | state fingerprints + delta stream |  |
| `M7.4` | COMPLETE | semantic actions and postconditions |  |
| `M7.5` | COMPLETE | targeted screenshot/vision fallback |  |
| `M7.6` | COMPLETE | control lease/takeover |  |
| `M7.7` | COMPLETE | prompt-injection provenance isolation |  |
| `M7.8` | COMPLETE | credential handle fill path |  |

### M8 — Cloud isolated execution

| Task | Status | Title | Acceptance / note |
|---|---|---|---|
| `M8.1` | COMPLETE | Cloud API/Postgres/object store |  |
| `M8.2` | COMPLETE | cloud session kernel lease + worker |  |
| `M8.3` | COMPLETE | Sandbox Gateway + sandbox substrate adapter |  |
| `M8.4` | COMPLETE | signed/versioned `modbit-guest` |  |
| `M8.5` | COMPLETE | typed guest process/fs/PTy RPC |  |
| `M8.6` | COMPLETE | credential broker + egress policy |  |
| `M8.7` | COMPLETE | local→cloud checkpoint handoff |  |
| `M8.8` | COMPLETE | cloud browser remote stream/CDP |  |
| `M8.9` | COMPLETE | sandbox-loss recovery |  |

### M9 — Engineering memory/effects/security hardening

| Task | Status | Title | Acceptance / note |
|---|---|---|---|
| `M9.1` | COMPLETE | Engineering Memory schemas/scopes/promotion |  |
| `M9.2` | COMPLETE | protected-effect receipt hash chain |  |
| `M9.3` | COMPLETE | full protected-path/secret redaction/broker hardening |  |
| `M9.4` | COMPLETE | external MCP gateway |  |
| `M9.5` | COMPLETE | emergency stop |  |
| `M9.6` | COMPLETE | security fuzz/property/attack suites |  |

### M10 — Release hardening

| Task | Status | Title | Acceptance / note |
|---|---|---|---|
| `M10.1` | COMPLETE | telemetry/cost/SLO dashboards |  |
| `M10.2` | REAL_TESTING | updater/signing/SBOM |  |
| `M10.3` | NOT_STARTED | full RC E2E catalog |  |
| `M10.4` | NOT_STARTED | performance regression gates |  |
| `M10.5` | NOT_STARTED | docs/runbooks/support diagnostics |  |
| `M10.6` | NOT_STARTED | Release Zero scenario |  |
| `M10.7` | NOT_STARTED | Canonical tool and capability conformance harness | every production tool family passes its real-substrate conformance suite; no canned success |

### M11 — Main-agent learning

| Task | Status | Title | Acceptance / note |
|---|---|---|---|

## Proof scenarios by milestone

| Milestone | Scenarios |
|---|---|
| M0 | — |
| M1 | — |
| M2 | E2E-001, E2E-002, E2E-003, E2E-019, E2E-020, E2E-021, E2E-022, EPR-E2E-000, EPR-E2E-001, EPR-E2E-002, EPR-E2E-003, EPR-E2E-004, EPR-E2E-005, EPR-E2E-014, EPR-E2E-015, EPR-E2E-016, EPR-FI-000, EPR-FI-001, EPR-FI-002, EPR-FI-003, EPR-FI-004, EPR-FI-005, EPR-FI-014, EPR-FI-015, EPR-FI-016, FI-11, FI-12, PX-E2E-000, PX-E2E-001, PX-E2E-014, PX-E2E-016, PX-E2E-017, PX-E2E-018, PX-E2E-019, PX-E2E-022, PX-E2E-026, PX-E2E-032, PX-E2E-033, PX-E2E-034, PX-E2E-036, PX-E2E-037, PX-E2E-038, PX-E2E-039, PX-E2E-040 |
| M3 | FI-24, PX-E2E-015, PX-E2E-020, PX-E2E-027, PX-E2E-028, PX-E2E-029, PX-E2E-035 |
| M4 | E2E-004, E2E-005, E2E-006, E2E-007, E2E-008, EPR-E2E-008, EPR-E2E-009, EPR-E2E-017, EPR-FI-008, EPR-FI-009, EPR-FI-017, FI-01, FI-02, FI-03, FI-04, FI-05, FI-06, FI-07, FI-08, FI-09, FI-10, FI-16, FI-19, FI-20, FI-21, FI-27, FI-28, FI-29 |
| M5 | E2E-011, E2E-012, EPR-E2E-006, EPR-FI-006, MEDIA-E2E-001, MEDIA-E2E-002, MEDIA-E2E-003, MEDIA-E2E-004, MEDIA-E2E-005, MEDIA-E2E-006, MEDIA-E2E-007, MEDIA-E2E-008, MEDIA-E2E-009, MEDIA-E2E-010, MEDIA-E2E-011, MEDIA-E2E-012, WSK-E2E-001, WSK-E2E-002, WSK-E2E-003, WSK-E2E-004, WSK-E2E-005, WSK-E2E-006, WSK-E2E-007, WSK-E2E-008, WSK-E2E-009, WSK-E2E-010 |
| M6 | E2E-009, E2E-010, EPR-E2E-007, EPR-E2E-018, EPR-FI-007, EPR-FI-018, FI-22, FI-23, PX-E2E-002, PX-E2E-004, PX-E2E-005, PX-E2E-006, PX-E2E-007, PX-E2E-010, PX-E2E-023, PX-E2E-024 |
| M7 | E2E-013, E2E-014, E2E-015, E2E-016, FI-13, FI-14, FI-15 |
| M8 | E2E-017, E2E-018, E2E-024, FI-17, FI-18, FI-30, PX-E2E-011 |
| M9 | E2E-023, EPR-E2E-010, EPR-E2E-011, EPR-E2E-019, EPR-FI-010, EPR-FI-011, EPR-FI-019, FI-25, FI-26, PX-E2E-008, PX-E2E-009 |
| M10 | E2E-025, EPR-E2E-012, EPR-E2E-013, EPR-FI-012, EPR-FI-013, PX-E2E-021, PX-E2E-025, PX-E2E-030, PX-E2E-031, PX-E2E-041, PX-E2E-042, PX-E2E-043, PX-E2E-044, PX-E2E-045, PX-E2E-046, PX-E2E-047, PX-E2E-048, PX-E2E-049, PX-E2E-050, PX-E2E-051, PX-E2E-052, PX-E2E-053, PX-E2E-054, PX-E2E-055, PX-E2E-056, PX-E2E-057, PX-E2E-058, PX-E2E-059, PX-E2E-060, PX-E2E-061, PX-E2E-062, PX-E2E-063, PX-E2E-064, PX-E2E-065, PX-E2E-066, PX-E2E-067, PX-E2E-068, PX-E2E-069, PX-E2E-070, PX-E2E-071, PX-E2E-072, PX-E2E-073, PX-E2E-074, PX-E2E-075, PX-E2E-076, PX-E2E-082, PX-E2E-083, PX-E2E-084, PX-E2E-085, PX-E2E-086, PX-E2E-087, PX-E2E-088, PX-E2E-089, PX-E2E-090, PX-E2E-091, PX-E2E-092, PX-E2E-093, PX-E2E-094, PX-E2E-095, PX-E2E-096, PX-E2E-097, PX-E2E-098, PX-E2E-099, PX-E2E-100, PX-E2E-101, PX-E2E-102, PX-E2E-103, PX-E2E-104, PX-E2E-105, PX-E2E-106, PX-E2E-107, PX-E2E-108, PX-E2E-109, PX-E2E-110, PX-E2E-111, PX-E2E-112, PX-E2E-113, PX-E2E-114, PX-E2E-115, PX-E2E-116, PX-E2E-117, PX-E2E-118, PX-E2E-119, PX-E2E-120, PX-E2E-121, PX-E2E-122, PX-E2E-123, PX-E2E-124, PX-E2E-125, PX-E2E-126, PX-E2E-127, PX-E2E-128, PX-E2E-129, PX-E2E-130, PX-E2E-131, PX-E2E-132, PX-E2E-133, PX-E2E-134, PX-E2E-135, PX-E2E-136, PX-E2E-137, PX-E2E-138, PX-E2E-139, PX-E2E-141, PX-E2E-142, PX-E2E-143, PX-E2E-144, PX-E2E-145, PX-E2E-146, PX-E2E-147, PX-E2E-148, PX-E2E-149, PX-E2E-150, PX-E2E-152, PX-E2E-153, PX-E2E-155, PX-E2E-156, PX-E2E-157, PX-E2E-158, PX-E2E-159, PX-E2E-161, PX-E2E-162, PX-E2E-167, PX-E2E-168, PX-E2E-171, PX-E2E-174, PX-E2E-176, PX-E2E-177, PX-E2E-178, PX-E2E-179, PX-E2E-182, PX-E2E-183, PX-E2E-184, PX-E2E-186, PX-E2E-188, PX-E2E-189, PX-E2E-192, PX-E2E-193, PX-E2E-194, PX-E2E-195, PX-E2E-196, PX-E2E-197, PX-E2E-198, PX-E2E-199, PX-E2E-200, PX-E2E-201, PX-E2E-202, PX-E2E-203, PX-E2E-204, PX-E2E-205, PX-E2E-206, PX-E2E-207, PX-E2E-208, PX-E2E-209, PX-E2E-210, PX-E2E-211, PX-E2E-212, PX-E2E-213, PX-E2E-214, PX-E2E-215, PX-E2E-216, PX-E2E-217, PX-E2E-218 |
| M11 | PX-E2E-220, PX-E2E-221, PX-E2E-222, PX-E2E-223, PX-E2E-224, PX-E2E-225, PX-E2E-226, PX-E2E-227, PX-E2E-228, PX-E2E-229, PX-E2E-230, PX-E2E-231, PX-E2E-232, PX-E2E-233, PX-E2E-234, PX-E2E-235, PX-E2E-236, PX-E2E-237, PX-E2E-238 |

## Document map

| Section | Documents |
|---|---|
| Authority and orientation | `00`, `01`, `02`, `03`, `04`, `05`, `06`, `07` |
| Architecture and subsystems | `10`, `11`, `12`, `13`, `14`, `15`, `16`, `17`, `18`, `19`, `20`, `21`, `22`, `23`, `24`, `25`, `26`, `27`, `28`, `29` |
| Implementation specifications | `30`, `31`, `32`, `33`, `34`, `35`, `36`, `37`, `38`, `39` |
| Requirements, tasks and traceability | `40`, `41`, `42`, `43`, `44`, `45`, `46`, `47`, `48`, `49` |
| Verification and testing | `50`, `51`, `52`, `53`, `54`, `55`, `56`, `57`, `58`, `59`, `60`, `61`, `62`, `63`, `64`, `65`, `66`, `67`, `68`, `69` |
| Delivery and operations | `70`, `71`, `72`, `73`, `74`, `75`, `76`, `77`, `78`, `79` |
| Agent process and governance | `80`, `81`, `82`, `83`, `84`, `85`, `86`, `87`, `88`, `89`, `90`, `91`, `92`, `93`, `94`, `95`, `96`, `97` |
| Live state | `98` |

## Query cookbook

```bash
python3 tools/graph.py ready              # what can be started now (respects milestone + task ordering)
python3 tools/graph.py ready --all        # include tasks in blocked milestones
python3 tools/graph.py show IMP-EV-0013   # a task with its REQ, QUAL, subsystem, milestone, docs
python3 tools/graph.py show EPR-006       # EPR task, prerequisites, qualification and real/fault proofs
python3 tools/graph.py show core-runtime  # a subsystem with everything it owns
python3 tools/graph.py set M1.1 AUDITING --agent agent-7
python3 tools/graph.py set M1.1 COMPLETE --evidence run:2026-09-20/e2e-003 --evidence commit:deadbeef
python3 tools/graph.py status             # milestone roll-up for docs/98_BUILD_MANIFEST.md
python3 tools/graph.py path               # topological milestone order and critical path
python3 tools/graph.py render --write     # refresh this file
python3 tools/check_dossier.py            # integrity gate (run before every handoff)
```

With `jq`:

```bash
jq '.nodes[] | select(.type=="imp_task" and .status!="NOT_STARTED") | {id,status,owner_agent}' graph/project-graph.json
jq -r '.edges[] | select(.type=="owned_by" and .to=="browser") | .from' graph/project-graph.json
```
