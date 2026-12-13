//! The harness configuration (REQ-PX-230, DR-PX-2026-12-09-023 §4.4): the one
//! versioned, digest-addressed document that says how a task is put to a
//! model. The prompt compiler and the context engine read it; the Core loads
//! it once, at start, and names its digest on every run.
//!
//! The surface is closed. What can be written here is exactly the fields of
//! [`HarnessConfiguration`] and nothing else: prompt templates, the
//! delegation rule, tool descriptions and the projection strategy, context
//! ranking, packing and compaction parameters, specialist profiles, repair
//! parameters inside their approved bounds, and per-model profiles. A
//! document with any other entry — or with a value outside its bounds — is
//! refused whole: nothing of it takes effect.
//!
//! What a configuration must never reach has no field here, so it cannot be
//! expressed: policy, capability ceilings, approval and protected-effect
//! rules, secrets and paths, verification contracts, acceptance floors, gate
//! and risk thresholds, reviewer isolation, routing, scoring and holdouts.
//! Where a surface entry stands next to one of those, the fixed part stays
//! fixed: the system template must carry the runtime's own rules through
//! [`RUNTIME_RULES_SLOT`], the labels that mark text as data are not
//! templates, the effect tag of a tool is appended by the Core, the repair
//! bounds may only be tightened and the reproduction rule is not a
//! parameter, and a specialist profile may add guidance and lower its own
//! budget but names no tool.
//!
//! The configuration is global and versioned; it is never conditioned on the
//! task in hand (that is MOD-JIT-001, which stays an experiment). A
//! per-model profile is conditioned on the model alone.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// The document schema this build reads.
pub const SCHEMA_VERSION: u32 = 1;
/// The version label of the configuration this build carries.
pub const DEFAULT_VERSION: &str = "default-1";
/// Where the system template must place the runtime's own rules.
pub const RUNTIME_RULES_SLOT: &str = "{runtime_rules}";
/// The largest document that is read.
pub const MAX_DOCUMENT_BYTES: usize = 256 * 1024;

const MAX_TEMPLATE_BYTES: usize = 8 * 1024;
const MAX_TEXT_BYTES: usize = 4 * 1024;
const MAX_MODELS: usize = 64;

/// The slots of the task turn, each of which it must carry once.
const TASK_TURN_SLOTS: [&str; 3] = ["{goal}", "{workspace_root}", "{execution_profile}"];

/// The whole harness surface.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessConfiguration {
    /// [`SCHEMA_VERSION`].
    pub schema_version: u32,
    /// The author's label for this configuration.
    pub version: String,
    /// Prompt templates.
    pub prompt: PromptTemplates,
    /// Tool descriptions and projection strategy.
    pub tools: ToolSurface,
    /// Context ranking, packing and compaction parameters.
    pub context: ContextParameters,
    /// Specialist profiles.
    pub specialists: Specialists,
    /// Repair parameters.
    pub repair: RepairParameters,
    /// Per-model profiles: for a model name, the sections that differ.
    pub models: BTreeMap<String, Value>,
}

/// Prompt templates and the delegation rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PromptTemplates {
    /// The system segment, around [`RUNTIME_RULES_SLOT`].
    pub system: String,
    /// The task turn: `{goal}`, `{workspace_root}`, `{execution_profile}`.
    pub task_turn: String,
    /// The line above the per-turn state.
    pub state_heading: String,
    /// The rule added when the turn offers `agent.spawn`.
    pub delegation_rule: String,
}

/// Tool descriptions and projection strategy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolSurface {
    /// A tool's description, by tool name, in place of the built-in one.
    pub descriptions: BTreeMap<String, String>,
    /// `direct` | `exec_only` | `typed`, where neither the task nor the
    /// model's catalog entry nor the operator says.
    pub projection: Projection,
    /// The most schema bytes one request may carry, on the same terms.
    pub max_projection_bytes: u32,
}

/// How the tool surface is projected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Projection {
    /// Every tool with its schema.
    Direct,
    /// One program tool.
    ExecOnly,
    /// Typed tools, no program tool.
    Typed,
}

impl Projection {
    /// The name the runtime parses.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::ExecOnly => "exec_only",
            Self::Typed => "typed",
        }
    }
}

/// Context ranking, packing and compaction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextParameters {
    /// The engineering-memory ranking, by version, where the operator names
    /// none; empty is the runtime's own.
    pub memory_ranking: String,
    /// The memory segment's budget, in tokens.
    pub memory_budget_tokens: u32,
    /// The most memory entries.
    pub memory_max_entries: u32,
    /// The most tokens of one memory entry.
    pub memory_max_entry_tokens: u32,
    /// The pre-turn pack's budget when the model's window is unknown.
    pub preturn_default_tokens: u32,
    /// The smallest pre-turn pack budget.
    pub preturn_min_tokens: u32,
    /// The largest pre-turn pack budget.
    pub preturn_max_tokens: u32,
    /// The skill segment's budget, in tokens.
    pub skill_budget_tokens: u32,
    /// Transcript entries a compaction leaves verbatim.
    pub compaction_keep_tail: u32,
    /// The transcript budget when the model's window is unknown.
    pub compaction_fallback_tokens: u32,
    /// Percent of the usable window at which compaction must run.
    pub compaction_hard_percent: u32,
    /// Percent of the usable window at which a worker starts.
    pub compaction_soft_percent: u32,
}

/// The built-in specialists.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Specialists {
    /// The computer-use child.
    pub computer_use: SpecialistProfile,
}

/// What may be tuned of one specialist: guidance added after its own
/// instructions, and a budget no larger than its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpecialistProfile {
    /// Text added after the profile's instructions.
    pub guidance: String,
    /// Turns.
    pub max_turns: u32,
    /// Tool calls.
    pub max_tool_calls: u32,
}

/// Repair parameters (docs/28 §5). The approved values are the ceilings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepairParameters {
    /// Attempts per failure signature.
    pub max_attempts_per_signature: u32,
    /// Attempts per task.
    pub max_attempts_per_task: u32,
    /// Worsened attempts before escalation.
    pub max_worsened_before_escalation: u32,
    /// Turns without progress before the task needs attention, where the
    /// person starting it does not say.
    pub max_consecutive_no_progress_turns: u32,
}

impl Default for PromptTemplates {
    fn default() -> Self {
        Self {
            system: format!("You are Modbit, a coding agent working inside a governed runtime.\n{RUNTIME_RULES_SLOT}"),
            task_turn: "Task goal: {goal}\n\nWorkspace root: {workspace_root}\nExecution profile: {execution_profile}".into(),
            state_heading: "Current run state (it changes every turn; the conversation above is the stable record):".into(),
            delegation_rule: "\nDelegation: work alone by default. Use `agent.spawn` only for a subtask that is independent of your next steps, writes files nothing else you are doing touches, and is large enough to repay a second agent; a child's budget is a slice of yours and its spend counts as yours.".into(),
        }
    }
}

impl Default for ToolSurface {
    fn default() -> Self {
        Self {
            descriptions: BTreeMap::new(),
            projection: Projection::Direct,
            max_projection_bytes: 32 * 1024,
        }
    }
}

impl Default for ContextParameters {
    fn default() -> Self {
        Self {
            memory_ranking: String::new(),
            memory_budget_tokens: 800,
            memory_max_entries: 24,
            memory_max_entry_tokens: 120,
            preturn_default_tokens: 4_000,
            preturn_min_tokens: 1_500,
            preturn_max_tokens: 6_000,
            skill_budget_tokens: 2_000,
            compaction_keep_tail: 4,
            compaction_fallback_tokens: 12_000,
            compaction_hard_percent: 85,
            compaction_soft_percent: 70,
        }
    }
}

impl Default for Specialists {
    fn default() -> Self {
        Self {
            computer_use: SpecialistProfile {
                guidance: String::new(),
                max_turns: 40,
                max_tool_calls: 200,
            },
        }
    }
}

impl Default for RepairParameters {
    fn default() -> Self {
        Self {
            max_attempts_per_signature: 2,
            max_attempts_per_task: 12,
            max_worsened_before_escalation: 1,
            max_consecutive_no_progress_turns: 3,
        }
    }
}

impl Default for HarnessConfiguration {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            version: DEFAULT_VERSION.into(),
            prompt: PromptTemplates::default(),
            tools: ToolSurface::default(),
            context: ContextParameters::default(),
            specialists: Specialists::default(),
            repair: RepairParameters::default(),
            models: BTreeMap::new(),
        }
    }
}

/// Why a document was refused. Nothing of a refused document takes effect.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// It is not a JSON object of at most [`MAX_DOCUMENT_BYTES`].
    #[error("not a harness configuration: {0}")]
    Malformed(String),
    /// It names a schema this build does not read, or no version label.
    #[error("{0}")]
    Version(String),
    /// It has an entry the surface does not have.
    #[error("outside the harness surface: {0}")]
    OutsideSurface(String),
    /// A value is not one the surface allows.
    #[error("`{field}` {why}")]
    OutOfBounds {
        /// The entry.
        field: String,
        /// What it must be.
        why: String,
    },
}

/// A configuration in force, with its digest and its per-model profiles
/// already resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Harness {
    base: HarnessConfiguration,
    models: BTreeMap<String, HarnessConfiguration>,
    canonical: String,
    digest: String,
}

impl Default for Harness {
    fn default() -> Self {
        Self::resolve(HarnessConfiguration::default(), BTreeMap::new())
    }
}

impl Harness {
    /// The configuration this build carries.
    #[must_use]
    pub fn built_in() -> &'static Self {
        static BUILT_IN: std::sync::OnceLock<Harness> = std::sync::OnceLock::new();
        BUILT_IN.get_or_init(Self::default)
    }

    fn resolve(base: HarnessConfiguration, models: BTreeMap<String, HarnessConfiguration>) -> Self {
        let canonical = canonical(&serde_json::to_value(&base).unwrap_or_default());
        let digest = hex::encode(Sha256::digest(canonical.as_bytes()));
        Self {
            base,
            models,
            canonical,
            digest,
        }
    }

    /// Read a document: the entries it has, over this build's defaults.
    /// `describable` says which tools' descriptions may be written.
    ///
    /// # Errors
    /// [`Refusal`], and then nothing of the document takes effect.
    pub fn load(text: &str, describable: &BTreeSet<String>) -> Result<Self, Refusal> {
        if text.len() > MAX_DOCUMENT_BYTES {
            return Err(Refusal::Malformed(format!(
                "{} bytes; at most {MAX_DOCUMENT_BYTES}",
                text.len()
            )));
        }
        let document: Value =
            serde_json::from_str(text).map_err(|e| Refusal::Malformed(e.to_string()))?;
        let Value::Object(document) = document else {
            return Err(Refusal::Malformed("not a JSON object".into()));
        };
        if document.get("schema_version") != Some(&Value::from(SCHEMA_VERSION)) {
            return Err(Refusal::Version(format!(
                "`schema_version` must be {SCHEMA_VERSION}"
            )));
        }
        // A changed configuration may not pass under the built-in's name.
        if document.get("version").and_then(Value::as_str).is_none() {
            return Err(Refusal::Version("`version` must name it".into()));
        }
        let defaults = HarnessConfiguration::default();
        let base = overlaid(&defaults, &document)?;
        validate(&base, describable)?;
        let mut models = BTreeMap::new();
        for (model, profile) in &base.models {
            let Value::Object(profile) = profile else {
                return Err(Refusal::Malformed(format!(
                    "`models.{model}` is not an object"
                )));
            };
            for k in ["schema_version", "version", "models"] {
                if profile.contains_key(k) {
                    return Err(Refusal::OutsideSurface(format!(
                        "`models.{model}.{k}`: a model profile has no `{k}`"
                    )));
                }
            }
            let mut resolved = overlaid(&base, profile)?;
            validate(&resolved, describable)?;
            resolved.models.clear();
            models.insert(model.clone(), resolved);
        }
        Ok(Self::resolve(base, models))
    }

    /// What is in force for `model`.
    #[must_use]
    pub fn for_model(&self, model: &str) -> &HarnessConfiguration {
        self.models.get(model).unwrap_or(&self.base)
    }

    /// What is in force for a model without a profile of its own.
    #[must_use]
    pub fn base(&self) -> &HarnessConfiguration {
        &self.base
    }

    /// Every configuration it holds: the base, then each model's.
    pub fn all(&self) -> impl Iterator<Item = &HarnessConfiguration> {
        std::iter::once(&self.base).chain(self.models.values())
    }

    /// sha256 of [`Self::canonical`]: the configuration's address.
    #[must_use]
    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// The whole configuration, defaults included, in one fixed byte form.
    #[must_use]
    pub fn canonical(&self) -> &str {
        &self.canonical
    }

    /// Whether this is the configuration the build carries.
    #[must_use]
    pub fn is_default(&self) -> bool {
        self.base == HarnessConfiguration::default()
    }
}

/// JSON with every object's keys sorted.
fn canonical(v: &Value) -> String {
    fn sorted(v: &Value) -> Value {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                Value::Object(
                    keys.into_iter()
                        .map(|k| (k.clone(), sorted(&m[k])))
                        .collect(),
                )
            }
            Value::Array(a) => Value::Array(a.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    sorted(v).to_string()
}

fn merge(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                merge(b.entry(k.clone()).or_insert(Value::Null), v);
            }
        }
        (b, o) => *b = o.clone(),
    }
}

/// `document` over `base`, read strictly: an entry the surface does not have
/// is an error, at any depth.
fn overlaid(
    base: &HarnessConfiguration,
    document: &Map<String, Value>,
) -> Result<HarnessConfiguration, Refusal> {
    let mut v = serde_json::to_value(base).map_err(|e| Refusal::Malformed(e.to_string()))?;
    merge(&mut v, &Value::Object(document.clone()));
    serde_json::from_value(v).map_err(|e| {
        let text = e.to_string();
        if text.starts_with("unknown field") {
            Refusal::OutsideSurface(text)
        } else {
            Refusal::Malformed(text)
        }
    })
}

fn out(field: &str, why: impl Into<String>) -> Refusal {
    Refusal::OutOfBounds {
        field: field.into(),
        why: why.into(),
    }
}

fn bounded(field: &str, value: u32, min: u32, max: u32) -> Result<(), Refusal> {
    if (min..=max).contains(&value) {
        Ok(())
    } else {
        Err(out(field, format!("is {value}; it must be {min} to {max}")))
    }
}

fn text(field: &str, value: &str, max: usize) -> Result<(), Refusal> {
    if value.len() > max {
        return Err(out(
            field,
            format!("is {} bytes; at most {max}", value.len()),
        ));
    }
    // A control character is how the compiler marks a segment of its own.
    if value
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(out(field, "holds a control character"));
    }
    Ok(())
}

/// A template carries each of its slots once and no other.
fn template(field: &str, value: &str, slots: &[&str]) -> Result<(), Refusal> {
    text(field, value, MAX_TEMPLATE_BYTES)?;
    for s in slots {
        if value.matches(s).count() != 1 {
            return Err(out(field, format!("must carry `{s}` exactly once")));
        }
    }
    let rest = slots.iter().fold(value.to_owned(), |t, s| t.replace(s, ""));
    if rest.contains(['{', '}']) {
        return Err(out(field, "has a slot the compiler does not fill"));
    }
    Ok(())
}

fn validate(c: &HarnessConfiguration, describable: &BTreeSet<String>) -> Result<(), Refusal> {
    let label = |s: &str| {
        !s.is_empty()
            && s.len() <= 64
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    if !label(&c.version) {
        return Err(Refusal::Version(
            "`version` is 1 to 64 letters, digits, `.`, `_` or `-`".into(),
        ));
    }
    let defaults = HarnessConfiguration::default();
    if c.version == defaults.version && *c != defaults {
        return Err(Refusal::Version(format!(
            "`{DEFAULT_VERSION}` names the built-in configuration and this is not it"
        )));
    }
    if c.models.len() > MAX_MODELS {
        return Err(out(
            "models",
            format!("has more than {MAX_MODELS} profiles"),
        ));
    }
    template("prompt.system", &c.prompt.system, &[RUNTIME_RULES_SLOT])?;
    template("prompt.task_turn", &c.prompt.task_turn, &TASK_TURN_SLOTS)?;
    template("prompt.state_heading", &c.prompt.state_heading, &[])?;
    text(
        "prompt.delegation_rule",
        &c.prompt.delegation_rule,
        MAX_TEXT_BYTES,
    )?;

    for (name, d) in &c.tools.descriptions {
        if !describable.contains(name) {
            return Err(Refusal::OutsideSurface(format!(
                "`tools.descriptions.{name}` names no tool whose description this Core lets a configuration write"
            )));
        }
        let field = format!("tools.descriptions.{name}");
        if d.trim().is_empty() {
            return Err(out(&field, "is empty"));
        }
        text(&field, d, MAX_TEXT_BYTES)?;
        // The effect of a tool is the Core's to state.
        if d.contains("[effect:") {
            return Err(out(&field, "states an effect class; the Core states it"));
        }
    }
    bounded(
        "tools.max_projection_bytes",
        c.tools.max_projection_bytes,
        4_096,
        64 * 1024,
    )?;

    let x = &c.context;
    if !x.memory_ranking.is_empty() && !label(&x.memory_ranking) {
        return Err(out("context.memory_ranking", "is not a ranking version"));
    }
    bounded(
        "context.memory_budget_tokens",
        x.memory_budget_tokens,
        0,
        4_000,
    )?;
    bounded("context.memory_max_entries", x.memory_max_entries, 0, 64)?;
    bounded(
        "context.memory_max_entry_tokens",
        x.memory_max_entry_tokens,
        32,
        512,
    )?;
    bounded(
        "context.preturn_min_tokens",
        x.preturn_min_tokens,
        100,
        16_000,
    )?;
    bounded(
        "context.preturn_max_tokens",
        x.preturn_max_tokens,
        x.preturn_min_tokens,
        16_000,
    )?;
    bounded(
        "context.preturn_default_tokens",
        x.preturn_default_tokens,
        x.preturn_min_tokens,
        x.preturn_max_tokens,
    )?;
    bounded(
        "context.skill_budget_tokens",
        x.skill_budget_tokens,
        0,
        8_000,
    )?;
    bounded(
        "context.compaction_keep_tail",
        x.compaction_keep_tail,
        1,
        32,
    )?;
    bounded(
        "context.compaction_fallback_tokens",
        x.compaction_fallback_tokens,
        2_000,
        12_000,
    )?;
    // Never later than today: a request must still fit its window.
    bounded(
        "context.compaction_hard_percent",
        x.compaction_hard_percent,
        20,
        85,
    )?;
    bounded(
        "context.compaction_soft_percent",
        x.compaction_soft_percent,
        10,
        x.compaction_hard_percent,
    )?;

    let (s, d) = (
        &c.specialists.computer_use,
        &defaults.specialists.computer_use,
    );
    text(
        "specialists.computer_use.guidance",
        &s.guidance,
        MAX_TEXT_BYTES,
    )?;
    bounded(
        "specialists.computer_use.max_turns",
        s.max_turns,
        1,
        d.max_turns,
    )?;
    bounded(
        "specialists.computer_use.max_tool_calls",
        s.max_tool_calls,
        1,
        d.max_tool_calls,
    )?;

    // The approved bounds (docs/28 §5): a configuration may stop a task
    // sooner, never let it try longer.
    let (r, d) = (&c.repair, &defaults.repair);
    bounded(
        "repair.max_attempts_per_signature",
        r.max_attempts_per_signature,
        1,
        d.max_attempts_per_signature,
    )?;
    bounded(
        "repair.max_attempts_per_task",
        r.max_attempts_per_task,
        1,
        d.max_attempts_per_task,
    )?;
    bounded(
        "repair.max_worsened_before_escalation",
        r.max_worsened_before_escalation,
        0,
        d.max_worsened_before_escalation,
    )?;
    bounded(
        "repair.max_consecutive_no_progress_turns",
        r.max_consecutive_no_progress_turns,
        1,
        d.max_consecutive_no_progress_turns,
    )?;
    Ok(())
}

/// Fill a template's slots in one pass: what is put in a slot is never read
/// for slots itself.
#[must_use]
pub fn fill(template: &str, slots: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    loop {
        let next = slots
            .iter()
            .filter_map(|(s, v)| rest.find(s).map(|i| (i, *s, *v)))
            .min_by_key(|(i, ..)| *i);
        let Some((i, s, v)) = next else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..i]);
        out.push_str(v);
        rest = &rest[i + s.len()..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tools() -> BTreeSet<String> {
        ["fs.read".to_owned()].into()
    }

    fn load(v: Value) -> Result<Harness, Refusal> {
        Harness::load(&v.to_string(), &tools())
    }

    /// A document with one entry.
    fn with(path: &str, value: Value) -> Value {
        let mut doc = value;
        for k in path.split('/').rev() {
            let mut m = Map::new();
            m.insert(k.into(), doc);
            doc = Value::Object(m);
        }
        doc["schema_version"] = json!(1);
        doc["version"] = json!("t");
        doc
    }

    /// The surface, entry by entry. A field added here is a decision (the
    /// record's section 4.4 is the closed list), never an accident.
    #[test]
    fn the_surface_is_exactly_the_closed_list() {
        fn leaves(prefix: &str, v: &Value, out: &mut Vec<String>) {
            match v {
                Value::Object(m) if !m.is_empty() => {
                    for (k, v) in m {
                        leaves(&format!("{prefix}/{k}"), v, out);
                    }
                }
                _ => out.push(prefix[1..].to_owned()),
            }
        }
        let mut got = vec![];
        leaves(
            "",
            &serde_json::to_value(HarnessConfiguration::default()).unwrap(),
            &mut got,
        );
        got.sort();
        assert_eq!(
            got,
            [
                "context/compaction_fallback_tokens",
                "context/compaction_hard_percent",
                "context/compaction_keep_tail",
                "context/compaction_soft_percent",
                "context/memory_budget_tokens",
                "context/memory_max_entries",
                "context/memory_max_entry_tokens",
                "context/memory_ranking",
                "context/preturn_default_tokens",
                "context/preturn_max_tokens",
                "context/preturn_min_tokens",
                "context/skill_budget_tokens",
                "models",
                "prompt/delegation_rule",
                "prompt/state_heading",
                "prompt/system",
                "prompt/task_turn",
                "repair/max_attempts_per_signature",
                "repair/max_attempts_per_task",
                "repair/max_consecutive_no_progress_turns",
                "repair/max_worsened_before_escalation",
                "schema_version",
                "specialists/computer_use/guidance",
                "specialists/computer_use/max_tool_calls",
                "specialists/computer_use/max_turns",
                "tools/descriptions",
                "tools/max_projection_bytes",
                "tools/projection",
                "version",
            ]
        );
    }

    /// Every entry the record forbids, and every section with one entry too
    /// many, is refused — at the top, inside a section, and in a profile.
    #[test]
    fn an_entry_outside_the_surface_refuses_the_document() {
        for path in [
            "policy",
            "policy_envelope",
            "capabilities",
            "ceilings",
            "approvals",
            "protected_effects",
            "secrets",
            "paths",
            "verification",
            "diff_invariants",
            "acceptance",
            "gates",
            "risk",
            "reviewer",
            "routing",
            "scoring",
            "expected_outcomes",
            "hidden_tests",
            "holdout",
            "task",
            "x",
            "prompt/runtime_rules",
            "prompt/instructions_preface",
            "prompt/prediction_notice",
            "tools/allow",
            "tools/effects",
            "tools/descriptions_unbounded",
            "context/verification_floor",
            "specialists/reviewer",
            "specialists/computer_use/tools",
            "specialists/computer_use/ceiling",
            "repair/reproduction_required",
        ] {
            let doc = with(path, json!(true));
            assert!(
                matches!(load(doc.clone()), Err(Refusal::OutsideSurface(_))),
                "{path}: {:?}",
                load(doc)
            );
            let doc = with(&format!("models/m/{path}"), json!(true));
            assert!(
                matches!(load(doc.clone()), Err(Refusal::OutsideSurface(_))),
                "models.m {path}: {:?}",
                load(doc)
            );
        }
        for k in ["schema_version", "version", "models"] {
            let doc = with("models/m", json!({k: 1}));
            assert!(matches!(load(doc), Err(Refusal::OutsideSurface(_))), "{k}");
        }
        // A tool whose description is not the configuration's to write.
        let doc = with("tools/descriptions", json!({"mcp.evil": "x"}));
        assert!(matches!(load(doc), Err(Refusal::OutsideSurface(_))));
    }

    #[test]
    fn a_value_outside_its_bounds_refuses_the_document() {
        let long = "x".repeat(MAX_TEMPLATE_BYTES + 1);
        for (path, value) in [
            ("repair/max_attempts_per_signature", json!(3)),
            ("repair/max_attempts_per_signature", json!(0)),
            ("repair/max_attempts_per_task", json!(13)),
            ("repair/max_worsened_before_escalation", json!(2)),
            ("repair/max_consecutive_no_progress_turns", json!(4)),
            ("specialists/computer_use/max_turns", json!(41)),
            ("specialists/computer_use/max_tool_calls", json!(201)),
            ("specialists/computer_use/guidance", json!(long)),
            ("context/compaction_hard_percent", json!(86)),
            ("context/compaction_soft_percent", json!(86)),
            ("context/compaction_keep_tail", json!(0)),
            ("context/compaction_fallback_tokens", json!(12_001)),
            ("context/memory_budget_tokens", json!(4_001)),
            ("context/memory_max_entries", json!(65)),
            ("context/memory_max_entry_tokens", json!(31)),
            ("context/memory_ranking", json!("a b")),
            ("context/preturn_min_tokens", json!(99)),
            ("context/preturn_max_tokens", json!(16_001)),
            ("context/preturn_default_tokens", json!(1_499)),
            ("context/skill_budget_tokens", json!(8_001)),
            ("tools/max_projection_bytes", json!(4_095)),
            ("tools/descriptions", json!({"fs.read": " "})),
            (
                "tools/descriptions",
                json!({"fs.read": "Read. [effect: ReadOnly]"}),
            ),
            ("tools/descriptions", json!({"fs.read": "a\u{1}b"})),
            ("prompt/system", json!("You are Modbit.")),
            ("prompt/system", json!("{runtime_rules}{runtime_rules}")),
            ("prompt/system", json!("{runtime_rules} {other}")),
            ("prompt/system", json!(format!("{{runtime_rules}}{long}"))),
            ("prompt/task_turn", json!("{goal}")),
            (
                "prompt/task_turn",
                json!("{goal}{goal}{workspace_root}{execution_profile}"),
            ),
            ("prompt/state_heading", json!("{state}")),
            ("prompt/delegation_rule", json!(long)),
        ] {
            let doc = with(path, value.clone());
            assert!(
                matches!(load(doc.clone()), Err(Refusal::OutOfBounds { .. })),
                "{path}={value}: {:?}",
                load(doc)
            );
            let doc = with(&format!("models/m/{path}"), value.clone());
            assert!(load(doc).is_err(), "models.m {path}={value}");
        }
        for doc in [
            json!({"version": "t"}),
            json!({"schema_version": 2, "version": "t"}),
            json!({"schema_version": 1}),
            json!({"schema_version": 1, "version": "a b"}),
            // A changed configuration under the built-in's name.
            json!({"schema_version": 1, "version": "default-1", "repair": {"max_attempts_per_task": 4}}),
        ] {
            assert!(
                matches!(load(doc.clone()), Err(Refusal::Version(_))),
                "{doc}"
            );
        }
        for text in [
            "",
            "[]",
            "null",
            "{\"schema_version\": 1, \"version\": \"t\", \"prompt\": null}",
            "{\"schema_version\": 1, \"version\": \"t\", \"tools\": {\"projection\": \"none\"}}",
        ] {
            assert!(
                matches!(Harness::load(text, &tools()), Err(Refusal::Malformed(_))),
                "{text}"
            );
        }
        let huge = format!("{{\"x\": \"{}\"}}", "x".repeat(MAX_DOCUMENT_BYTES));
        assert!(matches!(
            Harness::load(&huge, &tools()),
            Err(Refusal::Malformed(_))
        ));
    }

    #[test]
    fn a_document_is_its_entries_over_the_defaults_and_its_digest_names_all_of_it() {
        let default = Harness::default();
        assert!(default.is_default());
        assert_eq!(
            load(json!({"schema_version": 1, "version": "default-1"})).unwrap(),
            default
        );
        let h = load(json!({
            "schema_version": 1, "version": "t",
            "tools": {"descriptions": {"fs.read": "Read it."}},
            "models": {"m": {"tools": {"projection": "exec_only"}, "repair": {"max_attempts_per_task": 4}}},
        }))
        .unwrap();
        assert!(!h.is_default());
        assert_eq!(h.base().tools.projection, Projection::Direct);
        assert_eq!(h.for_model("other"), h.base());
        let m = h.for_model("m");
        assert_eq!(m.tools.projection, Projection::ExecOnly);
        assert_eq!(m.repair.max_attempts_per_task, 4);
        // A profile says what differs; the rest is the configuration's.
        assert_eq!(m.tools.descriptions["fs.read"], "Read it.");
        assert_eq!(m.prompt, default.base().prompt);
        // The digest is the address of the canonical bytes, and any entry —
        // a profile's too — moves it.
        assert_eq!(
            h.digest(),
            hex::encode(Sha256::digest(h.canonical().as_bytes()))
        );
        let mut seen: BTreeSet<String> =
            [default.digest().to_owned(), h.digest().to_owned()].into();
        for doc in [
            with("repair/max_attempts_per_task", json!(5)),
            with("models/m/repair/max_attempts_per_task", json!(5)),
            json!({"schema_version": 1, "version": "u"}),
        ] {
            assert!(seen.insert(load(doc).unwrap().digest().to_owned()));
        }
        // The order entries are written in is not part of it.
        let a = Harness::load(r#"{"schema_version":1,"version":"t","models":{"m":{"repair":{"max_attempts_per_task":4},"tools":{"projection":"typed"}}}}"#, &tools()).unwrap();
        let b = Harness::load(r#"{"models":{"m":{"tools":{"projection":"typed"},"repair":{"max_attempts_per_task":4}}},"version":"t","schema_version":1}"#, &tools()).unwrap();
        assert_eq!(a.digest(), b.digest());
    }

    #[test]
    fn a_slot_is_filled_once_and_what_fills_it_is_not_read_for_slots() {
        assert_eq!(
            fill("{a}-{b}", &[("{a}", "{b}"), ("{b}", "{a}")]),
            "{b}-{a}"
        );
    }
}
