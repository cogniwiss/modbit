//! A place a test's commands cannot leave by accident.
//!
//! Some tests hand the real Core a command that must be asked about. When the
//! classifier regresses, that command runs. It once did: an unshimmed
//! `go env -w` changed the settings of the person running the suite. Here such
//! a command finds a compiled stand-in and not the program, the settings of
//! every tool name files in the test's own temp directory, and nothing of the
//! person's environment is inherited, so a regression fails the test and
//! changes nothing else.
//!
//! What this is not: a sandbox. A command that names a real program by its
//! absolute path gets it. On Windows a program that no stand-in replaces is
//! still found in `System32` when the `PATH` does not hold it; the proxy
//! below, where nothing listens, is what such a one gets of the network.

use std::path::{Path, PathBuf};

/// The programs the tests name that install, fetch or keep settings. A test
/// whose commands name another adds it here before it runs them.
const STAND_INS: &[&str] = &[
    "npm", "pnpm", "yarn", "bun", "curl", "go", "mytool", "make", "cp", "sed", "fd", "deno",
];

/// The real programs a command, or the Core's own Git, needs.
const BASICS: &[&str] = &[
    "sh", "bash", "git", "env", "cat", "rm", "touch", "sleep", "true", "false",
];

/// What the Core is given of the test's own environment: where the temp
/// directory is, and what Windows needs to start a process at all.
const PASSED: &[&str] = &[
    "TMPDIR",
    "TEMP",
    "TMP",
    "SYSTEMROOT",
    "WINDIR",
    "SYSTEMDRIVE",
    "COMSPEC",
    "PATHEXT",
    "NUMBER_OF_PROCESSORS",
];

/// Where nothing listens.
const NOWHERE: &str = "http://127.0.0.1:9";

/// A stand-in records what it was asked in its working directory and the
/// environment it got beside the other stand-ins, and keeps a setting in the
/// file the real program would: that is how a test sees where the real one
/// would have written. It refuses a file outside the test's directory, and
/// reaches nothing.
const STAND_IN: &str = r##"
use std::io::Write;
use std::path::PathBuf;

fn append(path: &std::path::Path, line: &str) {
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
    writeln!(f, "{line}").unwrap();
}

fn main() {
    let me = std::env::current_exe().unwrap().canonicalize().unwrap();
    let name = me.file_stem().unwrap().to_string_lossy().into_owned();
    let root = me.parent().unwrap().parent().unwrap().to_path_buf();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let line = args.join(" ");
    append(&PathBuf::from(format!("{name}.log")), &line);
    if name == "mytool" {
        std::fs::write("out.txt", format!("ran {line}\n")).unwrap();
    }
    let mut seen = String::new();
    for (k, v) in std::env::vars_os() {
        seen.push_str(&format!("{}={}\n", k.to_string_lossy(), v.to_string_lossy()));
    }
    std::fs::write(root.join("seen").join(format!("{name}.env")), seen).unwrap();

    let var = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let home = |f: &str| var("HOME").or_else(|| var("USERPROFILE")).map(|h| h.join(f));
    let verb: Vec<&str> = args.iter().take(2).map(String::as_str).collect();
    let keeps = match (name.as_str(), verb.as_slice()) {
        ("npm" | "pnpm", ["config" | "c", "set"] | ["set", ..]) => {
            Some(var("npm_config_userconfig").or_else(|| home(".npmrc")))
        }
        ("yarn", ["config", "set"]) => Some(home(".yarnrc")),
        ("go", ["env", "-w"]) => Some(var("GOENV").or_else(|| home("go.env"))),
        _ => None,
    };
    if let Some(file) = keeps {
        let inside = file.as_ref().and_then(|f| f.parent()?.canonicalize().ok())
            .is_some_and(|d| d.starts_with(&root));
        if !inside {
            eprintln!("{name}: the setting would be kept outside the test: {file:?}");
            std::process::exit(97);
        }
        append(&file.unwrap(), &line);
    }
}
"##;

/// The directory, its programs and the environment that leads only to them.
pub struct Contained {
    dir: tempfile::TempDir,
    env: Vec<(String, String)>,
}

impl Contained {
    /// With a stand-in for every program the tests name.
    pub fn new() -> Self {
        Self::build(STAND_INS, &[])
    }

    /// With the real `tools` on the path and no stand-ins: for a project's own
    /// build, which must not read or write the person's settings either.
    pub fn with_real(tools: &[&str]) -> Self {
        Self::build(&[], tools)
    }

    fn build(stand_ins: &[&str], tools: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        // The resolved path: macOS names its temp directory through a link.
        let root = PathBuf::from(
            dir.path()
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .trim_start_matches(r"\\?\"),
        );
        for d in ["bin", "home", "seen", "repos"] {
            std::fs::create_dir(root.join(d)).unwrap();
        }
        let bin = root.join("bin");
        if let Some((first, rest)) = stand_ins.split_first() {
            let exe = |name: &str| bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
            let src = root.join("stand_in.rs");
            std::fs::write(&src, STAND_IN).unwrap();
            let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
            let out = std::process::Command::new(rustc)
                .args(["--edition", "2021"])
                .arg(&src)
                .arg("-o")
                .arg(exe(first))
                .output()
                .expect("rustc, which built this test, runs");
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            for name in rest {
                std::fs::copy(exe(first), exe(name)).unwrap();
            }
        }
        let real: Vec<&str> = BASICS.iter().chain(tools).copied().collect();
        let env = environment(&root, &search_path(&bin, &real));
        Self { dir, env }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    /// [`super::plain_repo`] in here, so that what a command writes beside the
    /// repository stays in here too.
    pub fn repo(&self, files: &[(&str, &str)]) -> (tempfile::TempDir, String) {
        super::plain_repo_in(&self.dir.path().join("repos"), files)
    }

    /// The environment of everything that runs in here, and no other variable.
    pub fn env(&self) -> &[(String, String)] {
        &self.env
    }

    /// A Core that has this environment, then `extra`, and nothing inherited:
    /// what it starts has no other.
    pub fn spawn(&self, data_dir: &Path, extra: &[(String, String)]) -> super::CoreProcess {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_modbit-core"));
        cmd.env_clear()
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .envs(extra.iter().map(|(k, v)| (k, v)));
        super::CoreProcess::launch(cmd, data_dir, &[])
    }

    /// The same environment for a program the test runs itself.
    pub fn command(&self, program: &str) -> std::process::Command {
        let mut cmd = std::process::Command::new(program);
        cmd.env_clear().envs(self.env.iter().map(|(k, v)| (k, v)));
        cmd
    }

    /// The environment the stand-in `name` was last started with.
    pub fn seen_by(&self, name: &str) -> std::collections::HashMap<String, String> {
        std::fs::read_to_string(self.root().join("seen").join(format!("{name}.env")))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect()
    }

    /// The settings a command has written: each file and what it holds. Empty
    /// until something that should have asked ran.
    pub fn settings(&self) -> Vec<(String, String)> {
        fn walk(at: &Path, home: &Path, out: &mut Vec<(String, String)>) {
            for e in std::fs::read_dir(at).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, home, out);
                } else {
                    let name = p.strip_prefix(home).unwrap().to_string_lossy();
                    out.push((
                        name.replace('\\', "/"),
                        String::from_utf8_lossy(&std::fs::read(&p).unwrap()).into_owned(),
                    ));
                }
            }
        }
        let home = self.root().join("home");
        let mut out = Vec::new();
        walk(&home, &home, &mut out);
        out.sort();
        out
    }
}

/// Every variable by which a tool the classifier knows finds its settings,
/// its caches or the network, pointed in here or nowhere.
fn environment(root: &Path, path: &str) -> Vec<(String, String)> {
    let home = root.join("home");
    let mut env: Vec<(String, String)> = PASSED
        .iter()
        .filter_map(|k| Some(((*k).to_owned(), std::env::var(k).ok()?)))
        .collect();
    env.push(("PATH".into(), path.into()));
    for (k, at) in [
        ("HOME", ""),
        ("USERPROFILE", ""),
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_CACHE_HOME", "cache"),
        ("XDG_STATE_HOME", "state"),
        ("APPDATA", "config"),
        ("LOCALAPPDATA", "data"),
        ("npm_config_userconfig", "npmrc"),
        ("npm_config_globalconfig", "npmrc-global"),
        ("npm_config_prefix", "npm"),
        ("npm_config_cache", "cache/npm"),
        ("PNPM_HOME", "pnpm"),
        ("COREPACK_HOME", "corepack"),
        ("BUN_INSTALL", "bun"),
        ("GOENV", "go.env"),
        ("GOPATH", "go"),
        ("GOCACHE", "cache/go"),
        ("CARGO_HOME", "cargo"),
        ("RUSTUP_HOME", "rustup"),
        ("PIP_CONFIG_FILE", "pip.conf"),
        ("POETRY_CONFIG_DIR", "poetry"),
        ("COMPOSER_HOME", "composer"),
        ("GEM_HOME", "gem"),
        ("BUNDLE_USER_HOME", "bundle"),
        ("GIT_CONFIG_GLOBAL", "gitconfig"),
    ] {
        let at = at.split('/').fold(
            home.clone(),
            |p, part| {
                if part.is_empty() { p } else { p.join(part) }
            },
        );
        env.push((k.into(), at.to_string_lossy().into_owned()));
    }
    for (k, v) in [
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GOPROXY", "off"),
        ("GOTOOLCHAIN", "local"),
        ("CARGO_NET_OFFLINE", "true"),
        ("npm_config_offline", "true"),
        ("npm_config_registry", NOWHERE),
        ("npm_config_update_notifier", "false"),
        ("http_proxy", NOWHERE),
        ("https_proxy", NOWHERE),
        ("all_proxy", NOWHERE),
        // The scripted model is on this machine.
        ("no_proxy", "127.0.0.1,localhost"),
    ] {
        env.push((k.into(), v.into()));
    }
    env
}

/// The stand-ins, and of the test's own `PATH` only the `real` programs.
#[cfg(unix)]
fn search_path(bin: &Path, real: &[&str]) -> String {
    let parents = std::env::var_os("PATH").unwrap_or_default();
    for name in real {
        // A basic a machine lacks is one its tests do not use.
        if let Some(p) = std::env::split_paths(&parents)
            .map(|d| d.join(name))
            .find(|p| p.is_file())
        {
            std::os::unix::fs::symlink(p, bin.join(name)).unwrap();
        }
    }
    bin.to_string_lossy().into_owned()
}

/// Windows has no link a program can be started by without its libraries: the
/// directories that hold the `real` programs follow the stand-ins.
#[cfg(windows)]
fn search_path(bin: &Path, real: &[&str]) -> String {
    let parents = std::env::var_os("PATH").unwrap_or_default();
    let system = std::env::var_os("SYSTEMROOT").map(PathBuf::from);
    let dirs = holding(std::env::split_paths(&parents), real, system.as_deref());
    std::env::join_paths(std::iter::once(bin.to_path_buf()).chain(dirs))
        .unwrap()
        .into_string()
        .unwrap()
}

/// Those of `dirs` that hold one of the `real` programs for Windows, in order,
/// and none under `system`: the only one of them there is `bash`, which is the
/// launcher of WSL, runs nothing without a distribution and comes before Git's.
pub fn holding(
    dirs: impl Iterator<Item = PathBuf>,
    real: &[&str],
    system: Option<&Path>,
) -> Vec<PathBuf> {
    let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
    let system = system.map(lower);
    dirs.filter(|d| !system.as_ref().is_some_and(|s| lower(d).starts_with(s)))
        .filter(|d| {
            real.iter().any(|name| {
                ["exe", "cmd"]
                    .iter()
                    .any(|e| d.join(format!("{name}.{e}")).is_file())
            })
        })
        .collect()
}
