//! Learning scopes (REQ-PX-236, DR-PX-2026-12-09-023 section 4.6).
//!
//! Every learning artifact — a memory item, a trace, a statistic, a
//! candidate — carries one. The scope says how far what was learned may
//! travel: [`LearningScope::GlobalPublic`] holds only what was learned from
//! public and synthetic training material; everything learned from a
//! customer's work is in one of the four private scopes and stays under its
//! tenant. No product path moves an artifact from a private scope into
//! `GLOBAL_PUBLIC`.

use serde::{Deserialize, Serialize};

/// How far a learning artifact may travel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LearningScope {
    /// Learned from public and synthetic training material only. Nothing a
    /// task learns in a customer's repository is ever in this scope.
    GlobalPublic,
    /// One tenant (an organization, or a space inside it).
    Tenant,
    /// One repository of one tenant, named by its identity, not by where a
    /// checkout of it happens to be.
    Repository,
    /// One working context of one tenant: a person, a session or a run.
    Workspace,
    /// One agent profile of one tenant.
    Agent,
}

impl LearningScope {
    /// The wire label (`GLOBAL_PUBLIC`, `TENANT`, `REPOSITORY`, `WORKSPACE`,
    /// `AGENT`).
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            LearningScope::GlobalPublic => "GLOBAL_PUBLIC",
            LearningScope::Tenant => "TENANT",
            LearningScope::Repository => "REPOSITORY",
            LearningScope::Workspace => "WORKSPACE",
            LearningScope::Agent => "AGENT",
        }
    }

    /// The scope a label names; `None` for anything else.
    #[must_use]
    pub fn parse(label: &str) -> Option<Self> {
        Some(match label {
            "GLOBAL_PUBLIC" => LearningScope::GlobalPublic,
            "TENANT" => LearningScope::Tenant,
            "REPOSITORY" => LearningScope::Repository,
            "WORKSPACE" => LearningScope::Workspace,
            "AGENT" => LearningScope::Agent,
            _ => return None,
        })
    }

    /// Whether the scope is private to a tenant (every scope but
    /// `GLOBAL_PUBLIC`).
    #[must_use]
    pub fn is_private(self) -> bool {
        self != LearningScope::GlobalPublic
    }

    /// The learning scope of a memory scope kind (`run`, `session`, `user`,
    /// `agent_profile`, `repository`, `space`, `organization`). Every memory
    /// scope is private: no kind maps to `GLOBAL_PUBLIC`, and a kind this
    /// build does not know is treated as the narrowest private scope.
    #[must_use]
    pub fn of_memory_scope_kind(kind: &str) -> Self {
        match kind {
            "organization" | "space" => LearningScope::Tenant,
            "repository" => LearningScope::Repository,
            "agent_profile" => LearningScope::Agent,
            _ => LearningScope::Workspace,
        }
    }

    /// The learning scope of a memory scope key (`kind:id`).
    #[must_use]
    pub fn of_memory_scope_key(key: &str) -> Self {
        Self::of_memory_scope_kind(key.split(':').next().unwrap_or_default())
    }

    /// Whether a name a person, a tool or a file may write asks for the
    /// global public scope (`global`, `public`, `global_public`, any case,
    /// `-` for `_`). A caller refuses it for a private artifact by name
    /// instead of treating it as an unknown scope.
    #[must_use]
    pub fn names_global_public(named: &str) -> bool {
        matches!(
            named.trim().to_ascii_lowercase().replace('-', "_").as_str(),
            "global" | "public" | "global_public" | "globalpublic"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_memory_scope_is_global_public_and_labels_round_trip() {
        for kind in [
            "run",
            "session",
            "user",
            "agent_profile",
            "repository",
            "space",
            "organization",
            "something-new",
            "",
        ] {
            let s = LearningScope::of_memory_scope_kind(kind);
            assert!(s.is_private(), "{kind}");
            assert_eq!(
                LearningScope::of_memory_scope_key(&format!("{kind}:x:y")),
                s
            );
        }
        for s in [
            LearningScope::GlobalPublic,
            LearningScope::Tenant,
            LearningScope::Repository,
            LearningScope::Workspace,
            LearningScope::Agent,
        ] {
            assert_eq!(LearningScope::parse(s.label()), Some(s));
            assert_eq!(
                serde_json::to_string(&s).unwrap(),
                format!("\"{}\"", s.label())
            );
        }
        assert!(LearningScope::names_global_public(" Global-Public "));
        assert!(!LearningScope::names_global_public("organization"));
    }
}
