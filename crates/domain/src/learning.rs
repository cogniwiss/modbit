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

/// Whose a learning artifact is and how far it may travel: what a trace, a
/// pattern, a candidate and its impact record all carry, under the same three
/// names. Empty in an artifact written before the binding, which is then
/// nobody's: its id holds and no tenant learns from it.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct LearningBinding {
    /// The tenant; empty in the global public scope and where none was
    /// recorded.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tenant: String,
    /// The [`LearningScope`], by label.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub learning_scope: String,
    /// The identity of the repository, never a path.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub repository: String,
}

impl LearningBinding {
    /// What was learned in one repository of a tenant.
    #[must_use]
    pub fn repository(tenant: &str, repository: &str) -> Self {
        Self {
            tenant: tenant.to_owned(),
            learning_scope: LearningScope::Repository.label().to_owned(),
            repository: repository.to_owned(),
        }
    }

    /// What a tenant shares among its repositories.
    #[must_use]
    pub fn tenant(tenant: &str) -> Self {
        Self {
            tenant: tenant.to_owned(),
            learning_scope: LearningScope::Tenant.label().to_owned(),
            repository: String::new(),
        }
    }

    /// Written before the binding, or by somebody who is no tenant.
    #[must_use]
    pub fn is_unbound(&self) -> bool {
        *self == Self::default()
    }

    /// The scope it names; `None` when unbound.
    #[must_use]
    pub fn scope(&self) -> Option<LearningScope> {
        LearningScope::parse(&self.learning_scope)
    }

    /// Whether the three agree. The global public scope holds nothing of a
    /// tenant's or a repository's, and a private scope says whose it is.
    ///
    /// # Errors
    /// Why it is refused.
    pub fn check(&self) -> Result<(), String> {
        if self.learning_scope.is_empty() {
            return Ok(());
        }
        match self.scope() {
            None => Err(format!("`{}` is no learning scope", self.learning_scope)),
            Some(LearningScope::GlobalPublic)
                if !self.tenant.is_empty() || !self.repository.is_empty() =>
            {
                Err("PRIVATE_TO_GLOBAL_REFUSED: what a tenant's run taught does not enter the global public scope".into())
            }
            Some(scope) if scope.is_private() && self.tenant.is_empty() => Err(format!(
                "a {} artifact names no tenant",
                self.learning_scope
            )),
            Some(_) => Ok(()),
        }
    }

    /// Whether a reader in `reader`'s position may learn from this. The
    /// global public scope is everybody's; a tenant's is its own, and a
    /// repository's only where that repository is worked on. What names no
    /// origin is read only by a reader who names none, and what is private to
    /// one working context or agent is not read across contexts.
    #[must_use]
    pub fn may_be_read_by(&self, reader: &Self) -> bool {
        if self.check().is_err() {
            return false;
        }
        let same_tenant = !self.tenant.is_empty() && self.tenant == reader.tenant;
        match self.scope() {
            None => self.is_unbound() && reader.is_unbound(),
            Some(LearningScope::GlobalPublic) => true,
            Some(LearningScope::Tenant) => same_tenant,
            Some(LearningScope::Repository) => {
                same_tenant && !self.repository.is_empty() && self.repository == reader.repository
            }
            Some(LearningScope::Workspace | LearningScope::Agent) => false,
        }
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

    /// Nothing is read across tenants or repositories, and a global public
    /// artifact with a tenant on it is nobody's.
    #[test]
    fn a_binding_is_read_only_from_its_own_side() {
        let repo = LearningBinding::repository;
        let a1 = repo("a", "git:1");
        let a = LearningBinding::tenant("a");
        let public = LearningBinding {
            learning_scope: "GLOBAL_PUBLIC".into(),
            ..LearningBinding::default()
        };
        let unbound = LearningBinding::default();
        let readers = [
            a1.clone(),
            repo("a", "git:2"),
            a.clone(),
            repo("b", "git:1"),
            unbound.clone(),
        ];
        let reads = |x: &LearningBinding| readers.clone().map(|r| x.may_be_read_by(&r));
        assert_eq!(reads(&a1), [true, false, false, false, false]);
        assert_eq!(reads(&a), [true, true, true, false, false]);
        assert_eq!(reads(&public), [true; 5]);
        assert_eq!(reads(&unbound), [false, false, false, false, true]);
        for bad in [
            ("a", "GLOBAL_PUBLIC", ""),
            ("", "GLOBAL_PUBLIC", "git:1"),
            ("", "REPOSITORY", "git:1"),
            ("a", "global_public", ""),
            ("a", "", "git:1"),
            ("a", "REPOSITORY", ""),
            ("a", "WORKSPACE", ""),
            ("a", "AGENT", ""),
        ] {
            let x = LearningBinding {
                tenant: bad.0.into(),
                learning_scope: bad.1.into(),
                repository: bad.2.into(),
            };
            assert_eq!(reads(&x), [false; 5], "{bad:?}");
        }
    }
}
