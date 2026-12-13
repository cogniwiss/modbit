//! Approved public repositories as corpus inputs.
//!
//! An input is a repository under an approved licence, pinned by commit and
//! listed in the corpus inputs. It is used where it is checked out and is
//! never copied into a corpus: a task over it is a recipe (one seeded edit of
//! one file at the pinned commit, by offset and digests) plus the paths and
//! digests of the tests withheld from the workspace. Its lineage is the
//! repository's root commits, so a fork or a second copy of one repository
//! is one lineage and cannot be in two splits.

// PX-168 lint policy: this file runs Git in a checked-out input; new spawns need review.
#![allow(clippy::disallowed_methods)]

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use super::verify::run;
use super::{
    Expected, Family, Invariant, Outcome, Refused, Rng, Source, Split, Task, Tree, is_plain_path,
};
use crate::sha256_hex;

/// The licences an input may carry (the record's section 4.5).
pub const LICENSES: [&str; 4] = ["MIT", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause"];
/// How many seeded edits are tried for one input before giving up.
pub const MAX_ATTEMPTS: usize = 60;

/// The synthetic part of the inputs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyntheticInput {
    /// The archetype and its version.
    pub archetype: String,
    /// How many lineages to generate.
    pub lineages: usize,
}

/// One approved public repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicInput {
    /// A plain word naming the input in task ids.
    pub id: String,
    /// Where the repository is published (https).
    pub url: String,
    /// SPDX identifier.
    pub license: String,
    /// The full commit id the input is pinned to.
    pub commit: String,
    /// The source files a seeded edit may touch.
    pub mutate: Vec<String>,
    /// The test files withheld from the workspace and used as hidden tests.
    pub tests: Vec<String>,
    /// The command that runs those tests (`python` is the interpreter).
    pub test_argv: Vec<String>,
    /// How many tasks to generate.
    pub tasks: usize,
}

/// `inputs.json`: everything a corpus is generated from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inputs {
    /// The seed of the corpus.
    pub seed: u64,
    /// The synthetic repositories.
    pub synthetic: SyntheticInput,
    /// The approved public repositories.
    pub public: Vec<PublicInput>,
}

impl Inputs {
    /// The digest a corpus records its inputs by.
    #[must_use]
    pub fn digest(&self) -> String {
        sha256_hex(&serde_json::to_vec(self).unwrap_or_default())
    }
}

/// Whether `input` may be used at all: an approved licence, a full commit
/// id, an https address and plain paths.
pub fn admit(input: &PublicInput) -> Result<(), Refused> {
    if !LICENSES.contains(&input.license.as_str()) {
        return Err(Refused::LicenseNotApproved {
            input: input.id.clone(),
            license: input.license.clone(),
        });
    }
    let pinned = input.commit.len() == 40
        && input
            .commit
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !pinned {
        return Err(Refused::NotPinned {
            input: input.id.clone(),
            detail: format!("{:?} is not a full commit id", input.commit),
        });
    }
    let unusable = |detail: &str| Refused::InputUnusable {
        input: input.id.clone(),
        detail: detail.to_owned(),
    };
    if !input.url.starts_with("https://") {
        return Err(unusable("its address is not https"));
    }
    if input.id.is_empty()
        || !input
            .id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(unusable("its id is not a plain word"));
    }
    if input.mutate.is_empty() || input.tests.is_empty() || input.test_argv.is_empty() {
        return Err(unusable(
            "it names no source file, no test file or no test command",
        ));
    }
    if !input
        .mutate
        .iter()
        .chain(&input.tests)
        .all(|p| is_plain_path(p))
    {
        return Err(unusable("a path is not a plain relative path"));
    }
    if input.mutate.iter().any(|p| input.tests.contains(p)) {
        return Err(unusable(
            "a file is both a source to edit and a withheld test",
        ));
    }
    Ok(())
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The checkout of an admitted input: at the pinned commit with no tracked
/// file changed. Returns the lineage (its root commits) and its tracked files.
fn open(input: &PublicInput, checkout: &Path) -> Result<(String, Vec<String>), Refused> {
    admit(input)?;
    let mismatch = |detail: String| Refused::CheckoutMismatch {
        input: input.id.clone(),
        detail,
    };
    let head = git(checkout, &["rev-parse", "HEAD"]).map_err(&mismatch)?;
    if head.trim() != input.commit {
        return Err(mismatch(format!(
            "HEAD is {}, the input is pinned to {}",
            head.trim(),
            input.commit
        )));
    }
    let dirty =
        git(checkout, &["status", "--porcelain", "--untracked-files=no"]).map_err(&mismatch)?;
    if !dirty.trim().is_empty() {
        return Err(mismatch(
            "a tracked file differs from the pinned commit (converted line endings count: clone with core.autocrlf=false)".to_owned(),
        ));
    }
    let mut roots: Vec<String> = git(checkout, &["rev-list", "--max-parents=0", "HEAD"])
        .map_err(&mismatch)?
        .lines()
        .map(str::to_owned)
        .collect();
    roots.sort();
    let files = git(checkout, &["ls-files", "-z"])
        .map_err(&mismatch)?
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect();
    Ok((
        format!("git:{}", sha256_hex(roots.join("\n").as_bytes())),
        files,
    ))
}

/// The lineage of a checkout of `input`.
pub fn lineage_of(input: &PublicInput, checkout: &Path) -> Result<String, Refused> {
    open(input, checkout).map(|(lineage, _)| lineage)
}

const OPERATORS: [(&str, &str); 10] = [
    (" == ", " != "),
    (" != ", " == "),
    (" <= ", " < "),
    (" >= ", " > "),
    (" < ", " <= "),
    (" > ", " >= "),
    (" + ", " - "),
    (" - ", " + "),
    (" and ", " or "),
    (" or ", " and "),
];

/// Every place a seeded edit may be made in Python `source`: an operator on
/// a code line that holds no string and is not a comment. `(offset, from, to)`.
#[must_use]
pub fn sites(source: &str) -> Vec<(usize, &'static str, &'static str)> {
    let mut found = Vec::new();
    let mut start = 0;
    for line in source.split_inclusive('\n') {
        let code = line.split('#').next().unwrap_or("");
        if !code.trim().is_empty() && !code.contains('"') && !code.contains('\'') {
            for (from, to) in OPERATORS {
                let mut at = 0;
                while let Some(i) = code[at..].find(from) {
                    found.push((start + at + i, from, to));
                    at += i + from.len();
                }
            }
        }
        start += line.len();
    }
    found.sort();
    found
}

fn copy_files(
    checkout: &Path,
    files: &[String],
    skip: &[String],
    dir: &Path,
) -> Result<(), Refused> {
    for path in files {
        if skip.contains(path) || !is_plain_path(path) {
            continue;
        }
        let from = checkout.join(path);
        if !from.is_file() {
            continue;
        }
        let to = dir.join(path);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).map_err(|e| Refused::Unreadable(e.to_string()))?;
        }
        fs::copy(&from, &to).map_err(|e| Refused::Unreadable(format!("{path}: {e}")))?;
    }
    Ok(())
}

/// The workspace of a public task under `dir`: the pinned files without the
/// withheld tests, with the task's edit applied. The checkout must be the
/// pinned input and the edited file must have the digests the recipe names.
pub fn materialize(
    input: &PublicInput,
    task: &Task,
    checkout: &Path,
    dir: &Path,
) -> Result<(), Refused> {
    let Source::Public {
        commit,
        path,
        offset,
        from,
        to,
        original_digest,
        mutated_digest,
        withheld,
        ..
    } = &task.source
    else {
        return Err(Refused::Generator(format!(
            "{} is not a public task",
            task.id
        )));
    };
    let (_, files) = open(input, checkout)?;
    let mismatch = |detail: String| Refused::CheckoutMismatch {
        input: input.id.clone(),
        detail,
    };
    if commit != &input.commit {
        return Err(mismatch(format!("task {} is pinned to {commit}", task.id)));
    }
    let skip: Vec<String> = withheld.keys().cloned().collect();
    copy_files(checkout, &files, &skip, dir)?;
    let original = fs::read_to_string(checkout.join(path))
        .map_err(|e| Refused::Unreadable(format!("{path}: {e}")))?;
    if &sha256_hex(original.as_bytes()) != original_digest {
        return Err(mismatch(format!(
            "{path} is not the file the task was generated from"
        )));
    }
    if original.get(*offset..offset + from.len()) != Some(from.as_str()) {
        return Err(mismatch(format!(
            "{path} does not hold {from:?} at {offset}"
        )));
    }
    let mutated = format!(
        "{}{to}{}",
        &original[..*offset],
        &original[offset + from.len()..]
    );
    if &sha256_hex(mutated.as_bytes()) != mutated_digest {
        return Err(mismatch(format!("the edit of {path} gives another file")));
    }
    fs::write(dir.join(path), mutated).map_err(|e| Refused::Unreadable(format!("{path}: {e}")))
}

/// Place the withheld tests of a public task in its workspace, each checked
/// against the digest the recipe names.
pub fn place_withheld(task: &Task, checkout: &Path, dir: &Path) -> Result<(), Refused> {
    let Source::Public {
        withheld, input, ..
    } = &task.source
    else {
        return Ok(());
    };
    for (path, digest) in withheld {
        let bytes = fs::read(checkout.join(path))
            .map_err(|e| Refused::Unreadable(format!("{path}: {e}")))?;
        if &sha256_hex(&bytes) != digest {
            return Err(Refused::CheckoutMismatch {
                input: input.clone(),
                detail: format!("withheld test {path} has another digest"),
            });
        }
        let to = dir.join(path);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).map_err(|e| Refused::Unreadable(e.to_string()))?;
        }
        fs::write(&to, bytes).map_err(|e| Refused::Unreadable(format!("{path}: {e}")))?;
    }
    Ok(())
}

/// Generate the tasks of one public input from its checkout: seeded edits of
/// its source files, keeping only an edit that its withheld tests catch
/// (they pass on the pinned commit and fail with the edit). `work` is an
/// empty directory for the runs.
pub fn generate(
    input: &PublicInput,
    checkout: &Path,
    seed: u64,
    python: &str,
    work: &Path,
) -> Result<Vec<Task>, Refused> {
    let (lineage, files) = open(input, checkout)?;
    let unusable = |detail: String| Refused::InputUnusable {
        input: input.id.clone(),
        detail,
    };
    for path in input.mutate.iter().chain(&input.tests) {
        if !files.contains(path) {
            return Err(unusable(format!(
                "{path} is not a tracked file of the pinned commit"
            )));
        }
    }
    let clean = work.join("clean");
    copy_files(checkout, &files, &[], &clean)?;
    let (code, output) = run(python, &input.test_argv, &clean)?;
    if code != 0 {
        return Err(unusable(format!(
            "its tests do not pass on the pinned commit (exit {code}): {}",
            output.lines().last().unwrap_or("")
        )));
    }
    let mut withheld = BTreeMap::new();
    for path in &input.tests {
        let bytes = fs::read(checkout.join(path)).map_err(|e| unusable(format!("{path}: {e}")))?;
        withheld.insert(path.clone(), sha256_hex(&bytes));
    }
    let mut candidates = Vec::new();
    let mut sources: BTreeMap<&str, String> = BTreeMap::new();
    for path in &input.mutate {
        let text = fs::read_to_string(checkout.join(path))
            .map_err(|e| unusable(format!("{path}: {e}")))?;
        for (offset, from, to) in sites(&text) {
            candidates.push((path.as_str(), offset, from, to));
        }
        sources.insert(path.as_str(), text);
    }
    Rng::named(seed, &format!("public:{}", input.id)).shuffle(&mut candidates);

    let mut tasks = Vec::new();
    for (attempt, (path, offset, from, to)) in candidates.into_iter().take(MAX_ATTEMPTS).enumerate()
    {
        if tasks.len() == input.tasks {
            break;
        }
        let original = &sources[path];
        let mutated = format!(
            "{}{to}{}",
            &original[..offset],
            &original[offset + from.len()..]
        );
        let dir = work.join(format!("try-{attempt}"));
        copy_files(checkout, &files, &[], &dir)?;
        fs::write(dir.join(path), &mutated).map_err(|e| unusable(format!("{path}: {e}")))?;
        let (code, _) = run(python, &input.test_argv, &dir)?;
        if code == 0 {
            // The tests do not notice this edit: it would be a task that is
            // solvable without a change.
            continue;
        }
        let number = tasks.len() + 1;
        tasks.push(Task {
            id: format!("{}-{}-{number}", input.id, Family::BugFix.label()),
            family: Family::BugFix,
            lineage: lineage.clone(),
            split: Split::Development,
            statement: format!(
                "The tests of this project passed and now fail after a recent change to `{path}`. The tests are not in the workspace. Find the defect in `{path}` and correct it."
            ),
            source: Source::Public {
                input: input.id.clone(),
                url: input.url.clone(),
                license: input.license.clone(),
                commit: input.commit.clone(),
                path: path.to_owned(),
                offset,
                from: from.to_owned(),
                to: to.to_owned(),
                original_digest: sha256_hex(original.as_bytes()),
                mutated_digest: sha256_hex(mutated.as_bytes()),
                withheld: withheld.clone(),
            },
            base: Tree::new(),
            reference: super::Change::default(),
            hidden: Tree::new(),
            hidden_argv: input.test_argv.clone(),
            invariants: input
                .mutate
                .iter()
                .filter(|p| p.as_str() != path)
                .map(|p| Invariant::Unchanged { path: p.clone() })
                .chain([Invariant::CommandPasses {
                    argv: input.test_argv.clone(),
                }])
                .collect(),
            expected: Expected {
                hidden_before: Outcome::Fail,
                hidden_after: Outcome::Pass,
                reference_paths: vec![path.to_owned()],
            },
        });
    }
    if tasks.is_empty() {
        return Err(unusable(
            "no seeded edit of its sources is caught by its tests".to_owned(),
        ));
    }
    Ok(tasks)
}

/// Prove a public task against its checkout: the withheld tests fail in its
/// workspace and pass once the edited file is the pinned one again.
pub fn verify_task(
    input: &PublicInput,
    task: &Task,
    checkout: &Path,
    python: &str,
    work: &Path,
) -> Result<(), Refused> {
    let Source::Public { path, .. } = &task.source else {
        return Err(Refused::Generator(format!(
            "{} is not a public task",
            task.id
        )));
    };
    let dir = work.join("workspace");
    materialize(input, task, checkout, &dir)?;
    place_withheld(task, checkout, &dir)?;
    if run(python, &task.hidden_argv, &dir)?.0 == 0 {
        return Err(Refused::SolvableWithoutChange {
            task: task.id.clone(),
        });
    }
    fs::copy(checkout.join(path), dir.join(path))
        .map_err(|e| Refused::Unreadable(format!("{path}: {e}")))?;
    let (code, output) = run(python, &task.hidden_argv, &dir)?;
    if code != 0 {
        return Err(Refused::ReferenceFails {
            task: task.id.clone(),
            output: output.lines().last().unwrap_or("").to_owned(),
        });
    }
    Ok(())
}
