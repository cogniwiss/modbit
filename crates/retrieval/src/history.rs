//! The history one workspace's facts are read from: the commits Git gave, the
//! HEAD they were read at and how far back they go (PX-224; docs/18 "Git
//! ownership/change history").
//!
//! A history is a fact about one commit, so it is valid for as long as HEAD
//! names that commit and no longer: the store keeps it under that commit and a
//! restarted Core uses it without reading Git again. A read that failed is a
//! [`History`] too, one that says why and is never stored, so a workspace
//! whose history could not be read is never taken for one that has none.

use serde::{Deserialize, Serialize};

use crate::graph::CommitRecord;

/// How many commits a history reads back.
pub const WINDOW: u32 = 200;

/// How a history came to be what it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryState {
    /// Git gave the commits.
    Read,
    /// The workspace is in no Git repository.
    NoRepository,
    /// The repository has no commit yet.
    NoCommits,
    /// Git could not be read (or was not, yet); the reason says why.
    #[default]
    Failed,
}

/// The recent commits of a workspace, read at one HEAD.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct History {
    /// Whether there is one.
    pub state: HistoryState,
    /// The commit it was read at.
    pub head: String,
    /// The workspace's directory below the repository's top, with a trailing
    /// `/`; empty for the top. The commits' paths are relative to it.
    pub prefix: String,
    /// The commits asked for.
    pub window: u32,
    /// The repository itself holds only part of its history: what identifies
    /// the commits it is cut at. `None` for a whole one.
    pub shallow: Option<String>,
    /// Newest first.
    pub commits: Vec<CommitRecord>,
    /// Why there is none.
    pub reason: String,
}

/// What a history is kept under: a commit's ancestors never change, so two
/// reads with one key give one history and Git need not be asked for the log
/// again. In a shallow repository the ancestors that are there do change,
/// under one HEAD, so where it is cut is part of the key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryKey {
    /// The commit HEAD names.
    pub head: String,
    /// The workspace's place in its repository.
    pub prefix: String,
    /// The commits asked for.
    pub window: u32,
    /// What identifies the commits a shallow repository is cut at.
    pub shallow: Option<String>,
}

/// What a history-derived answer says about the history it came from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryNote {
    /// State.
    pub state: HistoryState,
    /// The commit it was read at.
    pub head: String,
    /// The commits asked for.
    pub window: u32,
    /// The commits there were.
    pub commits_read: u32,
    /// Nothing lies beyond the window: these are all the commits there are.
    pub complete: bool,
    /// Why there is none, or that some is missing.
    pub reason: String,
}

impl History {
    /// A history that is not there, and why.
    #[must_use]
    pub fn missing(state: HistoryState, reason: impl Into<String>) -> Self {
        Self {
            state,
            reason: reason.into(),
            ..Self::default()
        }
    }

    /// Commits a caller already holds (tests, benchmarks): the whole history
    /// at the newest of them.
    #[must_use]
    pub fn of_commits(commits: Vec<CommitRecord>) -> Self {
        Self {
            state: HistoryState::Read,
            head: commits.first().map(|c| c.sha.clone()).unwrap_or_default(),
            window: u32::try_from(commits.len() + 1).unwrap_or(u32::MAX),
            commits,
            ..Self::default()
        }
    }

    /// Whether it may be stored: only what Git really gave, at a commit.
    #[must_use]
    pub fn storable(&self) -> bool {
        self.state == HistoryState::Read && !self.head.is_empty()
    }

    /// What it is kept under; `None` for one that may not be stored, which
    /// stands for no read.
    #[must_use]
    pub fn key(&self) -> Option<HistoryKey> {
        self.storable().then(|| HistoryKey {
            head: self.head.clone(),
            prefix: self.prefix.clone(),
            window: self.window,
            shallow: self.shallow.clone(),
        })
    }

    /// What an answer derived from it says about it.
    #[must_use]
    pub fn note(&self) -> HistoryNote {
        let read = u32::try_from(self.commits.len()).unwrap_or(u32::MAX);
        let complete =
            self.state == HistoryState::Read && read < self.window && self.shallow.is_none();
        let reason = if self.state != HistoryState::Read {
            self.reason.clone()
        } else if complete {
            String::new()
        } else if self.shallow.is_some() {
            "the repository is shallow: older commits are not in it".to_owned()
        } else {
            format!(
                "older commits than the newest {} were not read",
                self.window
            )
        };
        HistoryNote {
            state: self.state,
            head: self.head.clone(),
            window: self.window,
            commits_read: read,
            complete,
            reason,
        }
    }

    /// Files the commits name.
    #[must_use]
    pub fn files(&self) -> u64 {
        let all: std::collections::BTreeSet<&str> = self
            .commits
            .iter()
            .flat_map(|c| c.files.iter().map(String::as_str))
            .collect();
        all.len() as u64
    }
}
