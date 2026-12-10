//! `modbit-memory` — governed engineering memory (one canonical memory
//! interface; REQ-EV-0162, docs/19 "Engineering Memory", docs/18).
//!
//! Canonical owner: memory subsystem (`docs/12`, `docs/81`); the dependency
//! direction is enforced by `tools/architecture-lint`.
//!
//! This crate is the **pure domain** of engineering memory: the record
//! schema (scope, type, provenance, confidence, TTL, sensitivity,
//! supersedes/conflicts links, last validation revision), the promotion
//! gate that decides whether a proposed item may become curated durable
//! memory, and the supersession/conflict resolution the product surfaces
//! for inspection. It performs no I/O: the Core wraps it with the SQLite
//! metadata store, the `memory.query` / `memory.propose` tools and the
//! promotion events (docs/17, docs/30). Nothing here reads a transcript or
//! grants authority — a proposal from a transcript summary stays a proposal
//! until an independent validation promotes it (the M9.1 invariant).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The breadth a memory item applies to (docs/19: narrowest → broadest).
/// A scope carries the id of the specific run/session/repository/… it is
/// bound to; the broader scopes (`User`, `Organization`) name the principal
/// or tenant they belong to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum Scope {
    /// A single run.
    Run {
        /// The run id.
        id: String,
    },
    /// A session (across its runs).
    Session {
        /// The session id.
        id: String,
    },
    /// A human user.
    User {
        /// The user id.
        id: String,
    },
    /// An agent profile (a configured agent identity).
    AgentProfile {
        /// The agent profile id.
        id: String,
    },
    /// A repository, bound to the workspace it names.
    Repository {
        /// The repository/workspace id.
        id: String,
    },
    /// A space (a grouping of repositories/sessions).
    Space {
        /// The space id.
        id: String,
    },
    /// An organization / tenant.
    Organization {
        /// The organization/tenant id.
        id: String,
    },
}

impl Scope {
    /// The scope's breadth rank — narrowest (`Run` = 0) to broadest
    /// (`Organization` = 6). A narrower scope's memory is visible within it;
    /// a query at a given scope reads that scope and every broader one it is
    /// contained in (the caller supplies the containing ids).
    #[must_use]
    pub fn rank(&self) -> u8 {
        match self {
            Scope::Run { .. } => 0,
            Scope::Session { .. } => 1,
            Scope::User { .. } => 2,
            Scope::AgentProfile { .. } => 3,
            Scope::Repository { .. } => 4,
            Scope::Space { .. } => 5,
            Scope::Organization { .. } => 6,
        }
    }

    /// The scope's kind label (`run`, `session`, `user`, `agent_profile`,
    /// `repository`, `space`, `organization`) — the part of [`Scope::key`]
    /// before the colon.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Scope::Run { .. } => "run",
            Scope::Session { .. } => "session",
            Scope::User { .. } => "user",
            Scope::AgentProfile { .. } => "agent_profile",
            Scope::Repository { .. } => "repository",
            Scope::Space { .. } => "space",
            Scope::Organization { .. } => "organization",
        }
    }

    /// The learning scope of memory in this scope (REQ-PX-236). Every memory
    /// scope is private to its tenant: none is `GLOBAL_PUBLIC`.
    #[must_use]
    pub fn learning_scope(&self) -> modbit_domain::learning::LearningScope {
        modbit_domain::learning::LearningScope::of_memory_scope_kind(self.kind())
    }

    /// The canonical kind label for a name a person or tool may write
    /// (`agent` and `agent-profile` are `agent_profile`; case and `-` are
    /// forgiven). `None` for a name that is no scope — a caller refuses it
    /// instead of guessing a scope.
    #[must_use]
    pub fn canonical_kind(named: &str) -> Option<&'static str> {
        let n = named.trim().to_ascii_lowercase().replace('-', "_");
        Some(match n.as_str() {
            "run" => "run",
            "session" => "session",
            "user" => "user",
            "agent" | "agent_profile" | "agentprofile" => "agent_profile",
            "repository" | "repo" => "repository",
            "space" => "space",
            "organization" | "org" | "tenant" => "organization",
            _ => return None,
        })
    }

    /// Whether memory in this scope may be sensitive (docs/19: "sensitive
    /// memory requires policy-permitted scope"). The policy is the narrow
    /// ones: what stays with one run, one session or one person. A
    /// repository, a space, an organization or an agent profile is shared
    /// with whoever works there, so sensitive memory is refused in them.
    #[must_use]
    pub fn permits_sensitive(&self) -> bool {
        matches!(
            self,
            Scope::Run { .. } | Scope::Session { .. } | Scope::User { .. }
        )
    }

    /// A stable key for the scope (`kind:id`), used for grouping and dedup.
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Scope::Run { id } => format!("run:{id}"),
            Scope::Session { id } => format!("session:{id}"),
            Scope::User { id } => format!("user:{id}"),
            Scope::AgentProfile { id } => format!("agent_profile:{id}"),
            Scope::Repository { id } => format!("repository:{id}"),
            Scope::Space { id } => format!("space:{id}"),
            Scope::Organization { id } => format!("organization:{id}"),
        }
    }
}

/// The kind of engineering knowledge an item records (docs/19).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordType {
    /// A decision that was made (and why).
    Decision,
    /// A convention to follow.
    Convention,
    /// A durable fact about the system.
    Fact,
    /// A procedure (how to do a thing).
    Procedure,
    /// A failure pattern (what went wrong, how it is recognized).
    FailurePattern,
    /// Knowledge about a dependency.
    DependencyKnowledge,
    /// A user's stated preference.
    UserPreference,
}

/// Where an item came from — the origin that decides how far it must be
/// validated before it can be promoted (docs/19 "Promotion rules").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// The user stated it directly (trusted at the source).
    UserStated,
    /// The agent observed it while working (an inference, not yet checked).
    AgentObserved,
    /// A summary of a transcript — never promotable on its own (docs/19).
    TranscriptSummary,
    /// Content read from the web (untrusted until validated).
    WebContent,
    /// Output of a tool (untrusted until validated).
    ToolOutput,
    /// Told by a peer agent (untrusted until validated).
    PeerAgent,
    /// Scanned from the repository at a revision (binds to that revision).
    RepositoryScan,
}

impl Source {
    /// Whether an item from this source may be promoted on its own — i.e.
    /// without an independent validation recorded on it. Only what the user
    /// stated directly is trusted at its source.
    #[must_use]
    pub fn promotable_unvalidated(self) -> bool {
        matches!(self, Source::UserStated)
    }
}

/// How restricted an item is. Sensitive memory may be promoted only into a
/// scope the policy permits (the caller decides that permission; the gate
/// enforces that a sensitive item is not promoted without it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sensitivity {
    /// Ordinary engineering knowledge.
    Normal,
    /// Sensitive — a permitted scope is required to promote it.
    Sensitive,
}

/// The lifecycle state of a memory item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Proposed (`memory.propose`): a candidate, never read by `memory.query`.
    Proposed,
    /// Curated: promoted, durable, readable by scoped queries.
    Curated,
    /// Superseded by a later curated item.
    Superseded,
    /// Deleted by an allowed actor.
    Deleted,
    /// Past its TTL — no longer read, kept for inspection.
    Expired,
}

/// The marker that stands where personal detail was removed.
pub const PERSONAL_REDACTED: &str = "[personal]";

/// Remove user-specific detail from text before it reaches a shared scope
/// (PX-188): email addresses, phone numbers, and the account name inside a
/// home-directory path (`/Users/<name>/`, `/home/<name>/`,
/// `C:\\Users\\<name>\\`). Everything else is untouched, so ordinary
/// text keeps its meaning. Pure and idempotent.
#[must_use]
pub fn redact_personal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let rest: String = chars[i..].iter().take(12).collect();
        // A home directory: keep the prefix, drop the account name.
        let prefix = ["/Users/", "/home/", "C:\\Users\\", "c:\\users\\"]
            .into_iter()
            .find(|p| rest.starts_with(p));
        if let Some(p) = prefix {
            let sep = if p.contains('\\') { '\\' } else { '/' };
            let start = i + p.chars().count();
            let mut j = start;
            while j < chars.len() && chars[j] != sep && !chars[j].is_whitespace() {
                j += 1;
            }
            if j > start && chars[start..j].iter().collect::<String>() != PERSONAL_REDACTED {
                out.push_str(p);
                out.push_str(PERSONAL_REDACTED);
                i = j;
                continue;
            }
        }
        // An email address: a word run around an '@' with a dotted domain.
        if chars[i] == '@' && i > 0 {
            let mut a = i;
            while a > 0 && is_local(chars[a - 1]) {
                a -= 1;
            }
            let mut b = i + 1;
            while b < chars.len() && (chars[b].is_alphanumeric() || matches!(chars[b], '.' | '-')) {
                b += 1;
            }
            while b > i + 1 && chars[b - 1] == '.' {
                b -= 1;
            }
            let domain: String = chars[i + 1..b].iter().collect();
            if a < i && domain.contains('.') && !domain.starts_with('.') {
                let kept = out.chars().count() - (i - a);
                out = out.chars().take(kept).collect();
                out.push_str(PERSONAL_REDACTED);
                i = b;
                continue;
            }
        }
        // A phone number: 9+ digits across digits, spaces, dashes, dots,
        // parentheses and an optional leading plus.
        if chars[i].is_ascii_digit()
            || (chars[i] == '+' && chars.get(i + 1).is_some_and(char::is_ascii_digit))
        {
            let mut j = i;
            let mut digits = 0;
            while j < chars.len()
                && (chars[j].is_ascii_digit()
                    || matches!(chars[j], ' ' | '-' | '.' | '(' | ')' | '+'))
            {
                if chars[j].is_ascii_digit() {
                    digits += 1;
                }
                j += 1;
            }
            while j > i && !chars[j - 1].is_ascii_digit() {
                j -= 1;
            }
            let dotted_version = chars[i..j].iter().all(|c| c.is_ascii_digit() || *c == '.');
            if digits >= 9 && !dotted_version {
                out.push_str(PERSONAL_REDACTED);
                i = j;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn source_label(source: Source) -> String {
    serde_json::to_value(source)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn is_local(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '.' | '_' | '+' | '-' | '%')
}

pub use modbit_domain::knowledge::{EpistemicStatus, TrustTier};

/// What an item is about (REQ-PX-223): a file of the repository, or one
/// definition in it, with the digest of that content when the item was
/// bound. The item holds while every subject's content still has its
/// digest; where the file sits in history does not matter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subject {
    /// Root-relative path, `/`-separated.
    pub path: String,
    /// The definition inside the file (`name` or `Container::name`); `None`
    /// binds the whole file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    /// sha256 (hex) of the file's bytes, or of the definition's bytes.
    pub digest: String,
}

impl Subject {
    /// `path` or `path#symbol`.
    #[must_use]
    pub fn label(&self) -> String {
        match &self.symbol {
            Some(s) => format!("{}#{s}", self.path),
            None => self.path.clone(),
        }
    }
}

/// The outcomes recorded against an item (REQ-PX-223): how often a task
/// that carried it in its prompt was accepted or sent back, and the
/// confidence the item had before the first of them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Outcomes {
    /// Tasks that carried the item and were accepted.
    #[serde(default)]
    pub successes: u32,
    /// Tasks that carried the item and were sent back.
    #[serde(default)]
    pub failures: u32,
    /// The confidence before any outcome (the prior the outcomes move).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior: Option<f32>,
}

impl Outcomes {
    /// No outcome recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.successes == 0 && self.failures == 0 && self.prior.is_none()
    }
}

/// One governed engineering-memory item (docs/19: every field an item
/// stores). Values are the item's own; the store adds nothing implicit.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MemoryItem {
    /// Stable id (content-addressed at proposal; see [`MemoryItem::propose`]).
    pub id: String,
    /// The breadth it applies to.
    pub scope: Scope,
    /// The kind of knowledge.
    pub record_type: RecordType,
    /// A short, stable subject the item is about — its dedup/conflict key
    /// within a scope and record type (e.g. "test runner", "auth flow").
    pub topic: String,
    /// The knowledge itself (data, never authority).
    pub content: String,
    /// Where it came from.
    pub source: Source,
    /// Who recorded it (an actor label: `user:<id>`, `agent:<id>`, …).
    pub author: String,
    /// Confidence in the item, `0.0..=1.0`.
    pub confidence: f32,
    /// When it was created (ms).
    pub created_at_ms: i64,
    /// When it expires (ms); `None` = no TTL.
    pub expires_at_ms: Option<i64>,
    /// How restricted it is.
    pub sensitivity: Sensitivity,
    /// Items this one replaces (their ids) when it is promoted.
    pub supersedes: Vec<String>,
    /// Items this one is recorded to conflict with (their ids).
    pub conflicts: Vec<String>,
    /// The repository revision this item was last validated against
    /// (required to promote a `Repository`-scoped item; it staled when the
    /// revision moves on).
    pub last_validation_revision: Option<String>,
    /// Whether an independent validation has been recorded on the item (a
    /// check beyond the source itself). A proposal carries `false`.
    pub validated: bool,
    /// The lifecycle state.
    pub status: Status,
    /// The tenant the item's id is bound to (REQ-PX-236). An item written
    /// before ids were bound has none, and its id stays what it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<String>,
    /// The kind of claim the item makes (REQ-PX-223). An item written
    /// before the status existed stores none and reads as its source
    /// implies ([`MemoryItem::epistemic_status`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epistemic: Option<EpistemicStatus>,
    /// Evidence references (`<kind>:<value>`): what the item rests on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    /// What the item is about, bound by content digest. An item with
    /// subjects is invalid once one of them changes, and is not tied to
    /// the repository's revision.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subjects: Vec<Subject>,
    /// The outcomes recorded against the item; `confidence` follows them.
    #[serde(default, skip_serializing_if = "Outcomes::is_empty")]
    pub outcomes: Outcomes,
}

impl MemoryItem {
    /// The content-addressed id of an item: over the scope, record type,
    /// topic and content, and — when the item is bound to one — the tenant,
    /// so two tenants that write the same words in a scope key they share
    /// (a person id, an agent profile, a repository) hold two items.
    #[must_use]
    pub fn content_id(
        tenant: Option<&str>,
        scope: &Scope,
        record_type: RecordType,
        topic: &str,
        content: &str,
    ) -> String {
        let mut h = Sha256::new();
        if let Some(t) = tenant {
            h.update(b"tenant:");
            h.update(t.as_bytes());
            h.update([0]);
        }
        h.update(scope.key().as_bytes());
        h.update([0]);
        h.update(serde_json::to_vec(&record_type).unwrap_or_default());
        h.update([0]);
        h.update(topic.as_bytes());
        h.update([0]);
        h.update(content.as_bytes());
        hex::encode(h.finalize())
    }

    /// The item bound to `tenant`: its id is re-derived with the tenant in
    /// it ([`MemoryItem::content_id`]); nothing else changes.
    #[must_use]
    pub fn bound_to(mut self, tenant: &str) -> Self {
        self.id = Self::content_id(
            Some(tenant),
            &self.scope,
            self.record_type,
            &self.topic,
            &self.content,
        );
        self.tenant = Some(tenant.to_owned());
        self
    }

    /// A fresh proposal. Its id is content-addressed over the scope, record
    /// type, topic and content, so the same proposal made twice is one item
    /// (the store can dedup on id). A proposal is never validated and is
    /// always `Proposed`.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn propose(
        scope: Scope,
        record_type: RecordType,
        topic: impl Into<String>,
        content: impl Into<String>,
        source: Source,
        author: impl Into<String>,
        confidence: f32,
        created_at_ms: i64,
    ) -> Self {
        let topic = topic.into();
        let content = content.into();
        let id = Self::content_id(None, &scope, record_type, &topic, &content);
        MemoryItem {
            id,
            scope,
            record_type,
            topic,
            content,
            source,
            author: author.into(),
            confidence: confidence.clamp(0.0, 1.0),
            created_at_ms,
            expires_at_ms: None,
            sensitivity: Sensitivity::Normal,
            supersedes: Vec::new(),
            conflicts: Vec::new(),
            last_validation_revision: None,
            validated: false,
            status: Status::Proposed,
            tenant: None,
            epistemic: None,
            evidence: Vec::new(),
            subjects: Vec::new(),
            outcomes: Outcomes::default(),
        }
    }

    /// The kind of claim the item makes: the stored status, or the one its
    /// source implies for an item written before the status existed.
    #[must_use]
    pub fn epistemic_status(&self) -> EpistemicStatus {
        self.epistemic
            .unwrap_or_else(|| EpistemicStatus::of_source(&source_label(self.source)))
    }

    /// How far the item is trusted: from its source, the validation
    /// recorded on it and its status. Derived, never stored.
    #[must_use]
    pub fn trust_tier(&self) -> TrustTier {
        TrustTier::of(
            &source_label(self.source),
            self.validated,
            self.epistemic_status(),
        )
    }

    /// The item after one recorded outcome: the count moves, and the
    /// confidence is the prior moved by every outcome so far
    /// ([`modbit_domain::knowledge::confidence_after`]). The id does not
    /// change: an outcome is about the item, not a new item.
    #[must_use]
    pub fn with_outcome(&self, success: bool) -> Self {
        let mut next = self.clone();
        let prior = self.outcomes.prior.unwrap_or(self.confidence);
        next.outcomes.prior = Some(prior);
        if success {
            next.outcomes.successes = next.outcomes.successes.saturating_add(1);
        } else {
            next.outcomes.failures = next.outcomes.failures.saturating_add(1);
        }
        next.confidence = modbit_domain::knowledge::confidence_after(
            prior,
            next.outcomes.successes,
            next.outcomes.failures,
        );
        next
    }

    /// The item after a person's edit (PX-113). Only a proposal or a curated
    /// item can be edited. An edit that changes the topic or the content is
    /// a different item (ids are content-addressed): the result has a new id,
    /// names the edited one in `supersedes`, and the caller retires the old
    /// one in the same transaction. An edit of confidence or time to live
    /// alone keeps the id and the item is replaced in place. What a person
    /// edits is what that person states, so an edit by a `user:` author makes
    /// the item `UserStated` and validated; any other author leaves the source
    /// as it was and the item as unvalidated as it was.
    pub fn edited(
        &self,
        edit: &MemoryEdit,
        author: &str,
        now_ms: i64,
    ) -> Result<Self, EditRefusal> {
        if !matches!(self.status, Status::Proposed | Status::Curated) {
            return Err(EditRefusal::NotEditable {
                status: self.status,
            });
        }
        let topic = edit
            .topic
            .as_deref()
            .map_or_else(|| self.topic.clone(), |t| t.trim().to_owned());
        let content = edit.content.clone().unwrap_or_else(|| self.content.clone());
        if topic.is_empty() || content.trim().is_empty() {
            return Err(EditRefusal::Empty);
        }
        let mut next = MemoryItem::propose(
            self.scope.clone(),
            self.record_type,
            topic,
            content,
            self.source,
            self.author.clone(),
            edit.confidence.unwrap_or(self.confidence),
            self.created_at_ms,
        );
        if let Some(t) = &self.tenant {
            next = next.bound_to(t);
        }
        next.expires_at_ms = match edit.ttl_ms {
            Some(Some(ttl)) => Some(now_ms.saturating_add(ttl)),
            Some(None) => None,
            None => self.expires_at_ms,
        };
        next.sensitivity = edit.sensitivity.unwrap_or(self.sensitivity);
        next.supersedes = self.supersedes.clone();
        next.conflicts = self.conflicts.clone();
        next.last_validation_revision = self.last_validation_revision.clone();
        next.validated = self.validated;
        next.status = self.status;
        next.epistemic = self.epistemic;
        next.evidence = self.evidence.clone();
        next.subjects = self.subjects.clone();
        // The outcomes are about the words that were in the prompt: an
        // edit that keeps them and states no new confidence keeps the
        // outcomes; anything else starts from the edited confidence.
        if next.id == self.id && edit.confidence.is_none() {
            next.outcomes = self.outcomes;
        }
        if author.starts_with("user:") {
            next.source = Source::UserStated;
            next.validated = true;
            next.author = author.to_owned();
        }
        if next.id != self.id {
            next.created_at_ms = now_ms;
            if !next.supersedes.contains(&self.id) {
                next.supersedes.push(self.id.clone());
            }
        }
        Ok(next)
    }

    /// The item as it is stored when a person shares it into a broader scope
    /// (PX-188): the same knowledge with personal detail removed
    /// ([`redact_personal`]), a new proposal in `target` (content-addressed
    /// there), authored by the sharer, and never validated by the act of
    /// sharing. The source item's id stays with the caller, which records it
    /// on the event so the link back is kept. `None` when `target` is not
    /// broader than the item's own scope (a share only widens).
    #[must_use]
    pub fn shared_as(&self, target: Scope, author: &str, now_ms: i64) -> Option<Self> {
        if target.rank() <= self.scope.rank() {
            return None;
        }
        let mut out = MemoryItem::propose(
            target,
            self.record_type,
            redact_personal(&self.topic),
            redact_personal(&self.content),
            self.source,
            author,
            self.confidence,
            now_ms,
        );
        if let Some(t) = &self.tenant {
            out = out.bound_to(t);
        }
        out.sensitivity = self.sensitivity;
        out.expires_at_ms = self.expires_at_ms;
        out.last_validation_revision = self.last_validation_revision.clone();
        // What kind of claim it is travels with it. Its subjects do not:
        // they are paths of one repository, and a broader scope is not one.
        out.epistemic = self.epistemic;
        out.evidence = self.evidence.clone();
        Some(out)
    }

    /// The key an item occupies within its scope: scope + record type +
    /// topic. Two curated items with the same key are in conflict unless one
    /// supersedes the other.
    #[must_use]
    pub fn conflict_key(&self) -> String {
        format!(
            "{}|{}|{}",
            self.scope.key(),
            serde_json::to_string(&self.record_type).unwrap_or_default(),
            self.topic.trim().to_lowercase()
        )
    }

    /// Whether the item is past its TTL at `now_ms`.
    #[must_use]
    pub fn is_expired(&self, now_ms: i64) -> bool {
        self.expires_at_ms.is_some_and(|e| now_ms >= e)
    }
}

/// What a person changes in an item ([`MemoryItem::edited`]). Absent fields
/// stay as they are.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MemoryEdit {
    /// A new topic.
    pub topic: Option<String>,
    /// New content.
    pub content: Option<String>,
    /// A new confidence.
    pub confidence: Option<f32>,
    /// `Some(Some(ms))` sets a time to live from now, `Some(None)` removes it.
    pub ttl_ms: Option<Option<i64>>,
    /// A new sensitivity.
    pub sensitivity: Option<Sensitivity>,
}

/// Why an edit was refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EditRefusal {
    /// Only a proposal or a curated item is editable.
    NotEditable {
        /// The state it is in.
        status: Status,
    },
    /// The topic or the content would be empty.
    Empty,
}

/// What the caller knows at promotion time that the item itself cannot:
/// whether the item's scope is one the policy permits for sensitive memory,
/// and the current repository revision (to check a repository fact is not
/// stale). Supplied by the Core from the lease/policy and the workspace.
#[derive(Clone, Debug, Default)]
pub struct PromotionContext {
    /// The scope is permitted to hold sensitive memory (from policy).
    pub scope_permits_sensitive: bool,
    /// The current repository revision, when the workspace has one.
    pub current_repository_revision: Option<String>,
    /// Now (ms), to reject an already-expired proposal.
    pub now_ms: i64,
    /// For an item with subjects (REQ-PX-223): `Some(None)` when every
    /// subject's content still has its digest, `Some(Some(label))` naming
    /// the first that changed, `None` when nothing compared them.
    pub subject_check: Option<Option<String>>,
}

/// Why a promotion was refused (docs/19 "Promotion rules"). Each is a
/// distinct, inspectable reason — the product shows it, the agent never
/// works around it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PromotionRefusal {
    /// The item is not a proposal (already curated/superseded/deleted).
    NotProposed {
        /// The state it is in instead of `Proposed`.
        status: Status,
    },
    /// A transcript summary cannot promote on its own — it needs an
    /// independent validation first.
    TranscriptNotValidated,
    /// Web/tool/peer content is untrusted until validated.
    UntrustedSourceNotValidated {
        /// The untrusted source.
        source: Source,
    },
    /// A repository-scoped fact must bind to the current revision; it is
    /// missing or stale.
    RepositoryRevisionStale {
        /// The revision the item is bound to, if any.
        pinned: Option<String>,
        /// The workspace's current revision, if any.
        current: Option<String>,
    },
    /// Sensitive memory needs a policy-permitted scope.
    SensitiveScopeNotPermitted,
    /// The item is bound to subjects and one of them changed since it was
    /// bound, or nothing could compare them (REQ-PX-223).
    SubjectChanged {
        /// The subject that changed (`path` or `path#symbol`); `None` when
        /// the subjects could not be compared.
        subject: Option<String>,
    },
    /// The proposal is already expired.
    Expired,
    /// The content is empty.
    Empty,
}

/// Decide whether a proposed item may become curated durable memory. Pure:
/// the same item and context always give the same verdict, and the reason
/// (when refused) is one the product can show. Promotion never happens for a
/// transcript summary that carries no independent validation — the M9.1
/// invariant.
pub fn promotion_check(item: &MemoryItem, ctx: &PromotionContext) -> Result<(), PromotionRefusal> {
    if item.status != Status::Proposed {
        return Err(PromotionRefusal::NotProposed {
            status: item.status,
        });
    }
    if item.content.trim().is_empty() {
        return Err(PromotionRefusal::Empty);
    }
    if item.is_expired(ctx.now_ms) {
        return Err(PromotionRefusal::Expired);
    }
    // A transcript summary alone cannot promote (docs/19).
    if item.source == Source::TranscriptSummary && !item.validated {
        return Err(PromotionRefusal::TranscriptNotValidated);
    }
    // Web/tool/peer content is untrusted until validated.
    if !item.source.promotable_unvalidated()
        && item.source != Source::RepositoryScan
        && item.source != Source::AgentObserved
        && !item.validated
    {
        return Err(PromotionRefusal::UntrustedSourceNotValidated {
            source: item.source,
        });
    }
    // An agent's own observation is an inference — it too needs a validation
    // before it becomes durable (only what the user stated is trusted at the
    // source).
    if item.source == Source::AgentObserved && !item.validated {
        return Err(PromotionRefusal::UntrustedSourceNotValidated {
            source: item.source,
        });
    }
    // REQ-PX-223: an item bound to subjects is current while their content
    // is, wherever the repository's revision has moved to.
    if !item.subjects.is_empty() {
        match &ctx.subject_check {
            Some(None) => {}
            Some(Some(which)) => {
                return Err(PromotionRefusal::SubjectChanged {
                    subject: Some(which.clone()),
                });
            }
            None => return Err(PromotionRefusal::SubjectChanged { subject: None }),
        }
    } else if matches!(item.scope, Scope::Repository { .. })
        || item.source == Source::RepositoryScan
    {
        // Repository facts bind to the revision; a scan must carry the
        // current one (docs/19: they stale).
        match (
            &item.last_validation_revision,
            &ctx.current_repository_revision,
        ) {
            (Some(pinned), Some(current)) if pinned == current => {}
            (pinned, current) => {
                return Err(PromotionRefusal::RepositoryRevisionStale {
                    pinned: pinned.clone(),
                    current: current.clone(),
                });
            }
        }
    }
    // Sensitive memory needs a policy-permitted scope.
    if item.sensitivity == Sensitivity::Sensitive && !ctx.scope_permits_sensitive {
        return Err(PromotionRefusal::SensitiveScopeNotPermitted);
    }
    Ok(())
}

/// An in-memory index of curated and proposed items, for query and for
/// surfacing conflicts. The Core mirrors the durable SQLite store into one
/// of these to answer `memory.query` and the inspection view; this type
/// holds no I/O and is the single place the query and conflict semantics
/// live.
#[derive(Default)]
pub struct MemoryStore {
    items: BTreeMap<String, MemoryItem>,
}

impl MemoryStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert or replace an item by id (the caller's durable record is the
    /// source of truth; this mirrors it).
    pub fn upsert(&mut self, item: MemoryItem) {
        self.items.insert(item.id.clone(), item);
    }

    /// The item by id.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&MemoryItem> {
        self.items.get(id)
    }

    /// Every item, in id order.
    pub fn all(&self) -> impl Iterator<Item = &MemoryItem> {
        self.items.values()
    }

    /// Promote a proposal to curated at `now_ms`, superseding the items it
    /// names (they become `Superseded`). Returns the ids that were
    /// superseded. The caller has already run [`promotion_check`]; this
    /// applies the state change to the mirror.
    pub fn promote(&mut self, id: &str) -> Vec<String> {
        let (supersedes, curated) = match self.items.get_mut(id) {
            Some(item) if item.status == Status::Proposed => {
                item.status = Status::Curated;
                // Promotion is the governed validation: the gate has run and a
                // person or policy has said yes, so the curated item carries
                // that validation from here on.
                item.validated = true;
                (item.supersedes.clone(), true)
            }
            _ => (Vec::new(), false),
        };
        if !curated {
            return Vec::new();
        }
        let mut done = Vec::new();
        for sid in supersedes {
            if let Some(prior) = self.items.get_mut(&sid)
                && prior.status == Status::Curated
            {
                prior.status = Status::Superseded;
                done.push(sid);
            }
        }
        done
    }

    /// Curated items visible to a query at the given scope keys (the scope
    /// the run is in and every broader scope that contains it, which the
    /// caller supplies), newest first, expired items excluded. Never returns
    /// a proposal — the M9.1 invariant that `memory.query` reads only
    /// curated memory.
    #[must_use]
    pub fn query(&self, scope_keys: &[String], now_ms: i64) -> Vec<&MemoryItem> {
        let mut out: Vec<&MemoryItem> = self
            .items
            .values()
            .filter(|i| i.status == Status::Curated)
            .filter(|i| !i.is_expired(now_ms))
            .filter(|i| scope_keys.iter().any(|k| k == &i.scope.key()))
            .collect();
        out.sort_by(|a, b| b.created_at_ms.cmp(&a.created_at_ms).then(a.id.cmp(&b.id)));
        out
    }

    /// The conflicts among curated items: groups of two or more curated,
    /// unexpired items sharing a [`MemoryItem::conflict_key`] where none is
    /// superseded — the inspectable state QUAL-EV-0162 requires. Each group
    /// is the item ids, in id order.
    #[must_use]
    pub fn conflicts(&self, now_ms: i64) -> Vec<Vec<String>> {
        let mut by_key: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for item in self.items.values() {
            if item.status == Status::Curated && !item.is_expired(now_ms) {
                by_key
                    .entry(item.conflict_key())
                    .or_default()
                    .push(item.id.clone());
            }
        }
        by_key
            .into_values()
            .filter(|ids| ids.len() > 1)
            .map(|mut ids| {
                ids.sort();
                ids
            })
            .collect()
    }
}

/// What a task offers when it asks which curated memory applies to it.
#[derive(Clone, Debug, Default)]
pub struct SelectionInput<'a> {
    /// The scope keys of the task's chain (any order; precedence comes from
    /// each item's [`Scope::rank`]).
    pub scope_keys: &'a [String],
    /// The task goal (data; only its words are used).
    pub goal: &'a str,
    /// Further words that say what the task is about: selected paths,
    /// symbols, failing checks.
    pub hints: &'a [String],
    /// Now (ms): expired items are not selected.
    pub now_ms: i64,
    /// The repository's current revision, when known: a repository fact
    /// validated against another revision is stale.
    pub current_revision: Option<&'a str>,
    /// Which score orders the candidates (PX-186); recorded with the
    /// selection.
    pub ranking: Ranking,
    /// The subject check (REQ-PX-223): for each item with subjects whose
    /// content was compared with the workspace, `None` when every digest
    /// holds or the label of the first subject that changed. An item with
    /// subjects that is absent here was not checked and is not offered.
    pub subject_check: Option<&'a BTreeMap<String, Option<String>>>,
}

/// The score a selection orders its candidates by (PX-186). A ranking is
/// pure and deterministic over the store and the input; the one that ran is
/// recorded with the selection, with its weights, so a prompt's memory can
/// be traced to the rule that chose it. A new ranking is added here only
/// when the memory-ranking comparison of the memory axis
/// (`benchmarks/agent-engineering`, `competence-baseline memory-ranking`)
/// shows it recalls more at the same token budget; the PX-186 candidate
/// (recency, importance by record type, a diversity penalty) recalled less
/// and was reverted (`evidence/m10/PX-186`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ranking {
    /// M9.1/PX-113: keyword relevance 0.5, scope precedence 0.2, confidence
    /// 0.2, validated or user-stated 0.1.
    #[default]
    KeywordV1,
}

/// The weights of a [`Ranking`] (recorded with each selection).
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct RankingWeights {
    /// Keyword relevance to the goal and hints.
    pub relevance: f32,
    /// Scope precedence (narrower is higher).
    pub precedence: f32,
    /// The item's confidence.
    pub confidence: f32,
    /// Validated or stated by the user.
    pub validated: f32,
}

impl Ranking {
    /// Every ranking.
    pub const ALL: [Ranking; 1] = [Ranking::KeywordV1];

    /// The stable version label recorded with a selection.
    #[must_use]
    pub fn version(self) -> &'static str {
        match self {
            Ranking::KeywordV1 => "keyword-v1",
        }
    }

    /// The ranking a version label names; `None` for any other text.
    #[must_use]
    pub fn from_version(label: &str) -> Option<Self> {
        Ranking::ALL
            .into_iter()
            .find(|r| r.version() == label.trim())
    }

    /// The ranking's weights.
    #[must_use]
    pub fn weights(self) -> RankingWeights {
        match self {
            Ranking::KeywordV1 => RankingWeights {
                relevance: 0.5,
                precedence: 0.2,
                confidence: 0.2,
                validated: 0.1,
            },
        }
    }

    /// The record of the ranking kept with a selection: its version and
    /// weights.
    #[must_use]
    pub fn record(self) -> serde_json::Value {
        serde_json::json!({"version": self.version(), "weights": self.weights()})
    }
}

/// One item chosen for a task, with why.
#[derive(Clone, Debug)]
pub struct Selected<'a> {
    /// The item.
    pub item: &'a MemoryItem,
    /// Ranking score, `0.0..=1.0`.
    pub score: f32,
    /// Human-readable reasons (`relevant: topic,content`, `standing`,
    /// `scope:user`, …).
    pub reasons: Vec<String>,
    /// Other curated items on the same scope, type and topic (an unresolved
    /// conflict, shown to the model as one rather than silently picked).
    pub conflicts_with: Vec<String>,
}

/// Why an item was left out of a selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Excluded {
    /// The item.
    pub id: String,
    /// `sensitive` | `stale_revision` | `subject_changed:<path[#symbol]>` |
    /// `subject_unchecked` | `shadowed_by:<id>` | `irrelevant`.
    pub reason: String,
}

/// The outcome of [`MemoryStore::select`].
#[derive(Clone, Debug, Default)]
pub struct Selection<'a> {
    /// Chosen items, best first (score descending, then narrower scope,
    /// then id — deterministic).
    pub selected: Vec<Selected<'a>>,
    /// What was left out and why.
    pub excluded: Vec<Excluded>,
    /// The ranking that ordered `selected`.
    pub ranking: Ranking,
}

/// Words that carry no relevance signal.
const STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "that", "this", "from", "into", "are", "was", "were", "not",
    "you", "your", "how", "what", "when", "where", "why", "who", "can", "should", "would", "could",
    "has", "have", "had", "its", "our", "use", "using", "add", "fix", "make", "all",
];

fn terms_of(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for w in text.split(|c: char| !c.is_alphanumeric() && c != '_') {
        // `compute_total` is both itself and `compute`, `total`.
        for piece in std::iter::once(w).chain(w.split('_')) {
            let t = piece.to_lowercase();
            if t.chars().count() >= 3 && !STOPWORDS.contains(&t.as_str()) && !out.contains(&t) {
                out.push(t);
            }
        }
    }
    out
}

impl MemoryStore {
    /// Choose the curated memory that applies to a task: in scope, unexpired,
    /// not sensitive (a sensitive item is never offered to a prompt on its
    /// own), not a repository fact validated against a revision the
    /// repository has moved past, and relevant — it shares words with the
    /// task, or it is a standing convention or preference. An item whose
    /// topic and record type a narrower-scope item also holds is shadowed by
    /// it: precedence is run, session, user, agent profile, repository,
    /// space, organization, and the same key in one scope is a conflict that
    /// is carried, not resolved. Pure and deterministic.
    #[must_use]
    pub fn select<'a>(&'a self, input: &SelectionInput<'_>) -> Selection<'a> {
        let w = input.ranking.weights();
        let in_scope = self.query(input.scope_keys, input.now_ms);
        let mut terms = terms_of(input.goal);
        for h in input.hints {
            for t in terms_of(h) {
                if !terms.contains(&t) {
                    terms.push(t);
                }
            }
        }
        let mut excluded: Vec<Excluded> = Vec::new();
        let mut candidates: Vec<(&MemoryItem, f32, Vec<String>)> = Vec::new();
        for item in in_scope {
            if item.sensitivity == Sensitivity::Sensitive {
                excluded.push(Excluded {
                    id: item.id.clone(),
                    reason: "sensitive".into(),
                });
                continue;
            }
            // REQ-PX-223: an item bound to subjects is judged by their
            // content, and only by it: it holds while every digest holds,
            // whatever the repository's revision is, and it is not offered
            // once one changed or when nothing compared them.
            let bound = !item.subjects.is_empty();
            if bound {
                let verdict = input.subject_check.and_then(|c| c.get(&item.id));
                let reason = match verdict {
                    Some(None) => None,
                    Some(Some(which)) => Some(format!("subject_changed:{which}")),
                    None => Some("subject_unchecked".to_owned()),
                };
                if let Some(reason) = reason {
                    excluded.push(Excluded {
                        id: item.id.clone(),
                        reason,
                    });
                    continue;
                }
            }
            let binds_revision = !bound
                && matches!(item.scope, Scope::Repository { .. })
                && (item.record_type == RecordType::Fact || item.source == Source::RepositoryScan);
            if binds_revision
                && let Some(current) = input.current_revision
                && item.last_validation_revision.as_deref() != Some(current)
            {
                excluded.push(Excluded {
                    id: item.id.clone(),
                    reason: "stale_revision".into(),
                });
                continue;
            }
            let topic = item.topic.to_lowercase();
            let content = item.content.to_lowercase();
            let topic_hits = terms.iter().filter(|t| topic.contains(t.as_str())).count();
            let content_hits = terms
                .iter()
                .filter(|t| content.contains(t.as_str()))
                .count();
            let standing = matches!(
                item.record_type,
                RecordType::UserPreference | RecordType::Convention
            );
            if topic_hits == 0 && content_hits == 0 && !standing {
                excluded.push(Excluded {
                    id: item.id.clone(),
                    reason: "irrelevant".into(),
                });
                continue;
            }
            let denom = (3 * terms.len().max(1)) as f32;
            let relevance = ((3 * topic_hits + content_hits) as f32 / denom).min(1.0);
            let precedence = 1.0 - f32::from(item.scope.rank()) / 6.0;
            let validated = if item.validated || item.source == Source::UserStated {
                1.0
            } else {
                0.0
            };
            let score = w.relevance * relevance
                + w.precedence * precedence
                + w.confidence * item.confidence
                + w.validated * validated;
            let mut reasons = Vec::new();
            if topic_hits + content_hits > 0 {
                reasons.push(format!(
                    "relevant: {}",
                    match (topic_hits > 0, content_hits > 0) {
                        (true, true) => "topic,content",
                        (true, false) => "topic",
                        _ => "content",
                    }
                ));
            }
            if standing {
                reasons.push("standing".into());
            }
            reasons.push(format!("scope:{}", item.scope.kind()));
            candidates.push((item, score, reasons));
        }
        // Precedence: the narrowest scope holding a (record type, topic)
        // wins; a broader scope's item on it is shadowed.
        let key_of = |i: &MemoryItem| {
            (
                serde_json::to_string(&i.record_type).unwrap_or_default(),
                i.topic.trim().to_lowercase(),
            )
        };
        let mut narrowest: BTreeMap<(String, String), (u8, String)> = BTreeMap::new();
        for (item, _, _) in &candidates {
            let e = narrowest
                .entry(key_of(item))
                .or_insert((item.scope.rank(), item.id.clone()));
            if (item.scope.rank(), &item.id) < (e.0, &e.1) {
                *e = (item.scope.rank(), item.id.clone());
            }
        }
        let mut kept: Vec<(&MemoryItem, f32, Vec<String>)> = Vec::new();
        for (item, score, reasons) in candidates {
            let (rank, winner) = &narrowest[&key_of(item)];
            if item.scope.rank() > *rank {
                excluded.push(Excluded {
                    id: item.id.clone(),
                    reason: format!("shadowed_by:{winner}"),
                });
            } else {
                kept.push((item, score, reasons));
            }
        }
        let mut selected: Vec<Selected<'_>> = kept
            .iter()
            .map(|(item, score, reasons)| Selected {
                item,
                score: *score,
                reasons: reasons.clone(),
                conflicts_with: kept
                    .iter()
                    .filter(|(o, _, _)| o.id != item.id && o.conflict_key() == item.conflict_key())
                    .map(|(o, _, _)| o.id.clone())
                    .collect(),
            })
            .collect();
        selected.sort_by(best_first);
        excluded.sort_by(|a, b| a.id.cmp(&b.id));
        Selection {
            selected,
            excluded,
            ranking: input.ranking,
        }
    }
}

/// Score descending, then narrower scope, then id.
fn best_first(a: &Selected<'_>, b: &Selected<'_>) -> std::cmp::Ordering {
    b.score
        .partial_cmp(&a.score)
        .unwrap_or(std::cmp::Ordering::Equal)
        .then(a.item.scope.rank().cmp(&b.item.scope.rank()))
        .then(a.item.id.cmp(&b.item.id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(source: Source, scope: Scope) -> MemoryItem {
        MemoryItem::propose(
            scope,
            RecordType::Fact,
            "test runner",
            "the project uses cargo nextest",
            source,
            "agent:a",
            0.8,
            1_000,
        )
    }

    #[test]
    fn a_transcript_summary_never_promotes_on_its_own() {
        let it = item(
            Source::TranscriptSummary,
            Scope::Session { id: "s1".into() },
        );
        let ctx = PromotionContext {
            now_ms: 2_000,
            ..Default::default()
        };
        assert_eq!(
            promotion_check(&it, &ctx),
            Err(PromotionRefusal::TranscriptNotValidated)
        );
        // Even validated, a transcript summary needs the validation flag set
        // — with it, it may promote.
        let mut ok = it.clone();
        ok.validated = true;
        assert_eq!(promotion_check(&ok, &ctx), Ok(()));
    }

    #[test]
    fn untrusted_sources_need_validation_but_the_user_is_trusted() {
        let ctx = PromotionContext {
            now_ms: 2_000,
            ..Default::default()
        };
        for s in [
            Source::WebContent,
            Source::ToolOutput,
            Source::PeerAgent,
            Source::AgentObserved,
        ] {
            let it = item(s, Scope::User { id: "u1".into() });
            assert_eq!(
                promotion_check(&it, &ctx),
                Err(PromotionRefusal::UntrustedSourceNotValidated { source: s }),
                "{s:?}"
            );
            let mut v = it.clone();
            v.validated = true;
            assert_eq!(promotion_check(&v, &ctx), Ok(()), "{s:?} validated");
        }
        // What the user stated is trusted at the source.
        let u = item(Source::UserStated, Scope::User { id: "u1".into() });
        assert_eq!(promotion_check(&u, &ctx), Ok(()));
    }

    #[test]
    fn repository_facts_bind_to_the_current_revision() {
        let ctx_at_r2 = PromotionContext {
            current_repository_revision: Some("r2".into()),
            now_ms: 2_000,
            ..Default::default()
        };
        let mut it = item(Source::UserStated, Scope::Repository { id: "repo".into() });
        // No revision on the item: refused.
        assert!(matches!(
            promotion_check(&it, &ctx_at_r2),
            Err(PromotionRefusal::RepositoryRevisionStale { .. })
        ));
        // Bound to an old revision: stale, refused.
        it.last_validation_revision = Some("r1".into());
        assert!(matches!(
            promotion_check(&it, &ctx_at_r2),
            Err(PromotionRefusal::RepositoryRevisionStale { .. })
        ));
        // Bound to the current revision: promotes.
        it.last_validation_revision = Some("r2".into());
        assert_eq!(promotion_check(&it, &ctx_at_r2), Ok(()));
    }

    #[test]
    fn sensitive_memory_needs_a_permitted_scope() {
        let mut it = item(Source::UserStated, Scope::Organization { id: "org".into() });
        it.sensitivity = Sensitivity::Sensitive;
        let denied = PromotionContext {
            now_ms: 2_000,
            ..Default::default()
        };
        assert_eq!(
            promotion_check(&it, &denied),
            Err(PromotionRefusal::SensitiveScopeNotPermitted)
        );
        let permitted = PromotionContext {
            scope_permits_sensitive: true,
            now_ms: 2_000,
            ..Default::default()
        };
        assert_eq!(promotion_check(&it, &permitted), Ok(()));
    }

    #[test]
    fn an_expired_proposal_does_not_promote() {
        let mut it = item(Source::UserStated, Scope::User { id: "u1".into() });
        it.expires_at_ms = Some(1_500);
        let ctx = PromotionContext {
            now_ms: 2_000,
            ..Default::default()
        };
        assert_eq!(promotion_check(&it, &ctx), Err(PromotionRefusal::Expired));
    }

    #[test]
    fn query_reads_only_curated_in_scope_and_promote_supersedes() {
        let mut store = MemoryStore::new();
        let scope = Scope::User { id: "u1".into() };
        let mut a = item(Source::UserStated, scope.clone());
        a.id = "a".into();
        store.upsert(a.clone());
        // A proposal is never returned by query.
        assert!(store.query(&[scope.key()], 2_000).is_empty());
        // Promote a: now visible.
        assert!(store.promote("a").is_empty());
        assert_eq!(
            store
                .query(&[scope.key()], 2_000)
                .iter()
                .map(|i| i.id.as_str())
                .collect::<Vec<_>>(),
            vec!["a"]
        );
        // A later item that supersedes a: promoting it retires a.
        let mut b = MemoryItem::propose(
            scope.clone(),
            RecordType::Fact,
            "test runner",
            "the project uses cargo test now",
            Source::UserStated,
            "user:u1",
            0.9,
            3_000,
        );
        b.id = "b".into();
        b.supersedes = vec!["a".into()];
        store.upsert(b);
        assert_eq!(store.promote("b"), vec!["a".to_owned()]);
        let visible: Vec<&str> = store
            .query(&[scope.key()], 4_000)
            .iter()
            .map(|i| i.id.as_str())
            .collect();
        assert_eq!(visible, vec!["b"], "a is superseded, only b is visible");
        // No conflict now — b superseded a.
        assert!(store.conflicts(4_000).is_empty());
    }

    #[test]
    fn two_curated_items_on_one_topic_without_supersession_are_an_inspectable_conflict() {
        let mut store = MemoryStore::new();
        let scope = Scope::Repository { id: "repo".into() };
        for (id, content) in [("x", "use tabs"), ("y", "use spaces")] {
            let mut it = MemoryItem::propose(
                scope.clone(),
                RecordType::Convention,
                "indentation",
                content,
                Source::UserStated,
                "user:u1",
                0.7,
                1_000,
            );
            it.id = id.into();
            store.upsert(it);
            store.promote(id);
        }
        let conflicts = store.conflicts(2_000);
        assert_eq!(conflicts, vec![vec!["x".to_owned(), "y".to_owned()]]);
        // A query in the scope surfaces both (the product shows the
        // conflict; it does not silently pick one).
        assert_eq!(store.query(&[scope.key()], 2_000).len(), 2);
    }

    #[test]
    fn a_query_reads_the_run_scope_and_the_broader_scopes_it_names() {
        let mut store = MemoryStore::new();
        let run = Scope::Run { id: "r1".into() };
        let org = Scope::Organization { id: "org".into() };
        for (id, scope) in [("in_run", run.clone()), ("in_org", org.clone())] {
            let mut it = MemoryItem::propose(
                scope,
                RecordType::Fact,
                format!("topic-{id}"),
                "x",
                Source::UserStated,
                "user:u1",
                0.5,
                1_000,
            );
            it.id = id.into();
            store.upsert(it);
            store.promote(id);
        }
        // A query naming only the run scope sees the run item, not the org's.
        let run_only: Vec<&str> = store
            .query(&[run.key()], 2_000)
            .iter()
            .map(|i| i.id.as_str())
            .collect();
        assert_eq!(run_only, vec!["in_run"]);
        // Naming both (the run and the org that contains it) sees both.
        let both = store.query(&[run.key(), org.key()], 2_000);
        assert_eq!(both.len(), 2);
    }

    fn curated(
        store: &mut MemoryStore,
        scope: Scope,
        record_type: RecordType,
        topic: &str,
        content: &str,
    ) -> String {
        let it = MemoryItem::propose(
            scope,
            record_type,
            topic,
            content,
            Source::UserStated,
            "user:u1",
            0.8,
            1_000,
        );
        let id = it.id.clone();
        store.upsert(it);
        store.promote(&id);
        id
    }

    fn chain() -> Vec<String> {
        [
            Scope::Session { id: "s".into() },
            Scope::User { id: "u".into() },
            Scope::AgentProfile {
                id: "primary".into(),
            },
            Scope::Repository { id: "/r".into() },
            Scope::Space { id: "sp".into() },
            Scope::Organization { id: "o".into() },
        ]
        .iter()
        .map(Scope::key)
        .collect()
    }

    #[test]
    fn scope_names_resolve_and_only_the_narrow_scopes_permit_sensitive_memory() {
        assert_eq!(Scope::canonical_kind("agent"), Some("agent_profile"));
        assert_eq!(
            Scope::canonical_kind("Agent-Profile"),
            Some("agent_profile")
        );
        assert_eq!(Scope::canonical_kind("space"), Some("space"));
        assert_eq!(Scope::canonical_kind("galaxy"), None);
        for (scope, permitted) in [
            (Scope::Run { id: "r".into() }, true),
            (Scope::Session { id: "s".into() }, true),
            (Scope::User { id: "u".into() }, true),
            (Scope::AgentProfile { id: "a".into() }, false),
            (Scope::Repository { id: "r".into() }, false),
            (Scope::Space { id: "s".into() }, false),
            (Scope::Organization { id: "o".into() }, false),
        ] {
            assert_eq!(scope.permits_sensitive(), permitted, "{scope:?}");
            assert_eq!(scope.key().split(':').next(), Some(scope.kind()));
        }
    }

    #[test]
    fn a_narrower_scope_shadows_a_broader_one_on_the_same_topic() {
        let mut store = MemoryStore::new();
        let space = curated(
            &mut store,
            Scope::Space { id: "sp".into() },
            RecordType::Convention,
            "indentation",
            "use tabs",
        );
        let agent = curated(
            &mut store,
            Scope::AgentProfile {
                id: "primary".into(),
            },
            RecordType::Convention,
            "indentation",
            "use spaces",
        );
        let user = curated(
            &mut store,
            Scope::User { id: "u".into() },
            RecordType::Convention,
            "indentation",
            "use two spaces",
        );
        let keys = chain();
        let sel = store.select(&SelectionInput {
            scope_keys: &keys,
            goal: "format the module",
            now_ms: 2_000,
            ..Default::default()
        });
        let ids: Vec<&str> = sel.selected.iter().map(|s| s.item.id.as_str()).collect();
        assert_eq!(ids, vec![user.as_str()], "user < agent < space");
        let shadowed: Vec<(&str, &str)> = sel
            .excluded
            .iter()
            .map(|e| (e.id.as_str(), e.reason.as_str()))
            .collect();
        assert!(
            shadowed
                .iter()
                .any(|(id, r)| *id == agent && *r == format!("shadowed_by:{user}"))
                && shadowed
                    .iter()
                    .any(|(id, r)| *id == space && *r == format!("shadowed_by:{user}")),
            "{shadowed:?}"
        );
        // Without the user's own word, the agent profile outranks the space.
        let mut without_user = MemoryStore::new();
        for it in store.all().filter(|i| i.id != user) {
            without_user.upsert(it.clone());
        }
        let sel = without_user.select(&SelectionInput {
            scope_keys: &keys,
            goal: "format the module",
            now_ms: 2_000,
            ..Default::default()
        });
        assert_eq!(sel.selected.len(), 1);
        assert_eq!(sel.selected[0].item.id, agent);
    }

    #[test]
    fn selection_is_by_relevance_and_standing_and_never_offers_sensitive_expired_or_stale_items() {
        let mut store = MemoryStore::new();
        let relevant = curated(
            &mut store,
            Scope::Repository { id: "/r".into() },
            RecordType::Procedure,
            "release process",
            "run the signing step before tagging",
        );
        let unrelated = curated(
            &mut store,
            Scope::Repository { id: "/r".into() },
            RecordType::Procedure,
            "database migrations",
            "never edit an applied migration",
        );
        let standing = curated(
            &mut store,
            Scope::User { id: "u".into() },
            RecordType::UserPreference,
            "commit style",
            "short imperative subjects",
        );
        let mut secret = MemoryItem::propose(
            Scope::User { id: "u".into() },
            RecordType::Fact,
            "release process secret",
            "the release signing passphrase hint",
            Source::UserStated,
            "user:u1",
            0.9,
            1_000,
        );
        secret.sensitivity = Sensitivity::Sensitive;
        let secret_id = secret.id.clone();
        store.upsert(secret);
        store.promote(&secret_id);
        let mut stale = MemoryItem::propose(
            Scope::Repository { id: "/r".into() },
            RecordType::Fact,
            "release process owner",
            "the release process is owned by platform",
            Source::UserStated,
            "user:u1",
            0.9,
            1_000,
        );
        stale.last_validation_revision = Some("old".into());
        let stale_id = stale.id.clone();
        store.upsert(stale);
        store.promote(&stale_id);
        let mut expired = MemoryItem::propose(
            Scope::User { id: "u".into() },
            RecordType::Fact,
            "release process window",
            "releases happen on tuesday",
            Source::UserStated,
            "user:u1",
            0.9,
            1_000,
        );
        expired.expires_at_ms = Some(1_500);
        let expired_id = expired.id.clone();
        store.upsert(expired);
        store.promote(&expired_id);

        let keys = chain();
        let sel = store.select(&SelectionInput {
            scope_keys: &keys,
            goal: "fix the release process signing",
            now_ms: 2_000,
            current_revision: Some("new"),
            ..Default::default()
        });
        let ids: Vec<&str> = sel.selected.iter().map(|s| s.item.id.as_str()).collect();
        assert!(ids.contains(&relevant.as_str()), "{ids:?}");
        assert!(
            ids.contains(&standing.as_str()),
            "a standing preference applies to any task: {ids:?}"
        );
        for out in [&unrelated, &secret_id, &stale_id, &expired_id] {
            assert!(!ids.contains(&out.as_str()), "{out} must not be selected");
        }
        let reason = |id: &str| {
            sel.excluded
                .iter()
                .find(|e| e.id == id)
                .map(|e| e.reason.clone())
        };
        assert_eq!(reason(&unrelated).as_deref(), Some("irrelevant"));
        assert_eq!(reason(&secret_id).as_deref(), Some("sensitive"));
        assert_eq!(reason(&stale_id).as_deref(), Some("stale_revision"));
        // Expired items are not even candidates.
        assert_eq!(reason(&expired_id), None);
        // The relevant item outranks the merely standing one.
        assert_eq!(ids[0], relevant);
    }

    #[test]
    fn two_curated_items_in_one_scope_stay_a_conflict_in_the_selection() {
        let mut store = MemoryStore::new();
        let a = curated(
            &mut store,
            Scope::Repository { id: "/r".into() },
            RecordType::Convention,
            "branch naming",
            "feature/<name>",
        );
        let b = curated(
            &mut store,
            Scope::Repository { id: "/r".into() },
            RecordType::Convention,
            "branch naming",
            "<name>-wip",
        );
        let keys = chain();
        let sel = store.select(&SelectionInput {
            scope_keys: &keys,
            goal: "name the branch",
            now_ms: 2_000,
            ..Default::default()
        });
        assert_eq!(sel.selected.len(), 2, "no silent pick");
        for s in &sel.selected {
            let other = if s.item.id == a { &b } else { &a };
            assert_eq!(s.conflicts_with, vec![other.clone()]);
        }
    }

    #[test]
    fn an_edit_of_content_is_a_new_item_that_supersedes_and_a_user_edit_states_it() {
        let it = MemoryItem::propose(
            Scope::Repository { id: "/r".into() },
            RecordType::Convention,
            "indentation",
            "use tabs",
            Source::AgentObserved,
            "agent:a",
            0.5,
            1_000,
        );
        let edit = MemoryEdit {
            content: Some("use spaces".into()),
            ..Default::default()
        };
        let by_agent = it.edited(&edit, "agent:a", 2_000).unwrap();
        assert_ne!(by_agent.id, it.id);
        assert_eq!(by_agent.supersedes, vec![it.id.clone()]);
        assert!(!by_agent.validated, "an agent edit validates nothing");
        assert_eq!(by_agent.source, Source::AgentObserved);
        let by_user = it.edited(&edit, "user:u1", 2_000).unwrap();
        assert!(by_user.validated);
        assert_eq!(by_user.source, Source::UserStated);
        assert_eq!(by_user.author, "user:u1");
        assert_eq!(by_user.id, by_agent.id, "the id is content-addressed");
        // Confidence or time to live alone keeps the id: replaced in place.
        let ttl = it
            .edited(
                &MemoryEdit {
                    confidence: Some(0.9),
                    ttl_ms: Some(Some(5_000)),
                    ..Default::default()
                },
                "user:u1",
                2_000,
            )
            .unwrap();
        assert_eq!(ttl.id, it.id);
        assert_eq!(ttl.expires_at_ms, Some(7_000));
        assert!(ttl.supersedes.is_empty());
        // A retired or empty item is refused.
        let mut gone = it.clone();
        gone.status = Status::Superseded;
        assert!(matches!(
            gone.edited(&edit, "user:u1", 2_000),
            Err(EditRefusal::NotEditable { .. })
        ));
        assert_eq!(
            it.edited(
                &MemoryEdit {
                    content: Some("  ".into()),
                    ..Default::default()
                },
                "user:u1",
                2_000
            ),
            Err(EditRefusal::Empty)
        );
    }

    #[test]
    fn personal_detail_is_removed_and_ordinary_text_is_not() {
        let t = "Mail jane.doe+ci@example.co.uk or call +1 (415) 555-0132; \
                 the key is in /Users/jane/work/app and C:\\Users\\jane\\app";
        let r = redact_personal(t);
        for gone in ["jane", "example.co.uk", "555-0132"] {
            assert!(!r.contains(gone), "{gone} survived: {r}");
        }
        assert!(r.contains("/Users/[personal]/work/app"), "{r}");
        assert!(r.contains("C:\\Users\\[personal]\\app"), "{r}");
        // Not personal: a version, a port, a bare @, prose.
        let plain = "Use node 20.11.1 on port 8080; the @types scope is fine; run cargo test.";
        assert_eq!(redact_personal(plain), plain);
        assert_eq!(redact_personal(&r), r, "idempotent");
    }

    #[test]
    fn a_share_widens_redacts_and_never_validates() {
        let mine = MemoryItem::propose(
            Scope::User { id: "u1".into() },
            RecordType::UserPreference,
            "contact",
            "Reach me at jane@example.com about releases",
            Source::UserStated,
            "user:u1",
            0.9,
            1,
        );
        let space = Scope::Space { id: "s1".into() };
        let shared = mine.shared_as(space.clone(), "user:u1", 5).unwrap();
        assert_eq!(shared.scope, space);
        assert_eq!(shared.content, "Reach me at [personal] about releases");
        assert!(!shared.validated);
        assert_eq!(shared.status, Status::Proposed);
        assert_ne!(shared.id, mine.id);
        // A share only widens.
        assert!(
            mine.shared_as(Scope::Run { id: "r".into() }, "user:u1", 5)
                .is_none()
        );
        assert!(mine.shared_as(mine.scope.clone(), "user:u1", 5).is_none());
    }

    // ------------------------------------------------------------ PX-186

    #[test]
    fn px_186_the_kept_ranking_is_the_default_and_its_record_names_the_weights_the_score_uses() {
        assert_eq!(Ranking::default(), Ranking::KeywordV1);
        assert_eq!(Ranking::ALL, [Ranking::KeywordV1]);
        let w = Ranking::KeywordV1.weights();
        assert_eq!(
            (w.relevance, w.precedence, w.confidence, w.validated),
            (0.5, 0.2, 0.2, 0.1)
        );
        let rec = Ranking::KeywordV1.record();
        assert_eq!(rec["version"], "keyword-v1");
        assert_eq!(rec["weights"]["relevance"].as_f64(), Some(0.5));
        assert_eq!(
            Ranking::from_version(" keyword-v1 "),
            Some(Ranking::KeywordV1)
        );
        // The reverted candidate is no ranking (the Core falls back to the
        // default and records which ran).
        assert_eq!(
            Ranking::from_version("recency-importance-diversity-v2"),
            None
        );
        assert_eq!(Ranking::from_version(""), None);

        // The recorded weights are the ones the score uses: a lone relevant
        // user-stated, validated item of confidence 1 in the run scope (rank
        // 0) whose topic holds every goal word scores exactly their sum.
        let mut store = MemoryStore::new();
        let it = MemoryItem::propose(
            Scope::Session { id: "s".into() },
            RecordType::Fact,
            "staging port",
            "the staging port",
            Source::UserStated,
            "user:u1",
            1.0,
            1_000,
        );
        let id = it.id.clone();
        store.upsert(it);
        store.promote(&id);
        let keys = chain();
        let sel = store.select(&SelectionInput {
            scope_keys: &keys,
            goal: "staging port",
            now_ms: 2_000,
            ..Default::default()
        });
        assert_eq!(sel.ranking, Ranking::KeywordV1);
        let precedence = 1.0 - 1.0 / 6.0;
        let expect = w.relevance + w.precedence * precedence + w.confidence + w.validated;
        assert!(
            (sel.selected[0].score - expect).abs() < 1e-6,
            "{}",
            sel.selected[0].score
        );
    }

    #[test]
    fn px_186_selection_is_deterministic_over_the_store_and_never_offers_a_sensitive_item() {
        let mut store = MemoryStore::new();
        let repo = || Scope::Repository { id: "/r".into() };
        for (topic, content) in [
            (
                "deploy steps",
                "deploy staging: tag the build, push the tag",
            ),
            ("deploy procedure", "deploy staging: tag and push"),
            ("staging port", "staging listens on 9443"),
            (
                "staging window",
                "a staging deploy during the backup times out",
            ),
        ] {
            curated(&mut store, repo(), RecordType::Procedure, topic, content);
        }
        let mut secret = MemoryItem::propose(
            Scope::Session { id: "s".into() },
            RecordType::Fact,
            "staging deploy secret",
            "the staging deploy account and its port",
            Source::UserStated,
            "user:u1",
            1.0,
            1_000,
        );
        secret.sensitivity = Sensitivity::Sensitive;
        let sid = secret.id.clone();
        store.upsert(secret);
        store.promote(&sid);
        let keys = chain();
        let order = |s: &MemoryStore| {
            s.select(&SelectionInput {
                scope_keys: &keys,
                goal: "deploy staging port",
                now_ms: 2_000,
                ..Default::default()
            })
            .selected
            .iter()
            .map(|x| (x.item.id.clone(), x.score))
            .collect::<Vec<_>>()
        };
        let first = order(&store);
        assert_eq!(first.len(), 4);
        assert!(first.iter().all(|(id, _)| *id != sid));
        assert!(first.windows(2).all(|w| w[0].1 >= w[1].1));
        assert_eq!(first, order(&store));
        // A store filled in the opposite order selects the same.
        let mut reversed = MemoryStore::new();
        let mut all: Vec<MemoryItem> = store.all().cloned().collect();
        all.reverse();
        for it in all {
            reversed.upsert(it);
        }
        assert_eq!(first, order(&reversed));
    }

    fn bound(topic: &str, subjects: &[(&str, Option<&str>, &str)]) -> MemoryItem {
        let mut it = MemoryItem::propose(
            Scope::Repository { id: "r".into() },
            RecordType::Fact,
            topic,
            "the parser entry point returns a tree",
            Source::UserStated,
            "user:a",
            0.5,
            1,
        );
        it.subjects = subjects
            .iter()
            .map(|(p, s, d)| Subject {
                path: (*p).into(),
                symbol: s.map(str::to_owned),
                digest: (*d).into(),
            })
            .collect();
        it.last_validation_revision = Some("r1".into());
        it
    }

    #[test]
    fn px_223_a_bound_item_follows_its_subjects_and_not_the_revision() {
        let keys = vec!["repository:r".to_owned()];
        let it = bound("parser", &[("src/p.rs", Some("parse"), "d1")]);
        let id = it.id.clone();
        let mut store = MemoryStore::new();
        store.upsert(it);
        store.promote(&id);
        let select = |check: Option<&BTreeMap<String, Option<String>>>, rev: &str| {
            let sel = store.select(&SelectionInput {
                scope_keys: &keys,
                goal: "parser",
                hints: &[],
                now_ms: 10,
                current_revision: Some(rev),
                ranking: Ranking::default(),
                subject_check: check,
            });
            (
                sel.selected
                    .iter()
                    .map(|s| s.item.id.clone())
                    .collect::<Vec<_>>(),
                sel.excluded
                    .iter()
                    .map(|e| e.reason.clone())
                    .collect::<Vec<_>>(),
            )
        };
        // The digests hold: offered at the bound revision and at any other.
        let holds = BTreeMap::from([(id.clone(), None)]);
        assert_eq!(select(Some(&holds), "r1").0, vec![id.clone()]);
        assert_eq!(select(Some(&holds), "r2").0, vec![id.clone()]);
        // A subject changed: not offered, and the reason names it, even at
        // the revision the item was bound at.
        let changed = BTreeMap::from([(id.clone(), Some("src/p.rs#parse".to_owned()))]);
        let (sel, why) = select(Some(&changed), "r1");
        assert!(sel.is_empty());
        assert_eq!(why, vec!["subject_changed:src/p.rs#parse".to_owned()]);
        // Nothing compared the subjects: not offered.
        let (sel, why) = select(None, "r1");
        assert!(sel.is_empty());
        assert_eq!(why, vec!["subject_unchecked".to_owned()]);
        let (sel, why) = select(Some(&BTreeMap::new()), "r1");
        assert!(sel.is_empty());
        assert_eq!(why, vec!["subject_unchecked".to_owned()]);
    }

    #[test]
    fn px_223_an_unbound_repository_fact_still_stales_with_the_revision() {
        let keys = vec!["repository:r".to_owned()];
        let it = bound("parser", &[]);
        let id = it.id.clone();
        let mut store = MemoryStore::new();
        store.upsert(it);
        store.promote(&id);
        let sel = store.select(&SelectionInput {
            scope_keys: &keys,
            goal: "parser",
            hints: &[],
            now_ms: 10,
            current_revision: Some("r2"),
            ranking: Ranking::default(),
            subject_check: Some(&BTreeMap::new()),
        });
        assert!(sel.selected.is_empty());
        assert_eq!(sel.excluded[0].reason, "stale_revision");
    }

    #[test]
    fn px_223_promotion_of_a_bound_item_needs_current_subjects_not_the_revision() {
        let it = bound("parser", &[("src/p.rs", None, "d1")]);
        let ctx = |check: Option<Option<String>>| PromotionContext {
            scope_permits_sensitive: false,
            current_repository_revision: Some("r9".into()),
            now_ms: 10,
            subject_check: check,
        };
        assert_eq!(promotion_check(&it, &ctx(Some(None))), Ok(()));
        assert_eq!(
            promotion_check(&it, &ctx(Some(Some("src/p.rs".into())))),
            Err(PromotionRefusal::SubjectChanged {
                subject: Some("src/p.rs".into())
            })
        );
        assert_eq!(
            promotion_check(&it, &ctx(None)),
            Err(PromotionRefusal::SubjectChanged { subject: None })
        );
        // The unbound item keeps the revision rule.
        let unbound = bound("parser", &[]);
        assert!(matches!(
            promotion_check(&unbound, &ctx(Some(None))),
            Err(PromotionRefusal::RepositoryRevisionStale { .. })
        ));
    }

    #[test]
    fn px_223_outcomes_move_the_confidence_and_keep_the_id() {
        let it = bound("parser", &[]);
        let up = it.with_outcome(true);
        let down = it.with_outcome(false);
        assert_eq!(up.id, it.id);
        assert!(up.confidence > it.confidence && down.confidence < it.confidence);
        assert_eq!(up.outcomes.prior, Some(0.5));
        let mixed = up.with_outcome(false);
        assert_eq!((mixed.outcomes.successes, mixed.outcomes.failures), (1, 1));
        assert!((mixed.confidence - 0.5).abs() < 1e-6);
        // A person's edit that states a confidence starts over; one that
        // only changes the time to live keeps the outcomes.
        let kept = up
            .edited(
                &MemoryEdit {
                    ttl_ms: Some(Some(1000)),
                    ..MemoryEdit::default()
                },
                "user:a",
                20,
            )
            .unwrap();
        assert_eq!(kept.outcomes, up.outcomes);
        let restated = up
            .edited(
                &MemoryEdit {
                    confidence: Some(0.9),
                    ..MemoryEdit::default()
                },
                "user:a",
                20,
            )
            .unwrap();
        assert!(restated.outcomes.is_empty());
        assert!((restated.confidence - 0.9).abs() < 1e-6);
    }

    #[test]
    fn px_223_an_item_written_before_the_fields_reads_unchanged_and_writes_no_new_key() {
        let it = bound("parser", &[]);
        let doc = serde_json::to_string(&it).unwrap();
        for key in ["epistemic", "evidence", "subjects", "outcomes"] {
            assert!(
                !doc.contains(key),
                "{key} written for an item that has none"
            );
        }
        let back: MemoryItem = serde_json::from_str(&doc).unwrap();
        assert_eq!(back, it);
        assert_eq!(back.epistemic_status(), EpistemicStatus::Observed);
        assert_eq!(back.trust_tier(), TrustTier::UserStated);
        let mut agent = it.clone();
        agent.source = Source::AgentObserved;
        assert_eq!(agent.epistemic_status(), EpistemicStatus::Derived);
        assert_eq!(agent.trust_tier(), TrustTier::Unverified);
        agent.epistemic = Some(EpistemicStatus::Predicted);
        agent.validated = true;
        assert_eq!(agent.trust_tier(), TrustTier::Unverified);
    }
}
