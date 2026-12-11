//! What a knowledge record claims and how far it is trusted (REQ-PX-223,
//! DR-PX-2026-12-09-023 section 4.2).
//!
//! A memory item says which kind of claim it is — something that was
//! observed, something derived from observations, or a prediction — and it
//! carries a trust tier that follows from where it came from and whether an
//! independent check is recorded on it. Both are computed here, in one
//! place, for the item (`crates/memory`) and for its projection
//! (`crates/event-store`). A record written before the status existed has
//! none stored, and reads as the status its source implies.

use serde::{Deserialize, Serialize};

/// The kind of claim a knowledge record makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EpistemicStatus {
    /// Seen: stated by a person, read from the repository, or returned by a
    /// tool.
    Observed,
    /// Concluded from observations by an agent or a summary. Not seen.
    Derived,
    /// An expectation about a state nobody has observed. Never presented as
    /// repository state, and never a retrieval record.
    Predicted,
}

impl EpistemicStatus {
    /// The wire label (`OBSERVED`, `DERIVED`, `PREDICTED`).
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            EpistemicStatus::Observed => "OBSERVED",
            EpistemicStatus::Derived => "DERIVED",
            EpistemicStatus::Predicted => "PREDICTED",
        }
    }

    /// The status a label names, in either case; `None` for anything else.
    #[must_use]
    pub fn parse(label: &str) -> Option<Self> {
        Some(match label.trim().to_ascii_uppercase().as_str() {
            "OBSERVED" => EpistemicStatus::Observed,
            "DERIVED" => EpistemicStatus::Derived,
            "PREDICTED" => EpistemicStatus::Predicted,
            _ => return None,
        })
    }

    /// The status a record has when none is stored on it, from its source
    /// label (`user_stated`, `repository_scan`, `tool_output`, …): what a
    /// person stated, a repository scan read or a tool returned was
    /// observed; everything else is an inference.
    #[must_use]
    pub fn of_source(source: &str) -> Self {
        match source {
            "user_stated" | "repository_scan" | "tool_output" => EpistemicStatus::Observed,
            _ => EpistemicStatus::Derived,
        }
    }
}

/// How far a knowledge record is trusted. It is derived, never stored on
/// its own: the source and the recorded validation decide it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TrustTier {
    /// A person stated it.
    UserStated,
    /// An independent validation is recorded on it.
    Verified,
    /// Recorded by the product's own agent or tools, not yet checked.
    Unverified,
    /// It came from outside the product's control (the web, a peer agent, a
    /// transcript summary) and is not checked.
    External,
}

impl TrustTier {
    /// The wire label (`USER_STATED`, `VERIFIED`, `UNVERIFIED`, `EXTERNAL`).
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            TrustTier::UserStated => "USER_STATED",
            TrustTier::Verified => "VERIFIED",
            TrustTier::Unverified => "UNVERIFIED",
            TrustTier::External => "EXTERNAL",
        }
    }

    /// The tier of a record with this source label, validation flag and
    /// status. A prediction is never above `UNVERIFIED`: nothing validates
    /// a state nobody observed.
    #[must_use]
    pub fn of(source: &str, validated: bool, epistemic: EpistemicStatus) -> Self {
        let external = matches!(source, "web_content" | "peer_agent" | "transcript_summary");
        if epistemic == EpistemicStatus::Predicted {
            return if external {
                TrustTier::External
            } else {
                TrustTier::Unverified
            };
        }
        if source == "user_stated" {
            TrustTier::UserStated
        } else if validated {
            TrustTier::Verified
        } else if external {
            TrustTier::External
        } else {
            TrustTier::Unverified
        }
    }
}

/// The weight of a record's stated confidence against its recorded
/// outcomes: the prior counts as this many observations.
pub const CONFIDENCE_PRIOR_WEIGHT: f32 = 4.0;

/// The confidence of a record after its outcomes: the stated confidence as
/// a prior of [`CONFIDENCE_PRIOR_WEIGHT`] observations, then one
/// observation per recorded outcome. With no outcome it is the prior; it
/// stays inside `0.0..=1.0`; a success never lowers it and a failure never
/// raises it.
#[must_use]
pub fn confidence_after(prior: f32, successes: u32, failures: u32) -> f32 {
    let prior = prior.clamp(0.0, 1.0);
    let n = successes.saturating_add(failures);
    if n == 0 {
        return prior;
    }
    let s = successes as f32;
    ((prior * CONFIDENCE_PRIOR_WEIGHT + s) / (CONFIDENCE_PRIOR_WEIGHT + n as f32)).clamp(0.0, 1.0)
}

/// The kinds an evidence reference on a knowledge record may have.
pub const EVIDENCE_KINDS: &[&str] = &[
    "task",
    "event",
    "run",
    "test",
    "commit",
    "revision",
    "artifact",
    "effect",
    "checkpoint",
    "file",
];

/// Whether `reference` is a well-formed evidence reference: `<kind>:<value>`
/// with a kind of [`EVIDENCE_KINDS`], a non-empty value, no whitespace or
/// control character, and at most 300 bytes.
#[must_use]
pub fn is_evidence_reference(reference: &str) -> bool {
    let Some((kind, value)) = reference.split_once(':') else {
        return false;
    };
    EVIDENCE_KINDS.contains(&kind)
        && !value.is_empty()
        && reference.len() <= 300
        && !reference
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_with_no_stored_status_reads_as_its_source_implies() {
        assert_eq!(
            EpistemicStatus::of_source("user_stated"),
            EpistemicStatus::Observed
        );
        assert_eq!(
            EpistemicStatus::of_source("repository_scan"),
            EpistemicStatus::Observed
        );
        assert_eq!(
            EpistemicStatus::of_source("agent_observed"),
            EpistemicStatus::Derived
        );
        assert_eq!(
            EpistemicStatus::of_source("web_content"),
            EpistemicStatus::Derived
        );
        assert_eq!(
            EpistemicStatus::parse("predicted"),
            Some(EpistemicStatus::Predicted)
        );
        assert_eq!(EpistemicStatus::parse("guess"), None);
    }

    #[test]
    fn a_prediction_is_never_trusted_above_unverified() {
        use EpistemicStatus::{Derived, Observed, Predicted};
        assert_eq!(
            TrustTier::of("user_stated", true, Observed),
            TrustTier::UserStated
        );
        assert_eq!(
            TrustTier::of("agent_observed", true, Derived),
            TrustTier::Verified
        );
        assert_eq!(
            TrustTier::of("agent_observed", false, Derived),
            TrustTier::Unverified
        );
        assert_eq!(
            TrustTier::of("web_content", false, Derived),
            TrustTier::External
        );
        assert_eq!(
            TrustTier::of("user_stated", true, Predicted),
            TrustTier::Unverified
        );
        assert_eq!(
            TrustTier::of("agent_observed", true, Predicted),
            TrustTier::Unverified
        );
        assert_eq!(
            TrustTier::of("peer_agent", true, Predicted),
            TrustTier::External
        );
    }

    #[test]
    fn confidence_moves_with_outcomes_and_stays_in_range() {
        assert!((confidence_after(0.5, 0, 0) - 0.5).abs() < f32::EPSILON);
        let up = confidence_after(0.5, 1, 0);
        let down = confidence_after(0.5, 0, 1);
        assert!(up > 0.5 && down < 0.5);
        assert!((up - 0.6).abs() < 1e-6);
        assert!((down - 0.4).abs() < 1e-6);
        assert!(confidence_after(0.5, 2, 0) > up);
        assert!(confidence_after(1.0, 0, 1000) >= 0.0);
        assert!(confidence_after(0.0, 1000, 0) <= 1.0);
        assert!((confidence_after(7.0, 0, 0) - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn an_evidence_reference_has_a_known_kind_and_a_value() {
        assert!(is_evidence_reference("test:crate::a_test"));
        assert!(is_evidence_reference("commit:0a1b2c3"));
        assert!(is_evidence_reference(
            "task:00000000-0000-0000-0000-000000000001"
        ));
        assert!(!is_evidence_reference("done"));
        assert!(!is_evidence_reference("note:something"));
        assert!(!is_evidence_reference("test:"));
        assert!(!is_evidence_reference("test:a b"));
        assert!(!is_evidence_reference(&format!("test:{}", "a".repeat(400))));
    }
}
