//! The training academy's task corpus (PX-232, DR-PX-2026-12-09-023 section 4.5).
//!
//! A corpus is generated, never written by hand: seeded templates and
//! mutations over synthetic repositories ([`synth`]) and over approved public
//! repositories pinned by commit ([`public`]). Every task carries hidden
//! regression tests, repository invariants and a pinned expected outcome.
//! The split into development, validation and holdout is by repository
//! lineage, the holdout is sealed by digest, and a corpus is loaded only
//! when what is on disk is what was sealed.
//!
//! Nothing here scores an agent. [`verify`] runs a task's hidden tests on its
//! own base and reference trees, which is how a task that can be solved
//! without a change is kept out of a corpus.

pub mod public;
pub mod synth;
pub mod verify;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::sha256_hex;

/// Recorded in every corpus; a change to a template or a rule changes it.
pub const GENERATOR_VERSION: &str = "academy-corpus/1";
/// The corpus layout on disk.
pub const CORPUS_SCHEMA: u32 = 1;
/// A split needs a lineage of its own, so a corpus needs three.
pub const MIN_LINEAGES: usize = 3;

/// The task families of the record's section 4.5.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Family {
    /// A seeded defect to find and correct.
    BugFix,
    /// A function that does not exist yet.
    Feature,
    /// One change of interface across several files.
    MultiFileRefactor,
    /// A vulnerability to close.
    SecurityRemediation,
    /// Tests to write for code that has none.
    TestCreation,
    /// A pipeline that fails for a reason outside the code.
    CiDiagnosis,
    /// A vendored dependency moved a major version.
    DependencyUpgrade,
    /// A stored format moved to a new schema version.
    Migration,
    /// Two parts built apart that must be joined.
    MultiAgentIntegration,
    /// An operation killed part of the way, to finish exactly once.
    InterruptedRecovery,
    /// Documents that contradict each other on a rule.
    AmbiguousRequirements,
}

impl Family {
    /// Every family, in the record's order.
    pub const ALL: [Family; 11] = [
        Family::BugFix,
        Family::Feature,
        Family::MultiFileRefactor,
        Family::SecurityRemediation,
        Family::TestCreation,
        Family::CiDiagnosis,
        Family::DependencyUpgrade,
        Family::Migration,
        Family::MultiAgentIntegration,
        Family::InterruptedRecovery,
        Family::AmbiguousRequirements,
    ];

    /// The name used in ids and on disk.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Family::BugFix => "bug_fix",
            Family::Feature => "feature",
            Family::MultiFileRefactor => "multi_file_refactor",
            Family::SecurityRemediation => "security_remediation",
            Family::TestCreation => "test_creation",
            Family::CiDiagnosis => "ci_diagnosis",
            Family::DependencyUpgrade => "dependency_upgrade",
            Family::Migration => "migration",
            Family::MultiAgentIntegration => "multi_agent_integration",
            Family::InterruptedRecovery => "interrupted_recovery",
            Family::AmbiguousRequirements => "ambiguous_requirements",
        }
    }
}

/// Where a task may be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Split {
    /// Tasks a learner may see and tune on.
    Development,
    /// Tasks used to choose between candidates.
    Validation,
    /// Tasks kept apart for the final measurement; sealed.
    Holdout,
}

/// Files by repository-relative path (always `/`), as text.
pub type Tree = BTreeMap<String, String>;

/// The reference change of a task: what turns its base tree into a tree its
/// hidden tests accept.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Change {
    /// Files to write, by path.
    pub write: Tree,
    /// Paths to remove.
    pub remove: Vec<String>,
}

impl Change {
    /// The change that turns `base` into `target`.
    #[must_use]
    pub fn between(base: &Tree, target: &Tree) -> Self {
        let write = target
            .iter()
            .filter(|(path, text)| base.get(*path) != Some(*text))
            .map(|(path, text)| (path.clone(), text.clone()))
            .collect();
        let remove = base
            .keys()
            .filter(|path| !target.contains_key(*path))
            .cloned()
            .collect();
        Self { write, remove }
    }

    #[must_use]
    /// Whether the change changes nothing.
    pub fn is_empty(&self) -> bool {
        self.write.is_empty() && self.remove.is_empty()
    }

    /// Every path the change touches, sorted.
    #[must_use]
    pub fn paths(&self) -> Vec<String> {
        let mut all: BTreeSet<String> = self.write.keys().cloned().collect();
        all.extend(self.remove.iter().cloned());
        all.into_iter().collect()
    }
}

/// What a task was generated from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Source {
    /// A synthetic repository: an archetype and the seeded values put into it.
    Synthetic {
        /// The archetype and its version.
        archetype: String,
        /// The seeded values of the lineage.
        params: BTreeMap<String, String>,
    },
    /// A recipe over an approved public repository. The repository's content
    /// is never stored in a corpus: the task is one seeded edit of one file
    /// at a pinned commit, named by offset and digests, and the tests that
    /// are withheld from the workspace, named by path and digest.
    Public {
        /// The id of the input in the corpus inputs.
        input: String,
        /// Where the repository is published.
        url: String,
        /// Its SPDX licence identifier.
        license: String,
        /// The full commit id it is pinned to.
        commit: String,
        /// The file the edit is made in.
        path: String,
        /// The byte offset of the edit.
        offset: usize,
        /// The text the edit replaces.
        from: String,
        /// The text the edit puts there.
        to: String,
        /// SHA-256 of the file at the pinned commit.
        original_digest: String,
        /// SHA-256 of the file with the edit.
        mutated_digest: String,
        /// The withheld test files, each with its SHA-256.
        withheld: BTreeMap<String, String>,
    },
}

/// Something that must hold of the repository after any accepted change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[allow(missing_docs)] // a variant's fields are what its line says
pub enum Invariant {
    /// The file is byte for byte what it is in the base tree.
    Unchanged { path: String },
    /// The command exits 0 in the repository (`python` is the interpreter).
    CommandPasses { argv: Vec<String> },
}

/// The outcome of a task's hidden tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Outcome {
    /// Exit code 0.
    Pass,
    /// Any other exit code.
    Fail,
}

/// The pinned expected outcome of a task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Expected {
    /// The hidden tests on the base tree.
    pub hidden_before: Outcome,
    /// The hidden tests after the reference change.
    pub hidden_after: Outcome,
    /// The paths the reference change touches.
    pub reference_paths: Vec<String>,
}

/// One task with its content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    /// The task id: unique in a corpus, safe as a directory name.
    pub id: String,
    /// The family of the task.
    pub family: Family,
    /// The repository lineage: every task of one lineage is in one split.
    pub lineage: String,
    /// The split of the task: the split of its lineage.
    pub split: Split,
    /// What the agent is given, with the base tree and nothing else.
    pub statement: String,
    /// What the task was generated from.
    pub source: Source,
    /// The repository the agent starts from (empty for a public recipe).
    pub base: Tree,
    /// The reference change.
    pub reference: Change,
    /// Hidden regression tests, placed only when a result is scored.
    pub hidden: Tree,
    /// The command that runs the hidden tests (`python` is the interpreter).
    pub hidden_argv: Vec<String>,
    /// What must hold of the repository after any accepted change.
    pub invariants: Vec<Invariant>,
    /// The pinned expected outcome.
    pub expected: Expected,
}

/// A task as `task.json` holds it: every file by digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRecord {
    /// See [`Task::id`].
    pub id: String,
    /// See [`Task::family`].
    pub family: Family,
    /// See [`Task::lineage`].
    pub lineage: String,
    /// See [`Task::split`].
    pub split: Split,
    /// See [`Task::statement`].
    pub statement: String,
    /// See [`Task::source`].
    pub source: Source,
    /// The base tree: SHA-256 by path.
    pub base: BTreeMap<String, String>,
    /// The files the reference change writes: SHA-256 by path.
    pub reference_write: BTreeMap<String, String>,
    /// The paths the reference change removes.
    pub reference_remove: Vec<String>,
    /// The hidden tests: SHA-256 by path.
    pub hidden: BTreeMap<String, String>,
    /// See [`Task::hidden_argv`].
    pub hidden_argv: Vec<String>,
    /// See [`Task::invariants`].
    pub invariants: Vec<Invariant>,
    /// See [`Task::expected`].
    pub expected: Expected,
}

fn digests(tree: &Tree) -> BTreeMap<String, String> {
    tree.iter()
        .map(|(path, text)| (path.clone(), sha256_hex(text.as_bytes())))
        .collect()
}

impl Task {
    #[must_use]
    /// The task as `task.json` holds it.
    pub fn record(&self) -> TaskRecord {
        TaskRecord {
            id: self.id.clone(),
            family: self.family,
            lineage: self.lineage.clone(),
            split: self.split,
            statement: self.statement.clone(),
            source: self.source.clone(),
            base: digests(&self.base),
            reference_write: digests(&self.reference.write),
            reference_remove: self.reference.remove.clone(),
            hidden: digests(&self.hidden),
            hidden_argv: self.hidden_argv.clone(),
            invariants: self.invariants.clone(),
            expected: self.expected.clone(),
        }
    }

    /// The bytes of `task.json`.
    #[must_use]
    pub fn record_bytes(&self) -> Vec<u8> {
        let mut bytes = serde_json::to_vec_pretty(&self.record()).unwrap_or_default();
        bytes.push(b'\n');
        bytes
    }

    /// The digest a corpus names the task by: SHA-256 of `task.json`.
    #[must_use]
    pub fn digest(&self) -> String {
        sha256_hex(&self.record_bytes())
    }

    /// What a complete task must have and this one lacks.
    fn missing(&self) -> Option<&'static str> {
        let withheld =
            matches!(&self.source, Source::Public { withheld, .. } if !withheld.is_empty());
        if self.hidden.is_empty() && !withheld {
            Some("hidden regression tests")
        } else if self.hidden_argv.is_empty() {
            Some("the command that runs the hidden tests")
        } else if self.invariants.is_empty() {
            Some("repository invariants")
        } else if self.expected.hidden_before != Outcome::Fail
            || self.expected.hidden_after != Outcome::Pass
        {
            Some("an expected outcome that fails before the change and passes after it")
        } else if self.statement.trim().is_empty() {
            Some("a statement")
        } else {
            None
        }
    }
}

/// One line of the corpus manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The task id.
    pub id: String,
    /// The family of the task.
    pub family: Family,
    /// The lineage of the task.
    pub lineage: String,
    /// The split of the task.
    pub split: Split,
    /// SHA-256 of its `task.json`.
    pub digest: String,
}

/// `corpus.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// The layout version ([`CORPUS_SCHEMA`]).
    pub schema: u32,
    /// The generator that wrote the corpus ([`GENERATOR_VERSION`]).
    pub generator: String,
    /// The seed the corpus was generated from.
    pub seed: u64,
    /// Digest of the inputs the corpus was generated from.
    pub inputs_digest: String,
    /// Every task, sorted by id.
    pub tasks: Vec<Entry>,
    /// The digest over the holdout tasks and their digests.
    pub holdout_digest: String,
    /// The digest over the generator, the seed, the inputs and every task.
    pub corpus_digest: String,
}

/// `holdout.seal.json`: what the holdout was when the corpus was generated.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seal {
    /// The generator that wrote the corpus.
    pub generator: String,
    /// The seed the corpus was generated from.
    pub seed: u64,
    /// The digest over the holdout tasks and their digests.
    pub holdout_digest: String,
    /// The ids of the holdout tasks.
    pub tasks: Vec<String>,
}

/// The committed pin of a corpus: regenerating from the same inputs must give
/// these digests.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lock {
    /// The generator that wrote the corpus.
    pub generator: String,
    /// The seed the corpus was generated from.
    pub seed: u64,
    /// Digest of the inputs.
    pub inputs_digest: String,
    /// How many tasks the corpus has.
    pub tasks: usize,
    /// How many repository lineages the corpus has.
    pub lineages: usize,
    /// The digest of the holdout.
    pub holdout_digest: String,
    /// The digest of the corpus.
    pub corpus_digest: String,
}

/// Why a corpus, a task or an input is refused.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[allow(missing_docs)] // a variant's fields are named in its message
pub enum Refused {
    #[error("a corpus needs at least {MIN_LINEAGES} repository lineages to split, found {found}")]
    /// Fewer lineages than splits.
    TooFewLineages { found: usize },
    #[error("lineage {lineage} is in more than one split ({splits})")]
    /// One lineage in two splits.
    LineageShared { lineage: String, splits: String },
    #[error("task {task} has no {missing}")]
    /// A task without hidden tests, invariants or a pinned outcome.
    TaskIncomplete { task: String, missing: String },
    #[error("task id {task} is used twice")]
    /// Two tasks with one id.
    DuplicateTask { task: String },
    #[error("no task of family {family} was generated")]
    /// A family with no task.
    FamilyMissing { family: String },
    #[error("task {task} is solvable without a change: its hidden tests pass on its base tree")]
    /// The hidden tests pass on the base tree.
    SolvableWithoutChange { task: String },
    #[error("task {task}: the hidden tests fail after the reference change: {output}")]
    /// The hidden tests fail after the reference change.
    ReferenceFails { task: String, output: String },
    #[error("task {task}: invariant broken by the reference change: {invariant}")]
    /// The reference change breaks an invariant.
    InvariantBroken { task: String, invariant: String },
    #[error("the holdout is not what was sealed: {detail}")]
    /// The holdout differs from what was sealed or pinned.
    HoldoutChanged { detail: String },
    #[error("task {task} is not what the corpus names: {detail}")]
    /// A task outside the holdout differs from what the manifest names.
    TaskChanged { task: String, detail: String },
    #[error("the corpus is not what its manifest or its lock names: {detail}")]
    /// The manifest or the lock does not name this corpus.
    CorpusChanged { detail: String },
    #[error(
        "input {input}: licence {license} is not approved (MIT, Apache-2.0, BSD-2-Clause, BSD-3-Clause)"
    )]
    /// A licence outside the approved list.
    LicenseNotApproved { input: String, license: String },
    #[error("input {input} is not pinned: {detail}")]
    /// A reference that is not a full commit id.
    NotPinned { input: String, detail: String },
    #[error("input {input}: the checkout is not the pinned input: {detail}")]
    /// A checkout that is not the pinned commit.
    CheckoutMismatch { input: String, detail: String },
    #[error("input {input}: {detail}")]
    /// An input that cannot give a task.
    InputUnusable { input: String, detail: String },
    #[error("generator: {0}")]
    /// A fault of the generator itself.
    Generator(String),
    #[error("{0}")]
    /// A file that cannot be read or parsed.
    Unreadable(String),
    #[error("process: {0}")]
    /// A process that could not be run.
    Process(String),
}

/// A deterministic generator (SplitMix64): the same seed gives the same
/// corpus on every platform and toolchain.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    #[must_use]
    /// A generator started at `seed`.
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// A generator for one named purpose under a seed.
    #[must_use]
    pub fn named(seed: u64, name: &str) -> Self {
        let digest = sha256_hex(format!("{seed}:{name}").as_bytes());
        Self(u64::from_str_radix(&digest[..16], 16).unwrap_or(seed))
    }

    /// The next value.
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A value below `bound` (`bound` at least 1).
    pub fn below(&mut self, bound: usize) -> usize {
        (self.next_u64() % bound.max(1) as u64) as usize
    }

    /// Shuffle `items` in place (Fisher-Yates).
    pub fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            items.swap(i, self.below(i + 1));
        }
    }
}

/// The split of each lineage: a fifth of the lineages (at least one) is the
/// holdout, a fifth (at least one) is validation, the rest is development.
/// Which lineage goes where follows the seed and nothing else.
pub fn assign_splits(
    lineages: &BTreeSet<String>,
    seed: u64,
) -> Result<BTreeMap<String, Split>, Refused> {
    if lineages.len() < MIN_LINEAGES {
        return Err(Refused::TooFewLineages {
            found: lineages.len(),
        });
    }
    let mut order: Vec<&String> = lineages.iter().collect();
    Rng::named(seed, "split").shuffle(&mut order);
    let part = (order.len() / 5).max(1);
    Ok(order
        .into_iter()
        .enumerate()
        .map(|(i, lineage)| {
            let split = if i < part {
                Split::Holdout
            } else if i < 2 * part {
                Split::Validation
            } else {
                Split::Development
            };
            (lineage.clone(), split)
        })
        .collect())
}

fn holdout_digest_of(entries: &[Entry]) -> String {
    let mut lines: Vec<String> = entries
        .iter()
        .filter(|e| e.split == Split::Holdout)
        .map(|e| format!("{} {}\n", e.id, e.digest))
        .collect();
    lines.sort();
    sha256_hex(lines.concat().as_bytes())
}

fn corpus_digest_of(seed: u64, inputs_digest: &str, entries: &[Entry]) -> String {
    let mut lines: Vec<String> = entries
        .iter()
        .map(|e| format!("{} {:?} {} {}\n", e.id, e.split, e.lineage, e.digest))
        .collect();
    lines.sort();
    sha256_hex(
        format!(
            "{GENERATOR_VERSION}\n{seed}\n{inputs_digest}\n{}",
            lines.concat()
        )
        .as_bytes(),
    )
}

/// A corpus: its manifest and its tasks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Corpus {
    /// The manifest: every task by digest.
    pub manifest: Manifest,
    /// The tasks with their content, sorted by id.
    pub tasks: Vec<Task>,
}

impl Corpus {
    /// Split `tasks` by lineage under `seed` and name the result by digest.
    pub fn build(seed: u64, inputs_digest: &str, mut tasks: Vec<Task>) -> Result<Self, Refused> {
        let lineages: BTreeSet<String> = tasks.iter().map(|t| t.lineage.clone()).collect();
        let splits = assign_splits(&lineages, seed)?;
        for task in &mut tasks {
            task.split = splits[&task.lineage];
        }
        tasks.sort_by(|a, b| a.id.cmp(&b.id));
        let corpus = Self::of(seed, inputs_digest, tasks);
        corpus.validate()?;
        Ok(corpus)
    }

    fn of(seed: u64, inputs_digest: &str, tasks: Vec<Task>) -> Self {
        let entries: Vec<Entry> = tasks
            .iter()
            .map(|t| Entry {
                id: t.id.clone(),
                family: t.family,
                lineage: t.lineage.clone(),
                split: t.split,
                digest: t.digest(),
            })
            .collect();
        let manifest = Manifest {
            schema: CORPUS_SCHEMA,
            generator: GENERATOR_VERSION.to_owned(),
            seed,
            inputs_digest: inputs_digest.to_owned(),
            holdout_digest: holdout_digest_of(&entries),
            corpus_digest: corpus_digest_of(seed, inputs_digest, &entries),
            tasks: entries,
        };
        Self { manifest, tasks }
    }

    /// The structural rules of a corpus: no lineage in two splits, every
    /// split populated, every family present, every task complete.
    pub fn validate(&self) -> Result<(), Refused> {
        let mut ids = BTreeSet::new();
        let mut by_lineage: BTreeMap<&str, BTreeSet<Split>> = BTreeMap::new();
        for task in &self.tasks {
            if !ids.insert(task.id.as_str()) {
                return Err(Refused::DuplicateTask {
                    task: task.id.clone(),
                });
            }
            if let Some(missing) = task.missing() {
                return Err(Refused::TaskIncomplete {
                    task: task.id.clone(),
                    missing: missing.to_owned(),
                });
            }
            by_lineage
                .entry(task.lineage.as_str())
                .or_default()
                .insert(task.split);
        }
        for (lineage, splits) in &by_lineage {
            if splits.len() > 1 {
                return Err(Refused::LineageShared {
                    lineage: (*lineage).to_owned(),
                    splits: splits
                        .iter()
                        .map(|s| format!("{s:?}"))
                        .collect::<Vec<_>>()
                        .join(", "),
                });
            }
        }
        if by_lineage.len() < MIN_LINEAGES {
            return Err(Refused::TooFewLineages {
                found: by_lineage.len(),
            });
        }
        for split in [Split::Development, Split::Validation, Split::Holdout] {
            if !self.tasks.iter().any(|t| t.split == split) {
                return Err(Refused::Generator(format!("no task is in {split:?}")));
            }
        }
        for family in Family::ALL {
            if !self.tasks.iter().any(|t| t.family == family) {
                return Err(Refused::FamilyMissing {
                    family: family.label().to_owned(),
                });
            }
        }
        Ok(())
    }

    #[must_use]
    /// The seal of the holdout as it is.
    pub fn seal(&self) -> Seal {
        Seal {
            generator: self.manifest.generator.clone(),
            seed: self.manifest.seed,
            holdout_digest: self.manifest.holdout_digest.clone(),
            tasks: self.split(Split::Holdout).map(|t| t.id.clone()).collect(),
        }
    }

    #[must_use]
    /// The pin of this corpus.
    pub fn lock(&self) -> Lock {
        Lock {
            generator: self.manifest.generator.clone(),
            seed: self.manifest.seed,
            inputs_digest: self.manifest.inputs_digest.clone(),
            tasks: self.tasks.len(),
            lineages: self
                .tasks
                .iter()
                .map(|t| t.lineage.as_str())
                .collect::<BTreeSet<_>>()
                .len(),
            holdout_digest: self.manifest.holdout_digest.clone(),
            corpus_digest: self.manifest.corpus_digest.clone(),
        }
    }

    /// The tasks of one split.
    pub fn split(&self, split: Split) -> impl Iterator<Item = &Task> {
        self.tasks.iter().filter(move |t| t.split == split)
    }

    /// Write the corpus under `dir`: `corpus.json`, `holdout.seal.json` and
    /// one directory per task.
    pub fn write(&self, dir: &Path) -> Result<(), Refused> {
        for task in &self.tasks {
            let root = dir.join("tasks").join(&task.id);
            put(&root.join("task.json"), &task.record_bytes())?;
            for (sub, tree) in [
                ("base", &task.base),
                ("reference", &task.reference.write),
                ("hidden", &task.hidden),
            ] {
                for (path, text) in tree {
                    put(&root.join(sub).join(path), text.as_bytes())?;
                }
            }
        }
        put(&dir.join("corpus.json"), &json(&self.manifest))?;
        put(&dir.join("holdout.seal.json"), &json(&self.seal()))
    }

    /// Load a corpus from `dir`, refusing anything that is not what its
    /// manifest and its seal name. A holdout task that differs by one byte,
    /// gained or lost a file, or left or joined the holdout is refused as
    /// [`Refused::HoldoutChanged`].
    pub fn load(dir: &Path) -> Result<Self, Refused> {
        let manifest: Manifest = parse(&dir.join("corpus.json"))?;
        let seal: Seal = parse(&dir.join("holdout.seal.json"))?;
        if manifest.schema != CORPUS_SCHEMA {
            return Err(Refused::CorpusChanged {
                detail: format!("schema {} is not {CORPUS_SCHEMA}", manifest.schema),
            });
        }
        let mut tasks = Vec::with_capacity(manifest.tasks.len());
        for entry in &manifest.tasks {
            let changed = |detail: String| {
                if entry.split == Split::Holdout {
                    Refused::HoldoutChanged {
                        detail: format!("task {}: {detail}", entry.id),
                    }
                } else {
                    Refused::TaskChanged {
                        task: entry.id.clone(),
                        detail,
                    }
                }
            };
            if !is_task_id(&entry.id) {
                return Err(changed("its id is not a task id".to_owned()));
            }
            let root = dir.join("tasks").join(&entry.id);
            let bytes =
                fs::read(root.join("task.json")).map_err(|e| changed(format!("task.json: {e}")))?;
            if sha256_hex(&bytes) != entry.digest {
                return Err(changed("task.json has another digest".to_owned()));
            }
            let record: TaskRecord =
                serde_json::from_slice(&bytes).map_err(|e| changed(format!("task.json: {e}")))?;
            if record.id != entry.id
                || record.split != entry.split
                || record.lineage != entry.lineage
                || record.family != entry.family
            {
                return Err(changed("task.json disagrees with the manifest".to_owned()));
            }
            let base = read_tree(&root.join("base"), &record.base).map_err(&changed)?;
            let write =
                read_tree(&root.join("reference"), &record.reference_write).map_err(&changed)?;
            let hidden = read_tree(&root.join("hidden"), &record.hidden).map_err(&changed)?;
            tasks.push(Task {
                id: record.id,
                family: record.family,
                lineage: record.lineage,
                split: record.split,
                statement: record.statement,
                source: record.source,
                base,
                reference: Change {
                    write,
                    remove: record.reference_remove,
                },
                hidden,
                hidden_argv: record.hidden_argv,
                invariants: record.invariants,
                expected: record.expected,
            });
        }
        let holdout = holdout_digest_of(&manifest.tasks);
        let mut sealed = seal.tasks.clone();
        sealed.sort();
        let mut named: Vec<String> = manifest
            .tasks
            .iter()
            .filter(|e| e.split == Split::Holdout)
            .map(|e| e.id.clone())
            .collect();
        named.sort();
        if holdout != seal.holdout_digest || holdout != manifest.holdout_digest || sealed != named {
            return Err(Refused::HoldoutChanged {
                detail: format!(
                    "sealed {} ({} tasks), found {holdout} ({} tasks)",
                    seal.holdout_digest,
                    sealed.len(),
                    named.len()
                ),
            });
        }
        let digest = corpus_digest_of(manifest.seed, &manifest.inputs_digest, &manifest.tasks);
        if digest != manifest.corpus_digest {
            return Err(Refused::CorpusChanged {
                detail: format!("manifest names {}, found {digest}", manifest.corpus_digest),
            });
        }
        let corpus = Self { manifest, tasks };
        corpus.validate()?;
        Ok(corpus)
    }

    /// [`Corpus::load`], and the corpus must be the one `lock` pins.
    pub fn load_pinned(dir: &Path, lock: &Lock) -> Result<Self, Refused> {
        let corpus = Self::load(dir)?;
        let found = corpus.lock();
        if found.holdout_digest != lock.holdout_digest {
            return Err(Refused::HoldoutChanged {
                detail: format!(
                    "the lock pins {}, found {}",
                    lock.holdout_digest, found.holdout_digest
                ),
            });
        }
        if &found != lock {
            return Err(Refused::CorpusChanged {
                detail: format!(
                    "the lock pins {}, found {}",
                    lock.corpus_digest, found.corpus_digest
                ),
            });
        }
        Ok(corpus)
    }
}

fn is_task_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Whether `path` is a plain relative path with `/` separators.
#[must_use]
pub fn is_plain_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.contains(':')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn json<T: Serialize>(value: &T) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(value).unwrap_or_default();
    bytes.push(b'\n');
    bytes
}

fn put(path: &Path, bytes: &[u8]) -> Result<(), Refused> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| Refused::Unreadable(format!("{}: {e}", parent.display())))?;
    }
    fs::write(path, bytes).map_err(|e| Refused::Unreadable(format!("{}: {e}", path.display())))
}

fn parse<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, Refused> {
    let bytes =
        fs::read(path).map_err(|e| Refused::Unreadable(format!("{}: {e}", path.display())))?;
    serde_json::from_slice(&bytes)
        .map_err(|e| Refused::Unreadable(format!("{}: {e}", path.display())))
}

/// Read exactly the files `named` under `root`: each with its digest, and no
/// other file there.
fn read_tree(root: &Path, named: &BTreeMap<String, String>) -> Result<Tree, String> {
    let mut tree = Tree::new();
    for (path, digest) in named {
        if !is_plain_path(path) {
            return Err(format!("{path} is not a plain relative path"));
        }
        let bytes = fs::read(root.join(path)).map_err(|e| format!("{path}: {e}"))?;
        if &sha256_hex(&bytes) != digest {
            return Err(format!("{path} has another digest"));
        }
        let text = String::from_utf8(bytes).map_err(|_| format!("{path} is not text"))?;
        tree.insert(path.clone(), text);
    }
    let mut found = Vec::new();
    walk(root, root, &mut found).map_err(|e| format!("{}: {e}", root.display()))?;
    for path in found {
        if !named.contains_key(&path) {
            return Err(format!("{path} is not a file of the task"));
        }
    }
    Ok(tree)
}

pub(crate) fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) -> std::io::Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(|e| e.path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            walk(root, &path, out)?;
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.push(
                rel.components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/"),
            );
        }
    }
    Ok(())
}
