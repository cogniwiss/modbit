//! `academy-corpus`: generate, verify and pin the academy task corpus (PX-232).
//!
//! ```text
//! academy-corpus generate --inputs FILE --out DIR [--checkout ID=PATH]...
//! academy-corpus verify   --inputs FILE --dir DIR [--lock FILE] [--checkout ID=PATH]...
//! academy-corpus lock     --inputs FILE --out FILE [--checkout ID=PATH]...
//! ```
//!
//! `generate` writes a corpus. `verify` loads one (refusing a changed
//! holdout), then runs every task's hidden tests before and after its
//! reference change. `lock` writes the digests a regeneration must give.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use modbit_bench_agent_engineering::academy::public::{self, Inputs};
use modbit_bench_agent_engineering::academy::{Corpus, Lock, Refused, Source, synth, verify};

struct Args {
    inputs: PathBuf,
    out: Option<PathBuf>,
    dir: Option<PathBuf>,
    lock: Option<PathBuf>,
    checkouts: BTreeMap<String, PathBuf>,
}

fn parse(mut rest: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut args = Args {
        inputs: PathBuf::new(),
        out: None,
        dir: None,
        lock: None,
        checkouts: BTreeMap::new(),
    };
    while let Some(flag) = rest.next() {
        let value = rest.next().ok_or_else(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--inputs" => args.inputs = value.into(),
            "--out" => args.out = Some(value.into()),
            "--dir" => args.dir = Some(value.into()),
            "--lock" => args.lock = Some(value.into()),
            "--checkout" => {
                let (id, path) = value
                    .split_once('=')
                    .ok_or_else(|| "--checkout takes ID=PATH".to_owned())?;
                args.checkouts.insert(id.to_owned(), path.into());
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if args.inputs.as_os_str().is_empty() {
        return Err("--inputs FILE is required".to_owned());
    }
    Ok(args)
}

fn read_json<T: for<'de> serde::Deserialize<'de>>(path: &Path) -> Result<T, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

fn scratch(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("academy-corpus-{}-{name}", std::process::id()))
}

fn generate(inputs: &Inputs, args: &Args) -> Result<Corpus, Refused> {
    let mut tasks = synth::generate(inputs.seed, inputs.synthetic.lineages)?;
    if !inputs.public.is_empty() {
        let python = verify::python()?;
        for input in &inputs.public {
            public::admit(input)?;
            let checkout = args
                .checkouts
                .get(&input.id)
                .ok_or_else(|| Refused::InputUnusable {
                    input: input.id.clone(),
                    detail: "no --checkout was given for it".to_owned(),
                })?;
            let work = scratch(&format!("gen-{}", input.id));
            let made = public::generate(input, checkout, inputs.seed, &python, &work);
            let _ = std::fs::remove_dir_all(&work);
            tasks.extend(made?);
        }
    }
    Corpus::build(inputs.seed, &inputs.digest(), tasks)
}

fn verify_all(corpus: &Corpus, inputs: &Inputs, args: &Args) -> Result<usize, Refused> {
    let python = verify::python()?;
    for task in &corpus.tasks {
        let work = scratch(&format!("verify-{}", task.id));
        let done = match &task.source {
            Source::Synthetic { .. } => verify::verify_task(task, &python, &work).map(|_| ()),
            Source::Public { input, .. } => {
                let unusable = |detail: &str| Refused::InputUnusable {
                    input: input.clone(),
                    detail: detail.to_owned(),
                };
                match (
                    inputs.public.iter().find(|i| &i.id == input),
                    args.checkouts.get(input),
                ) {
                    (Some(spec), Some(checkout)) => {
                        public::verify_task(spec, task, checkout, &python, &work)
                    }
                    (None, _) => Err(unusable("it is not in the inputs")),
                    (_, None) => Err(unusable("no --checkout was given for it")),
                }
            }
        };
        let _ = std::fs::remove_dir_all(&work);
        done?;
    }
    Ok(corpus.tasks.len())
}

fn run() -> Result<String, String> {
    let mut argv = std::env::args().skip(1);
    let command = argv
        .next()
        .ok_or("usage: academy-corpus generate|verify|lock ...")?;
    let args = parse(argv)?;
    let inputs: Inputs = read_json(&args.inputs)?;
    let refused = |e: Refused| format!("refused: {e}");
    match command.as_str() {
        "generate" => {
            let out = args.out.as_deref().ok_or("--out DIR is required")?;
            let corpus = generate(&inputs, &args).map_err(refused)?;
            corpus.write(out).map_err(refused)?;
            Ok(format!(
                "{} tasks, corpus {}, holdout {}",
                corpus.tasks.len(),
                corpus.manifest.corpus_digest,
                corpus.manifest.holdout_digest
            ))
        }
        "verify" => {
            let dir = args.dir.as_deref().ok_or("--dir DIR is required")?;
            let corpus = match &args.lock {
                Some(path) => {
                    let lock: Lock = read_json(path)?;
                    Corpus::load_pinned(dir, &lock)
                }
                None => Corpus::load(dir),
            }
            .map_err(refused)?;
            let count = verify_all(&corpus, &inputs, &args).map_err(refused)?;
            Ok(format!(
                "{count} tasks fail before their reference change and pass after it; corpus {}",
                corpus.manifest.corpus_digest
            ))
        }
        "lock" => {
            let out = args.out.as_deref().ok_or("--out FILE is required")?;
            let corpus = generate(&inputs, &args).map_err(refused)?;
            let mut bytes = serde_json::to_vec_pretty(&corpus.lock()).map_err(|e| e.to_string())?;
            bytes.push(b'\n');
            std::fs::write(out, bytes).map_err(|e| format!("{}: {e}", out.display()))?;
            Ok(format!("locked corpus {}", corpus.manifest.corpus_digest))
        }
        other => Err(format!("unknown command {other}")),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(line) => {
            println!("{line}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("academy-corpus: {message}");
            ExitCode::FAILURE
        }
    }
}
