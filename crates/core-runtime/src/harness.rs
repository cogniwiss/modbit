//! Agent harness contracts (docs/14 "Agent harness contracts (PX-040)",
//! docs/28): the Core-enforced rules the one-agent runtime applies between
//! model output and tool execution. Pure: no I/O, no clocks.

// PX-168 lint policy: this file baselined expect/unwrap sites; new ones need review.
#![allow(clippy::expect_used)]
use modbit_domain::toolcall::EffectClass;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Per-task budgets (docs/14 contract 5; Alpha defaults).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budgets {
    /// Turns.
    pub max_turns: u32,
    /// Tool calls.
    pub max_tool_calls: u32,
    /// Consecutive turns without progress.
    pub max_consecutive_no_progress_turns: u32,
    /// Cost cap in the active model registry's minor units (REQ-PX-116);
    /// `None` = uncapped. Counts the task's own priced calls and what its
    /// children hold.
    #[serde(default)]
    pub max_cost_minor: Option<u64>,
    /// Wall-clock cap in milliseconds across the task's runs (REQ-PX-116);
    /// `None` = no deadline. A child's is its parent's remaining time.
    #[serde(default)]
    pub max_wall_ms: Option<u64>,
    /// Children the task may have alive at once; 0 = no delegation.
    #[serde(default = "default_max_children")]
    pub max_children: u32,
}

/// Turns a run's window allows by default (DR-PX-2026-10-25-017). A real
/// coding task (read, plan, edit, build, repair, test) does not fit sixty;
/// the number is a default a person or the environment can change, and never
/// the limit: [`MAX_TURNS_CEILING`] is.
pub const DEFAULT_MAX_TURNS: u32 = 200;
/// Tool calls a run's window allows by default.
pub const DEFAULT_MAX_TOOL_CALLS: u32 = 1000;
/// The most turns any window can be given, whoever asks.
pub const MAX_TURNS_CEILING: u32 = 1000;
/// The most tool calls any window can be given, whoever asks.
pub const MAX_TOOL_CALLS_CEILING: u32 = 5000;
/// How many windows of turns and tool calls a task is ever given: the first,
/// and one more each time a person resumes it after the budget ran out or an
/// autonomous run is extended while it is making progress. Cost and wall
/// clock are never windowed; they accumulate across all of them.
pub const MAX_BUDGET_WINDOWS: u32 = 4;

/// Verifications the Core runs on its own after edits, per task (PX-145).
/// Each is a full plan stage, so the bound keeps a model that edits and breaks
/// the build in turn from spending the budget on checks; the turn and
/// no-progress budgets and the repair policy still apply on top.
pub const MAX_AUTO_VERIFICATIONS: u32 = 60;

/// Live children a parent may have at once by default: what the Core's
/// capacity pool admits beside the parent's own run.
pub const DEFAULT_MAX_CHILDREN: u32 = 3;

fn default_max_children() -> u32 {
    DEFAULT_MAX_CHILDREN
}

impl Default for Budgets {
    fn default() -> Self {
        Self {
            max_turns: DEFAULT_MAX_TURNS,
            max_tool_calls: DEFAULT_MAX_TOOL_CALLS,
            // The no-progress bound is the repair policy's, not a second copy.
            max_consecutive_no_progress_turns: RepairPolicy::default()
                .max_consecutive_no_progress_turns,
            max_cost_minor: None,
            max_wall_ms: None,
            max_children: DEFAULT_MAX_CHILDREN,
        }
    }
}

impl Budgets {
    /// The caps as the hierarchical arithmetic sees them (`budget`).
    #[must_use]
    pub fn caps(&self) -> crate::budget::Caps {
        crate::budget::Caps {
            turns: u64::from(self.max_turns),
            tool_calls: u64::from(self.max_tool_calls),
            cost_minor: self.max_cost_minor,
            wall_ms: self.max_wall_ms,
        }
    }
}

/// The recorded plan (docs/28 PX-014).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    /// Observable outcome.
    pub outcome: String,
    /// Files expected to change.
    #[serde(default)]
    pub expected_files: Vec<String>,
    /// Verification the agent intends to run.
    #[serde(default)]
    pub verification: Vec<String>,
    /// Protected effects foreseen.
    #[serde(default)]
    pub protected_effects: Vec<String>,
    /// Version (1 = original).
    #[serde(default)]
    pub version: u32,
    /// Work nodes this version creates or changes (M6.1, REQ-EV-0052 /
    /// 0120): the plan's steps as a dependency graph outside the
    /// transcript. Absent fields leave a node as it is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<modbit_domain::agent::WorkNodeChange>,
}

/// Durable harness state carried into every Context Pack (docs/14 contract 4).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessState {
    /// Budgets.
    pub budgets: Budgets,
    /// Turns used.
    pub turns: u32,
    /// Tool calls used.
    pub tool_calls: u32,
    /// Turns and tool calls spent before the current window began
    /// (DR-PX-2026-10-25-017): the budgets above bound the window, not the
    /// task's lifetime, so a resume after `BUDGET_EXHAUSTED` can continue.
    #[serde(default)]
    pub window_turn_base: u32,
    /// See [`HarnessState::window_turn_base`].
    #[serde(default)]
    pub window_tool_base: u32,
    /// Windows the task has been given beyond its first.
    #[serde(default)]
    pub budget_windows: u32,
    /// Cost of the task's own model calls so far, minor units
    /// (REQ-PX-116): priced at each call's own binding in the active
    /// registry, from the canonical usage events.
    #[serde(default)]
    pub cost_minor: u64,
    /// Model calls whose cost cannot be stated (the provider reported no
    /// usage, or no registry prices the binding). Under a cost cap they
    /// stop the run: spend control that cannot see the spend is not control.
    #[serde(default)]
    pub cost_unmetered_calls: u32,
    /// Wall clock the task has used across its runs, milliseconds, less the
    /// time parked on a person's approval.
    #[serde(default)]
    pub wall_ms: u64,
    /// Time the runs spent parked on a person's approval (PX-156).
    #[serde(default)]
    pub parked_ms: u64,
    /// What the task's children hold against it (REQ-PX-116): reserved
    /// turns, tool calls and cost of the live ones, the spend of the rest.
    #[serde(default)]
    pub children_held: crate::budget::Held,
    /// Children alive now.
    #[serde(default)]
    pub live_children: u32,
    /// Whether the model has a skill to load this round (REQ-PX-105):
    /// `skill.load` is projected only then. Set each round from the files
    /// on disk; never part of the state the model reads.
    #[serde(skip)]
    pub skills_loadable: bool,
    /// Current plan.
    pub plan: Option<Plan>,
    /// Original write set (frozen by the first plan).
    pub original_write_set: Vec<String>,
    /// Files written outside the original write set.
    pub out_of_plan_files: Vec<String>,
    /// Open failure signatures (last failing command/test observations).
    pub open_failures: Vec<String>,
    /// Consecutive turns without progress.
    pub no_progress_turns: u32,
    /// Refused tool results, folded from the task's log (PX-153). Not part of
    /// what the model reads.
    #[serde(skip)]
    pub denials: crate::denials::DenialWatch,
    /// Candidate revision (workspace revision after the last write).
    pub candidate_revision: Option<u64>,
    /// Whether a self-review was recorded with no unresolved findings.
    pub self_review_clean: bool,
    /// Steering inputs applied so far.
    pub steers: u32,
    /// Languages the user allowed this task to edit although the product
    /// claims no tier for them (PX-029).
    #[serde(default)]
    pub unsupported_language_opt_in: Vec<String>,
    /// BASELINE verification recorded (docs/64 §1); writes wait for it.
    #[serde(default)]
    pub baseline_recorded: bool,
    /// Every path a write has landed on in this task (PX-145), so the Core
    /// can tell an edit the plan has finished from one it is still making.
    #[serde(default)]
    pub written_paths: Vec<String>,
    /// A write has landed since the last TARGETED, RERUN or COMPLETION run
    /// (PX-145): the Core verifies it itself at the end of the turn rather
    /// than waiting for the model to call `verify.run`.
    #[serde(default)]
    pub unverified_write: bool,
    /// Verifications the Core ran by itself after edits (PX-145), bounded by
    /// [`MAX_AUTO_VERIFICATIONS`] so a loop of edit and failure still ends.
    #[serde(default)]
    pub auto_verifications: u32,
    /// Derived verification plan object.
    #[serde(default)]
    pub verification_plan_ref: Option<String>,
    /// Test symbols failing at BASELINE (KNOWN_FAILING; DI-3 protected).
    #[serde(default)]
    pub baseline_failing: Vec<String>,
    /// Every BASELINE check with its status (regression attribution input).
    #[serde(default)]
    pub baseline_checks: Vec<(String, String)>,
    /// Quarantined (FLAKY) check ids.
    #[serde(default)]
    pub quarantined: Vec<String>,
    /// Open FLAG-class diff-invariant findings (block the SelfReview).
    #[serde(default)]
    pub open_flags: Vec<String>,
    /// Deferred tools activated by `tool.search` (projected with schemas from
    /// the next turn on; REQ-EV-0134).
    #[serde(default)]
    pub activated_tools: Vec<String>,
    /// PX-114: the projection mode a person set for this task
    /// (`ToolProjectionConfigured`); `None` = the model's or the Core's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projection_mode: Option<String>,
    /// PX-114: the schema-bytes budget a person set for this task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projection_max_bytes: Option<u64>,
    /// PX-114: this round projects `exec_only` (a runtime flag, never
    /// carried to the model or the log).
    #[serde(skip)]
    pub exec_only: bool,
    /// PX-114: the model asked for delegation through the tool search; the
    /// `agent.*` family is offered for the next round only.
    #[serde(skip)]
    pub delegation_offered: bool,
    /// Repair policy (docs/28 §5).
    #[serde(default)]
    pub repair_policy: RepairPolicy,
    /// Scope policy (docs/28 §3).
    #[serde(default)]
    pub scope_policy: ScopePolicy,
    /// Paths a user answer allowed beyond the scope bounds.
    #[serde(default)]
    pub scope_unlocked: Vec<String>,
    /// Paths waiting for the answer to a scope question.
    #[serde(default)]
    pub scope_question_pending: Vec<String>,
    /// The answer to the pending scope question, once it arrives.
    #[serde(default)]
    pub scope_answer: Option<String>,
    /// Paths the policy protects with a typed question before a write
    /// (docs/64 DI-9), from the assurance policy; `None` = the defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protected_paths: Option<Vec<String>>,
    /// Protected paths the user allowed this task to change by answering
    /// `continue` to a typed question naming them (docs/64 DI-9); rebuilt
    /// from `ProtectedPathsUnlocked` on the log.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected_unlocked: Vec<String>,
    /// The user's `continue` answer to a question naming protected paths,
    /// not yet recorded as `ProtectedPathsUnlocked`: question id, paths,
    /// answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protected_answer: Option<(String, Vec<String>, String)>,
    /// The factual risk of the candidate as last derived at a COMPLETION
    /// run (REQ-EPR-008): level, minimum assurance, obligations, reasons.
    /// Recorded for the model and the gate; never lowered by a later run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realized_risk: Option<serde_json::Value>,
    /// Tools the task's profile allows but this turn's projection withheld
    /// (docs/16 "Dynamic task-scoped projection", M5.1), each with what the
    /// model must declare to have it projected.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub withheld_tools: Vec<WithheldTool>,
    /// The Acceptance Gate's latest verdict (REQ-EPR-017): what evidence
    /// is still missing before the candidate can be accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<serde_json::Value>,
    /// What this task carried from the task it was forked from
    /// (REQ-EV-0122: the `BranchCarryoverCapsule`, as the model sees it):
    /// the source, the checkpoint, the decisions, the evidence, the context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carried: Option<serde_json::Value>,
    /// Recorded repair attempts, in order.
    #[serde(default)]
    pub repair_attempts: Vec<RepairAttempt>,
    /// Ordinal of the attempt whose change and verification are pending.
    #[serde(default)]
    pub pending_attempt: Option<u32>,
    /// Reproduction state when the goal reports a failure (docs/28 §5):
    /// `REPRODUCED`, `UNREPRODUCED` or `WAIVED` (the plan states the limitation).
    #[serde(default)]
    pub reproduction: Option<String>,
    /// Whether this task's goal reports a failure.
    #[serde(default)]
    pub goal_reports_failure: bool,
    /// Revision of the last COMPLETION run that passed attribution.
    #[serde(default)]
    pub completion_verified_revision: Option<u64>,
    /// The task's WorkGraph (M6.1): the plan's steps with dependencies,
    /// status, evidence and blockers, kept outside the transcript and
    /// rebuilt from the log; the model sees its summary in `work`.
    #[serde(default, skip_serializing)]
    pub work_graph: modbit_domain::agent::WorkGraph,
    /// The write scope a subagent's capsule admitted it for (M6.3); empty
    /// for a primary, whose plan is its scope.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub write_scope: Vec<String>,
    /// A subagent's capsule (M6.3): `(agent_id, parent_task_id, capsule_ref,
    /// tools, depth)`; `None` for a primary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capsule: Option<serde_json::Value>,
    /// The summary of the completion the run proposed (M6.5): the child's
    /// result envelope carries it to the parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_summary: Option<String>,
    /// REQ-PX-220: follow-ups proposed with the accepted completion, for
    /// the result envelope of a subagent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub completion_follow_ups: Vec<String>,
    /// The quality boundary's last STAY on this run (REQ-EPR-006): the leg
    /// ended rejected and no continuation could activate, in the words the
    /// log holds. A resumed run consults the boundary again while this is
    /// set — a stronger slot admitted since then continues the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality_rejection: Option<String>,
}

/// Baseline checks the model is shown individually (non-passing first); the
/// rest are counted by status.
pub const VIEW_BASELINE_CHECKS: usize = 20;
/// Newest repair attempts the model is shown; older ones are counted.
pub const VIEW_REPAIR_ATTEMPTS: usize = 4;
/// Entries of any other history list (open failures, out-of-plan files, open
/// flags, KNOWN_FAILING symbols) the model is shown.
pub const VIEW_LIST: usize = 20;

impl HarnessState {
    /// The state as the model sees it each turn (docs/14 contract 4), bounded
    /// (audit C defect 2): the lists that grow with the run keep a top-N chosen
    /// for what the model needs — failing checks before passing ones, the
    /// newest attempts and failures — and say how much they left out in a
    /// `*_summary` / `*_omitted` marker beside the list, never dropping the
    /// rest in silence. The full state stays in `self` and on the log; only
    /// what is serialized into the prompt is bounded. The prompt compiler
    /// bounds whatever is left (nested lists, long strings) as a backstop.
    #[must_use]
    pub fn prompt_view(&self) -> serde_json::Value {
        use serde_json::{Value, json};
        let mut v = serde_json::to_value(self).unwrap_or_default();
        let Some(map) = v.as_object_mut() else {
            return v;
        };
        // Baseline checks: non-passing first, then passing, up to the cap.
        if self.baseline_checks.len() > VIEW_BASELINE_CHECKS {
            let (failing, passing): (Vec<_>, Vec<_>) = self
                .baseline_checks
                .iter()
                .partition(|(_, status)| status != "PASS");
            let shown: Vec<&(String, String)> = failing
                .into_iter()
                .chain(passing)
                .take(VIEW_BASELINE_CHECKS)
                .collect();
            let mut by_status = std::collections::BTreeMap::<&str, u32>::new();
            for (_, status) in &self.baseline_checks {
                *by_status.entry(status.as_str()).or_default() += 1;
            }
            map.insert("baseline_checks".into(), json!(shown));
            map.insert(
                "baseline_checks_summary".into(),
                json!({
                    "total": self.baseline_checks.len(),
                    "shown": shown.len(),
                    "omitted": self.baseline_checks.len() - shown.len(),
                    "by_status": by_status,
                    "note": "non-passing checks are listed first; the rest are counted, not shown",
                }),
            );
        }
        // Repair attempts: the newest few, the rest counted.
        if self.repair_attempts.len() > VIEW_REPAIR_ATTEMPTS {
            let omitted = self.repair_attempts.len() - VIEW_REPAIR_ATTEMPTS;
            let shown = &self.repair_attempts[omitted..];
            map.insert("repair_attempts".into(), json!(shown));
            map.insert(
                "repair_attempts_summary".into(),
                json!({
                    "total": self.repair_attempts.len(),
                    "shown": shown.len(),
                    "omitted": omitted,
                    "note": "the newest attempts are shown; older ones are on the log",
                }),
            );
        }
        // Histories where the newest entries matter most keep the tail; the
        // frozen or declared sets keep their head.
        let mut cap = |key: &str, keep_newest: bool| {
            let Some(Value::Array(items)) = map.get_mut(key) else {
                return;
            };
            if items.len() <= VIEW_LIST {
                return;
            }
            let omitted = items.len() - VIEW_LIST;
            if keep_newest {
                items.drain(..omitted);
            } else {
                items.truncate(VIEW_LIST);
            }
            map.insert(format!("{key}_omitted"), json!(omitted));
        };
        cap("open_failures", true);
        cap("out_of_plan_files", true);
        cap("open_flags", true);
        cap("baseline_failing", false);
        cap("original_write_set", false);
        cap("quarantined", true);
        v
    }

    /// Start a new leg on the same run (REQ-EPR-006): the continuation's
    /// repair loop and no-progress count begin fresh; the failed leg's
    /// attempts stay on the log, and the candidate revision, the plan and
    /// the open failures are the workspace's facts and stay.
    pub fn begin_leg(&mut self) {
        self.repair_attempts.clear();
        self.pending_attempt = None;
        self.no_progress_turns = 0;
        self.quality_rejection = None;
    }
}

/// Why the harness refused something.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum HarnessRefusal {
    /// A write before the plan (docs/28 PX-014).
    PlanRequired,
    /// A subagent wrote outside the write scope its capsule admitted it
    /// for (M6.3, REQ-EV-0048): refused before any effector.
    WriteScopeDenied {
        /// The path.
        path: String,
        /// The scope.
        write_scope: Vec<String>,
    },
    /// A write to a path the current plan does not declare (docs/28 §3, PX-016):
    /// scope is never widened silently — revise the plan first.
    PlanRevisionRequired {
        /// The path.
        path: String,
        /// Plan version the write was checked against.
        plan_version: u32,
    },
    /// A fix before the reported failure was reproduced (docs/28 §5, PX-039).
    ReproductionRequired {
        /// The goal's reported failure is not reproduced yet.
        status: String,
        /// What unblocks it.
        next: String,
    },
    /// A write outside the original plan's write set that reached a
    /// ScopePolicy bound or an always-ask path (docs/28 §3, PX-038): the
    /// expansion needs a typed answer first.
    ScopeQuestionRequired {
        /// The path.
        path: String,
        /// Why.
        reason: String,
        /// Distinct out-of-plan files already written.
        out_of_plan_files: u32,
        /// Plan revisions so far.
        plan_revisions: u32,
    },
    /// An edit of a file in a language the product claims nothing about,
    /// without the user's per-task opt-in (docs/76 "Degradation path",
    /// PX-029): the product does not edit what it cannot reason about unless
    /// the user says so, and then the edit carries that provenance.
    UnsupportedLanguage {
        /// The path.
        path: String,
        /// The language, or `unknown` when the path says nothing.
        language: String,
        /// What the product does not claim here.
        degradation: Vec<String>,
    },
    /// An edit of a file the task has not retrieved at the current workspace
    /// revision (docs/28 §2, PX-015): retrieve before edit.
    RetrievalRequired {
        /// Paths without a current retrieval record.
        paths: Vec<String>,
        /// The current workspace revision.
        workspace_revision: u64,
    },
    /// A change after a failed verification without a recorded repair attempt
    /// (docs/28 §5, PX-018).
    RepairAttemptRequired {
        /// The open verification failure signatures.
        signatures: Vec<String>,
    },
    /// Completion proposed without a self-review (docs/28 PX-019).
    SelfReviewRequired,
    /// Completion proposed with unresolved findings.
    UnresolvedFindings {
        /// Count.
        unresolved: u32,
    },
    /// Completion proposed with an open failure (docs/14 contract 11).
    OpenFailures {
        /// Signatures.
        failures: Vec<String>,
    },
    /// Completion proposed with unresolved FLAG-class diff-invariant findings (docs/64 §4).
    OpenFlags {
        /// Findings.
        flags: Vec<String>,
    },
    /// The COMPLETION run blocked acceptance (regression, indeterminate, deny invariant).
    CompletionBlocked {
        /// Reasons.
        reasons: Vec<String>,
    },
}

/// A budget that ran out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exhausted {
    /// Budget name.
    pub budget: String,
    /// Limit.
    pub limit: u64,
    /// Used.
    pub used: u64,
}

/// Tools the harness itself serves (not effects; recorded on the Task).
pub const PLAN_TOOL: &str = "plan.update";
/// Completion proposal tool.
pub const COMPLETE_TOOL: &str = "task.complete";

/// Verification tool the harness serves (TARGETED run through the engine).
pub const VERIFY_TOOL: &str = "verify.run";
/// Harness tool: a typed question to the user (REQ-EV-0222); the run suspends until answered.
pub const ASK_TOOL: &str = "user.ask";
/// Scope policy (docs/28 §3 "Scope policy"; Alpha defaults, policy-overridable).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopePolicy {
    /// Distinct files written outside the original write set before a question.
    pub max_out_of_plan_files_without_question: u32,
    /// Plan revisions before a question.
    pub max_plan_revisions_without_question: u32,
    /// Paths that always need a question when they are outside the original
    /// write set: migrations, CI configuration, lockfiles and dependency
    /// manifests, security and policy files.
    pub always_ask_paths: Vec<String>,
    /// `FAIL_CLOSED` (Needs Attention) or `AUTO_ALLOW` when no user is present.
    pub headless_resolution: String,
}

impl Default for ScopePolicy {
    fn default() -> Self {
        Self {
            max_out_of_plan_files_without_question: 2,
            max_plan_revisions_without_question: 2,
            always_ask_paths: [
                "migrations/",
                ".github/",
                "Cargo.lock",
                "Cargo.toml",
                "package-lock.json",
                "pnpm-lock.yaml",
                "yarn.lock",
                "poetry.lock",
                "package.json",
                "pyproject.toml",
                "SECURITY.md",
                ".env",
                "policy/",
            ]
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
            headless_resolution: "FAIL_CLOSED".to_owned(),
        }
    }
}

impl ScopePolicy {
    /// Whether `path` is an always-ask path: a directory pattern (trailing
    /// `/`) matches any path under it, anything else matches the file name.
    #[must_use]
    pub fn always_ask(&self, path: &str) -> bool {
        let name = path.rsplit('/').next().unwrap_or(path);
        self.always_ask_paths.iter().any(|p| {
            if let Some(dir) = p.strip_suffix('/') {
                path.starts_with(&format!("{dir}/")) || path.contains(&format!("/{dir}/"))
            } else {
                name == p
            }
        })
    }
}

/// How the user resolved a scope question (docs/28 §3).
#[must_use]
pub fn scope_resolution(option_id: &str, text: &str) -> &'static str {
    let s = format!("{option_id} {text}").to_ascii_lowercase();
    if s.contains("continue") || s.contains("expand") {
        "CONTINUE"
    } else if s.contains("split") || s.contains("follow-up") || s.contains("follow up") {
        "SPLIT"
    } else {
        "STOP"
    }
}

/// Harness tool: record a repair attempt before changing code after a failed
/// verification (docs/28 §5, PX-018).
pub const REPAIR_TOOL: &str = "repair.attempt";

/// Repair policy (docs/28 §5 "Repair policy"; Alpha defaults, policy-overridable).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairPolicy {
    /// Attempts per failure signature.
    pub max_attempts_per_signature: u32,
    /// Attempts per task.
    pub max_attempts_per_task: u32,
    /// WORSENED attempts tolerated before escalation.
    pub max_worsened_before_escalation: u32,
    /// A goal that reports a failure must reproduce it before a fix.
    pub reproduction_required: bool,
    /// Turns without a transaction, verification, retrieval, plan revision or
    /// question before the task needs attention.
    pub max_consecutive_no_progress_turns: u32,
}

impl Default for RepairPolicy {
    fn default() -> Self {
        Self {
            max_attempts_per_signature: 2,
            // A broken build reports one failure at a time (a type error
            // hides the next), so a task that mends five of them in turn
            // needs more than six attempts; each attempt is still bounded
            // per signature, and an equivalent hypothesis is refused.
            max_attempts_per_task: 12,
            max_worsened_before_escalation: 1,
            reproduction_required: true,
            max_consecutive_no_progress_turns: 3,
        }
    }
}

/// Whether the goal reports a failure or defect, so the repair policy's
/// reproduction-first rule applies (docs/28 §5).
#[must_use]
pub fn goal_reports_failure(goal: &str) -> bool {
    const WORDS: &[&str] = &[
        "fail",
        "fails",
        "failing",
        "failure",
        "bug",
        "defect",
        "broken",
        "breaks",
        "crash",
        "crashes",
        "panic",
        "panics",
        "error",
        "errors",
        "regression",
        "regressed",
        "incorrect",
        "wrong",
        "does not",
        "doesn't",
        "not working",
        "reject",
        "rejects",
        "throws",
    ];
    let g = goal.to_ascii_lowercase();
    WORDS.iter().any(|w| g.contains(w))
}

/// A recorded repair attempt (docs/28 §5 `RepairAttempt`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairAttempt {
    /// 1-based ordinal within the task.
    pub attempt_ordinal: u32,
    /// The open failure signature (`verify:<check_id>:<hash>`).
    pub failure_signature: String,
    /// Hypothesis as given.
    pub hypothesis: String,
    /// Normalized fingerprint of the hypothesis.
    pub hypothesis_fingerprint: String,
    /// Evidence the agent cited.
    pub evidence_refs: Vec<String>,
    /// Intended fix.
    pub intended_fix: String,
    /// Workspace revision when the attempt started.
    pub start_revision: u64,
    /// `RESOLVED` | `PARTIAL` | `UNCHANGED` | `WORSENED` once concluded.
    pub outcome: Option<String>,
    /// Fingerprint of the change, once concluded.
    pub change_fingerprint: Option<String>,
    /// Fingerprint of the state the attempt started from (oscillation check).
    #[serde(default)]
    pub start_fingerprint: Option<String>,
}

/// Normalized equivalence key of a hypothesis: lower-case alphanumeric words,
/// stop words dropped, sorted and de-duplicated.
#[must_use]
pub fn hypothesis_fingerprint(text: &str) -> String {
    const STOP: &[&str] = &[
        "the", "a", "an", "is", "are", "to", "of", "in", "on", "and", "or", "it", "that", "this",
        "be", "by", "for", "with", "as", "at", "so", "we", "i", "should", "must", "then",
        "because", "since", "when", "if", "not", "no", "will", "can", "which", "its", "from",
        "into", "than", "also", "but", "still",
    ];
    let mut words: Vec<String> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .filter(|w| !STOP.contains(&w.as_str()))
        .collect();
    words.sort();
    words.dedup();
    words.join(" ")
}

/// Why the repair loop refused to run an attempt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairEscalation {
    /// Signature.
    pub failure_signature: String,
    /// Reason.
    pub reason: String,
    /// Attempts on the signature so far.
    pub attempts: u32,
}

/// Harness tool: search the deferred tool catalog and activate matches for
/// the next turns (REQ-EV-0134 / 0177 / 0229). Discovery never authorizes.
pub const TOOL_SEARCH: &str = "tool.search";

/// Fast Context specialist (REQ-EV-0174, docs/18 "Retrieval specialist"): a
/// bounded read-only sub-run that builds a Context Pack for a question. It is
/// projected to the agent like any harness tool; the specialist itself never
/// sees a tool that can change anything.
pub const CONTEXT_TOOL: &str = "context.fast";

/// The only tools a Fast Context specialist may see. Every one is read-only,
/// and the specialist's dispatcher refuses anything outside this list even if
/// the projection were wrong.
pub const CONTEXT_SPECIALIST_TOOLS: [&str; 11] = [
    "search.exact",
    "search.regex",
    "search.paths",
    "search.lexical",
    "search.symbols",
    "search.semantic",
    "search.graph",
    "search.retrieve",
    "search.impact",
    "context.pack",
    "fs.read",
];

/// Whether a Fast Context specialist may invoke `name`.
#[must_use]
pub fn specialist_may_invoke(name: &str) -> bool {
    CONTEXT_SPECIALIST_TOOLS.contains(&name)
}

/// Tools projected every turn with their schemas (the stable core); every
/// other host tool is deferred: named in `tool.search`, hydrated with its
/// schema only after discovery (REQ-EV-0177 lazy tool/schema context).
pub const CORE_TOOLS: &[&str] = &[
    "shell.exec",
    "shell.start",
    "shell.read",
    "shell.cancel",
    "search.retrieve",
    "search.exact",
    "context.pack",
    "skill.load",
];
/// Namespaces that are always core.
pub const CORE_NAMESPACES: &[&str] = &["fs", "change"];

/// The toolset (namespace) of a tool name.
#[must_use]
pub fn toolset_of(name: &str) -> &str {
    name.split('.').next().unwrap_or(name)
}

/// Whether a host tool is deferred until discovered.
#[must_use]
pub fn is_deferred(name: &str) -> bool {
    !CORE_TOOLS.contains(&name) && !CORE_NAMESPACES.contains(&toolset_of(name))
}

/// The workspace paths a write tool call targets, from its arguments.
#[must_use]
pub fn write_targets(tool_name: &str, arguments_json: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(arguments_json) else {
        return vec![];
    };
    match tool_name {
        "change.apply" => v["path"]
            .as_str()
            .map(|p| vec![p.to_owned()])
            .unwrap_or_default(),
        "change.batch" => v["ops"]
            .as_array()
            .map(|ops| {
                ops.iter()
                    .filter_map(|o| o["path"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        _ => vec![],
    }
}

/// Tool names that write the workspace (need a plan first).
pub const WRITE_TOOLS: &[&str] = &[
    "change.apply",
    "change.batch",
    "git.worktree.create",
    "git.worktree.close",
];

impl HarnessState {
    /// Check a turn may start; `Err` names the exhausted budget.
    pub fn check_turn_budget(&self) -> Result<(), Exhausted> {
        // Turns the children hold count against the parent (REQ-PX-116).
        let turns = u64::from(self.turns.saturating_sub(self.window_turn_base))
            .saturating_add(self.children_held.turns);
        if turns >= u64::from(self.budgets.max_turns) {
            return Err(Exhausted {
                budget: "max_turns".into(),
                limit: u64::from(self.budgets.max_turns),
                used: turns,
            });
        }
        // The tool-call window is judged at the same boundary, so the run
        // ends cleanly as BUDGET_EXHAUSTED instead of meeting a refusal on
        // every call it tries.
        self.check_tool_budget()?;
        // The round boundary is where cost and wall clock are judged, on
        // every path (a direct run included): the spend of the round that
        // just ended is on the log by now.
        if let Some(cap) = self.budgets.max_cost_minor {
            if self.cost_unmetered_calls > 0 {
                return Err(Exhausted {
                    budget: "cost_unmetered".into(),
                    limit: 0,
                    used: u64::from(self.cost_unmetered_calls),
                });
            }
            let used = self
                .cost_minor
                .saturating_add(self.children_held.cost_minor);
            if used >= cap {
                return Err(Exhausted {
                    budget: "max_cost_minor".into(),
                    limit: cap,
                    used,
                });
            }
        }
        if let Some(cap) = self.budgets.max_wall_ms
            && self.wall_ms >= cap
        {
            return Err(Exhausted {
                budget: "max_wall_ms".into(),
                limit: cap,
                used: self.wall_ms,
            });
        }
        if self.no_progress_turns >= self.budgets.max_consecutive_no_progress_turns {
            return Err(Exhausted {
                budget: "max_consecutive_no_progress_turns".into(),
                limit: u64::from(self.budgets.max_consecutive_no_progress_turns),
                used: u64::from(self.no_progress_turns),
            });
        }
        Ok(())
    }

    /// Check a tool call may run.
    pub fn check_tool_budget(&self) -> Result<(), Exhausted> {
        let calls = u64::from(self.tool_calls.saturating_sub(self.window_tool_base))
            .saturating_add(self.children_held.tool_calls);
        if calls >= u64::from(self.budgets.max_tool_calls) {
            return Err(Exhausted {
                budget: "max_tool_calls".into(),
                limit: u64::from(self.budgets.max_tool_calls),
                used: calls,
            });
        }
        Ok(())
    }

    /// Whether the plan's declared files have all been written (PX-145): a
    /// directory entry (ending in `/`) is covered by any write under it. A plan
    /// that names no file has nothing left to wait for.
    #[must_use]
    pub fn plan_edits_complete(&self) -> bool {
        let Some(plan) = &self.plan else {
            return true;
        };
        plan.expected_files.iter().all(|f| {
            if f.ends_with('/') {
                self.written_paths.iter().any(|w| w.starts_with(f.as_str()))
            } else {
                self.written_paths.iter().any(|w| w == f)
            }
        })
    }

    /// Open the next window of turns and tool calls: the ones spent so far no
    /// longer count against the budgets. `false` (and nothing changes) once
    /// the task has had [`MAX_BUDGET_WINDOWS`].
    pub fn open_budget_window(&mut self) -> bool {
        if self.budget_windows + 1 >= MAX_BUDGET_WINDOWS {
            return false;
        }
        self.budget_windows += 1;
        self.window_turn_base = self.turns;
        self.window_tool_base = self.tool_calls;
        true
    }

    /// Harness rule for a tool the model requested (before the kernel sees it).
    pub fn check_tool(&self, tool_name: &str) -> Result<(), HarnessRefusal> {
        if WRITE_TOOLS.contains(&tool_name) && self.plan.is_none() {
            return Err(HarnessRefusal::PlanRequired);
        }
        Ok(())
    }

    /// Open verification failure signatures (`verify:` entries).
    #[must_use]
    pub fn open_verify_signatures(&self) -> Vec<String> {
        self.open_failures
            .iter()
            .filter(|f| f.starts_with("verify:"))
            .cloned()
            .collect()
    }

    /// Resolve a check id or a full signature to an open signature.
    #[must_use]
    pub fn resolve_signature(&self, given: &str) -> Option<String> {
        let g = given.trim();
        self.open_verify_signatures().into_iter().find(|s| {
            s == g
                || s == &format!("verify:{g}")
                || s.strip_prefix("verify:")
                    .is_some_and(|rest| rest.starts_with(&format!("{g}:")))
        })
    }

    /// docs/28 §5 (PX-039): a goal that reports a failure must reproduce it
    /// before a fix transaction; an unreproduced failure is never silently
    /// treated as reproduced — the plan has to state the limitation.
    pub fn check_reproduction(&self) -> Result<(), HarnessRefusal> {
        if !self.repair_policy.reproduction_required || !self.goal_reports_failure {
            return Ok(());
        }
        match self.reproduction.as_deref() {
            Some("REPRODUCED" | "WAIVED") => Ok(()),
            Some(other) => Err(HarnessRefusal::ReproductionRequired {
                status: other.to_owned(),
                next: "run verify.run again with a reproduction command, or revise the plan stating the failure is UNREPRODUCED and why the change is still right".into(),
            }),
            // No verification has run yet: the mandatory BASELINE runs before
            // the first write and decides (docs/64 §1).
            None if !self.baseline_recorded => Ok(()),
            None => Err(HarnessRefusal::ReproductionRequired {
                status: "NOT_ATTEMPTED".into(),
                next: "run verify.run so the reported failure is reproduced as evidence".into(),
            }),
        }
    }

    /// Record what a verification run said about the reported failure.
    /// Returns the status when it changed.
    pub fn record_reproduction(&mut self, any_failing: bool) -> Option<&'static str> {
        if !self.repair_policy.reproduction_required
            || !self.goal_reports_failure
            || matches!(self.reproduction.as_deref(), Some("REPRODUCED" | "WAIVED"))
        {
            return None;
        }
        let status = if any_failing {
            "REPRODUCED"
        } else {
            "UNREPRODUCED"
        };
        if self.reproduction.as_deref() == Some(status) {
            return None;
        }
        self.reproduction = Some(status.to_owned());
        Some(status)
    }

    /// The plan states the failure could not be reproduced: the limitation is
    /// recorded and the fix may proceed (docs/28 §5).
    pub fn waive_reproduction(&mut self, outcome: &str, reason: &str) -> bool {
        if self.reproduction.as_deref() != Some("UNREPRODUCED") {
            return false;
        }
        let text = format!("{outcome} {reason}").to_ascii_lowercase();
        if text.contains("unreproduc") || text.contains("could not reproduce") {
            self.reproduction = Some("WAIVED".to_owned());
            true
        } else {
            false
        }
    }

    /// docs/28 §5: after a failed verification a change needs a recorded
    /// repair attempt first.
    pub fn check_repair_gate(&self) -> Result<(), HarnessRefusal> {
        let open = self.open_verify_signatures();
        if !open.is_empty() && self.pending_attempt.is_none() {
            return Err(HarnessRefusal::RepairAttemptRequired { signatures: open });
        }
        Ok(())
    }

    /// Record a new attempt or refuse it with the escalation reason (docs/28 §5:
    /// equivalent hypothesis, per-signature bound, per-task bound).
    pub fn start_attempt(
        &mut self,
        failure_signature: &str,
        hypothesis: &str,
        evidence_refs: Vec<String>,
        intended_fix: &str,
        start_revision: u64,
    ) -> Result<&RepairAttempt, RepairEscalation> {
        // (the attempt's start fingerprint is filled in when it concludes)
        let fp = hypothesis_fingerprint(hypothesis);
        let on_sig: Vec<&RepairAttempt> = self
            .repair_attempts
            .iter()
            .filter(|a| a.failure_signature == failure_signature)
            .collect();
        let attempts = on_sig.len() as u32;
        if on_sig.iter().any(|a| a.hypothesis_fingerprint == fp) {
            return Err(RepairEscalation {
                failure_signature: failure_signature.into(),
                reason: "equivalent hypothesis already attempted for this failure signature".into(),
                attempts,
            });
        }
        if attempts >= self.repair_policy.max_attempts_per_signature {
            return Err(RepairEscalation {
                failure_signature: failure_signature.into(),
                reason: format!(
                    "max_attempts_per_signature ({}) exhausted",
                    self.repair_policy.max_attempts_per_signature
                ),
                attempts,
            });
        }
        if self.repair_attempts.len() as u32 >= self.repair_policy.max_attempts_per_task {
            return Err(RepairEscalation {
                failure_signature: failure_signature.into(),
                reason: format!(
                    "max_attempts_per_task ({}) exhausted",
                    self.repair_policy.max_attempts_per_task
                ),
                attempts,
            });
        }
        let ordinal = self.repair_attempts.len() as u32 + 1;
        self.repair_attempts.push(RepairAttempt {
            attempt_ordinal: ordinal,
            failure_signature: failure_signature.into(),
            hypothesis: hypothesis.into(),
            hypothesis_fingerprint: fp,
            evidence_refs,
            intended_fix: intended_fix.into(),
            start_revision,
            outcome: None,
            change_fingerprint: None,
            start_fingerprint: None,
        });
        self.pending_attempt = Some(ordinal);
        Ok(self.repair_attempts.last().expect("pushed"))
    }

    /// Conclude the pending attempt from the verification signatures before
    /// and after it. Returns the outcome and, when the loop must stop, the
    /// escalation (oscillation / equivalent change, too many WORSENED).
    pub fn conclude_attempt(
        &mut self,
        before: &[String],
        after: &[String],
        change_fingerprint: &str,
        start_fingerprint: &str,
    ) -> Option<(u32, String, Option<RepairEscalation>)> {
        let ordinal = self.pending_attempt.take()?;
        let idx = self
            .repair_attempts
            .iter()
            .position(|a| a.attempt_ordinal == ordinal)?;
        let target = self.repair_attempts[idx].failure_signature.clone();
        let target_gone = !after.contains(&target);
        let new_failures = after.iter().any(|s| !before.contains(s));
        let outcome = match (target_gone, new_failures) {
            (true, false) => "RESOLVED",
            (true, true) => "PARTIAL",
            (false, false) => "UNCHANGED",
            (false, true) => "WORSENED",
        };
        let equivalent_change = !change_fingerprint.is_empty()
            && self.repair_attempts[..idx]
                .iter()
                .any(|a| a.change_fingerprint.as_deref() == Some(change_fingerprint));
        // Oscillation (docs/28 §5): the change puts the workspace back into a
        // state a previous attempt started from.
        let oscillating = !change_fingerprint.is_empty()
            && self.repair_attempts[..idx]
                .iter()
                .any(|a| a.start_fingerprint.as_deref() == Some(change_fingerprint));
        self.repair_attempts[idx].outcome = Some(outcome.into());
        self.repair_attempts[idx].change_fingerprint = Some(change_fingerprint.into());
        self.repair_attempts[idx].start_fingerprint = Some(start_fingerprint.into());
        let worsened = self
            .repair_attempts
            .iter()
            .filter(|a| a.outcome.as_deref() == Some("WORSENED"))
            .count() as u32;
        let attempts = self
            .repair_attempts
            .iter()
            .filter(|a| a.failure_signature == target)
            .count() as u32;
        let escalation = if equivalent_change {
            Some(RepairEscalation {
                failure_signature: target,
                reason: "the attempt's change is equivalent to a prior attempt's (no progress)"
                    .into(),
                attempts,
            })
        } else if oscillating {
            Some(RepairEscalation {
                failure_signature: target,
                reason: "the attempt reverts a prior attempt's change (oscillation)".into(),
                attempts,
            })
        } else if worsened > self.repair_policy.max_worsened_before_escalation {
            Some(RepairEscalation {
                failure_signature: target,
                reason: format!(
                    "{worsened} WORSENED attempts exceed max_worsened_before_escalation ({})",
                    self.repair_policy.max_worsened_before_escalation
                ),
                attempts,
            })
        } else {
            None
        };
        Some((ordinal, outcome.into(), escalation))
    }

    /// A write must stay inside the current plan's expected files (docs/28
    /// §3): a path outside it is refused until a `plan.update` declares it
    /// Whether this task may edit a file in `language` (PX-029): a language
    /// the product claims a tier for is editable; one it claims nothing about
    /// needs the user's per-task opt-in.
    #[must_use]
    pub fn may_edit_language(&self, language: &str) -> bool {
        self.unsupported_language_opt_in
            .iter()
            .any(|l| l == language || l == "*")
    }

    /// (the `PlanRevised` event carries the scope delta). An expected entry
    /// ending in `/` covers a directory.
    pub fn check_write(&self, path: &str) -> Result<(), HarnessRefusal> {
        if !self.write_scope.is_empty()
            && modbit_domain::agent::write_scopes_overlap(&self.write_scope, &[path.to_owned()])
                .is_empty()
        {
            return Err(HarnessRefusal::WriteScopeDenied {
                path: path.to_owned(),
                write_scope: self.write_scope.clone(),
            });
        }
        let Some(plan) = &self.plan else {
            return Err(HarnessRefusal::PlanRequired);
        };
        let covered = plan
            .expected_files
            .iter()
            .any(|e| e == path || (e.ends_with('/') && path.starts_with(e.as_str())) || e == "*");
        if !covered {
            return Err(HarnessRefusal::PlanRevisionRequired {
                path: path.to_owned(),
                plan_version: plan.version,
            });
        }
        // Scope policy (docs/28 §3): the plan may declare it, but expanding
        // beyond the original write set is bounded, not merely transparent.
        if self.original_write_set.iter().any(|f| f == path)
            || self.scope_unlocked.iter().any(|f| f == path)
        {
            return Ok(());
        }
        let revisions = plan.version.saturating_sub(1);
        let out_of_plan = u32::try_from(self.out_of_plan_files.len()).unwrap_or(u32::MAX);
        let mut reasons = Vec::new();
        if self.scope_policy.always_ask(path) {
            reasons.push("always_ask_paths match".to_owned());
        }
        if out_of_plan >= self.scope_policy.max_out_of_plan_files_without_question {
            reasons.push(format!(
                "{out_of_plan} file(s) already written outside the original plan (bound {})",
                self.scope_policy.max_out_of_plan_files_without_question
            ));
        }
        if revisions > self.scope_policy.max_plan_revisions_without_question {
            reasons.push(format!(
                "{revisions} plan revision(s) (bound {})",
                self.scope_policy.max_plan_revisions_without_question
            ));
        }
        if reasons.is_empty() {
            Ok(())
        } else {
            Err(HarnessRefusal::ScopeQuestionRequired {
                path: path.to_owned(),
                reason: reasons.join("; "),
                out_of_plan_files: out_of_plan,
                plan_revisions: revisions,
            })
        }
    }

    /// Counters the scope metric is measured with (docs/63): always against
    /// the original plan, never against the latest revision.
    #[must_use]
    pub fn scope_counters(&self) -> (u32, u32) {
        (
            u32::try_from(self.out_of_plan_files.len()).unwrap_or(u32::MAX),
            self.plan
                .as_ref()
                .map_or(0, |p| p.version.saturating_sub(1)),
        )
    }

    /// Record a plan (first call freezes the original write set).
    pub fn record_plan(&mut self, mut plan: Plan) -> (u32, Vec<String>, Vec<String>) {
        let version = self.plan.as_ref().map(|p| p.version + 1).unwrap_or(1);
        plan.version = version;
        let (added, removed) = match &self.plan {
            None => {
                self.original_write_set = plan.expected_files.clone();
                (plan.expected_files.clone(), vec![])
            }
            Some(prev) => (
                plan.expected_files
                    .iter()
                    .filter(|f| !prev.expected_files.contains(f))
                    .cloned()
                    .collect(),
                prev.expected_files
                    .iter()
                    .filter(|f| !plan.expected_files.contains(f))
                    .cloned()
                    .collect(),
            ),
        };
        self.plan = Some(plan);
        (version, added, removed)
    }

    /// Note a write to `path`; returns true when it is outside the original write set.
    pub fn note_write(&mut self, path: &str) -> bool {
        self.unverified_write = true;
        if !self.written_paths.iter().any(|p| p == path) {
            self.written_paths.push(path.to_owned());
        }
        let outside = !self.original_write_set.iter().any(|f| f == path);
        if outside && !self.out_of_plan_files.iter().any(|f| f == path) {
            self.out_of_plan_files.push(path.to_owned());
        }
        outside
    }

    /// Completion handshake (docs/14 contract 11, docs/28 PX-019).
    pub fn check_completion(&self, unresolved: u32) -> Result<(), HarnessRefusal> {
        if self.plan.is_none() {
            return Err(HarnessRefusal::PlanRequired);
        }
        if unresolved > 0 {
            return Err(HarnessRefusal::UnresolvedFindings { unresolved });
        }
        if !self.open_failures.is_empty() {
            return Err(HarnessRefusal::OpenFailures {
                failures: self.open_failures.clone(),
            });
        }
        if !self.open_flags.is_empty() {
            return Err(HarnessRefusal::OpenFlags {
                flags: self.open_flags.clone(),
            });
        }
        Ok(())
    }

    /// Resolve FLAG findings whose paths the plan now declares.
    pub fn resolve_flags_by_plan(&mut self) {
        if let Some(plan) = &self.plan {
            let files = plan.expected_files.clone();
            self.open_flags
                .retain(|f| !files.iter().any(|p| f.contains(p.as_str())));
        }
    }
}

/// A tool withheld from the projection, and why (docs/16, M5.1).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WithheldTool {
    /// Tool name.
    pub name: String,
    /// `DECLARE_WRITES` | `DECLARE_PROTECTED_EFFECT` | `REVIEWER_LEG` |
    /// `POLICY_DENIED` (REQ-EV-0041).
    pub reason: String,
    /// What to do.
    pub how: String,
}

/// What the active node has declared (docs/16 "only tools authorized and
/// likely useful for the active node"): derived from the plan, per leg role.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionScope {
    /// The plan declares files it will change.
    pub writes_declared: bool,
    /// Protected effects the plan declares (tool names, toolsets or
    /// capability ids).
    pub protected_declared: Vec<String>,
    /// `solver` | `reviewer` | `reviser` (docs/16: a reviewer leg gets
    /// read-only tools plus reversible writes and process execution scoped
    /// to its disposable worktree, never a protected effect).
    pub leg_role: String,
}

impl HarnessState {
    /// The projection scope this turn compiles under.
    #[must_use]
    pub fn projection_scope(&self, leg_role: &str) -> ProjectionScope {
        ProjectionScope {
            writes_declared: self
                .plan
                .as_ref()
                .is_some_and(|p| !p.expected_files.is_empty()),
            protected_declared: self
                .plan
                .as_ref()
                .map(|p| p.protected_effects.clone())
                .unwrap_or_default(),
            leg_role: leg_role.into(),
        }
    }
}

/// Whether a declared protected effect names this tool: exact name, a
/// toolset prefix (`git.worktree` covers `git.worktree.close`), or one of
/// the tool's capability ids.
fn declares(declared: &[String], name: &str, capabilities: &[String]) -> bool {
    declared.iter().any(|d| {
        let d = d.trim();
        !d.is_empty()
            && (d == name
                || name.starts_with(&format!("{d}."))
                || capabilities.iter().any(|c| c == d))
    })
}

/// Decide whether a registry tool is projected for the active node
/// (docs/16 "Dynamic task-scoped projection", REQ-EV-0096 as built in M5.1).
/// Read-only tools always are; a file-writing tool needs the plan to have
/// declared files; a protected, external, secret or destructive tool needs
/// the plan to have declared that effect; a reviewer leg sees read-only
/// tools and reversible writes (its worktree is disposable) and never a
/// protected class. The Capability Kernel is the boundary either way —
/// projection decides what the model is offered.
///
/// # Errors
/// The tool is withheld, with the reason and what to declare.
pub fn project(
    name: &str,
    effect_class: EffectClass,
    capabilities: &[String],
    scope: &ProjectionScope,
) -> Result<(), WithheldTool> {
    let writes_files = capabilities.iter().any(|c| c == "fs.write");
    match effect_class {
        EffectClass::ReadOnly => Ok(()),
        EffectClass::ReversibleWrite if scope.leg_role == "reviewer" => Ok(()),
        EffectClass::ReversibleWrite => {
            if writes_files && !scope.writes_declared {
                Err(WithheldTool {
                    name: name.into(),
                    reason: "DECLARE_WRITES".into(),
                    how: "declare the files you will change in `plan.update` (`expected_files`); write tools are projected from the next turn on".into(),
                })
            } else {
                Ok(())
            }
        }
        EffectClass::ProtectedWrite
        | EffectClass::ExternalSideEffect
        | EffectClass::SecretAccess
        | EffectClass::Destructive => {
            if scope.leg_role == "reviewer" {
                return Err(WithheldTool {
                    name: name.into(),
                    reason: "REVIEWER_LEG".into(),
                    how: "a reviewer leg never causes protected, external, secret or destructive effects".into(),
                });
            }
            if declares(&scope.protected_declared, name, capabilities) {
                Ok(())
            } else {
                Err(WithheldTool {
                    name: name.into(),
                    reason: "DECLARE_PROTECTED_EFFECT".into(),
                    how: format!(
                        "declare `{name}` (or its toolset) in `plan.update` (`protected_effects`); it is projected from the next turn on and still needs its approval"
                    ),
                })
            }
        }
    }
}

/// A failure signature normalized from a command/test observation
/// (docs/28 §5: failing check, error class, stable message fingerprint).
#[must_use]
pub fn failure_signature(tool_name: &str, error_code: &str, excerpt: &str) -> String {
    let fingerprint: String = excerpt
        .lines()
        .filter(|l| !l.trim().is_empty())
        .take(3)
        .collect::<Vec<_>>()
        .join("|");
    let h = hex::encode(Sha256::digest(fingerprint.as_bytes()));
    format!("{tool_name}:{error_code}:{}", &h[..12])
}

/// Bounded observation with declared truncation (docs/14 contract 2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observation {
    /// Text the model receives.
    pub text: String,
    /// Bytes of the full structured output.
    pub bytes_total: usize,
    /// Bytes included inline.
    pub bytes_included: usize,
    /// Whether anything was omitted.
    pub truncated: bool,
}

/// Build the observation the model sees for one tool result.
#[must_use]
pub fn observe(
    status: &str,
    error_code: Option<&str>,
    error_message: Option<&str>,
    structured_output: &str,
    stdout_ref: Option<&str>,
    result_ref: &str,
    ceiling_bytes: usize,
) -> Observation {
    observe_streams(
        status,
        error_code,
        error_message,
        structured_output,
        stdout_ref,
        None,
        result_ref,
        ceiling_bytes,
    )
}

/// [`observe`] for a result with both output streams: the `stderr_ref` is
/// named in the header beside the `stdout_ref`, so a cut of the structured
/// output at the ceiling never hides that stderr exists or where the whole of
/// it is (FIX-10: compiler errors and stack traces are on stderr; the
/// `stderr_preview` itself rides in the structured output).
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn observe_streams(
    status: &str,
    error_code: Option<&str>,
    error_message: Option<&str>,
    structured_output: &str,
    stdout_ref: Option<&str>,
    stderr_ref: Option<&str>,
    result_ref: &str,
    ceiling_bytes: usize,
) -> Observation {
    let total = structured_output.len();
    let included = total.min(ceiling_bytes);
    let mut cut = included;
    while cut > 0 && !structured_output.is_char_boundary(cut) {
        cut -= 1;
    }
    let body = &structured_output[..cut];
    let mut text = format!("status: {status}\n");
    if let Some(c) = error_code {
        text.push_str(&format!("error_code: {c}\n"));
    }
    if let Some(m) = error_message {
        text.push_str(&format!("error: {m}\n"));
    }
    text.push_str(&format!("bytes_total: {total}\nbytes_included: 0..{cut}\n"));
    if cut < total {
        text.push_str(&format!(
            "omitted: {cut}..{total} (page the full result with artifact.range on result_ref {result_ref})\n"
        ));
    }
    if let Some(s) = stdout_ref {
        text.push_str(&format!("stdout_ref: {s}\n"));
    }
    if let Some(s) = stderr_ref {
        text.push_str(&format!("stderr_ref: {s}\n"));
    }
    text.push_str("output:\n");
    text.push_str(body);
    Observation {
        text,
        bytes_total: total,
        bytes_included: cut,
        truncated: cut < total,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A run's state after `turn` turns of a long task: every verification
    /// pass adds checks and failures, every failed fix adds an attempt.
    fn long_run(turn: usize) -> HarnessState {
        let mut h = HarnessState {
            turns: u32::try_from(turn).unwrap(),
            ..HarnessState::default()
        };
        h.baseline_checks = (0..turn * 30)
            .map(|n| {
                (
                    format!("cargo:crate_{n}::tests::check_{n}"),
                    if n % 7 == 0 { "FAIL" } else { "PASS" }.to_owned(),
                )
            })
            .collect();
        h.baseline_failing = h
            .baseline_checks
            .iter()
            .filter(|(_, s)| s == "FAIL")
            .map(|(id, _)| id.clone())
            .collect();
        h.open_failures = (0..turn * 2)
            .map(|n| format!("verify:cargo:t.rs::f{n}:abcd"))
            .collect();
        h.out_of_plan_files = (0..turn).map(|n| format!("src/extra{n}.rs")).collect();
        h.repair_attempts = (0..turn)
            .map(|n| RepairAttempt {
                attempt_ordinal: u32::try_from(n + 1).unwrap(),
                failure_signature: "verify:cargo:t.rs::a:abcd".into(),
                hypothesis: "the guard is missing ".repeat(turn),
                evidence_refs: (0..turn).map(|e| format!("obj{e}")).collect(),
                ..RepairAttempt::default()
            })
            .collect();
        h
    }

    /// Audit C defect 2 (FIX-13): the lists that grow with a run no longer
    /// grow the request. After 50 turns of accumulation the model-facing
    /// state is bounded, says what it left out, and keeps what matters.
    #[test]
    fn the_prompt_view_is_bounded_across_fifty_turns_and_says_what_it_omits() {
        let sizes: Vec<usize> = (1..=50)
            .map(|turn| {
                let view = long_run(turn).prompt_view();
                modbit_prompt_bound(&view).to_string().len()
            })
            .collect();
        let plateau = sizes[10..].iter().copied().max().unwrap();
        assert!(
            sizes[49] <= sizes[10] * 3 / 2,
            "turn 50 is not much larger than turn 11: {sizes:?}"
        );
        assert!(plateau < 40 * 1024, "{plateau} bytes");
        // The unbounded state, for scale: what every turn used to carry.
        let raw = serde_json::to_string(&long_run(50)).unwrap().len();
        assert!(raw > 5 * plateau, "{raw} vs {plateau}");

        let h = long_run(50);
        let v = h.prompt_view();
        // Failing checks come first; the rest is counted by status.
        let checks = v["baseline_checks"].as_array().unwrap();
        assert_eq!(checks.len(), VIEW_BASELINE_CHECKS);
        assert!(checks.iter().all(|c| c[1] == "FAIL"), "{checks:?}");
        let s = &v["baseline_checks_summary"];
        assert_eq!(s["total"], 1500);
        assert_eq!(s["omitted"], 1500 - VIEW_BASELINE_CHECKS);
        assert_eq!(s["by_status"]["FAIL"], 215);
        assert_eq!(s["by_status"]["PASS"], 1285);
        // The newest attempts are shown, older ones counted.
        let attempts = v["repair_attempts"].as_array().unwrap();
        assert_eq!(attempts.len(), VIEW_REPAIR_ATTEMPTS);
        assert_eq!(attempts.last().unwrap()["attempt_ordinal"], 50);
        assert_eq!(attempts[0]["attempt_ordinal"], 47);
        assert_eq!(v["repair_attempts_summary"]["omitted"], 46);
        // Histories keep their newest entries and say how many went.
        let open = v["open_failures"].as_array().unwrap();
        assert_eq!(open.len(), VIEW_LIST);
        assert_eq!(open.last().unwrap(), "verify:cargo:t.rs::f99:abcd");
        assert_eq!(v["open_failures_omitted"], 100 - VIEW_LIST);
        assert_eq!(v["out_of_plan_files_omitted"], 50 - VIEW_LIST);
        assert_eq!(v["baseline_failing"].as_array().unwrap().len(), VIEW_LIST);
        assert_eq!(v["baseline_failing_omitted"], 215 - VIEW_LIST);
        // The state itself is untouched: the view bounds only the prompt.
        assert_eq!(h.baseline_checks.len(), 1500);
        assert_eq!(h.repair_attempts.len(), 50);
        // A short run is shown whole, with no markers.
        let small = long_run(0).prompt_view();
        assert!(small.get("baseline_checks_summary").is_none());
        assert!(small.get("repair_attempts_summary").is_none());
        assert!(small.get("open_failures_omitted").is_none());
    }

    /// The compiler bounds the view again (nested lists, long strings); this
    /// mirrors that final pass for the size assertion without a dependency
    /// on the compiler crate.
    fn modbit_prompt_bound(v: &serde_json::Value) -> serde_json::Value {
        match v {
            serde_json::Value::Array(a) => serde_json::Value::Array(
                a.iter()
                    .take(24)
                    .map(modbit_prompt_bound)
                    .collect::<Vec<_>>(),
            ),
            serde_json::Value::Object(m) => serde_json::Value::Object(
                m.iter()
                    .map(|(k, v)| (k.clone(), modbit_prompt_bound(v)))
                    .collect(),
            ),
            serde_json::Value::String(s) => {
                serde_json::Value::String(s.chars().take(400).collect())
            }
            other => other.clone(),
        }
    }

    #[test]
    fn repair_loop_records_attempts_and_escalates_on_equivalence_bounds_and_worsening() {
        let mut h = HarnessState::default();
        h.open_failures.push("verify:cargo:t.rs::a:abcd".into());
        assert!(matches!(
            h.check_repair_gate(),
            Err(HarnessRefusal::RepairAttemptRequired { .. })
        ));
        assert_eq!(
            h.resolve_signature("cargo:t.rs::a").as_deref(),
            Some("verify:cargo:t.rs::a:abcd")
        );
        assert_eq!(h.resolve_signature("other"), None);
        let sig = "verify:cargo:t.rs::a:abcd";
        let a = h
            .start_attempt(sig, "Reject the zero quantity", vec![], "guard", 3)
            .unwrap();
        assert_eq!((a.attempt_ordinal, a.start_revision), (1, 3));
        assert!(
            h.check_repair_gate().is_ok(),
            "pending attempt admits the change"
        );
        // Equivalent wording is refused.
        let e = h
            .start_attempt(sig, "reject zero quantity!", vec![], "x", 4)
            .unwrap_err();
        assert!(e.reason.contains("equivalent"));
        // WORSENED: the target stays and a new failure appears.
        let (o, outcome, esc) = h
            .conclude_attempt(
                &[sig.into()],
                &[sig.into(), "verify:other:1".into()],
                "fp-1",
                "start-1",
            )
            .unwrap();
        assert_eq!((o, outcome.as_str(), esc.is_none()), (1, "WORSENED", true));
        assert!(h.pending_attempt.is_none());
        // Second attempt, different hypothesis; an equivalent change escalates.
        h.start_attempt(sig, "Parse before validating", vec![], "y", 5)
            .unwrap();
        let (_, outcome, esc) = h
            .conclude_attempt(&[sig.into()], &[sig.into()], "fp-1", "start-2")
            .unwrap();
        assert_eq!(outcome, "UNCHANGED");
        assert!(esc.unwrap().reason.contains("equivalent"));
        // The per-signature bound (2) is exhausted.
        let e = h
            .start_attempt(sig, "Something new", vec![], "z", 6)
            .unwrap_err();
        assert!(e.reason.contains("max_attempts_per_signature"), "{e:?}");
        // RESOLVED when the target is gone and nothing new failed.
        let mut h2 = HarnessState::default();
        h2.start_attempt(sig, "h", vec![], "f", 1).unwrap();
        let (_, outcome, esc) = h2
            .conclude_attempt(&[sig.into()], &[], "fp-9", "start-9")
            .unwrap();
        assert_eq!((outcome.as_str(), esc.is_none()), ("RESOLVED", true));
        assert_eq!(
            hypothesis_fingerprint("The parser accepts zero; reject it"),
            "accepts parser reject zero"
        );
    }

    #[test]
    fn repair_policy_defaults_are_versioned_reproduction_gates_fixes_and_oscillation_escalates() {
        // PX-039: the Alpha defaults live in the versioned policy, and the
        // no-progress bound is the same number the budgets use.
        let p = RepairPolicy::default();
        assert_eq!(
            (
                p.max_attempts_per_signature,
                p.max_attempts_per_task,
                p.max_worsened_before_escalation,
                p.reproduction_required,
                p.max_consecutive_no_progress_turns
            ),
            (2, 12, 1, true, 3)
        );
        assert_eq!(
            Budgets::default().max_consecutive_no_progress_turns,
            p.max_consecutive_no_progress_turns
        );
        // Reproduction first: a goal that reports a failure gates the fix.
        assert!(goal_reports_failure("parse_quantity fails on zero"));
        assert!(!goal_reports_failure("add a helper for totals"));
        let mut r = HarnessState {
            goal_reports_failure: true,
            ..HarnessState::default()
        };
        assert!(
            r.check_reproduction().is_ok(),
            "the mandatory baseline has not run yet; it decides"
        );
        r.baseline_recorded = true;
        assert!(matches!(
            r.check_reproduction(),
            Err(HarnessRefusal::ReproductionRequired { .. })
        ));
        assert_eq!(r.record_reproduction(false), Some("UNREPRODUCED"));
        assert!(
            r.check_reproduction().is_err(),
            "unreproduced is never silently reproduced"
        );
        assert!(
            !r.waive_reproduction("fix it", "because"),
            "a bare plan does not waive it"
        );
        assert!(r.waive_reproduction(
            "fix it",
            "the failure is UNREPRODUCED locally; the guard is still right"
        ));
        assert!(r.check_reproduction().is_ok());
        let mut r2 = HarnessState {
            goal_reports_failure: true,
            ..HarnessState::default()
        };
        assert_eq!(r2.record_reproduction(true), Some("REPRODUCED"));
        assert!(r2.check_reproduction().is_ok());
        // Oscillation: a change that returns to a prior attempt's start state.
        let mut o = HarnessState::default();
        o.open_failures.push("verify:x:1".into());
        o.start_attempt("verify:x:1", "first", vec![], "f", 1)
            .unwrap();
        o.conclude_attempt(
            &["verify:x:1".into()],
            &["verify:x:1".into()],
            "state-b",
            "state-a",
        )
        .unwrap();
        o.start_attempt("verify:x:1", "second different", vec![], "f", 2)
            .unwrap();
        let (_, _, esc) = o
            .conclude_attempt(
                &["verify:x:1".into()],
                &["verify:x:1".into()],
                "state-a",
                "state-b",
            )
            .unwrap();
        assert!(esc.unwrap().reason.contains("oscillation"));
    }

    #[test]
    fn plan_gates_writes_and_completion_needs_clean_state() {
        let mut h = HarnessState::default();
        assert_eq!(
            h.check_tool("change.apply"),
            Err(HarnessRefusal::PlanRequired)
        );
        assert_eq!(h.check_tool("fs.read"), Ok(()));
        let (v, added, _) = h.record_plan(Plan {
            outcome: "x".into(),
            expected_files: vec!["a.rs".into()],
            ..Default::default()
        });
        assert_eq!((v, added.len()), (1, 1));
        assert_eq!(h.check_tool("change.apply"), Ok(()));
        assert!(!h.note_write("a.rs"));
        assert!(h.note_write("b.rs"));
        // PX-016: writes outside the current plan are refused until revised.
        assert!(h.check_write("a.rs").is_ok());
        assert!(matches!(
            h.check_write("b.rs"),
            Err(HarnessRefusal::PlanRevisionRequired { .. })
        ));
        let (v, added, _) = h.record_plan(Plan {
            outcome: "o".into(),
            expected_files: vec!["a.rs".into(), "b.rs".into(), "docs/".into()],
            ..Plan::default()
        });
        assert_eq!((v, added), (2, vec!["b.rs".to_owned(), "docs/".to_owned()]));
        assert!(h.check_write("b.rs").is_ok() && h.check_write("docs/x.md").is_ok());
        assert!(h.check_write("src/z.rs").is_err());
        assert_eq!(
            write_targets("change.batch", r#"{"ops":[{"path":"x"},{"path":"y"}]}"#),
            ["x", "y"]
        );
        let (v, added, removed) = h.record_plan(Plan {
            outcome: "x".into(),
            expected_files: vec!["b.rs".into()],
            ..Default::default()
        });
        assert_eq!(
            (v, added, removed),
            (3, vec![], vec!["a.rs".to_owned(), "docs/".to_owned()])
        );
        assert_eq!(
            h.original_write_set,
            vec!["a.rs".to_owned()],
            "original set is frozen"
        );
        h.open_failures.push("test.run:FAILED:abc".into());
        assert!(matches!(
            h.check_completion(0),
            Err(HarnessRefusal::OpenFailures { .. })
        ));
        h.open_failures.clear();
        assert!(matches!(
            h.check_completion(2),
            Err(HarnessRefusal::UnresolvedFindings { unresolved: 2 })
        ));
        assert_eq!(h.check_completion(0), Ok(()));
        h.budgets.max_turns = 1;
        h.turns = 1;
        assert_eq!(h.check_turn_budget().unwrap_err().budget, "max_turns");
    }

    #[test]
    fn a_window_of_turns_and_tool_calls_can_be_reopened_a_bounded_number_of_times() {
        let mut h = HarnessState::default();
        assert_eq!(
            (h.budgets.max_turns, h.budgets.max_tool_calls),
            (DEFAULT_MAX_TURNS, DEFAULT_MAX_TOOL_CALLS)
        );
        h.budgets.max_turns = 10;
        h.budgets.max_tool_calls = 20;
        h.turns = 10;
        assert_eq!(h.check_turn_budget().unwrap_err().budget, "max_turns");
        // The tool-call window is judged at the turn boundary too.
        h.turns = 3;
        h.tool_calls = 20;
        assert_eq!(h.check_turn_budget().unwrap_err().budget, "max_tool_calls");
        assert_eq!(h.check_tool_budget().unwrap_err().used, 20);
        // A new window does not forget what was spent; it stops counting it.
        h.turns = 10;
        assert!(h.open_budget_window());
        assert_eq!((h.window_turn_base, h.window_tool_base), (10, 20));
        assert_eq!(h.check_turn_budget(), Ok(()));
        h.turns = 19;
        h.tool_calls = 39;
        assert_eq!(h.check_turn_budget(), Ok(()));
        h.turns = 20;
        assert_eq!(h.check_turn_budget().unwrap_err().budget, "max_turns");
        // Only so many windows are ever given.
        let mut given = 1;
        while h.open_budget_window() {
            given += 1;
        }
        assert_eq!(
            given + 1,
            MAX_BUDGET_WINDOWS,
            "the first window plus {given} more"
        );
        assert!(!h.open_budget_window());
        h.turns = h.window_turn_base + 10;
        assert_eq!(
            h.check_turn_budget().unwrap_err().budget,
            "max_turns",
            "the last window ends for good"
        );
        // Cost and wall clock are not windowed.
        let mut c = HarnessState::default();
        c.budgets.max_cost_minor = Some(100);
        c.cost_minor = 100;
        c.open_budget_window();
        assert_eq!(c.check_turn_budget().unwrap_err().budget, "max_cost_minor");
        let mut w = HarnessState::default();
        w.budgets.max_wall_ms = Some(1_000);
        w.wall_ms = 1_000;
        assert!(w.open_budget_window());
        assert_eq!(
            w.check_turn_budget().unwrap_err().budget,
            "max_wall_ms",
            "a new window does not give back wall-clock time"
        );
        const { assert!(DEFAULT_MAX_TURNS <= MAX_TURNS_CEILING) };
        const { assert!(DEFAULT_MAX_TOOL_CALLS <= MAX_TOOL_CALLS_CEILING) };
    }

    #[test]
    fn projection_follows_the_plan_and_the_leg_role() {
        let caps = |c: &[&str]| c.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let mut h = HarnessState::default();
        // No plan: read-only tools only; writes and protected effects are
        // withheld with what unlocks them.
        let scope = h.projection_scope("solver");
        assert!(
            project(
                "fs.read",
                EffectClass::ReadOnly,
                &caps(&["fs.read"]),
                &scope
            )
            .is_ok()
        );
        assert!(
            project(
                "shell.exec",
                EffectClass::ReversibleWrite,
                &caps(&["shell.exec"]),
                &scope
            )
            .is_ok(),
            "process execution is not a file write"
        );
        let w = project(
            "change.apply",
            EffectClass::ReversibleWrite,
            &caps(&["fs.write"]),
            &scope,
        )
        .unwrap_err();
        assert_eq!(
            (w.name.as_str(), w.reason.as_str()),
            ("change.apply", "DECLARE_WRITES")
        );
        let w = project(
            "git.worktree.close",
            EffectClass::Destructive,
            &caps(&["git.worktree"]),
            &scope,
        )
        .unwrap_err();
        assert_eq!(w.reason, "DECLARE_PROTECTED_EFFECT");
        assert!(w.how.contains("git.worktree.close"));
        // The plan names files and a protected effect by toolset.
        h.plan = Some(Plan {
            outcome: "o".into(),
            expected_files: vec!["a.txt".into()],
            verification: vec![],
            protected_effects: vec!["git.worktree".into()],
            version: 1,
            steps: vec![],
        });
        let scope = h.projection_scope("solver");
        assert!(scope.writes_declared);
        assert!(
            project(
                "change.apply",
                EffectClass::ReversibleWrite,
                &caps(&["fs.write"]),
                &scope
            )
            .is_ok()
        );
        assert!(
            project(
                "git.worktree.close",
                EffectClass::Destructive,
                &caps(&["git.worktree"]),
                &scope
            )
            .is_ok()
        );
        assert!(
            project(
                "net.fetch",
                EffectClass::ExternalSideEffect,
                &caps(&["net.egress"]),
                &scope
            )
            .is_err(),
            "an undeclared effect stays withheld"
        );
        // A capability id declares too.
        h.plan.as_mut().unwrap().protected_effects = vec!["net.egress".into()];
        let scope = h.projection_scope("solver");
        assert!(
            project(
                "net.fetch",
                EffectClass::ExternalSideEffect,
                &caps(&["net.egress"]),
                &scope
            )
            .is_ok()
        );
        // A reviewer leg: reads and reversible writes in its disposable
        // worktree, never a protected class whatever the plan declares.
        let scope = h.projection_scope("reviewer");
        assert!(
            project(
                "change.apply",
                EffectClass::ReversibleWrite,
                &caps(&["fs.write"]),
                &scope
            )
            .is_ok()
        );
        let w = project(
            "net.fetch",
            EffectClass::ExternalSideEffect,
            &caps(&["net.egress"]),
            &scope,
        )
        .unwrap_err();
        assert_eq!(w.reason, "REVIEWER_LEG");
    }

    #[test]
    fn observations_declare_truncation() {
        let o = observe("SUCCESS", None, None, "0123456789", None, "ref", 4);
        assert!(o.truncated && o.bytes_included == 4 && o.bytes_total == 10);
        assert!(o.text.contains("omitted: 4..10"));
        let o = observe(
            "APPLICATION_FAILURE",
            Some("EXIT"),
            Some("boom"),
            "x",
            Some("s"),
            "ref",
            100,
        );
        assert!(
            !o.truncated && o.text.contains("error_code: EXIT") && o.text.contains("stdout_ref: s")
        );
        assert_eq!(
            failure_signature("test.run", "EXIT", "a\n\nb\nc\nd"),
            failure_signature("test.run", "EXIT", "a\nb\nc\nzzz")
        );
    }

    #[test]
    fn a_stderr_ref_is_named_in_the_header_even_when_the_output_is_cut() {
        let structured = format!(
            r#"{{"exit_code":101,"stderr_preview":"error[E0425]","stdout_preview":"{}"}}"#,
            "x".repeat(500)
        );
        let o = observe_streams(
            "APPLICATION_FAILURE",
            Some("NON_ZERO_EXIT"),
            None,
            &structured,
            Some("out-ref"),
            Some("err-ref"),
            "result-ref",
            64,
        );
        assert!(o.truncated);
        assert!(
            o.text
                .contains("stdout_ref: out-ref\nstderr_ref: err-ref\n")
        );
        // the existing entry point is the same thing without a stderr
        let o = observe("SUCCESS", None, None, "{}", Some("s"), "r", 64);
        assert!(!o.text.contains("stderr_ref"));
    }
}
