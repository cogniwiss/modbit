//! Who a CODEOWNERS file assigns a path to (PX-224; docs/18 "Git
//! ownership/change history").
//!
//! The file is read from the workspace at the moment of a question and its
//! answer names the digest of the bytes it came from, so nothing is stored
//! and nothing can be stale. It is a rule somebody wrote, not a count of
//! commits: the two kinds of owner are never merged.
//!
//! Read as GitHub reads it: of the three places the first that has a file is
//! used, whole; the last line that matches a path decides, also when it names
//! no owner. A line this reader does not understand is reported by number
//! with the reason and assigns nothing. When such a line comes after the one
//! that decided, the answer says it is uncertain.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Where the file may lie, in the order they are tried.
pub const PLACES: [&str; 3] = [".github/CODEOWNERS", "CODEOWNERS", "docs/CODEOWNERS"];

/// A larger file is not used (GitHub's own ceiling).
pub const MAX_BYTES: u64 = 3 * 1024 * 1024;

/// How many lines that were not understood an answer lists.
const MAX_LISTED: usize = 20;

/// Whether there is a file to answer from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeOwnersState {
    /// It was read.
    Read,
    /// None of the places has one.
    #[default]
    Absent,
    /// There is one and it could not be used; the reason says why.
    Unreadable,
    /// The workspace lies below the top of its repository, where the file
    /// that applies to it would be.
    OutsideWorkspace,
}

/// A line that assigns nothing because it was not understood.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unsupported {
    /// 1-based.
    pub line: u32,
    /// Why.
    pub reason: String,
}

/// The line that decided.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerRule {
    /// 1-based.
    pub line: u32,
    /// The pattern as written.
    pub pattern: String,
    /// A later line was not understood and might decide otherwise.
    pub uncertain: bool,
}

/// What a file says of one path.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeOwnersAnswer {
    /// Whether there is a file to answer from.
    pub state: CodeOwnersState,
    /// The file; empty when there is none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    /// sha256 of the bytes the answer came from.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content_hash: String,
    /// The line that decided; `None` when no line matches the path.
    pub rule: Option<OwnerRule>,
    /// The owners that line names; none means it assigns nobody.
    #[serde(skip)]
    pub assigned: Vec<String>,
    /// The first lines that were not understood.
    pub unsupported: Vec<Unsupported>,
    /// How many there are.
    pub unsupported_lines: u32,
    /// Why there is no answer.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

impl CodeOwnersAnswer {
    /// No answer, and why.
    #[must_use]
    pub fn none(state: CodeOwnersState, path: &str, reason: &str) -> Self {
        Self {
            state,
            path: path.to_owned(),
            reason: reason.to_owned(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug)]
struct Rule {
    line: u32,
    written: String,
    pattern: Pattern,
    owners: Vec<String>,
}

/// A parsed file.
#[derive(Clone, Debug, Default)]
pub struct CodeOwners {
    path: String,
    content_hash: String,
    rules: Vec<Rule>,
    unsupported: Vec<Unsupported>,
}

impl CodeOwners {
    /// Parse the bytes of the file at `path`; an error is a reason the whole
    /// file cannot be used.
    pub fn parse(path: &str, bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() as u64 > MAX_BYTES {
            return Err(format!("the file is larger than {MAX_BYTES} bytes"));
        }
        let text = std::str::from_utf8(bytes).map_err(|_| "the file is not UTF-8".to_owned())?;
        let mut out = Self {
            path: path.to_owned(),
            content_hash: hex::encode(Sha256::digest(bytes)),
            ..Self::default()
        };
        for (i, raw) in text.trim_start_matches('\u{feff}').lines().enumerate() {
            let line = u32::try_from(i + 1).unwrap_or(u32::MAX);
            let l = raw.trim();
            if l.is_empty() || l.starts_with('#') {
                continue;
            }
            match rule(line, l) {
                Ok(r) => out.rules.push(r),
                Err(reason) => out.unsupported.push(Unsupported { line, reason }),
            }
        }
        Ok(out)
    }

    /// What the file says of `path` (relative to the repository's top, `/`
    /// between its parts).
    #[must_use]
    pub fn of(&self, path: &str) -> CodeOwnersAnswer {
        let parts: Vec<&str> = path.split('/').collect();
        let hit = self.rules.iter().rev().find(|r| r.pattern.matches(&parts));
        CodeOwnersAnswer {
            state: CodeOwnersState::Read,
            path: self.path.clone(),
            content_hash: self.content_hash.clone(),
            rule: hit.map(|r| OwnerRule {
                line: r.line,
                pattern: r.written.clone(),
                uncertain: self.unsupported.iter().any(|u| u.line > r.line),
            }),
            assigned: hit.map(|r| r.owners.clone()).unwrap_or_default(),
            unsupported: self.unsupported.iter().take(MAX_LISTED).cloned().collect(),
            unsupported_lines: u32::try_from(self.unsupported.len()).unwrap_or(u32::MAX),
            reason: String::new(),
        }
    }
}

/// One line: a pattern, then owners up to a comment.
fn rule(line: u32, l: &str) -> Result<Rule, String> {
    let (written, rest) = pattern_token(l);
    let pattern = Pattern::parse(written)?;
    let mut owners: Vec<String> = Vec::new();
    for o in rest.split_whitespace() {
        if o.starts_with('#') {
            break;
        }
        if !is_owner(o) {
            return Err("an owner is neither @user, @org/team nor an e-mail address".to_owned());
        }
        if !owners.iter().any(|have| have == o) {
            owners.push(o.to_owned());
        }
    }
    Ok(Rule {
        line,
        written: written.to_owned(),
        pattern,
        owners,
    })
}

/// The pattern ends at the first white space no backslash stands before.
fn pattern_token(l: &str) -> (&str, &str) {
    let mut escaped = false;
    for (i, c) in l.char_indices() {
        if c.is_whitespace() && !escaped {
            return l.split_at(i);
        }
        escaped = c == '\\' && !escaped;
    }
    (l, "")
}

fn is_owner(o: &str) -> bool {
    let name = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if let Some(handle) = o.strip_prefix('@') {
        return match handle.split_once('/') {
            Some((org, team)) => name(org) && name(team),
            None => name(handle),
        };
    }
    o.split_once('@').is_some_and(|(who, at)| {
        !who.is_empty()
            && name(at)
            && at.contains('.')
            && !at.starts_with('.')
            && !at.ends_with('.')
    })
}

/// A path pattern, by its parts.
#[derive(Clone, Debug)]
struct Pattern {
    /// `None` is `**`: any number of parts.
    parts: Vec<Option<Vec<char>>>,
    /// Only a directory, so only what lies in it.
    directory: bool,
    /// Ends in `/*`: the files of that directory and no deeper.
    direct: bool,
}

impl Pattern {
    fn parse(written: &str) -> Result<Self, String> {
        if written.starts_with('!') {
            return Err("a pattern with `!` is not supported".to_owned());
        }
        if written.contains(['[', ']']) {
            return Err("`[` and `]` (a range or a section) are not supported".to_owned());
        }
        let mut plain = String::with_capacity(written.len());
        let mut chars = written.chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                plain.push(c);
                continue;
            }
            match chars.next() {
                Some(' ') => plain.push(' '),
                _ => return Err("a `\\` before anything but a space is not supported".to_owned()),
            }
        }
        let body = plain.strip_prefix('/').unwrap_or(&plain);
        let (body, directory) = match body.strip_suffix('/') {
            Some(b) => (b, true),
            None => (body, false),
        };
        let parts: Vec<&str> = body.split('/').collect();
        if parts.iter().any(|p| matches!(*p, "" | "." | "..")) {
            return Err("the pattern has an empty, `.` or `..` part".to_owned());
        }
        // A slash anywhere but at the end ties it to the top.
        let anchored = plain.starts_with('/') || parts.len() > 1;
        let direct = anchored && !directory && parts.last() == Some(&"*");
        let mut out: Vec<Option<Vec<char>>> = Vec::new();
        if !anchored {
            out.push(None);
        }
        for p in parts {
            let part = (p != "**").then(|| p.chars().collect());
            if part.is_none() && out.last() == Some(&None) {
                continue;
            }
            out.push(part);
        }
        Ok(Self {
            parts: out,
            directory,
            direct,
        })
    }

    /// It matches the path, or a directory the path lies in.
    fn matches(&self, path: &[&str]) -> bool {
        let whole = !self.directory && self.matches_whole(path);
        whole || (!self.direct && (1..path.len()).any(|n| self.matches_whole(&path[..n])))
    }

    fn matches_whole(&self, path: &[&str]) -> bool {
        // A `**` at the end is what lies inside, not the directory itself.
        if self.parts.len() > 1
            && self.parts.last() == Some(&None)
            && path.len() < self.parts.len() - self.parts.iter().filter(|p| p.is_none()).count() + 1
        {
            return false;
        }
        wild(
            &self.parts,
            path,
            |p| p.is_none(),
            |p, part| {
                let text: Vec<char> = part.chars().collect();
                p.as_ref()
                    .is_some_and(|p| wild(p, &text, |c| *c == '*', |c, t| *c == '?' || c == t))
            },
        )
    }
}

/// Wildcard match in time proportional to the product of the lengths: after a
/// mismatch only the last wildcard takes one more.
fn wild<P, T>(
    pattern: &[P],
    text: &[T],
    any: impl Fn(&P) -> bool,
    one: impl Fn(&P, &T) -> bool,
) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut back: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && any(&pattern[p]) {
            back = Some((p + 1, t));
            p += 1;
        } else if p < pattern.len() && one(&pattern[p], &text[t]) {
            p += 1;
            t += 1;
        } else if let Some((after, from)) = back {
            back = Some((after, from + 1));
            (p, t) = (after, from + 1);
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(any)
}
