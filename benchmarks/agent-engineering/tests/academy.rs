//! QUAL-PX-232 / PX-E2E-232: the academy corpus generator, its lineage split
//! and its sealed holdout, on real files, real Python processes and a real
//! Git repository.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use modbit_bench_agent_engineering::academy::public::{self, Inputs, PublicInput};
use modbit_bench_agent_engineering::academy::{
    Change, Corpus, Family, Invariant, Lock, Refused, Source, Split, Task, synth, verify,
};

fn suite() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("suites/academy")
}

fn inputs() -> Inputs {
    serde_json::from_slice(&fs::read(suite().join("inputs.json")).unwrap()).unwrap()
}

fn lock() -> Lock {
    serde_json::from_slice(&fs::read(suite().join("corpus.lock.json")).unwrap()).unwrap()
}

fn corpus() -> Corpus {
    let inputs = inputs();
    let tasks = synth::generate(inputs.seed, inputs.synthetic.lineages).unwrap();
    Corpus::build(inputs.seed, &inputs.digest(), tasks).unwrap()
}

fn flip_a_byte(path: &Path) {
    let mut bytes = fs::read(path).unwrap();
    let last = bytes.len() - 2;
    bytes[last] ^= 0x01;
    fs::write(path, bytes).unwrap();
}

/// The task after its own reference change.
fn solved(task: &Task) -> BTreeMap<String, String> {
    let mut tree = task.base.clone();
    tree.extend(task.reference.write.clone());
    for path in &task.reference.remove {
        tree.remove(path);
    }
    tree
}

#[test]
fn qual_px_232_the_same_inputs_give_the_same_corpus_and_the_committed_lock_pins_it() {
    let (first, second) = (corpus(), corpus());
    assert_eq!(
        first, second,
        "two generations from one seed are one corpus"
    );
    assert_eq!(first.manifest.corpus_digest, second.manifest.corpus_digest);

    // On disk too: two generations write the same bytes.
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    first.write(a.path()).unwrap();
    second.write(b.path()).unwrap();
    for name in ["corpus.json", "holdout.seal.json"] {
        assert_eq!(
            fs::read(a.path().join(name)).unwrap(),
            fs::read(b.path().join(name)).unwrap()
        );
    }
    assert_eq!(
        Corpus::load(a.path()).unwrap(),
        first,
        "what is loaded is what was generated"
    );

    // The committed lock is this corpus: a template, a rule or an input that
    // changes without the lock fails here.
    assert_eq!(
        first.lock(),
        lock(),
        "regeneration gives the pinned digests"
    );
    Corpus::load_pinned(a.path(), &lock()).unwrap();

    // Another seed is another corpus, and so is another number of lineages.
    let inputs = inputs();
    let other = Corpus::build(
        inputs.seed + 1,
        &inputs.digest(),
        synth::generate(inputs.seed + 1, inputs.synthetic.lineages).unwrap(),
    )
    .unwrap();
    assert_ne!(other.manifest.corpus_digest, first.manifest.corpus_digest);
    assert_ne!(other.manifest.holdout_digest, first.manifest.holdout_digest);
    assert!(matches!(
        Corpus::load_pinned(a.path(), &other.lock()),
        Err(Refused::HoldoutChanged { .. })
    ));
}

#[test]
fn qual_px_232_every_family_is_generated_and_every_task_is_complete() {
    let corpus = corpus();
    let lineages: BTreeSet<&str> = corpus.tasks.iter().map(|t| t.lineage.as_str()).collect();
    assert_eq!(lineages.len(), inputs().synthetic.lineages);
    assert_eq!(corpus.tasks.len(), lineages.len() * Family::ALL.len());
    for lineage in &lineages {
        let families: BTreeSet<Family> = corpus
            .tasks
            .iter()
            .filter(|t| t.lineage == *lineage)
            .map(|t| t.family)
            .collect();
        assert_eq!(
            families.len(),
            Family::ALL.len(),
            "{lineage} has every family"
        );
    }
    for task in &corpus.tasks {
        assert!(!task.hidden.is_empty(), "{}: hidden tests", task.id);
        assert!(
            !task.reference.is_empty(),
            "{}: a reference change",
            task.id
        );
        assert!(
            task.invariants
                .iter()
                .any(|i| matches!(i, Invariant::Unchanged { .. }))
                && task
                    .invariants
                    .iter()
                    .any(|i| matches!(i, Invariant::CommandPasses { .. })),
            "{}: invariants",
            task.id
        );
        assert_eq!(task.expected.reference_paths, task.reference.paths());
        // The workspace never holds a hidden test, and the statement never
        // names one.
        for path in task.hidden.keys() {
            assert!(!task.base.contains_key(path));
            assert!(!task.statement.contains("hidden"));
        }
        for text in task.base.values() {
            assert!(
                !text.contains("hidden_tests"),
                "{}: the workspace names the hidden tests",
                task.id
            );
        }
    }
    // Seeded choices differ between lineages: not one defect copied ten times.
    let defects: BTreeSet<String> = corpus
        .tasks
        .iter()
        .filter(|t| t.family == Family::BugFix)
        .filter_map(|t| match &t.source {
            Source::Synthetic { params, .. } => params.get("bug").cloned(),
            Source::Public { .. } => None,
        })
        .collect();
    assert!(defects.len() >= 3, "seeded defects: {defects:?}");

    // A corpus that lacks a family, or a task that lacks its hidden tests or
    // its invariants, is not a corpus.
    let inputs = inputs();
    let build = |tasks: Vec<Task>| Corpus::build(inputs.seed, &inputs.digest(), tasks);
    let all = synth::generate(inputs.seed, inputs.synthetic.lineages).unwrap();
    let without: Vec<Task> = all
        .iter()
        .filter(|t| t.family != Family::Migration)
        .cloned()
        .collect();
    assert_eq!(
        build(without),
        Err(Refused::FamilyMissing {
            family: "migration".to_owned()
        })
    );
    let mut bare = all.clone();
    bare[0].hidden.clear();
    assert!(matches!(build(bare), Err(Refused::TaskIncomplete { .. })));
    let mut loose = all.clone();
    loose[0].invariants.clear();
    assert!(matches!(build(loose), Err(Refused::TaskIncomplete { .. })));
    let two: Vec<Task> = synth::generate(inputs.seed, 2).unwrap();
    assert_eq!(build(two), Err(Refused::TooFewLineages { found: 2 }));
}

#[test]
fn qual_px_232_every_hidden_test_fails_before_the_reference_change_and_passes_after() {
    let python = verify::python().unwrap();
    let corpus = corpus();
    let work = tempfile::tempdir().unwrap();
    for task in &corpus.tasks {
        let verdict = verify::verify_task(task, &python, &work.path().join(&task.id))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_ne!(verdict.hidden_before, 0, "{}", task.id);
        assert_eq!(verdict.hidden_after, 0, "{}", task.id);
    }
}

/// Whether the process `pid` is still running.
fn alive(pid: u32) -> bool {
    if cfg!(windows) {
        let out = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&pid.to_string())
    } else {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .output()
            .unwrap()
            .status
            .success()
    }
}

#[test]
fn qual_px_232_a_command_that_never_finishes_is_stopped_with_every_process_it_started() {
    let python = verify::python().unwrap();
    let work = tempfile::tempdir().unwrap();
    // A grandchild that writes its pid and sleeps, holding the output pipes;
    // `wait` says whether the command itself sleeps too or exits at once,
    // leaving the grandchild behind with the pipes open.
    let script = |wait: bool| {
        format!(
            "import subprocess, sys, time\n\
             child = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(600)'], \
             stdout=sys.stdout, stderr=sys.stderr)\n\
             open('pid', 'w').write(str(child.pid))\n\
             {}",
            if wait { "time.sleep(600)\n" } else { "" }
        )
    };
    for wait in [true, false] {
        let dir = work.path().join(wait.to_string());
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("hang.py"), script(wait)).unwrap();
        let started = std::time::Instant::now();
        let argv = ["python".to_owned(), "hang.py".to_owned()];
        let refused = verify::run_within(&python, &argv, &dir, std::time::Duration::from_secs(5));
        let took = started.elapsed();
        match refused {
            Err(Refused::Process(detail)) => assert!(detail.contains("did not finish"), "{detail}"),
            other => panic!("a hanging command was not refused: {other:?}"),
        }
        assert!(took.as_secs() < 60, "stopping took {took:?}");
        let grandchild: u32 = fs::read_to_string(dir.join("pid"))
            .unwrap()
            .parse()
            .unwrap();
        let gone = (0..50).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            !alive(grandchild)
        });
        if cfg!(windows) && !wait {
            // Windows has no process group: once the command has exited,
            // `taskkill /T` cannot find the process it left behind. The run
            // is still refused within the limit (above); the leftover is
            // cleaned up here, not claimed.
            let _ = Command::new("taskkill")
                .args(["/F", "/PID", &grandchild.to_string()])
                .output();
        } else {
            assert!(
                gone,
                "process {grandchild} outlived the stopped command (wait = {wait})"
            );
        }
    }

    // A command that finishes inside the limit is unchanged: its exit code
    // and its output.
    let dir = work.path().join("quick");
    fs::create_dir_all(&dir).unwrap();
    let argv: Vec<String> = ["python", "-c", "import sys; print('out'); sys.exit(3)"]
        .map(str::to_owned)
        .into();
    let (code, output) =
        verify::run_within(&python, &argv, &dir, std::time::Duration::from_secs(60)).unwrap();
    assert_eq!((code, output.trim()), (3, "out"));
}

#[test]
fn qual_px_232_no_seeded_pipeline_names_an_importable_module_for_its_tests() {
    // `unittest discover -s NAME` imports NAME when no such directory exists;
    // `test` is CPython's whole regression suite wherever it is installed.
    // A tests directory a pipeline names is in the tree, or cannot be
    // imported, on every interpreter.
    let corpus = corpus();
    let mut seen = 0;
    for task in corpus
        .tasks
        .iter()
        .filter(|t| t.family == Family::CiDiagnosis)
    {
        let pipeline: serde_json::Value =
            serde_json::from_str(&task.base["ci/pipeline.json"]).unwrap();
        for step in pipeline["steps"].as_array().unwrap() {
            let argv: Vec<&str> = step["argv"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a.as_str().unwrap())
                .collect();
            let Some(at) = argv.iter().position(|a| *a == "-s") else {
                continue;
            };
            let dir = argv[at + 1];
            seen += 1;
            let present = task.base.keys().any(|p| p.starts_with(&format!("{dir}/")));
            let importable = dir.split('.').all(|part| {
                !part.is_empty() && part.chars().all(|c| c.is_alphanumeric() || c == '_')
            });
            assert!(
                present || !importable,
                "{}: `-s {dir}` is missing and importable",
                task.id
            );
        }
    }
    assert!(seen > 0, "no CI-diagnosis pipeline was checked");
    assert!(
        corpus.tasks.iter().any(|t| t.family == Family::CiDiagnosis
            && t.base["ci/pipeline.json"].contains(synth::WRONG_TESTS_DIR)),
        "the corpus has no task with the wrong tests directory"
    );
}

#[test]
fn qual_px_232_a_task_solvable_without_a_change_is_refused() {
    let python = verify::python().unwrap();
    let corpus = corpus();
    let work = tempfile::tempdir().unwrap();
    let mut number = 0;
    let mut dir = || {
        number += 1;
        work.path().join(number.to_string())
    };
    let pick = |family: Family| {
        corpus
            .tasks
            .iter()
            .find(|t| t.family == family)
            .unwrap()
            .clone()
    };

    // The base tree already satisfies the hidden tests.
    for family in Family::ALL {
        let mut task = pick(family);
        task.base = solved(&task);
        // A reference change is still named, so only running the tests shows it.
        task.reference = Change {
            write: [(
                "NOTES.md".to_owned(),
                "a change that solves nothing\n".to_owned(),
            )]
            .into(),
            remove: Vec::new(),
        };
        assert_eq!(
            verify::verify_task(&task, &python, &dir()),
            Err(Refused::SolvableWithoutChange {
                task: task.id.clone()
            }),
            "{}",
            family.label()
        );
    }
    // No reference change at all.
    let mut empty = pick(Family::BugFix);
    empty.reference = Change::default();
    assert!(matches!(
        verify::verify_task(&empty, &python, &dir()),
        Err(Refused::SolvableWithoutChange { .. })
    ));
    // A reference change that does not satisfy the hidden tests.
    let mut wrong = pick(Family::Feature);
    wrong.reference = Change {
        write: [("NOTES.md".to_owned(), "not the feature\n".to_owned())].into(),
        remove: Vec::new(),
    };
    assert!(matches!(
        verify::verify_task(&wrong, &python, &dir()),
        Err(Refused::ReferenceFails { .. })
    ));
    // A reference change that breaks an invariant: it edits a file that must
    // not change, and one that makes the visible tests fail.
    let mut edits = pick(Family::TestCreation);
    let protected = edits
        .invariants
        .iter()
        .find_map(|i| match i {
            Invariant::Unchanged { path } => Some(path.clone()),
            Invariant::CommandPasses { .. } => None,
        })
        .unwrap();
    let text = format!("{}\n# touched\n", edits.base[&protected]);
    edits.reference.write.insert(protected, text);
    assert!(matches!(
        verify::verify_task(&edits, &python, &dir()),
        Err(Refused::InvariantBroken { .. })
    ));
    let mut breaks = pick(Family::SecurityRemediation);
    breaks.reference.write.insert(
        "tests/test_broken.py".to_owned(),
        "import unittest\n\n\nclass T(unittest.TestCase):\n    def test_no(self):\n        self.fail('no')\n".to_owned(),
    );
    assert!(matches!(
        verify::verify_task(&breaks, &python, &dir()),
        Err(Refused::InvariantBroken { .. })
    ));

    // The contradictory-requirements task is not satisfied by the rule that
    // is not in force: the other lineage's fee body fails its hidden tests.
    let ambiguous: Vec<&Task> = corpus
        .tasks
        .iter()
        .filter(|t| t.family == Family::AmbiguousRequirements)
        .collect();
    let rule = |t: &Task| match &t.source {
        Source::Synthetic { params, .. } => params["fee_rule"].clone(),
        Source::Public { .. } => String::new(),
    };
    let even = ambiguous
        .iter()
        .find(|t| rule(t) == "half_even")
        .expect("a half-even lineage");
    let up = ambiguous
        .iter()
        .find(|t| rule(t) == "half_up")
        .expect("a half-up lineage");
    for (task, other) in [(even, up), (up, even)] {
        let core = |t: &Task| {
            t.reference
                .write
                .iter()
                .find(|(p, _)| p.ends_with("/core.py"))
                .unwrap()
                .1
                .clone()
        };
        let body = |text: &str| {
            let start = text.find("def fee(").unwrap();
            let end = text.find("def subtotal(").unwrap();
            text[start..end].to_owned()
        };
        let mut guessed = (*task).clone();
        let (path, mine) = guessed
            .reference
            .write
            .iter()
            .find(|(p, _)| p.ends_with("/core.py"))
            .map(|(p, t)| (p.clone(), t.clone()))
            .unwrap();
        guessed
            .reference
            .write
            .insert(path, mine.replace(&body(&mine), &body(&core(other))));
        // The visible fee test of the reference states the rule in force, so
        // leave it out: only the hidden tests judge the guess.
        guessed.reference.write.remove("tests/test_fee.py");
        assert!(
            matches!(
                verify::verify_task(&guessed, &python, &dir()),
                Err(Refused::ReferenceFails { .. })
            ),
            "{}: the rule that is not in force passes",
            task.id
        );
    }
}

#[test]
fn qual_px_232_no_repository_lineage_is_in_two_splits() {
    let corpus = corpus();
    let mut split_of: BTreeMap<&str, BTreeSet<Split>> = BTreeMap::new();
    for task in &corpus.tasks {
        split_of
            .entry(&task.lineage)
            .or_default()
            .insert(task.split);
    }
    assert!(split_of.values().all(|s| s.len() == 1));
    for split in [Split::Development, Split::Validation, Split::Holdout] {
        assert!(
            corpus.split(split).count() >= Family::ALL.len(),
            "{split:?} has a whole lineage"
        );
    }
    // (Lineages of one archetype are the same files up to names and seeded
    // values; three reference files are byte-identical across splits. The
    // split is by lineage and claims no more: see the task card.)

    // One task moved to another split: the corpus is refused, in memory and at load.
    let mut moved = corpus.clone();
    let victim = moved
        .tasks
        .iter()
        .position(|t| t.split == Split::Development)
        .unwrap();
    moved.tasks[victim].split = Split::Holdout;
    assert!(matches!(
        moved.validate(),
        Err(Refused::LineageShared { .. })
    ));

    let dir = tempfile::tempdir().unwrap();
    corpus.write(dir.path()).unwrap();
    let id = corpus.tasks[victim].id.clone();
    // Rewrite the task and the manifest consistently, as someone moving a
    // development task into the holdout would.
    let task_path = dir.path().join("tasks").join(&id).join("task.json");
    let text = fs::read_to_string(&task_path)
        .unwrap()
        .replace("\"split\": \"development\"", "\"split\": \"holdout\"");
    fs::write(&task_path, &text).unwrap();
    let manifest_path = dir.path().join("corpus.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    for entry in manifest["tasks"].as_array_mut().unwrap() {
        if entry["id"] == id.as_str() {
            entry["split"] = "holdout".into();
            entry["digest"] = modbit_bench_agent_engineering::sha256_hex(text.as_bytes()).into();
        }
    }
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    assert!(
        matches!(
            Corpus::load(dir.path()),
            Err(Refused::HoldoutChanged { .. })
        ),
        "a task that joins the holdout after the seal is refused"
    );

    // A second repository with the same root history is the same lineage:
    // the split is by lineage, not by task or by name.
    let inputs = inputs();
    let mut tasks = synth::generate(inputs.seed, inputs.synthetic.lineages).unwrap();
    let lineage = tasks[0].lineage.clone();
    let mut copy: Vec<Task> = tasks
        .iter()
        .filter(|t| t.lineage == lineage)
        .cloned()
        .collect();
    for task in &mut copy {
        task.id = format!("fork-{}", task.id);
    }
    tasks.extend(copy);
    let with_fork = Corpus::build(inputs.seed, &inputs.digest(), tasks).unwrap();
    let splits: BTreeSet<Split> = with_fork
        .tasks
        .iter()
        .filter(|t| t.lineage == lineage)
        .map(|t| t.split)
        .collect();
    assert_eq!(splits.len(), 1, "a fork goes where its lineage goes");
}

#[test]
fn qual_px_232_a_holdout_that_changed_by_one_byte_is_refused_at_load() {
    let corpus = corpus();
    let dir = tempfile::tempdir().unwrap();
    corpus.write(dir.path()).unwrap();
    assert_eq!(Corpus::load(dir.path()).unwrap().manifest, corpus.manifest);

    let holdout: Vec<&Task> = corpus.split(Split::Holdout).collect();
    let task = holdout[0];
    let root = dir.path().join("tasks").join(&task.id);
    let refused = |what: &str| match Corpus::load(dir.path()) {
        Err(Refused::HoldoutChanged { detail }) => detail,
        other => panic!("{what}: expected the holdout to be refused, got {other:?}"),
    };

    // One byte of a hidden test, of a workspace file, of a reference file and
    // of the task record, each restored before the next.
    let hidden = root.join("hidden").join(task.hidden.keys().next().unwrap());
    let base = root.join("base").join(task.base.keys().next().unwrap());
    let reference = root
        .join("reference")
        .join(task.reference.write.keys().next().unwrap());
    let record = root.join("task.json");
    for path in [&hidden, &base, &reference, &record] {
        let before = fs::read(path).unwrap();
        flip_a_byte(path);
        let detail = refused(&path.display().to_string());
        assert!(detail.contains(&task.id), "{detail}");
        fs::write(path, before).unwrap();
        Corpus::load(dir.path()).unwrap();
    }
    // A file added to, or taken from, a holdout task.
    let extra = root
        .join("hidden")
        .join("hidden_tests")
        .join("test_extra.py");
    fs::write(&extra, "").unwrap();
    refused("an added file");
    fs::remove_file(&extra).unwrap();
    let kept = fs::read(&hidden).unwrap();
    fs::remove_file(&hidden).unwrap();
    refused("a removed file");
    fs::write(&hidden, &kept).unwrap();
    Corpus::load(dir.path()).unwrap();

    // The file and the manifest changed together: the seal still refuses.
    let manifest_path = dir.path().join("corpus.json");
    let manifest_before = fs::read(&manifest_path).unwrap();
    let record_before = fs::read(&record).unwrap();
    let mut changed = task.clone();
    changed
        .hidden
        .values_mut()
        .next()
        .unwrap()
        .push_str("# weakened\n");
    fs::write(&hidden, changed.hidden.values().next().unwrap()).unwrap();
    fs::write(&record, changed.record_bytes()).unwrap();
    let mut manifest: serde_json::Value = serde_json::from_slice(&manifest_before).unwrap();
    for entry in manifest["tasks"].as_array_mut().unwrap() {
        if entry["id"] == task.id.as_str() {
            entry["digest"] = changed.digest().into();
        }
    }
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let detail = refused("task and manifest rewritten together");
    assert!(detail.contains(&corpus.manifest.holdout_digest), "{detail}");
    // The file and its record changed together and the manifest was left:
    // the record's own digest refuses it.
    fs::write(&manifest_path, &manifest_before).unwrap();
    let detail = refused("task and record rewritten together");
    assert!(detail.contains("task.json has another digest"), "{detail}");

    // Someone who also rewrites the seal and the manifest's digests gets a
    // corpus that loads, and that the committed lock refuses.
    let mut forged = corpus.clone();
    let at = forged.tasks.iter().position(|t| t.id == task.id).unwrap();
    forged.tasks[at] = changed;
    let forged = Corpus::build(
        corpus.manifest.seed,
        &corpus.manifest.inputs_digest,
        forged.tasks,
    )
    .unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    forged.write(elsewhere.path()).unwrap();
    Corpus::load(elsewhere.path()).unwrap();
    assert!(matches!(
        Corpus::load_pinned(elsewhere.path(), &lock()),
        Err(Refused::HoldoutChanged { .. })
    ));
    // Everything rewritten consistently except the seal: the seal alone refuses.
    fs::copy(
        dir.path().join("holdout.seal.json"),
        elsewhere.path().join("holdout.seal.json"),
    )
    .unwrap();
    match Corpus::load(elsewhere.path()) {
        Err(Refused::HoldoutChanged { detail }) => {
            assert!(
                detail.contains(&format!("sealed {}", corpus.manifest.holdout_digest)),
                "{detail}"
            );
        }
        other => {
            panic!("a manifest that agrees with itself and not with the seal loaded: {other:?}")
        }
    }

    // Back to the sealed bytes: it loads. No seal: it does not.
    fs::write(&hidden, kept).unwrap();
    fs::write(&record, record_before).unwrap();
    fs::write(&manifest_path, manifest_before).unwrap();
    Corpus::load_pinned(dir.path(), &lock()).unwrap();
    // A changed development task is refused too, under its own name.
    let dev = corpus.split(Split::Development).next().unwrap();
    let dev_file = dir
        .path()
        .join("tasks")
        .join(&dev.id)
        .join("base")
        .join(dev.base.keys().next().unwrap());
    let dev_before = fs::read(&dev_file).unwrap();
    flip_a_byte(&dev_file);
    assert!(matches!(
        Corpus::load(dir.path()),
        Err(Refused::TaskChanged { .. })
    ));
    fs::write(&dev_file, dev_before).unwrap();
    fs::remove_file(dir.path().join("holdout.seal.json")).unwrap();
    assert!(matches!(
        Corpus::load(dir.path()),
        Err(Refused::Unreadable(_))
    ));
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=academy",
            "-c",
            "user.email=academy@example.invalid",
            "-c",
            "commit.gpgsign=false",
            // A fixture checkout is byte for byte its commit, as a pinned
            // input must be: the Windows runner's system config sets
            // core.autocrlf=true, which wrote CRLF into a clone that
            // public.rs (no system config) then found changed.
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A small MIT-licensed library with its tests, committed: what a public
/// input is, without the network.
fn library(dir: &Path) -> String {
    fs::create_dir_all(dir.join("shapes")).unwrap();
    fs::create_dir_all(dir.join("tests")).unwrap();
    fs::write(
        dir.join("LICENSE"),
        "MIT License\n\nCopyright (c) the authors\n",
    )
    .unwrap();
    fs::write(dir.join("shapes/__init__.py"), "").unwrap();
    fs::write(
        dir.join("shapes/area.py"),
        "def rect(w, h):\n    if w < 0 or h < 0:\n        raise ValueError(w)\n    return w * h + 0\n\n\ndef grow(w, by):\n    return w + by\n\n\ndef within(a, low, high):\n    return a >= low and a <= high\n\n\ndef unused(a, b):\n    return a - b\n",
    )
    .unwrap();
    fs::write(
        dir.join("tests/test_area.py"),
        "import unittest\n\nfrom shapes import area\n\n\nclass T(unittest.TestCase):\n    def test_rect(self):\n        self.assertEqual(area.rect(2, 3), 6)\n        self.assertEqual(area.rect(0, 3), 0)\n        with self.assertRaises(ValueError):\n            area.rect(-1, 3)\n        with self.assertRaises(ValueError):\n            area.rect(1, -3)\n\n    def test_grow(self):\n        self.assertEqual(area.grow(2, 3), 5)\n\n    def test_within(self):\n        self.assertTrue(area.within(1, 1, 3))\n        self.assertTrue(area.within(3, 1, 3))\n        self.assertFalse(area.within(0, 1, 3))\n        self.assertFalse(area.within(4, 1, 3))\n",
    )
    .unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "shapes"]);
    git(dir, &["rev-parse", "HEAD"])
}

fn input(commit: &str) -> PublicInput {
    PublicInput {
        id: "shapes".to_owned(),
        url: "https://example.invalid/shapes.git".to_owned(),
        license: "MIT".to_owned(),
        commit: commit.to_owned(),
        mutate: vec!["shapes/area.py".to_owned()],
        tests: vec!["tests/test_area.py".to_owned()],
        test_argv: ["python", "-m", "unittest", "discover", "-s", "tests"]
            .map(str::to_owned)
            .to_vec(),
        tasks: 50,
    }
}

#[test]
fn qual_px_232_a_public_input_is_used_only_approved_pinned_and_as_a_recipe() {
    let python = verify::python().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let commit = library(repo.path());
    let spec = input(&commit);
    let work = tempfile::tempdir().unwrap();

    // Admission: the licence, the pin, the address.
    public::admit(&spec).unwrap();
    for license in ["GPL-3.0-only", "AGPL-3.0", "Proprietary", ""] {
        let refused = public::admit(&PublicInput {
            license: license.to_owned(),
            ..spec.clone()
        });
        assert!(
            matches!(refused, Err(Refused::LicenseNotApproved { .. })),
            "{license}"
        );
    }
    for pin in ["main", "v1.2.0", &commit[..12], ""] {
        let refused = public::admit(&PublicInput {
            commit: pin.to_owned(),
            ..spec.clone()
        });
        assert!(matches!(refused, Err(Refused::NotPinned { .. })), "{pin}");
    }
    assert!(matches!(
        public::admit(&PublicInput {
            url: "git@example.invalid:shapes.git".to_owned(),
            ..spec.clone()
        }),
        Err(Refused::InputUnusable { .. })
    ));
    assert!(matches!(
        public::generate(
            &PublicInput {
                license: "GPL-3.0-only".to_owned(),
                ..spec.clone()
            },
            repo.path(),
            7,
            &python,
            &work.path().join("refused"),
        ),
        Err(Refused::LicenseNotApproved { .. })
    ));

    // Generation: every task is an edit the withheld tests catch.
    let tasks = public::generate(&spec, repo.path(), 7, &python, &work.path().join("gen")).unwrap();
    let again =
        public::generate(&spec, repo.path(), 7, &python, &work.path().join("gen2")).unwrap();
    assert_eq!(tasks, again, "the same seed gives the same tasks");
    assert!(tasks.len() >= 4, "{} tasks", tasks.len());
    let source = fs::read_to_string(repo.path().join("shapes/area.py")).unwrap();
    let unused = source.find("return a - b").unwrap();
    let harmless = source.find("w * h + 0").unwrap();
    for (n, task) in tasks.iter().enumerate() {
        let Source::Public {
            offset,
            path,
            withheld,
            commit: pinned,
            ..
        } = &task.source
        else {
            panic!("a public task");
        };
        assert_eq!(pinned, &commit);
        assert_eq!(path, "shapes/area.py");
        assert!(withheld.contains_key("tests/test_area.py"));
        // An edit no test notices is a task solvable without a change: the
        // subtraction in `unused` and the `+ 0` never become tasks.
        assert!(
            !(unused..unused + 12).contains(offset),
            "an uncaught edit became a task"
        );
        assert!(
            !(harmless..harmless + 9).contains(offset),
            "an uncaught edit became a task"
        );
        // The recipe holds none of the repository: no file, and no line of
        // its source or its tests.
        assert!(task.base.is_empty() && task.hidden.is_empty() && task.reference.is_empty());
        let record = String::from_utf8(task.record_bytes()).unwrap();
        for line in [
            "raise ValueError(w)",
            "return w + by",
            "assertEqual(area.rect(2, 3), 6)",
        ] {
            assert!(
                !record.contains(line),
                "the recipe carries repository content"
            );
        }
        // The workspace has the edit and not the tests; the tests fail in it
        // and pass on the pinned file.
        let dir = work.path().join(format!("ws-{n}"));
        public::materialize(&spec, task, repo.path(), &dir).unwrap();
        assert!(
            !dir.join("tests/test_area.py").exists(),
            "the withheld tests are not in the workspace"
        );
        assert_ne!(
            fs::read_to_string(dir.join("shapes/area.py")).unwrap(),
            source
        );
        public::verify_task(
            &spec,
            task,
            repo.path(),
            &python,
            &work.path().join(format!("v-{n}")),
        )
        .unwrap();
    }

    // A clone is the same lineage, so a fork cannot sit in another split.
    let clone = tempfile::tempdir().unwrap();
    git(
        clone.path(),
        &["clone", "-q", &repo.path().display().to_string(), "."],
    );
    assert_eq!(
        public::lineage_of(&spec, clone.path()).unwrap(),
        public::lineage_of(&spec, repo.path()).unwrap()
    );
    let lineage = public::lineage_of(&spec, repo.path()).unwrap();
    assert!(lineage.starts_with("git:"));
    let inputs = inputs();
    let mut all = synth::generate(inputs.seed, inputs.synthetic.lineages).unwrap();
    all.extend(tasks.clone());
    let mixed = Corpus::build(inputs.seed, &inputs.digest(), all).unwrap();
    let splits: BTreeSet<Split> = mixed
        .tasks
        .iter()
        .filter(|t| t.lineage == lineage)
        .map(|t| t.split)
        .collect();
    assert_eq!(splits.len(), 1);
    // A corpus with recipes round-trips through the disk with nothing of the
    // repository beside it.
    let out = tempfile::tempdir().unwrap();
    mixed.write(out.path()).unwrap();
    assert_eq!(Corpus::load(out.path()).unwrap(), mixed);
    assert!(
        !out.path()
            .join("tasks")
            .join(&tasks[0].id)
            .join("base")
            .exists()
    );

    // A checkout that is not the pinned input is refused: any tracked file
    // edited in place (here one the task does not touch), then the edited
    // source, then a commit on top.
    fs::write(clone.path().join("LICENSE"), "another licence\n").unwrap();
    let relicensed = public::materialize(
        &spec,
        &tasks[0],
        clone.path(),
        &work.path().join("relicensed"),
    );
    assert!(
        matches!(relicensed, Err(Refused::CheckoutMismatch { .. })),
        "{relicensed:?}"
    );
    git(clone.path(), &["checkout", "-q", "--", "LICENSE"]);
    public::materialize(
        &spec,
        &tasks[0],
        clone.path(),
        &work.path().join("clean-clone"),
    )
    .unwrap();
    fs::write(
        clone.path().join("shapes/area.py"),
        source.replace("w * h", "w + h"),
    )
    .unwrap();
    let dirty = public::materialize(&spec, &tasks[0], clone.path(), &work.path().join("dirty"));
    assert!(
        matches!(dirty, Err(Refused::CheckoutMismatch { .. })),
        "{dirty:?}"
    );
    git(clone.path(), &["commit", "-q", "-am", "moved on"]);
    let moved = public::generate(&spec, clone.path(), 7, &python, &work.path().join("moved"));
    assert!(
        matches!(moved, Err(Refused::CheckoutMismatch { .. })),
        "{moved:?}"
    );

    // A repository whose tests do not pass at the pin, or notice nothing, is unusable.
    let weak = tempfile::tempdir().unwrap();
    library(weak.path());
    fs::write(weak.path().join("tests/test_area.py"), "import unittest\n\n\nclass T(unittest.TestCase):\n    def test_nothing(self):\n        pass\n").unwrap();
    git(
        weak.path(),
        &["commit", "-q", "-am", "tests that test nothing"],
    );
    let weak_spec = input(&git(weak.path(), &["rev-parse", "HEAD"]));
    assert!(matches!(
        public::generate(
            &weak_spec,
            weak.path(),
            7,
            &python,
            &work.path().join("weak")
        ),
        Err(Refused::InputUnusable { .. })
    ));
}
