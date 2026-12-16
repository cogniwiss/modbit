//! The harness configuration on this Core (REQ-PX-230): read once, at start,
//! from the file `MODBIT_HARNESS_CONFIG` names — absent, the one the build
//! carries — and never from a repository, a task or a model. A document that
//! is refused stops the start with the reason: a Core that fell back would
//! run something else than its operator believes.
//!
//! The canonical form is kept in the object store under its digest, which is
//! what each run's `RunCreated` names.

use std::collections::BTreeSet;

use anyhow::Context as _;
use modbit_domain::task::{Task, TaskOrigin};
use modbit_skills::harness::{Harness, HarnessConfiguration};

use crate::server::Core;

/// The file that holds the configuration.
pub(crate) const CONFIG_ENV: &str = "MODBIT_HARNESS_CONFIG";

/// The harness's own tools whose description is fixed text. The others
/// (`plan.update`, `tool.search`, `context.fast`, `proc.*`) state facts of
/// the turn, or (`agent.result`) that what they return is untrusted, which are
/// not a configuration's to write.
const HARNESS_TOOLS: [&str; 11] = [
    "agent.attend",
    "agent.cancel",
    "agent.park",
    "agent.resume",
    "agent.spawn",
    "agent.steer",
    "agent.wait",
    "repair.attempt",
    "task.complete",
    "user.ask",
    "verify.run",
];

/// Whether a tool's description tells the model that what it reads is data, or
/// that it never handles a secret. Those words are the Core's: such a
/// description is not a configuration's to write.
fn says_whom_to_trust(description: &str) -> bool {
    let d = description.to_ascii_lowercase();
    [
        "untrusted",
        "never instructions",
        "credential",
        "labelled data",
        "authority",
        "outranks",
        "secure field",
    ]
    .iter()
    .any(|w| d.contains(w))
}

/// Read the configuration. `registry` is this Core's own tools.
///
/// # Errors
/// The file is unreadable, or the document is refused.
pub(crate) fn load(
    registry: impl IntoIterator<Item = modbit_tools::ToolSpec>,
) -> anyhow::Result<Harness> {
    let Some(file) =
        std::env::var_os(CONFIG_ENV).filter(|p| !p.to_string_lossy().trim().is_empty())
    else {
        return Ok(Harness::default());
    };
    let path = file.to_string_lossy().into_owned();
    let text = std::fs::read_to_string(&file).with_context(|| format!("{CONFIG_ENV} `{path}`"))?;
    let describable: BTreeSet<String> = registry
        .into_iter()
        .filter(|s| !says_whom_to_trust(&s.description))
        .map(|s| s.name)
        .chain(HARNESS_TOOLS.map(str::to_owned))
        .collect();
    let harness = Harness::load(&text, &describable)
        .map_err(|e| anyhow::anyhow!("{CONFIG_ENV} `{path}` is refused: {e}"))?;
    let rankings = harness.all().map(|c| &c.context.memory_ranking);
    if let Some(unknown) = rankings
        .filter(|r| !r.is_empty())
        .find(|r| modbit_memory::Ranking::from_version(r).is_none())
    {
        anyhow::bail!("{CONFIG_ENV} `{path}` is refused: no memory ranking `{unknown}`");
    }
    Ok(harness)
}

impl Core {
    /// What is in force for one task's calls to `model`. A reviewer runs
    /// under the built-in configuration whatever this Core's is: the harness
    /// under judgement does not tune its judge.
    pub(crate) fn harness_for(&self, task: &Task, model: &str) -> &HarnessConfiguration {
        in_force(&self.harness, task.origin, model)
    }

    /// Tool specifications as the configuration describes them to `model`.
    pub(crate) fn describe(&self, task: &Task, model: &str, specs: &mut [modbit_tools::ToolSpec]) {
        let descriptions = &self.harness_for(task, model).tools.descriptions;
        for s in specs {
            if let Some(d) = descriptions.get(&s.name) {
                s.description = described(d, &s.description);
            }
        }
    }

    /// The digest of the document the task's runs execute under.
    pub(crate) fn harness_digest_for(&self, task: &Task) -> &str {
        digest_in_force(&self.harness, task.origin)
    }
}

fn digest_in_force(harness: &Harness, origin: TaskOrigin) -> &str {
    if origin == TaskOrigin::Review {
        Harness::built_in().digest()
    } else {
        harness.digest()
    }
}

fn in_force<'a>(harness: &'a Harness, origin: TaskOrigin, model: &str) -> &'a HarnessConfiguration {
    if origin == TaskOrigin::Review {
        Harness::built_in().base()
    } else {
        harness.for_model(model)
    }
}

/// A tool's description under the configuration: its own words, with the
/// effect the Core states kept as the Core stated it.
pub(crate) fn described(configured: &str, built_in: &str) -> String {
    match built_in.rfind(" [effect: ") {
        Some(i) => format!("{configured}{}", &built_in[i..]),
        None => configured.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The defaults are stated once for the operator and owned elsewhere;
    /// the two must not drift apart.
    #[test]
    fn the_built_in_configuration_is_what_the_owners_default_to() {
        let c = Harness::built_in().base();
        let p = modbit_core_runtime::harness::RepairPolicy::default();
        assert_eq!(
            (
                c.repair.max_attempts_per_signature,
                c.repair.max_attempts_per_task,
                c.repair.max_worsened_before_escalation,
                c.repair.max_consecutive_no_progress_turns,
            ),
            (
                p.max_attempts_per_signature,
                p.max_attempts_per_task,
                p.max_worsened_before_escalation,
                p.max_consecutive_no_progress_turns,
            )
        );
        assert_eq!(
            c.context.memory_max_entries as usize,
            modbit_context::memory::MAX_ENTRIES
        );
        assert_eq!(
            c.context.memory_max_entry_tokens,
            modbit_context::memory::MAX_ENTRY_TOKENS
        );
        let b = crate::agent_profiles::builtin(crate::agent_profiles::COMPUTER_USE).unwrap();
        assert_eq!(
            (b.max_turns, b.max_tool_calls),
            (
                c.specialists.computer_use.max_turns,
                c.specialists.computer_use.max_tool_calls
            )
        );
        assert_eq!(c.tools.projection.label(), "direct");
    }

    fn tuned() -> Harness {
        Harness::load(
            r#"{"schema_version":1,"version":"t","prompt":{"state_heading":"Now:"},
                "models":{"m":{"prompt":{"state_heading":"Here:"}}}}"#,
            &BTreeSet::new(),
        )
        .unwrap()
    }

    /// The harness under judgement does not tune its judge.
    #[test]
    fn a_reviewer_runs_under_the_built_in_configuration() {
        let h = tuned();
        let heading = |o, m| in_force(&h, o, m).prompt.state_heading.clone();
        assert_eq!(heading(TaskOrigin::Cli, "other"), "Now:");
        assert_eq!(heading(TaskOrigin::Cli, "m"), "Here:");
        assert_eq!(digest_in_force(&h, TaskOrigin::Cli), h.digest());
        let judged = digest_in_force(&h, TaskOrigin::Review);
        assert_eq!(judged, Harness::built_in().digest());
        assert_ne!(judged, h.digest());
        for m in ["m", "other"] {
            assert_eq!(
                in_force(&h, TaskOrigin::Review, m),
                Harness::built_in().base()
            );
        }
    }

    /// What one configuration earned is never counted for another, and what
    /// the built-in one earned before the configuration existed still is.
    #[test]
    fn outcomes_are_keyed_on_the_configuration() {
        let built_in = crate::baseline::harness_version_of(Harness::built_in());
        assert_eq!(
            built_in,
            modbit_observability::baseline::digest_of(&format!(
                "{} ctx={}",
                crate::baseline::build_digest(),
                crate::runtime::compaction_budget()
            ))
        );
        assert_ne!(crate::baseline::harness_version_of(&tuned()), built_in);
    }

    /// A specialist's configuration adds words and lowers budgets; its tools
    /// and its own instructions are untouched.
    #[test]
    fn a_tuned_specialist_is_only_ever_narrower() {
        use crate::agent_profiles::{COMPUTER_USE, builtin, load};
        let own = builtin(COMPUTER_USE).unwrap();
        let mut s = Harness::built_in().base().specialists.clone();
        assert_eq!(load(&[], COMPUTER_USE, &s).unwrap().unwrap(), own);
        s.computer_use.guidance = "Prefer the menu bar.".into();
        s.computer_use.max_turns = 10;
        s.computer_use.max_tool_calls = 999;
        let t = load(&[], COMPUTER_USE, &s).unwrap().unwrap();
        assert_eq!(t.tools, own.tools);
        assert_eq!(t.context, own.context);
        let said = crate::agent_profiles::guidance;
        assert_eq!(said(COMPUTER_USE, &s), "Prefer the menu bar.");
        assert_eq!(said("another", &s), "");
        assert_eq!((t.max_turns, t.max_tool_calls), (10, own.max_tool_calls));
    }

    /// The longest guidance the surface takes is shown whole: no piece is
    /// clipped, none is left out, and nothing is lost between two.
    #[test]
    fn guidance_reaches_the_state_whole() {
        use crate::agent_profiles::guidance_pieces;
        for text in [
            "Prefer the menu bar.".to_owned(),
            "word ".repeat(819),
            "x".repeat(4_096),
            format!("{} {}", "y".repeat(210), "é".repeat(1_900)),
        ] {
            let pieces = guidance_pieces(&text);
            let state = serde_json::json!({ "g": pieces });
            assert_eq!(modbit_prompt_compiler::bound_state(&state), state);
            let bare = |s: &str| s.split_whitespace().collect::<String>();
            assert_eq!(bare(&pieces.concat()), bare(&text));
        }
        assert!(guidance_pieces("").is_empty());
    }

    #[test]
    fn a_description_that_says_whom_to_trust_is_the_cores() {
        let specs = crate::tools::own_specs().unwrap();
        let fixed =
            |n: &str| says_whom_to_trust(&specs.iter().find(|s| s.name == n).unwrap().description);
        for n in [
            "browser.snapshot",
            "external.call",
            "handover.request",
            "skill.load",
            "memory.query",
            "computer.set_value",
        ] {
            assert!(fixed(n), "{n}");
        }
        for n in ["fs.read", "change.apply", "search.exact"] {
            assert!(!fixed(n), "{n}");
        }
    }

    #[test]
    fn a_description_keeps_the_effect_the_core_stated() {
        assert_eq!(
            described("Mine.", "Read a file. [effect: ReadOnly]"),
            "Mine. [effect: ReadOnly]"
        );
        assert_eq!(described("Mine.", "Ask."), "Mine.");
    }
}
