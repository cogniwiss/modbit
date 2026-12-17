//! Request, leg and gate accounting and outcomes (REQ-EPR-010; docs/27 §10
//! and §11, docs/38 "CompleteAccountingAndAttribution", docs/34 "Verified
//! workflow economics and routing observability").
//!
//! A request is a task. Its record is derived from the canonical log alone —
//! the task's runs, the review tasks its reviewer legs ran on and the late
//! invoices reconciled into it — so it can be rebuilt at any time and is not
//! a second authority. The durable `RequestOutcomeRecorded` pins the record
//! as of a run's end, a review's conclusion or a reconciliation; a later
//! record supersedes an earlier one and records are never summed.
//!
//! What the record will not do matters as much as what it does:
//!
//! * Unknown cost is never zero. An attempt whose usage the provider never
//!   reported, and an invocation a crash cut off before its attempt was
//!   recorded, hold the reservation of the slot they ran in until a late
//!   invoice settles them; one with nothing to hold is counted unpriced and
//!   the record says its cost is incomplete.
//! * Nothing is counted twice. Attempts are keyed by run, plan, slot and
//!   ordinal; a replayed record of the same attempt, or a second invoice for
//!   it, is named and ignored.
//! * A request's success is not its legs' success. A failed initial leg
//!   stays failed when an escalation succeeds; reviewer findings, revisions
//!   and gate verdicts are kept apart, and a gate's later correction is an
//!   observation of its own.
//! * Raw signals are kept by reference — the event that carried them, when
//!   and whose — never by content, so the content's retention governs them.
//!   A signal whose source can no longer be read is unavailable, not absent.
//! * Only this Core's tenant is read, and no saving is claimed: a direct
//!   frontier comparison is an estimate unless an alternative actually ran.

use std::collections::{HashMap, HashSet};

use modbit_domain::event::{Actor, AggregateType};
use modbit_domain::routing::{ConditionalExecutionPlan, RoutingCandidate};
use modbit_domain::run::RunState;
use modbit_domain::task::{TaskEvent, TaskState, WaitReason};
use modbit_domain::{RunId, TaskId, TenantId};
use modbit_event_store::{EventStore, NewEvent, StoredEvent};
use modbit_protocol::v1 as wire;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::runtime::{Lineage, append, typed};
use crate::server::Core;

/// Accounting rules version, carried by every record.
/// `/2` ends the wall clock at the request's last run's end; `/1` let it run
/// on through whatever the Core or a person recorded about it afterwards.
pub(crate) const ACCOUNTING_VERSION: &str = "request-accounting/2";

/// What the record does not claim.
const NOT_CLAIMED: &[&str] = &[
    "Held money is a reservation kept for work whose usage is unknown; it is settled by a late invoice, never refunded as free.",
    "Deterministic verification runs as local processes and has no price; its time is reported, not a cost.",
    "The direct-frontier comparison is an estimate from the compiler's own expected cost; no alternative was executed, so no saving is claimed.",
    "Signals are kept by reference to the event that carried them; an unavailable one could not be read, which is not the same as not having happened.",
    "No reward model version is active: there is no composite reward, only the raw signals.",
];

/// What an attempt cost at the registry in force.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Priced {
    /// Minor units.
    pub minor: u64,
    /// Registry generation of the prices.
    pub registry_generation: String,
}

/// Price reported usage at the registry's prices for a binding: plain input
/// at the input price, the cached subset at the cached price (never above
/// the input price), cache writes at the input price plus the write
/// surcharge, and output at the output price — each rounded up, the same
/// basis the switch economics use (REQ-EPR-009). `None` when no registry is
/// active or it does not price the binding.
pub(crate) fn price(
    registry: Option<&modbit_providers::registry::ModelRegistry>,
    endpoint: &str,
    model: &str,
    usage: &modbit_providers::Usage,
) -> Option<Priced> {
    let registry = registry?;
    let e = &registry.entry(endpoint, model)?.economics;
    Some(Priced {
        minor: price_at(e, usage),
        registry_generation: registry.generation().to_owned(),
    })
}

/// `price` at one binding's economics.
fn price_at(e: &modbit_providers::registry::Economics, usage: &modbit_providers::Usage) -> u64 {
    use modbit_providers::economics::cost_minor;
    let cached = usage.cached_input_tokens.min(usage.input_tokens);
    let write = usage
        .cache_write_input_tokens
        .min(usage.input_tokens - cached);
    let plain = usage.input_tokens - cached - write;
    let cached_price = e
        .cached_input_per_mtok_minor
        .unwrap_or(e.input_per_mtok_minor)
        .min(e.input_per_mtok_minor);
    cost_minor(plain.saturating_add(write), e.input_per_mtok_minor)
        .saturating_add(cost_minor(cached, cached_price))
        .saturating_add(cost_minor(write, e.cache_write_per_mtok_minor.unwrap_or(0)))
        .saturating_add(cost_minor(usage.output_tokens, e.output_per_mtok_minor))
}

// ---- The record ----

/// The request's accounting and outcome record (docs/27 §10 RoutingTrace and
/// §11.2 OutcomeRecord, kept apart by docs/27 §11.3).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct OutcomeRecord {
    /// Rules version.
    pub accounting_version: String,
    /// Tenant, session and task (the request).
    pub tenant_id: String,
    /// Session.
    pub session_id: String,
    /// Task.
    pub task_id: String,
    /// Every version the request ran under.
    pub versions: Versions,
    /// One routing decision per plan admitted for the request.
    pub decisions: Vec<DecisionRecord>,
    /// What ran, in order: legs with their slots and attempts.
    pub executed_path: Vec<Leg>,
    /// Derived label of what ran (never a template).
    pub path_label: String,
    /// Complete cost.
    pub cost: Cost,
    /// Reservations and their settlement.
    pub reservations: Reservations,
    /// Request-level observation.
    pub request: RequestOutcome,
    /// Leg-level observations.
    pub legs: LegOutcomes,
    /// Gate-level observations.
    pub gates: Vec<GateObservation>,
    /// Realized-risk observations.
    pub risks: Vec<RiskObservation>,
    /// Raw signals, by reference.
    pub signals: Signals,
    /// Counterfactual, labelled.
    pub counterfactual: Counterfactual,
    /// Reward.
    pub reward: Reward,
    /// Signals the record could not observe, by name.
    pub missing_signals: Vec<String>,
    /// Records ignored as duplicates, by key.
    pub duplicates_ignored: Vec<String>,
    /// What the record does not claim.
    pub not_claimed: Vec<String>,
}

/// Versions (docs/27 §10).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Versions {
    /// Per plan: its pinned provenance.
    pub plans: Vec<PlanVersions>,
    /// Request Profiler `profiler@cohort`, per profile recorded.
    pub profiler: Vec<String>,
    /// Skills selected, `name@version#content_hash`.
    pub skills: Vec<String>,
    /// Acceptance Gate rules versions that judged the request.
    pub gate: Vec<String>,
    /// Realized-risk `policy/rules` versions.
    pub risk: Vec<String>,
    /// Outcome Statistics versions the admissions measured against.
    pub statistics: Vec<String>,
    /// Threshold versions.
    pub thresholds: Vec<String>,
    /// Switch economics versions.
    pub economics: Vec<String>,
    /// Registry generations attempts were priced under.
    pub priced_under: Vec<String>,
}

/// One plan's provenance.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct PlanVersions {
    /// Plan.
    pub plan_id: String,
    /// Run.
    pub run_id: String,
    /// Routing epoch.
    pub routing_epoch: u64,
    /// Policy version.
    pub policy: String,
    /// Registry generation.
    pub registry_generation: String,
    /// Profiler version.
    pub profiler: String,
    /// Statistics version.
    pub statistics: String,
    /// Compiler version.
    pub compiler: String,
    /// Gate version.
    pub gate: String,
    /// Risk version.
    pub risk: String,
    /// Content digest of the plan.
    pub content_digest: String,
}

/// One routing decision.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct DecisionRecord {
    /// Plan.
    pub plan_id: String,
    /// Run.
    pub run_id: String,
    /// Epoch.
    pub routing_epoch: u64,
    /// Whether a decision record was on the log (plans admitted before
    /// REQ-EPR-010 have none, and nothing is invented for them).
    pub recorded: bool,
    /// Selector code, `OPERATOR` or `DIRECT`.
    pub selection: String,
    /// Admission feasibility.
    pub feasibility: String,
    /// Whether the plan may be described as meeting the target.
    pub target_met: bool,
    /// Chosen plan's quality mean, basis points, when recorded.
    pub chosen_quality_mean_bp: Option<u32>,
    /// Chosen plan's quality lower bound, basis points.
    pub chosen_quality_lcb_bp: u32,
    /// Choice probability, basis points, when recorded.
    pub choice_probability_bp: Option<u32>,
    /// Compile time, when recorded.
    pub routing_latency_ms: Option<u64>,
    /// Every candidate considered.
    pub candidates: Vec<RoutingCandidate>,
    /// Money admission reserved for the plan.
    pub reserved_minor: u64,
}

/// One leg: consecutive slots of one role and binding within one run (a
/// reconciled transaction on the same binding is the same leg), or one
/// reviewer activation with the review task it ran on.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Leg {
    /// 1-based position in the executed path.
    pub ordinal: u32,
    /// `solver` | `reviewer` | `reviser`.
    pub role: String,
    /// `INITIAL` | `QUALITY_REJECTED` | `REVIEW_REQUIRED` | `REVISION` |
    /// `RETURNED`.
    pub trigger: String,
    /// `endpoint/model`.
    pub binding: String,
    /// The task it ran on (the request, or the review task).
    pub task_id: String,
    /// The slots it ran in.
    pub segments: Vec<Segment>,
    /// Every attempt, the failed, cancelled and cut-off ones included.
    pub attempts: Vec<AttemptRecord>,
    /// Total input tokens reported.
    pub input_tokens: u64,
    /// Cached subset.
    pub cached_input_tokens: u64,
    /// Cache-write subset.
    pub cache_write_tokens: u64,
    /// Output tokens reported.
    pub output_tokens: u64,
    /// Priced spend.
    pub cost_minor: u64,
    /// Held for attempts of unknown usage.
    pub held_minor: u64,
    /// Attempts whose cost cannot be stated.
    pub unpriced_attempts: u32,
    /// Sum of attempt latencies.
    pub latency_ms: u64,
    /// Attempts beyond the first.
    pub retries: u32,
    /// Tool calls on its task during the leg (reviewer legs: the review
    /// task's own; solver legs: none attributed per leg — see `cost.tools`).
    pub tool_calls: u32,
    /// Their time.
    pub tool_ms: u64,
    /// First event of the leg.
    pub started_at_ms: i64,
    /// Last event of the leg.
    pub ended_at_ms: i64,
    /// `SUCCEEDED` | `REJECTED` | `REVISED` | `SUPERSEDED` | `FAILED` |
    /// `UNVERIFIED` | `CANCELLED` | `OPEN` for solvers; the verdict, or
    /// `NO_REPORT` | `OPEN`, for reviewers.
    pub outcome: String,
}

/// One slot a leg ran in.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Segment {
    /// Run.
    pub run_id: String,
    /// Plan.
    pub plan_id: String,
    /// Slot.
    pub slot_id: String,
    /// Activations recorded.
    pub activations: u32,
    /// Money the activations reserved.
    pub reserved_minor: u64,
}

/// One attempt.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct AttemptRecord {
    /// Run.
    pub run_id: String,
    /// Plan.
    pub plan_id: String,
    /// Slot.
    pub slot_id: String,
    /// Ordinal within the slot; 0 for an invocation cut off before its
    /// attempt was recorded.
    pub attempt: u32,
    /// `SUCCEEDED` | `FAILED` | `CANCELLED` | `INTERRUPTED` | `TIMED_OUT` |
    /// `CUT_OFF` | `IN_FLIGHT`.
    pub outcome: String,
    /// `REPORTED` | `RECONCILED` | `UNKNOWN`.
    pub usage: String,
    /// Total input, when known.
    pub input_tokens: Option<u64>,
    /// Cached subset, when known.
    pub cached_input_tokens: Option<u64>,
    /// Cache-write subset, when known.
    pub cache_write_tokens: Option<u64>,
    /// Output, when known.
    pub output_tokens: Option<u64>,
    /// Priced cost, when priced.
    pub cost_minor: Option<u64>,
    /// Held reservation, when the usage is unknown.
    pub held_minor: u64,
    /// Registry generation of the price.
    pub priced_under: String,
    /// Latency, when recorded.
    pub latency_ms: Option<u64>,
    /// Provider request id, when given.
    pub provider_request_id: Option<String>,
    /// The event that recorded it, `event:<offset>`.
    pub source: String,
}

/// Complete cost (docs/27 §10.1: every leg, not the winning one).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Cost {
    /// Currency of the plans.
    pub currency: String,
    /// Scale.
    pub scale: u8,
    /// Priced inference, reported and reconciled.
    pub inference_minor: u64,
    /// Held for attempts of unknown usage.
    pub held_unknown_minor: u64,
    /// `inference_minor + held_unknown_minor`.
    pub total_minor: u64,
    /// Attempts whose cost cannot be stated at all.
    pub unpriced_attempts: u32,
    /// Whether every attempt is priced: nothing held, nothing unpriced.
    pub complete: bool,
    /// Solver inference (initial legs, escalations and revisions).
    pub solver_minor: u64,
    /// Reviewer inference.
    pub reviewer_minor: u64,
    /// Total input tokens.
    pub input_tokens: u64,
    /// Cached subset.
    pub cached_input_tokens: u64,
    /// Cache-write subset.
    pub cache_write_tokens: u64,
    /// Output tokens.
    pub output_tokens: u64,
    /// Deterministic verification.
    pub verification: VerificationCost,
    /// Tool and process time.
    pub tools: ToolCost,
    /// From the request's first event to the end of its last run (its
    /// reviewer's included), milliseconds; to its latest event while a run
    /// is open. What is recorded about a run that is over - its ticket, its
    /// worktree, a decision on it - does not lengthen it (REQ-PX-220).
    pub wall_clock_ms: u64,
    /// REQ-PX-139: what the request's subagents (and theirs) cost, each
    /// counted once as its own subtree — the same priced attempts, from the
    /// same log, that each child's own record holds.
    #[serde(default)]
    pub children_minor: u64,
    /// `total_minor + children_minor`: the cost of the request and
    /// everything it delegated.
    #[serde(default)]
    pub subtree_minor: u64,
    /// Whether the request's cost *and* every child's is fully priced.
    #[serde(default)]
    pub subtree_complete: bool,
    /// The children, one row each.
    #[serde(default)]
    pub children: Vec<ChildCost>,
}

/// One child's cost as the parent's record rolls it up (REQ-PX-139).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct ChildCost {
    /// The child task.
    pub task_id: String,
    /// The agent node.
    pub agent_id: String,
    /// The child's own cost record total.
    pub total_minor: u64,
    /// The child's own cost and its children's.
    pub subtree_minor: u64,
    /// Held for attempts of unknown usage.
    pub held_unknown_minor: u64,
    /// Input tokens of the child's own legs.
    pub input_tokens: u64,
    /// Cached subset.
    pub cached_input_tokens: u64,
    /// Output tokens.
    pub output_tokens: u64,
    /// Whether the child's subtree is fully priced.
    pub complete: bool,
}

/// Deterministic verification cost.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct VerificationCost {
    /// Verification runs recorded (the request's and its reviewers').
    pub runs: u32,
    /// Checks in them.
    pub checks: u32,
    /// Process time of the checks.
    pub process_ms: u64,
    /// Money, when priced; local processes are not.
    pub cost_minor: Option<u64>,
    /// `LOCAL_PROCESS_UNPRICED`.
    pub basis: String,
}

/// Tool and process time.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct ToolCost {
    /// Tool calls on the request task.
    pub request_calls: u32,
    /// Their time.
    pub request_ms: u64,
    /// Tool calls on review tasks.
    pub reviewer_calls: u32,
    /// Their time.
    pub reviewer_ms: u64,
}

/// Reservations and settlement (docs/38 step 3).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Reservations {
    /// Reserved by slot activations on the request.
    pub activated_minor: u64,
    /// Settled at priced spend.
    pub settled_minor: u64,
    /// Held for unknown usage until reconciled.
    pub held_minor: u64,
    /// Released once the request stopped: activated less settled and held;
    /// `None` while it may still spend.
    pub released_minor: Option<u64>,
}

/// Request-level observation (docs/27 §11.3).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct RequestOutcome {
    /// Task state.
    pub task_state: String,
    /// Whether the task can do nothing more.
    pub terminal: bool,
    /// Why the last run stopped, when it stopped short.
    pub stop: String,
    /// `pass` | `fail` | `partial` | `cancelled` | `open`.
    pub final_outcome: String,
    /// Verified: a candidate stands whose completion verification passed
    /// with checks, not rejected by the gate or the independent reviewer at
    /// its revision.
    pub verified_success: bool,
    /// Verified with no repair attempt, escalation or revision.
    pub first_pass_success: bool,
    /// Candidate revision judged last.
    pub candidate_revision: Option<u64>,
    /// `PASSED` | `FAILED` | `NO_CHECKS` | `NOT_RUN`.
    pub verification: String,
    /// Repair attempts recorded.
    pub repair_turns: u32,
    /// Escalations activated.
    pub escalations: u32,
    /// Revisions activated.
    pub revisions: u32,
    /// Human interventions (steer, input, pause, cancel, answers, patches,
    /// approvals).
    pub human_interventions: u32,
    /// An independent review is under way, or has reported and is not yet
    /// decided.
    pub review_pending: bool,
    /// The Acceptance Gate requires an independent review of the standing
    /// candidate, none has decided it and none is under way: it could not be
    /// started, or ended without a report. The obligation stands for a
    /// person, and until it is met the request is not verified, whatever its
    /// checks showed (the owner's decision of 2026-12-16), and it is open
    /// when they passed. `verification` says what they showed.
    #[serde(default)]
    pub review_unmet: bool,
}

/// Leg-level observations (docs/27 §11.3).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct LegOutcomes {
    /// Whether the initial leg succeeded; `None` while undecided. A later
    /// escalation's success never makes it true.
    pub initial_leg_success: Option<bool>,
    /// The initial leg's binding.
    pub initial_leg: String,
    /// Escalations.
    pub escalations: Vec<EscalationOutcome>,
    /// Independent reviews.
    pub reviews: Vec<ReviewOutcome>,
    /// Revisions.
    pub revisions: Vec<RevisionOutcome>,
}

/// One escalation.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct EscalationOutcome {
    /// Plan whose slot activated.
    pub plan_id: String,
    /// Slot the failed leg ran in.
    pub from_slot: String,
    /// Slot that activated.
    pub to_slot: String,
    /// Binding before.
    pub from_binding: String,
    /// Binding after.
    pub to_binding: String,
    /// `REPAIR_ESCALATED` | `NO_PROGRESS` | `RESUMED`.
    pub cause: String,
    /// Gate result that rejected the failed leg.
    pub gate_ref: String,
    /// Whether the continuation succeeded; `None` while undecided.
    pub success: Option<bool>,
}

/// One independent review.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct ReviewOutcome {
    /// Reviewer slot.
    pub slot_id: String,
    /// Reviewer binding.
    pub binding: String,
    /// Review task.
    pub review_task_id: String,
    /// Revision reviewed.
    pub candidate_revision: u64,
    /// Verdict, when reported.
    pub verdict: Option<String>,
    /// Findings validated at the revision (genuine-defect evidence).
    pub validated_findings: u32,
    /// Findings the evidence did not support (false positives).
    pub unsupported_findings: u32,
    /// Highest validated severity.
    pub highest_severity: String,
    /// Whether the review found a genuine defect; `None` until it reported.
    pub genuine_defect_found: Option<bool>,
}

/// One revision.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct RevisionOutcome {
    /// Revision ordinal.
    pub revision: u32,
    /// Bound.
    pub max_revisions: u32,
    /// Binding it ran on.
    pub binding: String,
    /// Whether the revised candidate passed the next review; `None` while
    /// undecided.
    pub success: Option<bool>,
}

/// One Acceptance Gate evaluation and what later evidence said about it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct GateObservation {
    /// Gate result object.
    pub gate_ref: String,
    /// Rules version.
    pub gate_version: String,
    /// Candidate revision.
    pub candidate_revision: u64,
    /// ACCEPT | REJECT | INCONCLUSIVE.
    pub verdict: String,
    /// What triggered it.
    pub trigger: String,
    /// Required assurance.
    pub required_assurance: String,
    /// Independent review required.
    pub independent_review_required: bool,
    /// Human required.
    pub human_required: bool,
    /// Reject reasons.
    pub reject_reasons: Vec<String>,
    /// Risk record consumed.
    pub realized_risk_ref: String,
    /// `ACCEPTED_LATER_SHOWN_WRONG` | `REJECTED_LATER_SHOWN_VALID` |
    /// `NONE_OBSERVED`.
    pub correction: String,
    /// The later evidence, `event:<offset>`, when any.
    pub correction_source: Option<String>,
}

/// One realized-risk derivation.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct RiskObservation {
    /// Risk record.
    pub realized_risk_ref: String,
    /// Candidate revision.
    pub candidate_revision: u64,
    /// Level.
    pub level: String,
    /// Minimum assurance.
    pub minimum_assurance: String,
    /// Policy version.
    pub policy_version: String,
    /// Rules version.
    pub rules_version: String,
    /// Later evidence of a miss or an over-classification; none is derived
    /// from the log today.
    pub correction: String,
}

/// A raw signal, by reference.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Signal {
    /// Event type that carried it.
    pub kind: String,
    /// Its value where it has one (a decision), never content.
    pub value: String,
    /// `event:<offset>`.
    pub source: String,
    /// When.
    pub at_ms: i64,
    /// `user` | `reviewer` | `agent` | `core` | `external`.
    pub actor: String,
}

/// Raw signals (docs/27 §11.1).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Signals {
    /// A person's accept or return.
    pub explicit: Vec<Signal>,
    /// Steering or input after a candidate was first proposed.
    pub corrections: Vec<Signal>,
    /// Restores and direct edits after a candidate was first proposed.
    pub reverts: Vec<Signal>,
    /// Every human intervention.
    pub interventions: Vec<Signal>,
    /// Tests in the last completion verification, when it ran any.
    pub tests_passed: Option<bool>,
    /// Builds in it, when it ran any.
    pub build_passed: Option<bool>,
    /// Pull request merged (`true`) or closed unmerged (`false`), when a
    /// forge reported either.
    pub merge: Option<bool>,
    /// Kept past a configured window; `None`: no window is configured.
    pub keep: Option<bool>,
    /// Signal-bearing events whose payload could not be read.
    pub unavailable: Vec<String>,
}

/// Counterfactual, labelled (docs/27 §10.2).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Counterfactual {
    /// The direct frontier plan's expected cost, when the compiler
    /// considered one other than the chosen plan.
    pub direct_frontier_minor: Option<u64>,
    /// Its binding.
    pub direct_frontier_binding: Option<String>,
    /// `ESTIMATED` | `CHOSEN_WAS_FRONTIER` | `NO_CANDIDATES`.
    pub label: String,
    /// An observed alternative's cost: the first replay (EPR-011) that
    /// finished, never an estimate.
    pub observed_minor: Option<u64>,
    /// `NOT_EXECUTED` | `RUNNING` (a replay is under way) | `OBSERVED`.
    pub observed_label: String,
    /// Every replay of an alternative of this request (EPR-011): what it
    /// ran, on which snapshot, under which ceiling and versions, and what it
    /// observed when it finished.
    #[serde(default)]
    pub replays: Vec<ReplayObservation>,
}

/// One isolated replay of an alternative plan (EPR-011).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct ReplayObservation {
    /// Replay id.
    pub replay_id: String,
    /// The replay's own task.
    pub replay_task_id: String,
    /// The alternative plan.
    pub plan_id: String,
    /// Its bindings.
    pub bindings: Vec<String>,
    /// The snapshot replayed (the request's own).
    pub snapshot_commit: String,
    /// Registry generation shared by the decision and the replay.
    pub registry_generation: String,
    /// Statistics version the decision was compiled under.
    pub stats_version: String,
    /// The ceiling it ran under.
    pub capability_ceiling: String,
    /// Credential-bearing files left out of its scratch copy.
    pub sanitized: Vec<String>,
    /// `RUNNING` | `OBSERVED`.
    pub status: String,
    /// Its final outcome, when observed.
    pub final_outcome: Option<String>,
    /// Whether it verified, when observed.
    pub verified_success: Option<bool>,
    /// What it cost, when observed.
    pub total_minor: Option<u64>,
}

/// Reward (docs/27 §11.2): raw signals only while no version is active.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Reward {
    /// `none`.
    pub reward_version: String,
    /// Composite, basis points, when a version is active.
    pub composite_bp: Option<u32>,
}

/// A run's end the record is written with, before it is on the log: the
/// record rides in the same append as the end (docs/38 step 4).
#[derive(Clone, Debug)]
pub(crate) struct Pending {
    /// Task state the batch installs.
    pub task_state: &'static str,
    /// Why the run stopped short, when it did.
    pub stop: String,
    /// A reviewer leg activates in the same batch.
    pub review_pending: bool,
    /// When the run ends: the time its terminal events are recorded with,
    /// also for a run that was suspended before. `None` when the run is
    /// already over and the log says when.
    pub at: Option<modbit_domain::Timestamp>,
}

// ---- Derivation ----

struct Ev<'a> {
    offset: u64,
    at: i64,
    ty: &'a str,
    task: Option<TaskId>,
    run: Option<RunId>,
    actor: &'a Actor,
    aggregate_id: [u8; 16],
    payload: Option<Value>,
}

static NULL: Value = Value::Null;

/// An event's payload, or null when it could not be read.
fn p<'a>(e: &'a Ev) -> &'a Value {
    e.payload.as_ref().unwrap_or(&NULL)
}

fn state_name(s: TaskState) -> &'static str {
    match s {
        TaskState::Created => "Created",
        TaskState::Queued => "Queued",
        TaskState::Running => "Running",
        TaskState::Waiting(_) => "Waiting",
        TaskState::ReadyForReview => "ReadyForReview",
        TaskState::Completed => "Completed",
        TaskState::Failed => "Failed",
        TaskState::Cancelled => "Cancelled",
    }
}

fn push_unique(v: &mut Vec<String>, s: String) {
    if !s.is_empty() && !v.contains(&s) {
        v.push(s);
    }
}

fn u(v: &Value) -> u64 {
    v.as_u64().unwrap_or(0)
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

/// Derive the request's record from the log. `pending` describes a run end
/// being appended with the record; `None` reads the log as it stands.
pub(crate) fn derive(
    store: &EventStore,
    tenant: TenantId,
    task_id: TaskId,
    pending: Option<&Pending>,
) -> Option<OutcomeRecord> {
    derive_until(store, tenant, task_id, pending, u64::MAX)
}

/// The request's record as of the event at `until`: what an earlier run of
/// the request left, whatever the runs after it did. Task states are not on
/// this reading's side of the log, so the caller gives the request's in
/// `pending`.
#[allow(clippy::too_many_lines)]
pub(crate) fn derive_until(
    store: &EventStore,
    tenant: TenantId,
    task_id: TaskId,
    pending: Option<&Pending>,
    until: u64,
) -> Option<OutcomeRecord> {
    let task = store.task(&task_id).ok()??;
    let mut all = store.read_session(&task.session_id, 0, usize::MAX).ok()?;
    all.retain(|e| e.offset <= until);
    // Only this tenant's log is read (a handed-off envelope keeps its
    // origin tenant as provenance and is not this request's accounting).
    let mine = |e: &&StoredEvent| e.envelope.tenant_id == tenant;
    // The review tasks this request's reviewer legs ran on.
    let mut review_tasks: HashSet<TaskId> = HashSet::new();
    for e in all.iter().filter(mine) {
        if e.envelope.task_id == Some(task_id)
            && e.envelope.event_type == "ReviewLegActivated"
            && let Ok(p) = store.payload(&e.envelope)
            && let Ok(t) = serde_json::from_value::<TaskId>(p["review_task_id"].clone())
        {
            review_tasks.insert(t);
        }
    }
    let mut unavailable: Vec<String> = Vec::new();
    let evs: Vec<Ev> = all
        .iter()
        .filter(mine)
        .filter(|e| {
            e.envelope
                .task_id
                .is_some_and(|t| t == task_id || review_tasks.contains(&t))
        })
        .map(|e| {
            let payload = match store.payload(&e.envelope) {
                Ok(p) => Some(p),
                Err(_) => {
                    push_unique(
                        &mut unavailable,
                        format!("{}@event:{}", e.envelope.event_type, e.offset),
                    );
                    None
                }
            };
            Ev {
                offset: e.offset,
                at: e.envelope.occurred_at.0,
                ty: e.envelope.event_type.as_str(),
                task: e.envelope.task_id,
                run: e.envelope.run_id,
                actor: &e.envelope.actor,
                aggregate_id: e.envelope.aggregate_id,
                payload,
            }
        })
        .collect();
    let on_request = |e: &Ev| e.task == Some(task_id);

    let mut rec = OutcomeRecord {
        accounting_version: ACCOUNTING_VERSION.to_owned(),
        tenant_id: tenant.to_string(),
        session_id: task.session_id.to_string(),
        task_id: task_id.to_string(),
        not_claimed: NOT_CLAIMED.iter().map(|s| (*s).to_owned()).collect(),
        ..Default::default()
    };

    // -- Plans, decisions, activations, attempts, in log order.
    let mut plans: HashMap<(RunId, String), ConditionalExecutionPlan> = HashMap::new();
    let mut plan_order: Vec<(RunId, String)> = Vec::new();
    let mut admissions: HashMap<(RunId, String), Value> = HashMap::new();
    let mut decisions: HashMap<(RunId, String), Value> = HashMap::new();
    // (offset, run, plan, slot, reserved)
    let mut activations: Vec<(u64, RunId, String, String, u64)> = Vec::new();
    let mut attempts: Vec<(u64, i64, TaskId, AttemptRecord)> = Vec::new();
    let mut attempt_keys: HashSet<(RunId, String, String, u32)> = HashSet::new();
    let mut reconciled: HashMap<(RunId, String, String, u32), (u64, Value)> = HashMap::new();
    // Invocations started and not yet recorded as an attempt, per run.
    let mut open_invocation: HashMap<RunId, (u64, i64, TaskId)> = HashMap::new();
    let mut cut_off: Vec<(u64, i64, TaskId, RunId)> = Vec::new();
    let mut run_first: HashMap<RunId, (u64, TaskId)> = HashMap::new();
    let mut run_ended: HashSet<RunId> = HashSet::new();

    for e in &evs {
        if let Some(r) = e.run
            && let Some(t) = e.task
        {
            run_first.entry(r).or_insert((e.offset, t));
        }
        match e.ty {
            "RoutingPlanCompiled" => {
                if let Ok(plan) =
                    serde_json::from_value::<ConditionalExecutionPlan>(p(e)["plan"].clone())
                {
                    let key = (plan.run_id, plan.plan_id.clone());
                    if !plans.contains_key(&key) {
                        plan_order.push(key.clone());
                    }
                    plans.insert(key, plan);
                }
            }
            "RoutingPlanAdmitted" => {
                if let Some(r) = e.run {
                    admissions.insert((r, s(&p(e)["plan_id"])), p(e).clone());
                }
            }
            "RoutingDecisionRecorded" => {
                if let Some(r) = e.run {
                    decisions.insert((r, s(&p(e)["plan_id"])), p(e).clone());
                }
            }
            "SlotActivated" => {
                if let Some(r) = e.run {
                    activations.push((
                        e.offset,
                        r,
                        s(&p(e)["plan_id"]),
                        s(&p(e)["slot_id"]),
                        u(&p(e)["reserved_minor"]),
                    ));
                }
            }
            "ModelInvocationStarted" => {
                if let (Some(r), Some(t)) = (e.run, e.task)
                    && let Some((o, at, t0)) = open_invocation.insert(r, (e.offset, e.at, t))
                {
                    cut_off.push((o, at, t0, r));
                }
            }
            "RoutingAttemptRecorded" => {
                let (Some(r), Some(t)) = (e.run, e.task) else {
                    continue;
                };
                open_invocation.remove(&r);
                let x = p(e);
                let key = (
                    r,
                    s(&x["plan_id"]),
                    s(&x["slot_id"]),
                    x["attempt"].as_u64().unwrap_or(0) as u32,
                );
                if !attempt_keys.insert(key.clone()) {
                    rec.duplicates_ignored.push(format!(
                        "attempt {}/{}/{}#{} at event:{}",
                        key.0, key.1, key.2, key.3, e.offset
                    ));
                    continue;
                }
                let known = x["usage_known"].as_bool().unwrap_or(false);
                let opt = |k: &str| if known { x[k].as_u64() } else { None };
                attempts.push((
                    e.offset,
                    e.at,
                    t,
                    AttemptRecord {
                        run_id: r.to_string(),
                        plan_id: key.1.clone(),
                        slot_id: key.2.clone(),
                        attempt: key.3,
                        outcome: s(&x["outcome"]),
                        usage: if known { "REPORTED" } else { "UNKNOWN" }.into(),
                        input_tokens: opt("input_tokens"),
                        cached_input_tokens: opt("cached_input_tokens"),
                        cache_write_tokens: opt("cache_write_tokens"),
                        output_tokens: opt("output_tokens"),
                        cost_minor: if known {
                            x["cost_minor"].as_u64()
                        } else {
                            None
                        },
                        held_minor: 0,
                        priced_under: s(&x["priced_under"]),
                        latency_ms: x["latency_ms"].as_u64(),
                        provider_request_id: x["provider_request_id"].as_str().map(str::to_owned),
                        source: format!("event:{}", e.offset),
                    },
                ));
            }
            "UsageReconciled" if on_request(e) => {
                let x = p(e);
                let Ok(r) = serde_json::from_value::<RunId>(x["run_id"].clone()) else {
                    continue;
                };
                let key = (
                    r,
                    s(&x["plan_id"]),
                    s(&x["slot_id"]),
                    x["attempt"].as_u64().unwrap_or(0) as u32,
                );
                let label = format!(
                    "invoice for {}/{}/{}#{} at event:{}",
                    key.0, key.1, key.2, key.3, e.offset
                );
                match reconciled.entry(key) {
                    std::collections::hash_map::Entry::Occupied(_) => {
                        rec.duplicates_ignored.push(label);
                    }
                    std::collections::hash_map::Entry::Vacant(v) => {
                        v.insert((e.offset, x.clone()));
                    }
                }
            }
            "RunCompleted" | "RunCancelled" | "RunFailed" | "RunSuspended" => {
                if let Some(r) = e.run {
                    run_ended.insert(r);
                    // A run that ended with an invocation still open lost
                    // it: nothing will record that attempt now.
                    if let Some((o, at, t)) = open_invocation.remove(&r) {
                        cut_off.push((o, at, t, r));
                    }
                }
            }
            _ => {}
        }
    }
    let run_is_live = |r: &RunId| !run_ended.contains(r) && pending.is_none();
    for (r, (o, at, t)) in open_invocation {
        // Open at the end of the log: in flight while the run is live, cut
        // off when the run is being ended with this record.
        if run_is_live(&r) {
            let slot = slot_in_force(&activations, r, o);
            attempts.push((
                o,
                at,
                t,
                AttemptRecord {
                    run_id: r.to_string(),
                    plan_id: slot.0,
                    slot_id: slot.1,
                    attempt: 0,
                    outcome: "IN_FLIGHT".into(),
                    usage: "UNKNOWN".into(),
                    source: format!("event:{o}"),
                    ..Default::default()
                },
            ));
        } else {
            cut_off.push((o, at, t, r));
        }
    }
    for (o, at, t, r) in cut_off {
        let slot = slot_in_force(&activations, r, o);
        attempts.push((
            o,
            at,
            t,
            AttemptRecord {
                run_id: r.to_string(),
                plan_id: slot.0,
                slot_id: slot.1,
                attempt: 0,
                outcome: "CUT_OFF".into(),
                usage: "UNKNOWN".into(),
                source: format!("event:{o}"),
                ..Default::default()
            },
        ));
    }
    attempts.sort_by_key(|(o, ..)| *o);

    // Late invoices settle unknown attempts, once.
    for (_, _, _, a) in &mut attempts {
        let Ok(r) = RunId::parse(&a.run_id) else {
            continue;
        };
        if a.usage == "UNKNOWN"
            && a.attempt > 0
            && let Some((o, x)) =
                reconciled.get(&(r, a.plan_id.clone(), a.slot_id.clone(), a.attempt))
        {
            a.usage = "RECONCILED".into();
            a.input_tokens = x["input_tokens"].as_u64();
            a.cached_input_tokens = x["cached_input_tokens"].as_u64();
            a.cache_write_tokens = x["cache_write_tokens"].as_u64();
            a.output_tokens = x["output_tokens"].as_u64();
            a.cost_minor = x["cost_minor"].as_u64();
            a.priced_under = s(&x["priced_under"]);
            a.source = format!("{} reconciled at event:{o}", a.source);
        }
    }
    // What is still unknown holds its slot's reservation.
    let slot_reserve = |run: &str, plan: &str, slot: &str| -> u64 {
        RunId::parse(run)
            .ok()
            .and_then(|r| plans.get(&(r, plan.to_owned())))
            .and_then(|pl| pl.slots.iter().find(|s| s.slot_id == slot))
            .map_or(0, |s| s.budget.reserved.minor_units)
    };
    for (_, _, _, a) in &mut attempts {
        if a.usage == "UNKNOWN" {
            a.held_minor = slot_reserve(&a.run_id, &a.plan_id, &a.slot_id);
        }
    }

    // -- Versions and decisions.
    for key in &plan_order {
        let Some(plan) = plans.get(key) else { continue };
        let pv = &plan.provenance;
        rec.versions.plans.push(PlanVersions {
            plan_id: plan.plan_id.clone(),
            run_id: plan.run_id.to_string(),
            routing_epoch: plan.routing_epoch,
            policy: pv.policy_version.clone(),
            registry_generation: pv.registry_generation.clone(),
            profiler: pv.profiler_version.clone(),
            statistics: pv.statistics_version.clone(),
            compiler: pv.compiler_version.clone(),
            gate: pv.gate_version.clone(),
            risk: pv.risk_version.clone(),
            content_digest: plan.content_digest.clone(),
        });
        let adm = admissions.get(key).cloned().unwrap_or_default();
        push_unique(&mut rec.versions.statistics, s(&adm["stats_version"]));
        push_unique(&mut rec.versions.thresholds, s(&adm["thresholds_version"]));
        let d = decisions.get(key);
        rec.decisions.push(DecisionRecord {
            plan_id: plan.plan_id.clone(),
            run_id: plan.run_id.to_string(),
            routing_epoch: plan.routing_epoch,
            recorded: d.is_some(),
            selection: d.map(|d| s(&d["selection"])).unwrap_or_default(),
            feasibility: s(&adm["feasibility"]),
            target_met: adm["target_met"].as_bool().unwrap_or(false),
            chosen_quality_mean_bp: d
                .and_then(|d| d["chosen_quality_mean_bp"].as_u64())
                .map(|v| v as u32),
            chosen_quality_lcb_bp: adm["quality_lcb_bp"].as_u64().unwrap_or(0) as u32,
            choice_probability_bp: d
                .and_then(|d| d["choice_probability_bp"].as_u64())
                .map(|v| v as u32),
            routing_latency_ms: d.and_then(|d| d["routing_latency_ms"].as_u64()),
            candidates: d
                .and_then(|d| serde_json::from_value(d["candidates"].clone()).ok())
                .unwrap_or_default(),
            reserved_minor: u(&adm["reserved_minor"]),
        });
    }
    if let Some(first) = plan_order.first().and_then(|k| plans.get(k)) {
        rec.cost.currency = first.total_budget.currency.clone();
        rec.cost.scale = first.total_budget.scale;
    }

    // -- Other observations, in log order.
    let mut continuations: Vec<(u64, Value)> = Vec::new();
    let mut review_legs: Vec<(u64, i64, Value)> = Vec::new();
    let mut reviewer_results: Vec<(u64, Value)> = Vec::new();
    let mut revisions: Vec<(u64, Value)> = Vec::new();
    let mut gates: Vec<(u64, Value)> = Vec::new();
    let mut decisions_by_person: Vec<(u64, i64, Value)> = Vec::new();
    let mut reviewer_decisions: Vec<(u64, Value)> = Vec::new();
    let mut completion: Option<(u64, Value)> = None;
    let mut completions: Vec<(u64, Value)> = Vec::new();
    let mut first_ready: Option<u64> = None;
    let mut returned_to_work: Vec<u64> = Vec::new();
    let mut tool_started: HashMap<[u8; 16], (i64, bool)> = HashMap::new();
    let mut stop_marks: Vec<(u64, &'static str)> = Vec::new();
    let mut starts: Vec<u64> = Vec::new();
    let (mut first_at, mut last_at) = (i64::MAX, i64::MIN);
    // The runs open at this point of the log, and when the last one ended.
    let mut open_runs: HashSet<RunId> = HashSet::new();
    let mut run_end_at: Option<i64> = None;
    for e in &evs {
        first_at = first_at.min(e.at);
        last_at = last_at.max(e.at);
        match (e.ty, e.run) {
            ("RunStarted" | "RunResumed", Some(r)) => {
                open_runs.insert(r);
            }
            ("RunCompleted" | "RunCancelled" | "RunFailed" | "RunSuspended", Some(r)) => {
                open_runs.remove(&r);
                run_end_at = Some(e.at);
            }
            _ => {}
        }
        let x = p(e);
        let request = on_request(e);
        match e.ty {
            "ContinuationActivated" if request => continuations.push((e.offset, x.clone())),
            "ReviewLegActivated" if request => review_legs.push((e.offset, e.at, x.clone())),
            "ReviewerResultRecorded" if request => reviewer_results.push((e.offset, x.clone())),
            "RevisionActivated" if request => revisions.push((e.offset, x.clone())),
            "AcceptanceGateEvaluated" if request => gates.push((e.offset, x.clone())),
            "RealizedRiskDerived" if request => {
                rec.risks.push(RiskObservation {
                    realized_risk_ref: s(&x["realized_risk_ref"]),
                    candidate_revision: u(&x["candidate_revision"]),
                    level: s(&x["level"]),
                    minimum_assurance: s(&x["minimum_assurance"]),
                    policy_version: s(&x["policy_version"]),
                    rules_version: s(&x["rules_version"]),
                    correction: "NONE_OBSERVED".into(),
                });
                push_unique(
                    &mut rec.versions.risk,
                    format!("{}/{}", s(&x["policy_version"]), s(&x["rules_version"])),
                );
            }
            "RequestProfiled" if request => push_unique(
                &mut rec.versions.profiler,
                format!("{}@{}", s(&x["profiler_version"]), s(&x["cohort_version"])),
            ),
            "SkillSelected" if request => push_unique(
                &mut rec.versions.skills,
                format!(
                    "{}@{}#{}",
                    s(&x["name"]),
                    s(&x["version"]),
                    s(&x["content_hash"])
                ),
            ),
            "RouteReevaluated" if request => {
                push_unique(&mut rec.versions.economics, s(&x["economics_version"]));
            }
            "VerificationRunRecorded" | "VerificationBaselineRecorded" => {
                rec.cost.verification.runs += 1;
                for c in x["checks"].as_array().into_iter().flatten() {
                    rec.cost.verification.checks += 1;
                    rec.cost.verification.process_ms += u(&c["duration_ms"]);
                }
                if request && x["stage"].as_str() == Some("COMPLETION") {
                    completion = Some((e.offset, x.clone()));
                    completions.push((e.offset, x.clone()));
                }
            }
            "RepairAttemptRecorded" if request => rec.request.repair_turns += 1,
            "ReviewDecisionRecorded" if request => {
                if s(&x["provenance"]).starts_with("user") {
                    decisions_by_person.push((e.offset, e.at, x.clone()));
                } else {
                    reviewer_decisions.push((e.offset, x.clone()));
                }
            }
            "TaskReadyForReview" if request => {
                first_ready.get_or_insert(e.offset);
            }
            "TaskReturnedToWork" if request => returned_to_work.push(e.offset),
            "RunStarted" | "RunResumed" if request => starts.push(e.offset),
            "NoProgressDetected" if request => stop_marks.push((e.offset, "NO_PROGRESS")),
            "HarnessBudgetExhausted" if request => stop_marks.push((e.offset, "BUDGET_EXHAUSTED")),
            "UserQuestionAsked" if request => stop_marks.push((e.offset, "NEEDS_INPUT")),
            "UserQuestionAnswered" if request => stop_marks.push((e.offset, "ANSWERED")),
            "ForgePullRequestUpdated" | "ForgePullRequestOpened" if request => {
                let state = s(&x["state"]).to_ascii_lowercase();
                if state == "merged" || x["result"]["merged"].as_bool() == Some(true) {
                    rec.signals.merge = Some(true);
                } else if state == "closed" {
                    rec.signals.merge = Some(false);
                }
            }
            "ToolCallProposed" => {
                tool_started.insert(e.aggregate_id, (e.at, request));
            }
            "ToolCallSucceeded" | "ToolCallFailed" | "ToolCallCancelled" => {
                if let Some((at, req)) = tool_started.remove(&e.aggregate_id) {
                    let ms = u64::try_from(e.at - at).unwrap_or(0);
                    if req {
                        rec.cost.tools.request_calls += 1;
                        rec.cost.tools.request_ms += ms;
                    } else {
                        rec.cost.tools.reviewer_calls += 1;
                        rec.cost.tools.reviewer_ms += ms;
                    }
                }
            }
            _ => {}
        }
        // Human interventions and corrections: by reference, never content.
        if request && matches!(e.actor, Actor::User(_)) {
            let kind = e.ty;
            if matches!(
                kind,
                "TaskSteered"
                    | "TaskInputQueued"
                    | "TaskPauseRequested"
                    | "TaskResumeRequested"
                    | "TaskCancelRequested"
                    | "UserQuestionAnswered"
                    | "UserPatchApplied"
                    | "ApprovalResolved"
                    | "CheckpointRestored"
            ) {
                let sig = Signal {
                    kind: kind.to_owned(),
                    value: String::new(),
                    source: format!("event:{}", e.offset),
                    at_ms: e.at,
                    actor: "user".into(),
                };
                let after_ready = first_ready.is_some_and(|r| e.offset > r);
                if after_ready && matches!(kind, "TaskSteered" | "TaskInputQueued") {
                    rec.signals.corrections.push(sig.clone());
                }
                if after_ready && matches!(kind, "CheckpointRestored" | "UserPatchApplied") {
                    rec.signals.reverts.push(sig.clone());
                }
                rec.signals.interventions.push(sig);
            }
        }
    }
    rec.signals.unavailable = unavailable;
    rec.request.human_interventions = rec.signals.interventions.len() as u32;
    for (o, at, x) in &decisions_by_person {
        rec.signals.explicit.push(Signal {
            kind: "ReviewDecisionRecorded".into(),
            value: s(&x["decision"]),
            source: format!("event:{o}"),
            at_ms: *at,
            actor: "user".into(),
        });
    }

    // -- Request outcome.
    let task_state = pending.map_or_else(|| state_name(task.state), |p| p.task_state);
    rec.request.task_state = task_state.to_owned();
    rec.request.terminal = matches!(task_state, "Completed" | "Cancelled" | "Failed");
    // Why the last run stopped short, in the vocabulary the run's end uses
    // (`Pending::stop`). Every stop waits and asks for attention, so the
    // wait reason and the attention flag do not tell them apart; the events
    // that do are read, newest first, after the run last (re)started.
    let last_start = starts.last().copied().unwrap_or(0);
    let marks: Vec<&str> = stop_marks
        .iter()
        .filter(|(o, _)| *o > last_start)
        .map(|(_, c)| *c)
        .collect();
    let asked = marks.iter().filter(|c| **c == "NEEDS_INPUT").count();
    let answered = marks.iter().filter(|c| **c == "ANSWERED").count();
    let live_stop = match task.state {
        TaskState::Waiting(reason) => {
            if asked > answered {
                "NEEDS_INPUT"
            } else if let Some(m) = marks
                .iter()
                .rev()
                .find(|c| matches!(**c, "NO_PROGRESS" | "BUDGET_EXHAUSTED"))
            {
                m
            } else {
                match reason {
                    WaitReason::Provider => "PROVIDER_FAILED",
                    WaitReason::Capacity => "CAPACITY",
                    WaitReason::Approval => "NEEDS_APPROVAL",
                    WaitReason::Paused => "PAUSED",
                    _ => "NEEDS_ATTENTION",
                }
            }
        }
        _ => "",
    };
    rec.request.stop = pending.map_or_else(|| live_stop.to_owned(), |p| p.stop.clone());
    let (verification, revision) = match &completion {
        None => ("NOT_RUN".to_owned(), None),
        Some((_, x)) => {
            let checks = x["checks"].as_array().cloned().unwrap_or_default();
            let passed = checks.iter().filter(|c| c["status"] == "PASS").count();
            let v = match s(&x["status"]).as_str() {
                "PASSED" if passed == 0 => "NO_CHECKS",
                "UNKNOWN" if checks.is_empty() => "NO_CHECKS",
                "PASSED" => "PASSED",
                _ => "FAILED",
            };
            let kind_ok = |k: &str| -> Option<bool> {
                let of: Vec<&Value> = checks
                    .iter()
                    .filter(|c| c["kind"].as_str() == Some(k))
                    .filter(|c| {
                        matches!(
                            c["status"].as_str(),
                            Some("PASS" | "FAIL" | "ERROR" | "TIMEOUT")
                        )
                    })
                    .collect();
                (!of.is_empty()).then(|| of.iter().all(|c| c["status"] == "PASS"))
            };
            rec.signals.tests_passed = kind_ok("tests");
            rec.signals.build_passed = kind_ok("build");
            (
                v.to_owned(),
                s(&x["candidate_revision"]).parse::<u64>().ok(),
            )
        }
    };
    rec.request.verification = verification.clone();
    rec.request.candidate_revision =
        revision.or_else(|| gates.last().map(|(_, g)| u(&g["candidate_revision"])));
    let at_revision =
        |g: &Value| Some(u(&g["candidate_revision"])) == rec.request.candidate_revision;
    let gate = gates.iter().rev().map(|(_, g)| g).find(|g| at_revision(g));
    let gate_rejects = gate.is_some_and(|g| g["verdict"] == "REJECT");
    let reviewer_returned = reviewer_decisions
        .iter()
        .rev()
        .find(|(_, d)| Some(u(&d["candidate_revision"])) == rec.request.candidate_revision)
        .is_some_and(|(_, d)| d["decision"] == "RETURN");
    rec.request.escalations = continuations.len() as u32;
    rec.request.revisions = revisions.len() as u32;
    let reported: HashSet<String> = reviewer_results
        .iter()
        .map(|(_, r)| s(&r["review_task_id"]))
        .collect();
    rec.request.review_pending = pending.is_some_and(|p| p.review_pending)
        || review_legs.iter().any(|(_, _, l)| {
            let t = s(&l["review_task_id"]);
            !reported.contains(&t)
                && TaskId::parse(&t)
                    .ok()
                    .and_then(|id| store.task(&id).ok().flatten())
                    .is_some_and(|rt| {
                        !matches!(
                            rt.state,
                            TaskState::Completed | TaskState::Cancelled | TaskState::Failed
                        )
                    })
        })
        // A report is not yet a decision: the reviewer's run ends and its
        // verdict is applied to the candidate after it. Read in between, a
        // candidate its reviewer blocked would be a verified one, so the
        // review is pending until a decision follows its report (the
        // reviewer's, or a person's when the Core stopped first). A report
        // on a revision the candidate has left holds nothing.
        || (!rec.request.terminal
            && reviewer_results
                .iter()
                .rev()
                .find(|(_, r)| {
                    Some(u(&r["candidate_revision"])) == rec.request.candidate_revision
                })
                .is_some_and(|(reported_at, _)| {
                    !reviewer_decisions
                        .iter()
                        .map(|(o, _)| o)
                        .chain(decisions_by_person.iter().map(|(o, _, _)| o))
                        .any(|o| o > reported_at)
                }));
    let candidate_stands = matches!(task_state, "ReadyForReview" | "Completed");
    // Read from the gate, whatever kept the review from running. A person's
    // ACCEPT at the revision discharges it, as does the reviewer's decision.
    rec.request.review_unmet = candidate_stands
        && !rec.request.review_pending
        && gate
            .is_some_and(|g| g["independent_review_required"] == true && g["verdict"] != "ACCEPT")
        && !reviewer_decisions.iter().any(|(_, d)| at_revision(d))
        && !decisions_by_person
            .iter()
            .any(|(_, _, d)| at_revision(d) && d["decision"] == "ACCEPT");
    rec.request.verified_success = candidate_stands
        && verification == "PASSED"
        && !gate_rejects
        && !reviewer_returned
        && !rec.request.review_unmet;
    rec.request.first_pass_success = rec.request.verified_success
        && rec.request.repair_turns == 0
        && rec.request.escalations == 0
        && rec.request.revisions == 0;
    let open_stop = matches!(
        rec.request.stop.as_str(),
        "NEEDS_INPUT" | "NEEDS_APPROVAL" | "CAPACITY"
    );
    rec.request.final_outcome = if task_state == "Cancelled" {
        "cancelled"
    } else if rec.request.review_pending
        // A person's ACCEPT can make it a pass. A candidate whose checks did
        // not pass is refused one, so it is what it is now.
        || (rec.request.review_unmet && verification == "PASSED" && !gate_rejects)
    {
        "open"
    } else if rec.request.verified_success {
        "pass"
    } else if candidate_stands {
        "partial"
    } else if matches!(task_state, "Created" | "Queued" | "Running") || open_stop {
        "open"
    } else {
        "fail"
    }
    .to_owned();

    // -- Legs. Solver segments by first appearance on the request's runs;
    // a new run of the request is a new leg (a revision or a return to
    // work), and consecutive segments of one binding within a run are one.
    let mut runs_in_order: Vec<(u64, RunId)> = run_first
        .iter()
        .filter(|(_, (_, t))| *t == task_id)
        .map(|(r, (o, _))| (*o, *r))
        .collect();
    runs_in_order.sort();
    let run_cause = |r: RunId| -> &'static str {
        let idx = runs_in_order.iter().position(|(_, x)| *x == r).unwrap_or(0);
        if idx == 0 {
            return "INITIAL";
        }
        let (prev_start, _) = runs_in_order[idx - 1];
        let (start, _) = runs_in_order[idx];
        if revisions.iter().any(|(o, _)| *o > prev_start && *o < start) {
            "REVISION"
        } else if returned_to_work
            .iter()
            .any(|o| *o > prev_start && *o < start)
        {
            "RETURNED"
        } else {
            "INITIAL"
        }
    };
    // (first offset, run, plan, slot)
    let mut segments: Vec<(u64, RunId, String, String)> = Vec::new();
    let mut seen_seg: HashSet<(RunId, String, String)> = HashSet::new();
    for (o, r, pl, sl, _) in &activations {
        if seen_seg.insert((*r, pl.clone(), sl.clone())) {
            segments.push((*o, *r, pl.clone(), sl.clone()));
        }
    }
    for (o, _, t, a) in &attempts {
        if *t != task_id {
            continue;
        }
        let Ok(r) = RunId::parse(&a.run_id) else {
            continue;
        };
        if seen_seg.insert((r, a.plan_id.clone(), a.slot_id.clone())) {
            segments.push((*o, r, a.plan_id.clone(), a.slot_id.clone()));
        }
    }
    segments.sort_by_key(|(o, ..)| *o);
    let slot_of = |r: RunId, pl: &str, sl: &str| {
        plans
            .get(&(r, pl.to_owned()))
            .and_then(|p| p.slots.iter().find(|s| s.slot_id == sl).cloned())
    };
    let mut legs: Vec<(u64, Leg)> = Vec::new();
    for (o, r, pl, sl) in &segments {
        if run_first.get(r).is_some_and(|(_, t)| *t != task_id) {
            continue;
        }
        let slot = slot_of(*r, pl, sl);
        let role = slot
            .as_ref()
            .map_or_else(|| "solver".to_owned(), |s| s.role.clone());
        if role == "reviewer" {
            // A reviewer activation is its own leg, below.
            continue;
        }
        let binding = slot
            .as_ref()
            .map_or_else(String::new, |s| format!("{}/{}", s.endpoint, s.model));
        let trigger = match run_cause(*r) {
            "INITIAL" => slot
                .as_ref()
                .map_or_else(|| "INITIAL".to_owned(), |s| trigger_name(&s.trigger)),
            other => other.to_owned(),
        };
        let seg = Segment {
            run_id: r.to_string(),
            plan_id: pl.clone(),
            slot_id: sl.clone(),
            activations: activations
                .iter()
                .filter(|(_, ar, ap, asl, _)| ar == r && ap == pl && asl == sl)
                .count() as u32,
            reserved_minor: activations
                .iter()
                .filter(|(_, ar, ap, asl, _)| ar == r && ap == pl && asl == sl)
                .map(|(.., m)| *m)
                .sum(),
        };
        // An initial slot re-admitted in a reconciled transaction on the
        // same binding continues the leg; a continuation slot never merges
        // into the leg it continues.
        let continues = legs.last().is_some_and(|(_, l)| {
            l.role == role
                && l.binding == binding
                && l.trigger == trigger
                && l.segments.last().is_some_and(|x| x.run_id == seg.run_id)
        });
        if continues {
            if let Some((_, l)) = legs.last_mut() {
                l.segments.push(seg);
            }
        } else {
            legs.push((
                *o,
                Leg {
                    role,
                    trigger,
                    binding,
                    task_id: task_id.to_string(),
                    segments: vec![seg],
                    ..Default::default()
                },
            ));
        }
    }
    for (o, _, l) in &review_legs {
        let t = s(&l["review_task_id"]);
        legs.push((
            *o,
            Leg {
                role: "reviewer".into(),
                trigger: "REVIEW_REQUIRED".into(),
                binding: format!("{}/{}", s(&l["endpoint"]), s(&l["model"])),
                task_id: t,
                segments: vec![Segment {
                    run_id: String::new(),
                    plan_id: s(&l["plan_id"]),
                    slot_id: s(&l["slot_id"]),
                    activations: 1,
                    reserved_minor: u(&l["reserved_minor"]),
                }],
                ..Default::default()
            },
        ));
    }
    legs.sort_by_key(|(o, _)| *o);
    // Attempts to their legs.
    for (_, at, t, a) in &attempts {
        let leg = if *t == task_id {
            legs.iter_mut().find(|(_, l)| {
                l.task_id == task_id.to_string()
                    && l.role != "reviewer"
                    && l.segments.iter().any(|x| {
                        x.run_id == a.run_id && x.plan_id == a.plan_id && x.slot_id == a.slot_id
                    })
            })
        } else {
            let tid = t.to_string();
            legs.iter_mut()
                .find(|(_, l)| l.role == "reviewer" && l.task_id == tid)
        };
        let Some((_, l)) = leg else { continue };
        if l.started_at_ms == 0 || *at < l.started_at_ms {
            l.started_at_ms = *at;
        }
        l.ended_at_ms = l.ended_at_ms.max(*at);
        l.attempts.push(a.clone());
    }
    for (_, l) in &mut legs {
        for a in &l.attempts {
            l.input_tokens += a.input_tokens.unwrap_or(0);
            l.cached_input_tokens += a.cached_input_tokens.unwrap_or(0);
            l.cache_write_tokens += a.cache_write_tokens.unwrap_or(0);
            l.output_tokens += a.output_tokens.unwrap_or(0);
            l.latency_ms += a.latency_ms.unwrap_or(0);
            match (a.usage.as_str(), a.cost_minor) {
                ("REPORTED" | "RECONCILED", Some(c)) => l.cost_minor += c,
                ("UNKNOWN", _) if a.held_minor > 0 => l.held_minor += a.held_minor,
                _ => l.unpriced_attempts += 1,
            }
            push_unique(&mut rec.versions.priced_under, a.priced_under.clone());
        }
        l.retries = u32::try_from(l.attempts.iter().filter(|a| a.attempt > 1).count()).unwrap_or(0);
    }
    // Reviewer tool time, per review task.
    {
        let mut per_task: HashMap<String, (u32, u64)> = HashMap::new();
        let mut started: HashMap<[u8; 16], i64> = HashMap::new();
        for e in &evs {
            let Some(t) = e.task.filter(|t| *t != task_id) else {
                continue;
            };
            match e.ty {
                "ToolCallProposed" => {
                    started.insert(e.aggregate_id, e.at);
                }
                "ToolCallSucceeded" | "ToolCallFailed" | "ToolCallCancelled" => {
                    if let Some(at) = started.remove(&e.aggregate_id) {
                        let x = per_task.entry(t.to_string()).or_default();
                        x.0 += 1;
                        x.1 += u64::try_from(e.at - at).unwrap_or(0);
                    }
                }
                _ => {}
            }
        }
        for (_, l) in legs.iter_mut().filter(|(_, l)| l.role == "reviewer") {
            if let Some((n, ms)) = per_task.get(&l.task_id) {
                l.tool_calls = *n;
                l.tool_ms = *ms;
            }
        }
    }

    // -- Leg outcomes.
    let solver_idx: Vec<usize> = legs
        .iter()
        .enumerate()
        .filter(|(_, (_, l))| l.role != "reviewer")
        .map(|(i, _)| i)
        .collect();
    // A solver leg's outcome is what came after it: an escalation means
    // the gate rejected it, a revision means the reviewer returned it, a
    // new run otherwise means a person returned it; the last one's is the
    // request's.
    for (pos, &i) in solver_idx.iter().enumerate() {
        let outcome = {
            let next = solver_idx.get(pos + 1).map(|&j| legs[j].1.trigger.as_str());
            if next == Some("QUALITY_REJECTED") {
                "REJECTED"
            } else if next == Some("LEG_FAILED") {
                // The provider failed it outright (REQ-EV-0030).
                "FAILED"
            } else if next == Some("REVISION") {
                "REVISED"
            } else if next.is_some() {
                "SUPERSEDED"
            } else {
                match rec.request.final_outcome.as_str() {
                    "pass" => "SUCCEEDED",
                    "cancelled" => "CANCELLED",
                    "open" => "OPEN",
                    "partial" => "UNVERIFIED",
                    _ => "FAILED",
                }
            }
        };
        legs[i].1.outcome = outcome.to_owned();
    }
    for (_, l) in legs.iter_mut().filter(|(_, l)| l.role == "reviewer") {
        l.outcome = reviewer_results
            .iter()
            .rev()
            .find(|(_, r)| s(&r["review_task_id"]) == l.task_id)
            .map(|(_, r)| s(&r["verdict"]))
            .unwrap_or_else(|| {
                let ended = TaskId::parse(&l.task_id)
                    .ok()
                    .and_then(|id| store.task(&id).ok().flatten())
                    .is_some_and(|rt| {
                        matches!(
                            rt.state,
                            TaskState::Completed | TaskState::Cancelled | TaskState::Failed
                        )
                        // REQ-PX-133: once the request is over, a reviewer
                        // that is not running is over too. A Core that died
                        // under it leaves it suspended, with nothing to end it.
                        || (rec.request.terminal
                            && !store
                                .runs_for_task(&rt.task_id)
                                .unwrap_or_default()
                                .iter()
                                .any(|r| matches!(r.state, RunState::Pending | RunState::Running)))
                    });
                if ended { "NO_REPORT" } else { "OPEN" }.to_owned()
            });
    }
    let decided = |o: &str| -> Option<bool> {
        match o {
            "SUCCEEDED" => Some(true),
            "OPEN" | "CANCELLED" => None,
            _ => Some(false),
        }
    };
    if let Some(&first) = solver_idx.first() {
        rec.legs.initial_leg = legs[first].1.binding.clone();
        rec.legs.initial_leg_success = decided(&legs[first].1.outcome);
    }
    for (_, c) in &continuations {
        let to = legs.iter().find(|(_, l)| {
            l.role != "reviewer"
                && l.segments
                    .iter()
                    .any(|x| x.plan_id == s(&c["plan_id"]) && x.slot_id == s(&c["slot_id"]))
        });
        let from_binding = plans
            .iter()
            .find(|((_, pid), _)| *pid == s(&c["from_plan_id"]))
            .and_then(|(_, p)| p.slots.iter().find(|x| x.slot_id == s(&c["from_slot_id"])))
            .map(|x| format!("{}/{}", x.endpoint, x.model))
            .unwrap_or_default();
        rec.legs.escalations.push(EscalationOutcome {
            plan_id: s(&c["plan_id"]),
            from_slot: s(&c["from_slot_id"]),
            to_slot: s(&c["slot_id"]),
            from_binding,
            to_binding: format!("{}/{}", s(&c["endpoint"]), s(&c["model"])),
            cause: s(&c["cause"]),
            gate_ref: s(&c["gate_ref"]),
            success: to.and_then(|(_, l)| decided(&l.outcome)),
        });
    }
    for (_, _, l) in &review_legs {
        let t = s(&l["review_task_id"]);
        let r = reviewer_results
            .iter()
            .rev()
            .find(|(_, r)| s(&r["review_task_id"]) == t)
            .map(|(_, r)| r);
        rec.legs.reviews.push(ReviewOutcome {
            slot_id: s(&l["slot_id"]),
            binding: format!("{}/{}", s(&l["endpoint"]), s(&l["model"])),
            review_task_id: t,
            candidate_revision: u(&l["candidate_revision"]),
            verdict: r.map(|r| s(&r["verdict"])),
            validated_findings: r.map_or(0, |r| u(&r["validated_findings"]) as u32),
            unsupported_findings: r.map_or(0, |r| u(&r["unsupported_findings"]) as u32),
            highest_severity: r.map(|r| s(&r["highest_severity"])).unwrap_or_default(),
            genuine_defect_found: r.map(|r| u(&r["validated_findings"]) > 0),
        });
    }
    for (o, v) in &revisions {
        let next = reviewer_results
            .iter()
            .find(|(ro, _)| ro > o)
            .map(|(_, r)| s(&r["verdict"]));
        rec.legs.revisions.push(RevisionOutcome {
            revision: u(&v["revision"]) as u32,
            max_revisions: u(&v["max_revisions"]) as u32,
            binding: format!("{}/{}", s(&v["endpoint"]), s(&v["model"])),
            success: match next.as_deref() {
                Some("PASS") => Some(true),
                Some(_) => Some(false),
                None if rec.request.final_outcome == "fail" => Some(false),
                None => None,
            },
        });
    }

    // -- Gate observations and their later corrections.
    for (o, g) in &gates {
        let rev = u(&g["candidate_revision"]);
        let verdict = s(&g["verdict"]);
        let later_return = decisions_by_person.iter().find(|(d, _, x)| {
            d > o && u(&x["candidate_revision"]) == rev && x["decision"] == "RETURN"
        });
        let later_pass = completions.iter().find(|(c, x)| {
            c > o
                && s(&x["candidate_revision"]).parse::<u64>().ok() == Some(rev)
                && x["status"] == "PASSED"
        });
        let (correction, source) = match verdict.as_str() {
            "ACCEPT" => later_return.map_or(("NONE_OBSERVED", None), |(d, ..)| {
                ("ACCEPTED_LATER_SHOWN_WRONG", Some(format!("event:{d}")))
            }),
            "REJECT" => later_pass.map_or(("NONE_OBSERVED", None), |(c, _)| {
                ("REJECTED_LATER_SHOWN_VALID", Some(format!("event:{c}")))
            }),
            _ => ("NONE_OBSERVED", None),
        };
        push_unique(&mut rec.versions.gate, s(&g["gate_version"]));
        rec.gates.push(GateObservation {
            gate_ref: s(&g["gate_ref"]),
            gate_version: s(&g["gate_version"]),
            candidate_revision: rev,
            verdict,
            trigger: s(&g["trigger"]),
            required_assurance: s(&g["required_assurance"]),
            independent_review_required: g["independent_review_required"]
                .as_bool()
                .unwrap_or(false),
            human_required: g["human_required"].as_bool().unwrap_or(false),
            reject_reasons: g["reject_reasons"]
                .as_array()
                .map(|a| a.iter().map(s).collect())
                .unwrap_or_default(),
            realized_risk_ref: s(&g["realized_risk_ref"]),
            correction: correction.to_owned(),
            correction_source: source,
        });
    }

    // -- Cost, reservations.
    for (i, (_, l)) in legs.iter_mut().enumerate() {
        l.ordinal = i as u32 + 1;
    }
    rec.executed_path = legs.into_iter().map(|(_, l)| l).collect();
    rec.path_label = crate::routing::path_label(
        &rec.executed_path
            .iter()
            .map(|l| (l.role.clone(), l.trigger.clone(), l.binding.clone()))
            .collect::<Vec<_>>(),
    );
    for l in &rec.executed_path {
        rec.cost.inference_minor += l.cost_minor;
        rec.cost.held_unknown_minor += l.held_minor;
        rec.cost.unpriced_attempts += l.unpriced_attempts;
        rec.cost.input_tokens += l.input_tokens;
        rec.cost.cached_input_tokens += l.cached_input_tokens;
        rec.cost.cache_write_tokens += l.cache_write_tokens;
        rec.cost.output_tokens += l.output_tokens;
        if l.role == "reviewer" {
            rec.cost.reviewer_minor += l.cost_minor;
        } else {
            rec.cost.solver_minor += l.cost_minor;
        }
    }
    rec.cost.total_minor = rec.cost.inference_minor + rec.cost.held_unknown_minor;
    rec.cost.complete = rec.cost.held_unknown_minor == 0 && rec.cost.unpriced_attempts == 0;
    rec.cost.verification.basis = "LOCAL_PROCESS_UNPRICED".into();
    if last_at >= first_at && first_at != i64::MAX {
        // A run that ends now ends now, though it was suspended before.
        let end = pending
            .and_then(|p| p.at)
            .map(|at| at.0)
            .or(run_end_at.filter(|_| open_runs.is_empty()))
            .unwrap_or(last_at);
        rec.cost.wall_clock_ms = u64::try_from(end - first_at).unwrap_or(0);
    }
    rec.reservations.activated_minor = activations
        .iter()
        .filter(|(_, r, ..)| run_first.get(r).is_some_and(|(_, t)| *t == task_id))
        .map(|(.., m)| *m)
        .sum::<u64>()
        + review_legs
            .iter()
            .map(|(_, _, l)| u(&l["reserved_minor"]))
            .sum::<u64>();
    rec.reservations.settled_minor = rec.cost.inference_minor;
    rec.reservations.held_minor = rec.cost.held_unknown_minor;
    rec.reservations.released_minor = (rec.request.final_outcome != "open").then(|| {
        rec.reservations
            .activated_minor
            .saturating_sub(rec.reservations.settled_minor + rec.reservations.held_minor)
    });

    // -- Counterfactual: labelled, never a saving.
    let first_decision = rec.decisions.iter().find(|d| d.recorded);
    rec.counterfactual.observed_label = "NOT_EXECUTED".into();
    rec.counterfactual.label = match first_decision {
        None => "NO_CANDIDATES".into(),
        Some(d) => {
            let frontier = d
                .candidates
                .iter()
                .filter(|c| c.hard_eligible && c.bindings.len() == 1)
                .max_by_key(|c| (c.quality_mean_bp, c.expected_cost_minor));
            match frontier {
                Some(f) if f.plan_id != d.plan_id => {
                    rec.counterfactual.direct_frontier_minor = Some(f.expected_cost_minor);
                    rec.counterfactual.direct_frontier_binding = f.bindings.first().cloned();
                    "ESTIMATED".into()
                }
                Some(_) => "CHOSEN_WAS_FRONTIER".into(),
                None => "NO_CANDIDATES".into(),
            }
        }
    };
    // Replays of alternatives (EPR-011): observed only from the replay's own
    // recorded outcome, never inferred.
    for e in all.iter().filter(mine).filter(|e| {
        e.envelope.task_id == Some(task_id)
            && e.envelope.event_type == "CounterfactualReplayStarted"
    }) {
        let Ok(p) = store.payload(&e.envelope) else {
            continue;
        };
        let strings = |v: &Value| -> Vec<String> {
            v.as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect()
        };
        let mut obs = ReplayObservation {
            replay_id: s(&p["replay_id"]),
            replay_task_id: s(&p["replay_task_id"]),
            plan_id: s(&p["plan_id"]),
            bindings: strings(&p["bindings"]),
            snapshot_commit: s(&p["snapshot_commit"]),
            registry_generation: s(&p["registry_generation"]),
            stats_version: s(&p["stats_version"]),
            capability_ceiling: s(&p["capability_ceiling"]),
            sanitized: strings(&p["sanitized"]),
            status: "RUNNING".into(),
            ..ReplayObservation::default()
        };
        if let Ok(replay) = serde_json::from_value::<TaskId>(p["replay_task_id"].clone())
            && let Some((_, json)) = latest_recorded(store, replay)
            && let Ok(r) = serde_json::from_str::<Value>(&json)
        {
            let outcome = s(&r["request"]["final_outcome"]);
            // A replay that ended owing a review it cannot have is over:
            // nobody reviews a scratch copy. It is observed as it stands,
            // open and not verified.
            let over = outcome != "open" || r["request"]["review_unmet"] == true;
            if !outcome.is_empty() && over {
                obs.status = "OBSERVED".into();
                obs.final_outcome = Some(outcome);
                obs.verified_success = r["request"]["verified_success"].as_bool();
                obs.total_minor = r["cost"]["total_minor"].as_u64();
            }
        }
        rec.counterfactual.replays.push(obs);
    }
    if let Some(o) = rec
        .counterfactual
        .replays
        .iter()
        .find(|o| o.status == "OBSERVED")
    {
        rec.counterfactual.observed_minor = o.total_minor;
        rec.counterfactual.observed_label = "OBSERVED".into();
    } else if !rec.counterfactual.replays.is_empty() {
        rec.counterfactual.observed_label = "RUNNING".into();
    }
    rec.reward.reward_version = "none".into();

    // -- What could not be observed.
    let mut missing = Vec::new();
    if rec.signals.explicit.is_empty() {
        missing.push("explicit_feedback".to_owned());
    }
    if rec.signals.tests_passed.is_none() {
        missing.push("tests_passed".to_owned());
    }
    if rec.signals.build_passed.is_none() {
        missing.push("build_passed".to_owned());
    }
    if rec.signals.merge.is_none() {
        missing.push("merge_signal".to_owned());
    }
    missing.push("keep_signal: no keep window is configured".to_owned());
    missing.push("composite_reward: no reward version is active".to_owned());
    if rec.cost.unpriced_attempts > 0 {
        missing.push(format!(
            "price: {} attempt(s) have no price and no reservation to hold",
            rec.cost.unpriced_attempts
        ));
    }
    if rec.decisions.iter().any(|d| !d.recorded) {
        missing.push("routing_decision: a plan was admitted without a decision record".to_owned());
    }
    for u in &rec.signals.unavailable {
        missing.push(format!("unavailable: {u}"));
    }
    rec.missing_signals = missing;
    rollup_children(store, tenant, task_id, &mut rec, 0);
    Some(rec)
}

/// Deepest chain of delegation the rollup follows.
const ROLLUP_DEPTH: u32 = 6;

/// REQ-PX-139: add what the request's subagents cost to its record. A child
/// is read through the same `derive` that yields its own record, so the
/// parent's number is the sum of numbers that already exist, never a second
/// computation; a child's own children are inside its subtree and counted
/// once.
fn rollup_children(
    store: &EventStore,
    tenant: TenantId,
    task_id: TaskId,
    rec: &mut OutcomeRecord,
    depth: u32,
) {
    rec.cost.children.clear();
    rec.cost.children_minor = 0;
    let own_complete = rec.cost.complete;
    let mut all_complete = own_complete;
    if depth < ROLLUP_DEPTH
        && let Ok(Some(task)) = store.task(&task_id)
    {
        let mut seen: HashSet<TaskId> = HashSet::new();
        for n in store
            .agent_nodes(&task_id)
            .unwrap_or_default()
            .into_iter()
            .filter(|n| n.kind == "SUBAGENT")
        {
            let Some(child) = n
                .child_task_id
                .or_else(|| crate::spawn::latest_admission(store, &task, n.agent_id).map(|a| a.0))
            else {
                continue;
            };
            if child == task_id || !seen.insert(child) {
                continue;
            }
            let Some(mut c) = derive(store, tenant, child, None) else {
                continue;
            };
            if depth + 1 >= ROLLUP_DEPTH {
                c.cost.children.clear();
            }
            all_complete &= c.cost.subtree_complete;
            rec.cost.children_minor += c.cost.subtree_minor;
            rec.cost.children.push(ChildCost {
                task_id: child.to_string(),
                agent_id: n.agent_id.to_string(),
                total_minor: c.cost.total_minor,
                subtree_minor: c.cost.subtree_minor,
                held_unknown_minor: c.cost.held_unknown_minor,
                input_tokens: c.cost.input_tokens,
                cached_input_tokens: c.cost.cached_input_tokens,
                output_tokens: c.cost.output_tokens,
                complete: c.cost.subtree_complete,
            });
        }
    }
    rec.cost.subtree_minor = rec.cost.total_minor + rec.cost.children_minor;
    rec.cost.subtree_complete = all_complete;
}

/// The slot in force on a run at an offset: its latest activation before
/// it, else the direct slot.
fn slot_in_force(
    activations: &[(u64, RunId, String, String, u64)],
    run: RunId,
    offset: u64,
) -> (String, String) {
    activations
        .iter()
        .rfind(|(o, r, ..)| *r == run && *o < offset)
        .map_or_else(
            || {
                (
                    modbit_domain::routing::direct_plan_id(run),
                    modbit_domain::routing::DIRECT_SLOT.to_owned(),
                )
            },
            |(_, _, p, s, _)| (p.clone(), s.clone()),
        )
}

fn trigger_name(t: &modbit_domain::routing::Trigger) -> String {
    serde_json::to_value(t)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("{t:?}"))
}

// ---- Recording ----

/// The record as a `RequestOutcomeRecorded` event, with the record stored
/// as an object. `None` for a review task (its reviewer leg is part of the
/// request it reviews) and for a task the log cannot read.
pub(crate) fn record_event(
    store: &EventStore,
    tenant: TenantId,
    task_id: TaskId,
    trigger: &str,
    pending: Option<&Pending>,
    actor: &Actor,
) -> Option<NewEvent> {
    let task = store.task(&task_id).ok()??;
    if crate::critique::is_review(&task) {
        return None;
    }
    let rec = derive(store, tenant, task_id, pending)?;
    let bytes = serde_json::to_vec(&rec).ok()?;
    let record_ref = store.objects().put(&bytes).ok()?;
    Some(typed(
        "RequestOutcomeRecorded",
        &TaskEvent::RequestOutcomeRecorded {
            record_ref,
            accounting_version: ACCOUNTING_VERSION.to_owned(),
            trigger: trigger.to_owned(),
            final_outcome: rec.request.final_outcome.clone(),
            verified_success: rec.request.verified_success,
            first_pass_success: rec.request.first_pass_success,
            initial_leg_success: rec.legs.initial_leg_success,
            total_minor: rec.cost.total_minor,
            unknown_minor: rec.cost.held_unknown_minor,
            currency: rec.cost.currency.clone(),
            scale: rec.cost.scale,
            missing_signals: rec.missing_signals.clone(),
        },
        actor.clone(),
    ))
}

/// Append a fresh record for a request on its own (a review concluded).
pub(crate) async fn append_record(core: &Core, task_id: TaskId, trigger: &str, actor: &Actor) {
    let mut store = core.store.lock().await;
    let Ok(Some(task)) = store.task(&task_id) else {
        return;
    };
    let Some(ev) = record_event(&store, core.tenant_id, task_id, trigger, None, actor) else {
        return;
    };
    let _ = append(
        &mut store,
        core,
        Lineage::task(core.tenant_id, task.session_id, task_id),
        AggregateType::Task,
        *task_id.as_bytes(),
        vec![ev],
    );
}

// ---- Surface ----

/// The latest durable record of a request: its object ref and content.
fn latest_recorded(store: &EventStore, task_id: TaskId) -> Option<(String, String)> {
    let events = store
        .read_aggregate(task_id.as_bytes(), 0, usize::MAX)
        .ok()?;
    let e = events
        .iter()
        .rev()
        .find(|e| e.envelope.event_type == "RequestOutcomeRecorded")?;
    let p = store.payload(&e.envelope).ok()?;
    let r = s(&p["record_ref"]);
    let json = store
        .objects()
        .get(&r)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default();
    Some((r, json))
}

/// `GetRequestOutcome`.
pub(crate) async fn view(core: &Core, task_id: TaskId) -> wire::RequestOutcomeView {
    let store = core.store.lock().await;
    let Some(rec) = derive(&store, core.tenant_id, task_id, None) else {
        return wire::RequestOutcomeView::default();
    };
    let (recorded_ref, recorded_json) = latest_recorded(&store, task_id).unwrap_or_default();
    wire::RequestOutcomeView {
        found: true,
        accounting_version: rec.accounting_version.clone(),
        record_json: serde_json::to_string(&rec).unwrap_or_default(),
        recorded_ref,
        recorded_json,
        final_outcome: rec.request.final_outcome.clone(),
        verified_success: rec.request.verified_success,
        first_pass_success: rec.request.first_pass_success,
        initial_leg_success: rec
            .legs
            .initial_leg_success
            .map(|b| b.to_string())
            .unwrap_or_default(),
        total_minor: rec.cost.total_minor,
        unknown_minor: rec.cost.held_unknown_minor,
        currency: rec.cost.currency.clone(),
        scale: u32::from(rec.cost.scale),
        missing_signals: rec.missing_signals.clone(),
        path_label: rec.path_label.clone(),
    }
}

/// `ReconcileUsage`: a late invoice for an attempt of unknown usage.
pub(crate) async fn reconcile(
    core: &Core,
    p: &wire::ReconcileUsage,
    task_id: TaskId,
    run_id: RunId,
    actor: &Actor,
) -> Result<wire::UsageReconciliationView, (String, String)> {
    let mut store = core.store.lock().await;
    let task = store
        .task(&task_id)
        .ok()
        .flatten()
        .ok_or_else(|| ("UNKNOWN_TASK".to_owned(), task_id.to_string()))?;
    if crate::critique::is_review(&task) {
        return Err((
            "REVIEW_TASK".into(),
            "a review task's usage is accounted on the request it reviews; reconcile against that request".into(),
        ));
    }
    if p.cached_input_tokens.saturating_add(p.cache_write_tokens) > p.input_tokens {
        return Err((
            "BAD_PAYLOAD".into(),
            "cached and cache-written input are subsets of the total input".into(),
        ));
    }
    // The attempt, on this tenant's log for this request's run (or a
    // review task's run of this request).
    let events = store
        .read_session(&task.session_id, 0, usize::MAX)
        .unwrap_or_default();
    let mut attempt: Option<Value> = None;
    let mut already: Option<Value> = None;
    for e in events
        .iter()
        .filter(|e| e.envelope.tenant_id == core.tenant_id)
    {
        match e.envelope.event_type.as_str() {
            "RoutingAttemptRecorded" if e.envelope.run_id == Some(run_id) => {
                let Ok(x) = store.payload(&e.envelope) else {
                    continue;
                };
                if s(&x["plan_id"]) == p.plan_id
                    && s(&x["slot_id"]) == p.slot_id
                    && x["attempt"].as_u64() == Some(u64::from(p.attempt))
                    && attempt.is_none()
                {
                    attempt = Some(x);
                }
            }
            "UsageReconciled" if e.envelope.task_id == Some(task_id) => {
                let Ok(x) = store.payload(&e.envelope) else {
                    continue;
                };
                if serde_json::from_value::<RunId>(x["run_id"].clone()).ok() == Some(run_id)
                    && s(&x["plan_id"]) == p.plan_id
                    && s(&x["slot_id"]) == p.slot_id
                    && x["attempt"].as_u64() == Some(u64::from(p.attempt))
                    && already.is_none()
                {
                    already = Some(x);
                }
            }
            _ => {}
        }
    }
    let run_task = store
        .runs_for_task(&task_id)
        .unwrap_or_default()
        .iter()
        .any(|r| r.run_id == run_id);
    let Some(attempt) = attempt.filter(|_| run_task) else {
        return Err((
            "NO_SUCH_ATTEMPT".into(),
            format!(
                "no attempt {}/{}#{} on run {run_id} of this request",
                p.plan_id, p.slot_id, p.attempt
            ),
        ));
    };
    if let Some(prior) = &already {
        // Delivered before: charged once, and not again.
        return Ok(wire::UsageReconciliationView {
            reconciled: false,
            duplicate: true,
            cost_minor: prior["cost_minor"].as_u64().unwrap_or(0),
            priced: prior["cost_minor"].as_u64().is_some(),
            priced_under: s(&prior["priced_under"]),
            record_ref: String::new(),
        });
    }
    if attempt["usage_known"].as_bool() == Some(true) {
        return Err((
            "ALREADY_KNOWN".into(),
            "the provider reported this attempt's usage when it ended; a second figure would charge it twice".into(),
        ));
    }
    let recorded_id = attempt["provider_request_id"].as_str().unwrap_or_default();
    if !p.provider_request_id.is_empty()
        && !recorded_id.is_empty()
        && recorded_id != p.provider_request_id
    {
        return Err((
            "REQUEST_ID_MISMATCH".into(),
            format!(
                "the invoice names provider request {} and the attempt recorded {recorded_id}",
                p.provider_request_id
            ),
        ));
    }
    // Priced at the binding of the slot the attempt ran in.
    let binding = store
        .routing_plans(&run_id)
        .unwrap_or_default()
        .into_iter()
        .find(|row| row.plan_id == p.plan_id)
        .and_then(|row| {
            row.slots
                .iter()
                .find(|x| x.slot_id == p.slot_id)
                .map(|x| (x.endpoint.clone(), x.model.clone()))
        });
    let usage = modbit_providers::Usage {
        input_tokens: p.input_tokens,
        output_tokens: p.output_tokens,
        cached_input_tokens: p.cached_input_tokens,
        cache_write_input_tokens: p.cache_write_tokens,
    };
    let priced = binding.and_then(|(ep, m)| {
        price(
            crate::model_registry::priced_by(core, &ep, &m).as_ref(),
            &ep,
            &m,
            &usage,
        )
    });
    let invoice_ref = store
        .objects()
        .put(p.invoice_json.as_bytes())
        .map_err(|e| ("STORE".to_owned(), e.to_string()))?;
    let reconciled = typed(
        "UsageReconciled",
        &TaskEvent::UsageReconciled {
            run_id,
            plan_id: p.plan_id.clone(),
            slot_id: p.slot_id.clone(),
            attempt: p.attempt,
            provider_request_id: (!recorded_id.is_empty())
                .then(|| recorded_id.to_owned())
                .or_else(|| {
                    (!p.provider_request_id.is_empty()).then(|| p.provider_request_id.clone())
                }),
            input_tokens: p.input_tokens,
            cached_input_tokens: p.cached_input_tokens,
            cache_write_tokens: p.cache_write_tokens,
            output_tokens: p.output_tokens,
            cost_minor: priced.as_ref().map(|x| x.minor),
            priced_under: priced
                .as_ref()
                .map(|x| x.registry_generation.clone())
                .unwrap_or_default(),
            source: p.source.clone(),
            invoice_ref,
        },
        actor.clone(),
    );
    let lt = Lineage::task(core.tenant_id, task.session_id, task_id);
    append(
        &mut store,
        core,
        lt,
        AggregateType::Task,
        *task_id.as_bytes(),
        vec![reconciled],
    )
    .map_err(|e| ("STORE".to_owned(), e))?;
    let record = record_event(
        &store,
        core.tenant_id,
        task_id,
        "USAGE_RECONCILED",
        None,
        actor,
    );
    let mut record_ref = String::new();
    if let Some(ev) = record {
        record_ref = s(&ev.payload["record_ref"]);
        let _ = append(
            &mut store,
            core,
            lt,
            AggregateType::Task,
            *task_id.as_bytes(),
            vec![ev],
        );
    }
    Ok(wire::UsageReconciliationView {
        reconciled: true,
        duplicate: false,
        cost_minor: priced.as_ref().map_or(0, |x| x.minor),
        priced: priced.is_some(),
        priced_under: priced.map(|x| x.registry_generation).unwrap_or_default(),
        record_ref,
    })
}

#[cfg(test)]
mod tests {
    //! The parts of REQ-EPR-010 / EPR-FI-010 a Core run cannot stage: the
    //! pricing arithmetic, a replayed attempt record, another tenant's
    //! envelopes in the session, and a payload retention removed. Each runs
    //! on the real SQLite store and object directory.
    use super::*;
    use modbit_domain::routing::{
        Budget, Money, Provenance, ROUTING_SCHEMA_VERSION, Slot, Trigger,
    };
    use modbit_domain::run::{OwnerLocation, RunEvent};
    use modbit_domain::{SessionId, Timestamp};
    use modbit_event_store::AppendRequest;

    fn ev<E: Serialize>(t: &str, e: &E, actor: Actor) -> NewEvent {
        let mut n = NewEvent::new(t, serde_json::to_value(e).unwrap(), actor);
        n.occurred_at = Some(Timestamp::now());
        n
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        root: std::path::PathBuf,
        store: EventStore,
        tenant: TenantId,
        session: SessionId,
        task: TaskId,
        run: RunId,
    }

    impl Fixture {
        fn append(
            &mut self,
            tenant: TenantId,
            aggregate_type: AggregateType,
            run: bool,
            events: Vec<NewEvent>,
        ) -> Result<Vec<StoredEvent>, modbit_event_store::Error> {
            let aggregate_id = match aggregate_type {
                AggregateType::Session => *self.session.as_bytes(),
                AggregateType::Task => *self.task.as_bytes(),
                _ => *self.run.as_bytes(),
            };
            self.store.append(AppendRequest {
                tenant_id: tenant,
                session_id: self.session,
                task_id: (aggregate_type != AggregateType::Session).then_some(self.task),
                run_id: run.then_some(self.run),
                turn_id: None,
                step_id: None,
                aggregate_type,
                aggregate_id,
                expected_sequence: None,
                events,
            })
        }

        fn attempt(&mut self, tenant: TenantId, n: u32, cost: u64) {
            let e = ev(
                "RoutingAttemptRecorded",
                &RunEvent::RoutingAttemptRecorded {
                    plan_id: "plan-acct".into(),
                    slot_id: "initial".into(),
                    attempt: n,
                    outcome: "SUCCEEDED".into(),
                    usage_known: true,
                    input_tokens: Some(1_000),
                    output_tokens: Some(100),
                    provider_request_id: Some(format!("req-{n}")),
                    cached_input_tokens: Some(0),
                    cache_write_tokens: Some(0),
                    latency_ms: Some(10),
                    cost_minor: Some(cost),
                    priced_under: "registry-1".into(),
                },
                Actor::Core("test".into()),
            );
            self.append(tenant, AggregateType::Run, true, vec![e])
                .unwrap();
        }

        fn derive(&self) -> OutcomeRecord {
            derive(&self.store, self.tenant, self.task, None).unwrap()
        }
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let store = EventStore::open(&root).unwrap();
        let mut f = Fixture {
            _dir: dir,
            root,
            store,
            tenant: TenantId::from_bytes([0xA1; 16]),
            session: SessionId::new(),
            task: TaskId::new(),
            run: RunId::new(),
        };
        let (tenant, session, task, run) = (f.tenant, f.session, f.task, f.run);
        let core = Actor::Core("test".into());
        f.append(
            tenant,
            AggregateType::Session,
            false,
            vec![ev(
                "SessionCreated",
                &modbit_domain::session::SessionEvent::SessionCreated {
                    tenant_id: tenant,
                    user_id: modbit_domain::UserId::new(),
                    space_id: modbit_domain::SpaceId::new(),
                },
                core.clone(),
            )],
        )
        .unwrap();
        f.append(
            tenant,
            AggregateType::Task,
            false,
            vec![ev(
                "TaskCreated",
                &TaskEvent::TaskCreated {
                    session_id: session,
                    goal_text: "account for it".into(),
                    workspace_id: modbit_domain::WorkspaceId::new(),
                    workspace_root: None,
                    base_revision: None,
                    execution_profile: "local_trusted".into(),
                    policy_profile_id: None,
                    origin: modbit_domain::task::TaskOrigin::Desktop,
                },
                core.clone(),
            )],
        )
        .unwrap();
        let usd = |m: u64| Money {
            minor_units: m,
            currency: "USD".into(),
            scale: 2,
        };
        let plan = ConditionalExecutionPlan {
            schema_version: ROUTING_SCHEMA_VERSION,
            plan_id: "plan-acct".into(),
            tenant_id: tenant,
            session_id: session,
            task_id: task,
            run_id: run,
            routing_epoch: 0,
            lease_generation: 1,
            created_at_ms: 1_700_000_000_000,
            provenance: Provenance {
                policy_version: "policy-1".into(),
                registry_generation: "registry-1".into(),
                profiler_version: "profiler-1".into(),
                statistics_version: "stats-1".into(),
                compiler_version: "compiler-1".into(),
                gate_version: "gate-1".into(),
                risk_version: "risk-1".into(),
                legacy_decode: None,
                skill_set: String::new(),
            },
            input_digest: "b".repeat(64),
            slots: vec![Slot {
                slot_id: "initial".into(),
                predecessor: None,
                trigger: Trigger::Initial,
                max_activations: 1,
                endpoint: "openai".into(),
                model: "gpt-5-mini".into(),
                role: "solver".into(),
                budget: Budget {
                    timeout_ms: 120_000,
                    max_output_tokens: 4096,
                    max_retries: 1,
                    reserved: usd(200),
                },
            }],
            max_total_attempts: 4,
            max_revisions: 0,
            verification_reserve: usd(50),
            total_budget: usd(1_000),
            content_digest: String::new(),
        }
        .sealed();
        f.append(
            tenant,
            AggregateType::Run,
            true,
            vec![
                ev(
                    "RunCreated",
                    &RunEvent::RunCreated {
                        task_id: task,
                        attempt: 1,
                        owner_location: OwnerLocation::Local,
                        kernel_lease_generation: 1,
                        harness_digest: String::new(),
                    },
                    core.clone(),
                ),
                ev(
                    "RoutingPlanCompiled",
                    &RunEvent::RoutingPlanCompiled {
                        plan_ref: modbit_domain::routing::plan_digest(&plan),
                        plan: Box::new(plan),
                    },
                    core.clone(),
                ),
                ev(
                    "SlotActivated",
                    &RunEvent::SlotActivated {
                        plan_id: "plan-acct".into(),
                        slot_id: "initial".into(),
                        activation: 1,
                        reserved_minor: 200,
                    },
                    core,
                ),
            ],
        )
        .unwrap();
        f
    }

    /// A task cancelled with no loop alive ends its open runs, and the
    /// record is the end of the newest one: the run whose span carries it.
    #[test]
    fn the_record_of_a_cancel_without_a_loop_names_the_newest_open_run() {
        let mut f = fixture();
        let core = Actor::Core("test".into());
        let first = std::mem::replace(&mut f.run, RunId::new());
        let created = RunEvent::RunCreated {
            task_id: f.task,
            attempt: 2,
            owner_location: OwnerLocation::Local,
            kernel_lease_generation: 1,
            harness_digest: String::new(),
        };
        let created = ev("RunCreated", &created, core.clone());
        f.append(f.tenant, AggregateType::Run, true, vec![created])
            .unwrap();
        let task = f.store.task(&f.task).unwrap().unwrap();
        let parts = crate::runtime::cancel_parts(&f.store, f.tenant, &task, &core);
        let run_of = |name: &str| -> Vec<Option<RunId>> {
            parts
                .iter()
                .filter(|p| p.events[0].event_type == name)
                .map(|p| p.run_id)
                .collect()
        };
        assert_eq!(run_of("RequestOutcomeRecorded"), [Some(f.run)]);
        assert_eq!(run_of("RunCancelled"), [Some(f.run), Some(first)]);
        assert_eq!(run_of("TaskCancelled"), [None]);
        // One end, one time (REQ-PX-220).
        let times: std::collections::HashSet<_> = parts
            .iter()
            .flat_map(|p| &p.events)
            .map(|e| e.occurred_at.map(|t| t.0))
            .collect();
        assert_eq!(times.len(), 1, "{times:?}");
        f.store.append_all(parts, None).unwrap();
        let (reference, _) = latest_recorded(&f.store, f.task).unwrap();
        let recorded: OutcomeRecord =
            serde_json::from_slice(&f.store.objects().get(&reference).unwrap()).unwrap();
        let derived = derive(&f.store, f.tenant, f.task, None).unwrap();
        assert_eq!(recorded.cost.wall_clock_ms, derived.cost.wall_clock_ms);
    }

    /// A parked run is cancelled later: the record written with the cancel
    /// states the time to the cancel, as any later derivation does, and not
    /// the time to the suspension.
    #[test]
    fn the_record_of_a_cancelled_suspended_run_ends_at_the_cancel() {
        let mut f = fixture();
        let core = Actor::Core("test".into());
        let (tenant, parked) = (f.tenant, Timestamp::now());
        let mut events = vec![
            ev("RunStarted", &RunEvent::RunStarted, core.clone()),
            ev("RunSuspended", &RunEvent::RunSuspended, core.clone()),
        ];
        for e in &mut events {
            e.occurred_at = Some(parked);
        }
        f.append(tenant, AggregateType::Run, true, events).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(60));
        let task = f.store.task(&f.task).unwrap().unwrap();
        let parts = crate::runtime::cancel_parts(&f.store, f.tenant, &task, &core);
        f.store.append_all(parts, None).unwrap();
        let (_, recorded) = latest_recorded(&f.store, f.task).unwrap();
        let recorded: OutcomeRecord = serde_json::from_str(&recorded).unwrap();
        let derived = f.derive();
        assert!(derived.cost.wall_clock_ms >= 60, "the premise");
        assert_eq!(recorded.cost.wall_clock_ms, derived.cost.wall_clock_ms);
    }

    /// Put `plan_id` in force on the current run and continue its first leg on
    /// its stronger slot, which made `attempts`: an outcome, and its price
    /// when the provider said what it used.
    fn escalate(f: &mut Fixture, plan_id: &str, attempts: &[(&str, Option<u64>)]) {
        let core = Actor::Core("test".into());
        let mut plan: ConditionalExecutionPlan = f
            .store
            .read_session(&f.session, 0, usize::MAX)
            .unwrap()
            .iter()
            .find(|e| e.envelope.event_type == "RoutingPlanCompiled")
            .map(|e| f.store.payload(&e.envelope).unwrap()["plan"].clone())
            .map(|p| serde_json::from_value(p).unwrap())
            .unwrap();
        plan.plan_id = plan_id.into();
        plan.run_id = f.run;
        plan.routing_epoch += 1;
        plan.slots.push(Slot {
            slot_id: "stronger".into(),
            predecessor: Some("initial".into()),
            trigger: Trigger::QualityRejected,
            model: "gpt-5".into(),
            ..plan.slots[0].clone()
        });
        let plan = plan.sealed();
        let active = |slot: &str| RunEvent::SlotActivated {
            plan_id: plan_id.into(),
            slot_id: slot.into(),
            activation: 1,
            reserved_minor: 200,
        };
        let mut events = vec![
            ev(
                "RoutingPlanCompiled",
                &RunEvent::RoutingPlanCompiled {
                    plan_ref: modbit_domain::routing::plan_digest(&plan),
                    plan: Box::new(plan),
                },
                core.clone(),
            ),
            ev("SlotActivated", &active("initial"), core.clone()),
            ev("SlotActivated", &active("stronger"), core.clone()),
            ev(
                "ContinuationActivated",
                &RunEvent::ContinuationActivated {
                    plan_id: plan_id.into(),
                    from_plan_id: plan_id.into(),
                    from_slot_id: "initial".into(),
                    slot_id: "stronger".into(),
                    activation: 1,
                    trigger: "QUALITY_REJECTED".into(),
                    cause: "NO_PROGRESS".into(),
                    endpoint: "openai".into(),
                    model: "gpt-5".into(),
                    gate_ref: String::new(),
                    candidate_revision: 1,
                    reject_reasons: vec![],
                    failed_leg_attempts: 1,
                    failed_leg_repair_attempts: 0,
                    spent_minor: 0,
                    reserved_minor: 200,
                    remaining_minor: 0,
                    currency: "USD".into(),
                    scale: 2,
                    note: String::new(),
                },
                core.clone(),
            ),
        ];
        for (n, (outcome, cost)) in (1..).zip(attempts) {
            let used = cost.map(|_| 1_000);
            let attempt = RunEvent::RoutingAttemptRecorded {
                plan_id: plan_id.into(),
                slot_id: "stronger".into(),
                attempt: n,
                outcome: (*outcome).into(),
                usage_known: cost.is_some(),
                input_tokens: used,
                output_tokens: used,
                provider_request_id: None,
                cached_input_tokens: None,
                cache_write_tokens: None,
                latency_ms: Some(10),
                cost_minor: *cost,
                priced_under: "registry-1".into(),
            };
            events.push(ev("RoutingAttemptRecorded", &attempt, core.clone()));
        }
        f.append(f.tenant, AggregateType::Run, true, events)
            .unwrap();
    }

    /// REQ-PX-133: a continuation cancelled with its request is over and
    /// nothing decided it. It is one sample with what it spent and no
    /// outcome; while the request is open it is none.
    #[test]
    fn a_cancelled_escalation_is_a_cost_and_no_outcome() {
        use modbit_bench_outcome_statistics::Spent;
        for (attempts, cost, spent) in [
            (
                &[("SUCCEEDED", Some(30)), ("SUCCEEDED", Some(40))][..],
                Some(70),
                (70, 0),
            ),
            // The call it was waiting for may have been billed.
            (
                &[("SUCCEEDED", Some(30)), ("CANCELLED", None)][..],
                None,
                (30, 200),
            ),
            // Cancelled before it asked anything: it cost nothing.
            (&[][..], Some(0), (0, 0)),
        ] {
            let mut f = fixture();
            escalate(&mut f, "cascade", attempts);
            let open = f.derive();
            assert_eq!(open.request.final_outcome, "open", "the premise");
            assert_eq!(crate::statistics::samples_from_record(&open, &|_| None), []);
            let task = f.store.task(&f.task).unwrap().unwrap();
            let core = Actor::Core("test".into());
            let parts = crate::runtime::cancel_parts(&f.store, f.tenant, &task, &core);
            f.store.append_all(parts, None).unwrap();
            let rec = f.derive();
            assert_eq!(rec.legs.escalations[0].success, None, "undecided, as ever");
            let samples = crate::statistics::samples_from_record(&rec, &|_| None);
            assert_eq!(samples.len(), 1, "{samples:?}");
            let (priced_minor, held_minor) = spent;
            assert_eq!(
                (samples[0].cost_minor, samples[0].undecided),
                (
                    cost,
                    Some(Spent {
                        priced_minor,
                        held_minor
                    })
                ),
                "{samples:?}"
            );
        }
    }

    /// REQ-PX-133: a reviewer is over when its request is and it runs no more.
    /// One that still runs is not, and one suspended under a request that is
    /// under way is not either: that review is still owed.
    #[test]
    fn a_reviewer_is_over_when_its_request_is_and_it_runs_no_more() {
        let mut f = fixture();
        let (tenant, request) = (f.tenant, f.task);
        let core = Actor::Core("test".into());
        let review = TaskId::new();
        let leg = RunEvent::ReviewLegActivated {
            plan_id: "plan-acct".into(),
            slot_id: "reviewer".into(),
            activation: 1,
            endpoint: "openai".into(),
            model: "gpt-5".into(),
            candidate_revision: 1,
            gate_ref: String::new(),
            env_id: "env-1".into(),
            review_task_id: review,
            brief_ref: String::new(),
            reserved_minor: 10,
        };
        let leg = ev("ReviewLegActivated", &leg, core.clone());
        f.append(tenant, AggregateType::Run, true, vec![leg])
            .unwrap();
        let created = [
            TaskEvent::TaskCreated {
                session_id: f.session,
                goal_text: "review it".into(),
                workspace_id: modbit_domain::WorkspaceId::new(),
                workspace_root: None,
                base_revision: None,
                execution_profile: "review_isolated".into(),
                policy_profile_id: None,
                origin: modbit_domain::task::TaskOrigin::Review,
            },
            TaskEvent::TaskQueued,
            TaskEvent::TaskStarted,
        ]
        .map(|e| ev(e.event_type(), &e, core.clone()));
        (f.task, f.run) = (review, RunId::new());
        f.append(tenant, AggregateType::Task, false, created.into())
            .unwrap();
        let started = [
            RunEvent::RunCreated {
                task_id: review,
                attempt: 1,
                owner_location: OwnerLocation::Local,
                kernel_lease_generation: 1,
                harness_digest: String::new(),
            },
            RunEvent::RunStarted,
        ]
        .map(|e| ev(e.event_type(), &e, core.clone()));
        f.append(tenant, AggregateType::Run, true, started.into())
            .unwrap();
        let outcome = |f: &Fixture, task_state: &'static str| {
            let p = Pending {
                task_state,
                stop: String::new(),
                review_pending: false,
                at: None,
            };
            let rec = derive(&f.store, f.tenant, request, Some(&p)).unwrap();
            let leg = rec.executed_path.iter().find(|l| l.role == "reviewer");
            leg.unwrap().outcome.clone()
        };
        for over in ["ReadyForReview", "Cancelled", "Completed", "Failed"] {
            assert_eq!(outcome(&f, over), "OPEN", "it runs: {over}");
        }
        let suspended = ev("RunSuspended", &RunEvent::RunSuspended, core);
        f.append(tenant, AggregateType::Run, true, vec![suspended])
            .unwrap();
        assert_eq!(outcome(&f, "ReadyForReview"), "OPEN", "still owed");
        for over in ["Cancelled", "Completed", "Failed"] {
            assert_eq!(outcome(&f, over), "NO_REPORT", "{over}");
        }
    }

    /// REQ-PX-133: a request a person returned to work escalates again in its
    /// next run. That continuation is a sample of its own with its own cost.
    #[test]
    fn an_escalation_of_a_returned_request_keeps_its_cost() {
        let mut f = fixture();
        let core = Actor::Core("test".into());
        escalate(&mut f, "cascade-1", &[("SUCCEEDED", Some(30))]);
        let events = [
            TaskEvent::TaskQueued,
            TaskEvent::TaskStarted,
            TaskEvent::TaskReadyForReview,
            TaskEvent::TaskReturnedToWork,
        ]
        .map(|e| ev(e.event_type(), &e, core.clone()));
        f.append(f.tenant, AggregateType::Task, false, events.into())
            .unwrap();
        f.run = RunId::new();
        let created = RunEvent::RunCreated {
            task_id: f.task,
            attempt: 2,
            owner_location: OwnerLocation::Local,
            kernel_lease_generation: 1,
            harness_digest: String::new(),
        };
        f.append(
            f.tenant,
            AggregateType::Run,
            true,
            vec![ev("RunCreated", &created, core)],
        )
        .unwrap();
        escalate(&mut f, "cascade-2", &[("SUCCEEDED", Some(40))]);
        let failed = Pending {
            task_state: "Waiting",
            stop: "NO_PROGRESS".into(),
            review_pending: false,
            at: None,
        };
        let rec = derive(&f.store, f.tenant, f.task, Some(&failed)).unwrap();
        let last = rec.executed_path.last().unwrap();
        assert_eq!(
            (last.trigger.as_str(), last.cost_minor),
            ("RETURNED", 40),
            "the premise: {last:?}"
        );
        let samples = crate::statistics::samples_from_record(&rec, &|_| None);
        let seen: Vec<_> = samples
            .iter()
            .map(|s| (s.success, s.cost_minor, s.undecided))
            .collect();
        assert_eq!(
            seen,
            [(false, Some(30), None), (false, Some(40), None)],
            "{samples:?}"
        );
    }

    #[test]
    fn each_subset_of_the_input_is_charged_at_its_own_price() {
        let e = modbit_providers::registry::Economics {
            input_per_mtok_minor: 1_000_000,
            output_per_mtok_minor: 2_000_000,
            currency: "USD".into(),
            scale: 2,
            cached_input_per_mtok_minor: Some(100_000),
            cache_write_per_mtok_minor: Some(250_000),
            cache_ttl_ms: None,
        };
        let usage = |input, cached, write, output| modbit_providers::Usage {
            input_tokens: input,
            output_tokens: output,
            cached_input_tokens: cached,
            cache_write_input_tokens: write,
        };
        // 50 plain + 10 written at 1.00 each, 10 written surcharge 0.25,
        // 40 cached at 0.10, 12 out at 2.00.
        assert_eq!(price_at(&e, &usage(100, 40, 10, 12)), 60 + 3 + 4 + 24);
        // A cached price above the input price is held at the input price.
        let dear = modbit_providers::registry::Economics {
            cached_input_per_mtok_minor: Some(5_000_000),
            ..e.clone()
        };
        assert_eq!(price_at(&dear, &usage(100, 100, 0, 0)), 100);
        // Subsets larger than the total are clamped, never negative.
        assert_eq!(price_at(&e, &usage(10, 40, 40, 0)), 1);
    }

    /// A review is settled by the decision its report led to, not by the
    /// report: between the two the request is open, whatever the verdict, so
    /// that a candidate its reviewer blocked never reads as a verified one.
    #[test]
    fn a_reported_review_is_pending_until_its_decision_is_recorded() {
        let ready = Pending {
            task_state: "ReadyForReview",
            stop: String::new(),
            review_pending: false,
            at: Some(Timestamp::now()),
        };
        for (verdict, decision, provenance, settled) in [
            ("BLOCK", "RETURN", "independent_reviewer", "partial"),
            ("PASS", "ACCEPT", "independent_reviewer", "pass"),
            // A person may settle it, when the Core never got to.
            ("PASS", "ACCEPT", "user_review", "pass"),
        ] {
            let mut f = fixture();
            let tenant = f.tenant;
            let core = Actor::Core("test".into());
            let decide = |f: &mut Fixture, core: &Actor| {
                f.append(
                    tenant,
                    AggregateType::Task,
                    false,
                    vec![ev(
                        "ReviewDecisionRecorded",
                        &TaskEvent::ReviewDecisionRecorded {
                            decision: decision.into(),
                            candidate_revision: 3,
                            accepted: vec![],
                            rejected: vec![],
                            commit: None,
                            note: String::new(),
                            provenance: provenance.into(),
                        },
                        core.clone(),
                    )],
                )
                .unwrap();
            };
            let report = |f: &mut Fixture, core: &Actor, revision: u64| {
                f.append(
                    tenant,
                    AggregateType::Task,
                    false,
                    vec![ev(
                        "ReviewerResultRecorded",
                        &TaskEvent::ReviewerResultRecorded {
                            review_task_id: TaskId::new(),
                            env_id: "env-1".into(),
                            candidate_revision: revision,
                            verdict: verdict.into(),
                            confidence: 85,
                            result_ref: String::new(),
                            validated_findings: 0,
                            unsupported_findings: 0,
                            highest_severity: "NONE".into(),
                            summary: String::new(),
                        },
                        core.clone(),
                    )],
                )
                .unwrap();
            };
            let at = |f: &Fixture, p: &Pending| {
                derive(&f.store, f.tenant, f.task, Some(p)).unwrap().request
            };
            f.append(
                tenant,
                AggregateType::Run,
                true,
                vec![ev(
                    "VerificationRunRecorded",
                    &RunEvent::VerificationRunRecorded {
                        verification_run_id: "v-1".into(),
                        stage: "COMPLETION".into(),
                        plan_ref: String::new(),
                        candidate_revision: "3".into(),
                        environment_digest: String::new(),
                        status: "PASSED".into(),
                        report_refs: vec![],
                        checks: vec![modbit_domain::run::CheckSummary {
                            check_id: "gate".into(),
                            kind: "tests".into(),
                            status: "PASS".into(),
                            duration_ms: 1,
                            error_class: None,
                            message_fingerprint: None,
                            path: None,
                        }],
                    },
                    core.clone(),
                )],
            )
            .unwrap();
            // An earlier decision settles an earlier review, not this one.
            decide(&mut f, &core);
            // A report nothing decided, on a revision the candidate has left.
            report(&mut f, &core, 2);
            let r = at(&f, &ready);
            assert!(!r.review_pending, "{verdict}: an old revision's: {r:?}");
            report(&mut f, &core, 3);
            let r = at(&f, &ready);
            assert_eq!(r.verification, "PASSED", "{verdict}: the premise: {r:?}");
            assert!(r.review_pending, "{verdict}: {r:?}");
            assert_eq!(r.final_outcome, "open", "{verdict}: {r:?}");
            // A request that is over waits for nothing.
            let over = Pending {
                task_state: "Completed",
                ..ready.clone()
            };
            assert!(!at(&f, &over).review_pending, "{verdict}");
            decide(&mut f, &core);
            let r = at(&f, &ready);
            assert!(!r.review_pending, "{verdict}: {r:?}");
            assert_eq!(r.final_outcome, settled, "{verdict}: {r:?}");
        }
    }

    /// A review the gate requires and nothing decided is stated as unmet,
    /// not as pending, until a person accepts the candidate or a reviewer
    /// decides at its revision. Until then the request is open and not
    /// verified, whoever asked for it; what the checks showed is left as it
    /// is.
    #[test]
    fn a_required_review_nobody_decided_is_unmet_until_someone_does() {
        let core = Actor::Core("test".into());
        let ready = Pending {
            task_state: "ReadyForReview",
            stop: String::new(),
            review_pending: false,
            at: None,
        };
        let gate = |required: bool, verdict: &str, revision: u64| {
            let event = RunEvent::AcceptanceGateEvaluated {
                verification_run_id: "v-1".into(),
                gate_ref: String::new(),
                gate_version: String::new(),
                candidate_revision: revision,
                verdict: verdict.into(),
                required_assurance: String::new(),
                independent_review_required: required,
                human_required: false,
                missing_evidence: vec![],
                reject_reasons: vec![],
                realized_risk_ref: String::new(),
                trigger: "COMPLETION_RUN".into(),
            };
            ev("AcceptanceGateEvaluated", &event, core.clone())
        };
        let verified = || {
            let event = RunEvent::VerificationRunRecorded {
                verification_run_id: "v-1".into(),
                stage: "COMPLETION".into(),
                plan_ref: String::new(),
                candidate_revision: "3".into(),
                environment_digest: String::new(),
                status: "PASSED".into(),
                report_refs: vec![],
                checks: vec![modbit_domain::run::CheckSummary {
                    check_id: "gate".into(),
                    kind: "tests".into(),
                    status: "PASS".into(),
                    duration_ms: 1,
                    error_class: None,
                    message_fingerprint: None,
                    path: None,
                }],
            };
            ev("VerificationRunRecorded", &event, core.clone())
        };
        let request =
            |f: &Fixture, p: &Pending| derive(&f.store, f.tenant, f.task, Some(p)).unwrap().request;
        for (why, gates, unmet) in [
            ("required", vec![(true, "INCONCLUSIVE", 3)], true),
            ("not required", vec![(false, "ACCEPT", 3)], false),
            ("met at the gate", vec![(true, "ACCEPT", 3)], false),
            (
                "an old revision's",
                vec![(true, "INCONCLUSIVE", 2), (false, "ACCEPT", 3)],
                false,
            ),
        ] {
            let mut f = fixture();
            let mut events = vec![verified()];
            events.extend(gates.into_iter().map(|(r, v, n)| gate(r, v, n)));
            f.append(f.tenant, AggregateType::Run, true, events)
                .unwrap();
            let r = request(&f, &ready);
            assert_eq!(r.review_unmet, unmet, "{why}: {r:?}");
            assert!(!r.review_pending, "{why}: {r:?}");
            assert_eq!(r.verification, "PASSED", "{why}: {r:?}");
            assert_eq!(r.verified_success, !unmet, "{why}: {r:?}");
            assert_eq!(r.first_pass_success, !unmet, "{why}: {r:?}");
            let outcome = if unmet { "open" } else { "pass" };
            assert_eq!(r.final_outcome, outcome, "{why}: {r:?}");
            // Checks that did not pass are not a person's to accept.
            let mut unchecked = fixture();
            unchecked
                .append(
                    unchecked.tenant,
                    AggregateType::Run,
                    true,
                    vec![gate(true, "INCONCLUSIVE", 3)],
                )
                .unwrap();
            assert_eq!(request(&unchecked, &ready).final_outcome, "partial");
            // A reviewer that starts with the run's end is under way.
            let started = Pending {
                review_pending: true,
                ..ready.clone()
            };
            assert!(!request(&f, &started).review_unmet, "{why}");
            let gone = Pending {
                task_state: "Cancelled",
                ..ready.clone()
            };
            assert!(!request(&f, &gone).review_unmet, "{why}: nothing stands");
        }
        for (decision, provenance, revision, unmet) in [
            ("ACCEPT", "user_review", 3, false),
            ("ACCEPT", "user_review", 2, true),
            ("RETURN", "user_review", 3, true),
            ("ACCEPT", "independent_reviewer", 3, false),
            ("RETURN", "independent_reviewer", 3, false),
        ] {
            let mut f = fixture();
            let events = vec![verified(), gate(true, "INCONCLUSIVE", 3)];
            f.append(f.tenant, AggregateType::Run, true, events)
                .unwrap();
            let event = TaskEvent::ReviewDecisionRecorded {
                decision: decision.into(),
                candidate_revision: revision,
                accepted: vec![],
                rejected: vec![],
                commit: None,
                note: String::new(),
                provenance: provenance.into(),
            };
            let event = ev("ReviewDecisionRecorded", &event, core.clone());
            f.append(f.tenant, AggregateType::Task, false, vec![event])
                .unwrap();
            let r = request(&f, &ready);
            let why = format!("{decision} by {provenance} at {revision}");
            assert_eq!(r.review_unmet, unmet, "{why}");
            assert_eq!(r.verified_success, decision == "ACCEPT" && !unmet, "{why}");
            let outcome = match (unmet, decision) {
                (true, _) => "open",
                (false, "ACCEPT") => "pass",
                (false, _) => "partial",
            };
            assert_eq!(r.final_outcome, outcome, "{why}");
        }
    }

    /// A record of a run that is over ends when the log says the run did,
    /// however late it is read.
    #[test]
    fn a_record_read_for_a_run_already_over_ends_with_the_run() {
        let mut f = fixture();
        let core = Actor::Core("test".into());
        let over = Timestamp(Timestamp::now().0 + 5_000);
        let mut events = vec![
            ev("RunStarted", &RunEvent::RunStarted, core.clone()),
            ev("RunSuspended", &RunEvent::RunSuspended, core),
        ];
        events[1].occurred_at = Some(over);
        f.append(f.tenant, AggregateType::Run, true, events)
            .unwrap();
        let wall = |at: Option<Timestamp>| {
            let p = Pending {
                task_state: "Running",
                stop: String::new(),
                review_pending: false,
                at,
            };
            let r = derive(&f.store, f.tenant, f.task, Some(&p)).unwrap();
            r.cost.wall_clock_ms
        };
        assert_eq!(wall(None), f.derive().cost.wall_clock_ms);
        assert_eq!(
            wall(Some(Timestamp(over.0 + 700))),
            wall(None) + 700,
            "a run that ends now ends now"
        );
    }

    #[test]
    fn a_replayed_attempt_record_is_counted_once_and_named() {
        let mut f = fixture();
        let tenant = f.tenant;
        f.attempt(tenant, 1, 7);
        f.attempt(tenant, 1, 7);
        f.attempt(tenant, 2, 9);
        let r = f.derive();
        assert_eq!(r.cost.inference_minor, 16, "{:#?}", r.cost);
        assert_eq!(r.executed_path[0].attempts.len(), 2);
        assert_eq!(r.duplicates_ignored.len(), 1, "{:?}", r.duplicates_ignored);
        assert!(r.duplicates_ignored[0].contains("plan-acct/initial#1"));
        assert_eq!(r.reservations.activated_minor, 200);
    }

    #[test]
    fn another_tenants_envelopes_in_the_session_are_not_this_requests_accounting() {
        let mut f = fixture();
        let tenant = f.tenant;
        f.attempt(tenant, 1, 7);
        // A foreign envelope lands in the same session and run (the store
        // keeps an imported envelope's origin tenant as provenance).
        f.attempt(TenantId::from_bytes([0xB2; 16]), 2, 900);
        let r = f.derive();
        assert_eq!(r.cost.inference_minor, 7, "{:#?}", r.cost);
        assert_eq!(r.executed_path[0].attempts.len(), 1);
        assert_eq!(r.tenant_id, tenant.to_string());
        assert!(!serde_json::to_string(&r).unwrap().contains("req-2"));
    }

    #[test]
    fn a_signal_whose_payload_retention_removed_is_unavailable_not_absent() {
        let mut f = fixture();
        let tenant = f.tenant;
        f.attempt(tenant, 1, 7);
        let before = f.derive();
        // A person's steering, large enough to be kept as an object.
        let stored = f
            .append(
                tenant,
                AggregateType::Task,
                false,
                vec![ev(
                    "TaskSteered",
                    &TaskEvent::TaskSteered {
                        text: "x".repeat(70 * 1024),
                        provenance: String::new(),
                        untrusted: false,
                        input_ids: vec![],
                    },
                    Actor::User(modbit_domain::UserId::new()),
                )],
            )
            .unwrap();
        let offset = stored[0].offset;
        let modbit_domain::event::PayloadRef::Object { object_hash, .. } =
            &stored[0].envelope.payload
        else {
            panic!("a 70 KiB payload is an object");
        };
        // Retention removes the content; the envelope stays for audit.
        std::fs::remove_file(
            f.root
                .join("objects")
                .join(&object_hash[..2])
                .join(&object_hash[2..]),
        )
        .unwrap();
        let after = f.derive();
        let label = format!("TaskSteered@event:{offset}");
        assert_eq!(after.signals.unavailable, vec![label.clone()]);
        assert!(
            after
                .missing_signals
                .iter()
                .any(|m| m == &format!("unavailable: {label}")),
            "{:?}",
            after.missing_signals
        );
        // The intervention still counts: its envelope says who and when.
        assert_eq!(after.request.human_interventions, 1);
        assert_eq!(
            after.signals.interventions[0].source,
            format!("event:{offset}")
        );
        // Nothing about the money or the outcome moved (the request's
        // wall-clock span did: the steering is part of it).
        assert_eq!(
            (
                after.cost.inference_minor,
                after.cost.held_unknown_minor,
                after.cost.total_minor
            ),
            (
                before.cost.inference_minor,
                before.cost.held_unknown_minor,
                before.cost.total_minor
            )
        );
        assert_eq!(after.request.final_outcome, before.request.final_outcome);
        assert!(!after.request.verified_success);
    }
}
