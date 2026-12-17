//! Repository Knowledge Artifact (REQ-EV-0060, docs/18 "Repository
//! knowledge"): a generated map of what lives where, built from the same
//! indexes retrieval uses.
//!
//! It is a discovery aid and a cache, never authority. Every claim names the
//! files it was derived from and the content hash each had at build time, so a
//! reader can always check it against the source — and when the source moves,
//! the claim says so instead of quietly aging. Nothing here decides anything:
//! the artifact points at code, and the code answers.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::codeowners::{CodeOwnersAnswer, OwnerRule};
use crate::history::History;

/// One source a claim was derived from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimSource {
    /// Root-relative path.
    pub path: String,
    /// sha256 of the file's text when the claim was written.
    pub content_hash: String,
}

/// What a claim is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimKind {
    /// What a module contains.
    Contents,
    /// What a module exports.
    Exports,
    /// What a module depends on.
    Dependencies,
    /// What depends on a module.
    Dependents,
    /// Which tests exercise it.
    Tests,
    /// Who changed a file, by the history (PX-224).
    HistoryOwner,
    /// Which file changed together with it, by the history (PX-224).
    Cochange,
    /// Whom the CODEOWNERS file assigns a file to (PX-224).
    CodeOwner,
}

/// The commits a claim was counted in: which history, how much of it there
/// was, and which of it supports the claim (PX-224).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitBasis {
    /// The commit the history was read at.
    pub head: String,
    /// The newest commit that supports the claim.
    pub commit: String,
    /// Commits that support it.
    pub commits: u32,
    /// Commits of the window that touched the path.
    pub of: u32,
    /// Commits the history was asked for.
    pub window: u32,
    /// Commits there were.
    pub commits_read: u32,
    /// The window reached the first commit.
    pub complete: bool,
}

/// One statement about the repository, with the sources it came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    /// Module the claim is about (a directory path, or `.` for the root).
    pub module: String,
    /// Kind.
    pub kind: ClaimKind,
    /// The statement, in words.
    pub text: String,
    /// The files it was derived from, with their hashes at build time.
    pub sources: Vec<ClaimSource>,
    /// The other modules and files the text names. A reader who may not know
    /// of one of them may not be shown the claim (PX-224).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
    /// The file the claim is about; empty when it is about the module.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    /// What it says of that file, as a value: an author, a path.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub value: String,
    /// The commits it was counted in, for a claim from the history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub basis: Option<CommitBasis>,
    /// The line of the CODEOWNERS file that says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<OwnerRule>,
}

impl Claim {
    /// A claim about a module.
    fn of_module(
        module: &str,
        kind: ClaimKind,
        text: String,
        sources: Vec<ClaimSource>,
        names: Vec<String>,
    ) -> Self {
        Self {
            module: module.to_owned(),
            kind,
            text,
            sources,
            names,
            path: String::new(),
            value: String::new(),
            basis: None,
            rule: None,
        }
    }
}

/// One module of the repository, as the artifact sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Module {
    /// Directory path (`.` for the root).
    pub path: String,
    /// Files directly in it.
    pub files: Vec<String>,
    /// Top-level symbols it exports, as `kind name`.
    pub exports: Vec<String>,
    /// Modules it imports from.
    pub depends_on: Vec<String>,
    /// Modules that import it.
    pub depended_on_by: Vec<String>,
    /// Test files that reach it.
    pub tests: Vec<String>,
}

/// The generated artifact.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnowledgeArtifact {
    /// Workspace revision it was built at.
    pub revision: u64,
    /// Files it covers.
    pub files: usize,
    /// Modules, deepest paths last.
    pub modules: Vec<Module>,
    /// Claims, each with its sources.
    pub claims: Vec<Claim>,
    /// What this artifact is and is not, carried with the data so no reader
    /// has to remember it.
    pub authority: String,
    /// sha256 over the claims, so a client can tell two builds apart.
    pub artifact_hash: String,
}

/// A claim checked against the repository as it is now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckedClaim {
    /// The claim.
    pub claim: Claim,
    /// `fresh` | `stale` | `missing`.
    pub status: String,
    /// Sources that changed or vanished, with what changed.
    pub changed: Vec<String>,
}

/// The sentence every reader gets with the artifact.
pub const AUTHORITY: &str = "This is a generated map of the repository: a discovery aid and a cache, never authority. Every claim names the files it came from; read those files before acting on a claim. A claim whose sources changed is reported as stale and must not be used as evidence.";

fn sha(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p.as_bytes());
        h.update([0]);
    }
    hex::encode(h.finalize())
}

/// The module a path belongs to: its directory, or `.` at the root.
#[must_use]
pub fn module_of(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((dir, _)) if !dir.is_empty() => dir.to_owned(),
        _ => ".".to_owned(),
    }
}

/// Whether a path looks like a test file (the same rule the evidence graph
/// uses, kept here so the artifact does not need the graph to say it).
fn is_test(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    p.contains("/tests/")
        || p.starts_with("tests/")
        || p.contains("/test/")
        || p.starts_with("test/")
        || p.contains("_test.")
        || p.contains(".test.")
        || p.contains("test_")
        || p.contains(".spec.")
}

/// What `build` needs to know about one file.
pub struct FileFacts<'a> {
    /// Root-relative path.
    pub path: &'a str,
    /// sha256 of its text.
    pub content_hash: &'a str,
    /// Top-level symbols, as `(kind, name)`.
    pub exports: Vec<(String, String)>,
    /// Paths it imports.
    pub imports: Vec<String>,
    /// Test files that reach it.
    pub tests: Vec<String>,
}

/// Whom a CODEOWNERS file assigns `path` to, as claims that rest on that file
/// alone: who changed the path is another kind of claim (PX-224).
#[must_use]
pub fn assigned_claims(path: &str, answer: &CodeOwnersAnswer) -> Vec<Claim> {
    let Some(rule) = &answer.rule else {
        return vec![];
    };
    let doubt = if rule.uncertain {
        "; a later line was not understood and might decide otherwise"
    } else {
        ""
    };
    answer
        .assigned
        .iter()
        .map(|owner| Claim {
            path: path.to_owned(),
            value: owner.clone(),
            rule: Some(rule.clone()),
            ..Claim::of_module(
                &module_of(path),
                ClaimKind::CodeOwner,
                format!(
                    "{} line {} (`{}`) assigns {path} to {owner}{doubt}",
                    answer.path, rule.line, rule.pattern
                ),
                vec![ClaimSource {
                    path: answer.path.clone(),
                    content_hash: answer.content_hash.clone(),
                }],
                vec![],
            )
        })
        .collect()
}

/// How far from a module a test may import it (the evidence graph's bound).
const TEST_DEPTH: u32 = 3;

/// What each file imports and is imported by, to find what a claim about
/// importers and tests was derived from.
struct Edges<'a> {
    imports: BTreeMap<&'a str, Vec<&'a str>>,
    importers: BTreeMap<&'a str, Vec<&'a str>>,
}

impl<'a> Edges<'a> {
    fn of(files: &'a [FileFacts<'_>]) -> Self {
        let (mut imports, mut importers) = (BTreeMap::new(), BTreeMap::new());
        for f in files {
            for i in &f.imports {
                let (from, to): (&str, &str) = (f.path, i);
                imports.entry(from).or_insert_with(Vec::new).push(to);
                importers.entry(to).or_insert_with(Vec::new).push(from);
            }
        }
        Self { imports, importers }
    }

    /// The files that import one of `own` directly.
    fn importing(&self, own: &'a [String]) -> BTreeSet<&'a str> {
        own.iter()
            .filter_map(|p| self.importers.get(p.as_str()))
            .flatten()
            .copied()
            .collect()
    }

    /// `tests` and the files through which they reach `own`, by the shortest
    /// ways: a change to any of them can end the reach.
    fn between(&self, own: &'a [String], tests: &'a [String]) -> BTreeSet<&'a str> {
        let mut distance: BTreeMap<&str, u32> = own.iter().map(|p| (p.as_str(), 0)).collect();
        let mut frontier: Vec<&str> = own.iter().map(String::as_str).collect();
        for d in 1..=TEST_DEPTH {
            let mut next = Vec::new();
            for p in frontier {
                for i in self.importers.get(p).into_iter().flatten() {
                    if !distance.contains_key(i) {
                        distance.insert(i, d);
                        next.push(*i);
                    }
                }
            }
            frontier = next;
        }
        let mut out = BTreeSet::new();
        let mut open: Vec<&str> = tests.iter().map(String::as_str).collect();
        while let Some(p) = open.pop() {
            if !out.insert(p) {
                continue;
            }
            let Some(d) = distance.get(p) else { continue };
            for i in self.imports.get(p).into_iter().flatten() {
                if distance.get(i).is_some_and(|n| n < d) {
                    open.push(i);
                }
            }
        }
        out
    }
}

/// What the history says of one file, as claims: who changed it and what
/// changed with it, in the order and number the two lists of the graph's
/// answer have them. `digest` is a file's content hash now, `None` for one
/// that is not there (PX-224).
#[must_use]
pub fn history_claims(
    path: &str,
    history: &History,
    owners: &[(String, u32)],
    cochange: &[(String, u32)],
    digest: &dyn Fn(&str) -> Option<String>,
) -> Vec<Claim> {
    let touching: Vec<&crate::graph::CommitRecord> = history
        .commits
        .iter()
        .filter(|c| c.files.iter().any(|f| f == path))
        .collect();
    let of = u32::try_from(touching.len()).unwrap_or(u32::MAX);
    let note = history.note();
    let source = |p: &str| {
        digest(p).map(|content_hash| ClaimSource {
            path: p.to_owned(),
            content_hash,
        })
    };
    let within = if note.complete {
        format!("the {} commit(s) there are", note.commits_read)
    } else {
        format!("the newest {} commit(s)", note.commits_read)
    };
    let claim = |kind, value: &str, commits: u32, newest: Option<&str>, what: String| Claim {
        path: path.to_owned(),
        value: value.to_owned(),
        basis: Some(CommitBasis {
            head: note.head.clone(),
            commit: newest.unwrap_or_default().to_owned(),
            commits,
            of,
            window: note.window,
            commits_read: note.commits_read,
            complete: note.complete,
        }),
        ..Claim::of_module(
            &module_of(path),
            kind,
            format!("{what} {commits} of the {of} commit(s) that touched {path}, in {within}"),
            source(path).into_iter().collect(),
            vec![],
        )
    };
    let mut out = Vec::new();
    for (author, n) in owners {
        let newest = touching.iter().find(|c| c.author == *author);
        out.push(claim(
            ClaimKind::HistoryOwner,
            author,
            *n,
            newest.map(|c| c.sha.as_str()),
            format!("{author} made"),
        ));
    }
    for (other, n) in cochange {
        let newest = touching.iter().find(|c| c.files.contains(other));
        let mut c = claim(
            ClaimKind::Cochange,
            other,
            *n,
            newest.map(|c| c.sha.as_str()),
            format!("{other} changed in"),
        );
        c.sources.extend(source(other));
        c.names.push(other.clone());
        out.push(c);
    }
    out
}

/// Build the artifact from per-file facts.
#[must_use]
pub fn build(revision: u64, files: &[FileFacts<'_>]) -> KnowledgeArtifact {
    let mut modules: BTreeMap<String, Module> = BTreeMap::new();
    let mut sources: BTreeMap<String, Vec<ClaimSource>> = BTreeMap::new();
    for f in files {
        let m = module_of(f.path);
        let entry = modules.entry(m.clone()).or_insert_with(|| Module {
            path: m.clone(),
            files: vec![],
            exports: vec![],
            depends_on: vec![],
            depended_on_by: vec![],
            tests: vec![],
        });
        entry.files.push(f.path.to_owned());
        for (kind, name) in &f.exports {
            let e = format!("{kind} {name}");
            if !entry.exports.contains(&e) {
                entry.exports.push(e);
            }
        }
        for i in &f.imports {
            let dep = module_of(i);
            if dep != m && !entry.depends_on.contains(&dep) {
                entry.depends_on.push(dep);
            }
        }
        for t in &f.tests {
            if !entry.tests.contains(t) {
                entry.tests.push(t.clone());
            }
        }
        sources.entry(m).or_default().push(ClaimSource {
            path: f.path.to_owned(),
            content_hash: f.content_hash.to_owned(),
        });
    }
    // Dependents are the mirror of dependencies, so they cannot disagree.
    let edges: Vec<(String, String)> = modules
        .values()
        .flat_map(|m| m.depends_on.iter().map(|d| (m.path.clone(), d.clone())))
        .collect();
    for (from, to) in edges {
        if let Some(t) = modules.get_mut(&to)
            && !t.depended_on_by.contains(&from)
        {
            t.depended_on_by.push(from);
        }
    }
    let hashes: BTreeMap<&str, &str> = files.iter().map(|f| (f.path, f.content_hash)).collect();
    let file_edges = Edges::of(files);
    let mut claims = Vec::new();
    for m in modules.values() {
        let src = sources.get(&m.path).cloned().unwrap_or_default();
        // A claim about who imports or tests the module was read from those
        // files: when one of them changes it may have ended (PX-224).
        let with = |others: BTreeSet<&str>| -> Vec<ClaimSource> {
            let mut all = src.clone();
            all.extend(
                others
                    .into_iter()
                    .filter(|p| !m.files.iter().any(|f| f == p))
                    .filter_map(|p| {
                        Some(ClaimSource {
                            path: p.to_owned(),
                            content_hash: (*hashes.get(p)?).to_owned(),
                        })
                    }),
            );
            all
        };
        let code: Vec<&String> = m.files.iter().filter(|f| !is_test(f)).collect();
        claims.push(Claim::of_module(
            &m.path,
            ClaimKind::Contents,
            format!(
                "{} holds {} file(s) ({} of them test files): {}",
                m.path,
                m.files.len(),
                m.files.len() - code.len(),
                m.files.join(", ")
            ),
            src.clone(),
            vec![],
        ));
        if !m.exports.is_empty() {
            claims.push(Claim::of_module(
                &m.path,
                ClaimKind::Exports,
                format!("{} defines {}", m.path, m.exports.join(", ")),
                src.clone(),
                vec![],
            ));
        }
        if !m.depends_on.is_empty() {
            claims.push(Claim::of_module(
                &m.path,
                ClaimKind::Dependencies,
                format!("{} imports from {}", m.path, m.depends_on.join(", ")),
                src.clone(),
                m.depends_on.clone(),
            ));
        }
        if !m.depended_on_by.is_empty() {
            claims.push(Claim::of_module(
                &m.path,
                ClaimKind::Dependents,
                format!("{} is imported by {}", m.path, m.depended_on_by.join(", ")),
                with(file_edges.importing(&m.files)),
                m.depended_on_by.clone(),
            ));
        }
        if !m.tests.is_empty() {
            claims.push(Claim::of_module(
                &m.path,
                ClaimKind::Tests,
                format!("{} is exercised by {}", m.path, m.tests.join(", ")),
                with(file_edges.between(&m.files, &m.tests)),
                m.tests.clone(),
            ));
        }
    }
    let artifact_hash = sha(&claims.iter().map(|c| c.text.as_str()).collect::<Vec<_>>());
    KnowledgeArtifact {
        revision,
        files: files.len(),
        modules: modules.into_values().collect(),
        claims,
        authority: AUTHORITY.to_owned(),
        artifact_hash,
    }
}

/// Check claims against the repository as it is now: `current` maps path to
/// the file's hash today (a path that is gone is simply absent).
///
/// A claim is fresh only when every source it names still has the hash it had.
/// This is what keeps the artifact a cache rather than a second truth.
#[must_use]
pub fn check(
    artifact: &KnowledgeArtifact,
    current: &BTreeMap<String, String>,
    module: Option<&str>,
) -> Vec<CheckedClaim> {
    artifact
        .claims
        .iter()
        .filter(|c| module.is_none_or(|m| c.module == m || c.module.starts_with(&format!("{m}/"))))
        .map(|claim| {
            let mut changed = Vec::new();
            let mut missing = false;
            for s in &claim.sources {
                match current.get(&s.path) {
                    Some(now) if now == &s.content_hash => {}
                    Some(now) => changed.push(format!(
                        "{} changed ({} -> {})",
                        s.path,
                        &s.content_hash[..8.min(s.content_hash.len())],
                        &now[..8.min(now.len())]
                    )),
                    None => {
                        missing = true;
                        changed.push(format!("{} is gone", s.path));
                    }
                }
            }
            let status = if missing {
                "missing"
            } else if changed.is_empty() {
                "fresh"
            } else {
                "stale"
            };
            CheckedClaim {
                claim: claim.clone(),
                status: status.to_owned(),
                changed,
            }
        })
        .collect()
}
