//! Broker: sessions, process/PTY lifecycle, durable bounded output log,
//! replay, ownership.

// PX-168 lint policy: this file spawns processes and baselined expect/unwrap sites; new ones need review.
#![allow(clippy::disallowed_methods, clippy::expect_used)]
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[cfg(windows)]
use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
#[cfg(windows)]
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;

use anyhow::{Context, Result};
use modbit_protocol::client::BoxedStream;
use modbit_protocol::framing::{FrameError, read_message, write_message};
use modbit_protocol::local::{Endpoint, ReadyLine, encode_hex};
use modbit_protocol::v1::exec_frame::Body;
use modbit_protocol::v1::{
    AcquireTerminalLease, Attach, Cancel, ExecError, ExecFrame, ExecRequest, ExecStarted, HelloAck,
    ListServices, ListSessions, OutputChunk, ProcessExited, ReleaseTerminalLease, SessionInfo,
    SessionList, SessionListener, SessionListeners, StdinWritten, TerminalAck, TerminalLeaseState,
    TerminalResize, TerminalResized, WriteStdin,
};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokio::sync::{Mutex, mpsc, watch};

use crate::leftover::ProcessIdentity;
use crate::seglog::{self, ReadOutcome, SegLog, TAG_PTY, TAG_STDERR, TAG_STDOUT};

/// Largest output frame sent to a client (REQ-EV-0108).
const CHUNK: usize = 64 * 1024;

/// The most stdin bytes one write may carry (PX-099): a bigger one is
/// refused INPUT_TOO_LARGE and writes nothing.
const MAX_STDIN_BYTES: usize = 64 * 1024;

/// How long a full acknowledgement window waits for an `Ack` before the
/// attachment is dropped to cursor-pull (PX-099), when the attach names none.
const DEFAULT_STALL_MS: u64 = 30_000;

/// PTY bounds a `Resize` may ask for.
const MAX_PTY_ROWS: u32 = 500;
const MAX_PTY_COLS: u32 = 1000;

/// The terminal's size when nobody asked for one.
const DEFAULT_PTY_ROWS: u32 = 40;
const DEFAULT_PTY_COLS: u32 = 120;

/// Connection numbers: the input lease is held by a connection.
static CONNECTIONS: AtomicU64 = AtomicU64::new(1);

/// The terminal owner lease (PX-099): the connection a person attached
/// through holds the right to type into the terminal; the agent's writes are
/// refused while it does.
struct InputLease {
    /// The connection that holds it (it ends with the connection).
    conn: u64,
    /// Who the Core says holds it, for the record.
    holder: String,
    /// Where to tell the holder that it was taken from them.
    notify: mpsc::Sender<ExecFrame>,
}

fn tag_name(t: u8) -> &'static str {
    match t {
        TAG_STDOUT => "stdout",
        TAG_STDERR => "stderr",
        _ => "pty",
    }
}

/// What can write to a running process.
enum Stdin {
    Pipe(tokio::process::ChildStdin),
    Pty(Box<dyn Write + Send>),
    Closed,
}

/// How to kill a running process.
enum Killer {
    Child(Arc<Mutex<Option<tokio::process::Child>>>),
    Pty(Arc<std::sync::Mutex<Option<Box<dyn portable_pty::Child + Send + Sync>>>>),
}

struct Session {
    id: String,
    request_id: String,
    argv: Vec<String>,
    /// Working directory (EPR-018: a review environment's processes are
    /// found and ended by it).
    cwd: String,
    /// The principal that owns the session (`task:<id>`), or empty for a
    /// session the host itself started. Only the owner and the host (the
    /// empty requester) may list, read, write to or cancel it.
    owner: String,
    /// Bytes written to the log (cursor high-water mark); watchers wake on change.
    written: watch::Sender<u64>,
    running: AtomicBool,
    exited: Mutex<Option<ProcessExited>>,
    stdin: Mutex<Stdin>,
    killer: Mutex<Option<Killer>>,
    /// The Windows job object confining this session's whole tree: every
    /// descendant dies with the session — by terminate at cancel/timeout/
    /// exit, or by the kernel when the handle closes with a dead broker
    /// (KILL_ON_JOB_CLOSE). On Unix the boundary is the process group and
    /// this stays None (WIN-04, REQ-EV-0221).
    job: tokio::sync::Mutex<Option<crate::job::Job>>,
    cancelled: AtomicBool,
    data_bytes: AtomicU64,
    /// The segmented, indexed output log (bounded by the replay window).
    log: std::sync::Mutex<SegLog>,
    /// Where the log's segments live (readers open them outside the lock).
    log_dir: PathBuf,
    /// Durable metadata beside the log (M4.5): what a restarted broker
    /// needs to serve the session's replay and report its state.
    meta_path: PathBuf,
    started_at_ms: i64,
    /// Terminal replay generation (docs/13 "Fencing and epochs"): the newest
    /// attach generation; an older attach is refused, a newer one ends the
    /// older attachments.
    generation: AtomicU64,
    /// The process died with a previous broker: the log is durable and
    /// replayable, the exit unknown.
    lost: AtomicBool,
    /// The PTY master, kept so `Resize` can change the terminal's size
    /// (PX-099); taken (dropped) when the process ends.
    pty_master: std::sync::Mutex<Option<Box<dyn portable_pty::MasterPty + Send>>>,
    /// Whether the session runs on a PTY, and the size it has now.
    pty: AtomicBool,
    rows: AtomicU32,
    cols: AtomicU32,
    /// The person's input lease, if one is held (PX-099).
    lease: std::sync::Mutex<Option<InputLease>>,
    /// The broker's replay window per session, for the registry.
    replay_window_bytes: u64,
    /// The process runs inside the review sandbox (PX-152): a non-zero exit
    /// whose output carries the platform's refusal is a sandbox denial.
    confined: bool,
    /// The process the session started (0 until it has one, and for a
    /// session recovered from a previous broker, whose process is not ours):
    /// the root of the tree whose listening sockets `ListServices` reports
    /// (PX-132).
    pid: AtomicU32,
    /// That process, as a later broker can recognize it: kept in the metadata
    /// so one this broker dies without ending is ended by the next.
    process: std::sync::Mutex<Option<ProcessIdentity>>,
}

/// What survives a broker restart beside the output log (M4.5).
#[derive(Clone, Debug, Serialize, Deserialize)]
struct SessionMeta {
    id: String,
    request_id: String,
    argv: Vec<String>,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    owner: String,
    started_at_ms: i64,
    /// Exit, once known.
    exited: Option<ExitMeta>,
    /// Newest attach generation seen.
    #[serde(default)]
    generation: u64,
    /// PX-099: whether it runs on a PTY and the size it was last given.
    #[serde(default)]
    pty: bool,
    #[serde(default)]
    rows: u32,
    #[serde(default)]
    cols: u32,
    /// The process the session started (absent before one is running).
    #[serde(default)]
    process: Option<ProcessIdentity>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ExitMeta {
    exit_code: Option<i32>,
    signal: Option<i32>,
    duration_ms: u64,
    output_ref: String,
    total_bytes: u64,
    timed_out: bool,
    cancelled: bool,
    #[serde(default)]
    lost: bool,
    /// The cursor of the first byte `output_ref` holds (0 = all of it).
    #[serde(default)]
    retained_from: u64,
    /// PX-152: the sandbox refused something the process attempted.
    #[serde(default)]
    sandbox_denied: Option<DeniedMeta>,
}

/// The persisted form of [`modbit_protocol::v1::SandboxDenied`].
#[derive(Clone, Debug, Serialize, Deserialize)]
struct DeniedMeta {
    exit_code: i32,
    operation: String,
    excerpt: String,
}

impl DeniedMeta {
    fn of(d: &modbit_protocol::v1::SandboxDenied) -> Self {
        Self {
            exit_code: d.exit_code,
            operation: d.operation.clone(),
            excerpt: d.excerpt.clone(),
        }
    }

    fn wire(&self) -> modbit_protocol::v1::SandboxDenied {
        modbit_protocol::v1::SandboxDenied {
            code: review_sandbox::DENIED_CODE.to_owned(),
            exit_code: self.exit_code,
            operation: self.operation.clone(),
            excerpt: self.excerpt.clone(),
        }
    }
}

/// Whether an environment variable is one that carries a credential (M7.7,
/// docs/22 "Prompt-injection isolation", docs/23): a child process never
/// inherits it, whatever a command asks — the broker holds no secret a
/// shell could print. Names are matched by their shape, so a new provider's
/// key is covered before anyone lists it.
fn secret_bearing(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    n.ends_with("_API_KEY")
        || n.ends_with("_TOKEN")
        || n.ends_with("_SECRET")
        || n.ends_with("_SECRET_KEY")
        || n.ends_with("_ACCESS_KEY")
        || n.ends_with("_PRIVATE_KEY")
        || n.contains("PASSWORD")
        || n.contains("PASSPHRASE")
        || n == "OPENAI_API_KEY"
        || n == "ANTHROPIC_API_KEY"
        || n == "MODBIT_GITHUB_TOKEN"
        || n == "GITHUB_TOKEN"
        || n == "GH_TOKEN"
}

/// What is set (`Some`) or removed (`None`) in a command's environment, in
/// order, on top of this broker's own when the request inherits it and of
/// nothing otherwise.
fn child_env(req: &ExecRequest) -> Vec<(OsString, Option<OsString>)> {
    let mut env = Vec::new();
    // Also when it is inherited, where it says nothing new: Windows' `Command`
    // searches its own directory and the system's before a `PATH` that was not
    // set on it, and the ConPTY one takes the registry's `PATH` instead.
    if let Some(p) = std::env::var_os("PATH") {
        env.push(("PATH".into(), Some(p)));
    }
    if req.inherit_env {
        // Inherited or not, no credential of this process reaches a child.
        for (k, _) in std::env::vars_os() {
            if secret_bearing(&k.to_string_lossy()) {
                env.push((k, None));
            }
        }
    } else {
        #[cfg(windows)]
        for k in ["SYSTEMROOT", "SystemRoot", "COMSPEC", "TEMP", "TMP"] {
            if let Some(v) = std::env::var_os(k) {
                env.push((k.into(), Some(v)));
            }
        }
    }
    for (k, v) in req.env.iter().filter(|(k, _)| !secret_bearing(k)) {
        env.push((k.into(), Some(v.into())));
    }
    env
}

/// What to start for a command's first word: elsewhere the name, which the
/// system looks up in the command's `PATH`; on Windows the path the policy
/// resolved it to, because there `Command` completes a name only with `.exe`
/// and takes a relative path against this broker's directory.
fn program_for(program: &str, cwd: &Path, env: &[(OsString, Option<OsString>)]) -> String {
    if cfg!(windows) {
        resolved_program(program, cwd, env)
    } else {
        program.to_owned()
    }
}

/// The file the policy says `program` is, in the command's own `PATH` and
/// directory. A bare name that is not there stays a name: the system may know
/// it, and no rule covers it (`PROGRAM_NOT_FOUND`).
fn resolved_program(program: &str, cwd: &Path, env: &[(OsString, Option<OsString>)]) -> String {
    let path = env
        .iter()
        .rev()
        .find(|(k, _)| k == "PATH" || cfg!(windows) && k.eq_ignore_ascii_case("PATH"))
        .and_then(|(_, v)| v.as_ref())
        .map(|v| v.to_string_lossy().into_owned())
        .unwrap_or_default();
    modbit_policy::runmode::resolve_program(program, &cwd.to_string_lossy(), &path).unwrap_or_else(
        || {
            if program.contains(['/', '\\']) {
                cwd.join(program).to_string_lossy().into_owned()
            } else {
                program.to_owned()
            }
        },
    )
}

/// Why a terminal on Windows does not start `program`, the path
/// [`program_for`] gave, with `args`.
///
/// The system runs a batch file with `cmd.exe /c` and the command line as it
/// is, so an argument `a&b` would start `b`. A piped command is escaped by the
/// standard library; portable-pty only quotes, and takes no line of ours.
#[cfg_attr(not(windows), allow(dead_code))]
fn terminal_refusal(program: &str, args: &[String]) -> Option<String> {
    let path = Path::new(program);
    // portable-pty would search on, with another extension in place of the
    // name's own.
    if !(path.is_absolute() && path.is_file()) {
        return Some(format!("program `{program}` was not found"));
    }
    // Windows drops dots and spaces at the end of a file's name.
    let name = program.trim_end_matches(['.', ' ']).to_ascii_lowercase();
    if !(name.ends_with(".cmd") || name.ends_with(".bat")) {
        return None;
    }
    // Quotes do not help: `%` is read inside them, and the batch file puts
    // its arguments on lines of its own.
    let active = |c: char| "&|<>^%!\"\r\n".contains(c);
    // `C:\Program Files (x86)` is an ordinary place; an unquoted path ends at
    // `,`, `;` or `=`.
    let in_program = program.contains(active)
        || !program.contains([' ', '\t']) && program.contains([',', ';', '=']);
    let bad = if in_program {
        program
    } else {
        args.iter()
            .find(|a| a.contains(|c| active(c) || "()".contains(c)))?
    };
    Some(format!(
        "BATCH_ARGUMENT_REFUSED: `{program}` is a batch file, and in a terminal cmd.exe would act \
         on a character of {bad:?}; nothing was started. Run it without a terminal"
    ))
}

/// The value of a secret-bearing variable this broker's own environment
/// holds: a command whose requested environment carries such a value is
/// refused before it runs (the model never legitimately knows one).
fn leaks_own_secret(env: &std::collections::HashMap<String, String>) -> Option<String> {
    let own: Vec<(String, String)> = std::env::vars()
        .filter(|(k, v)| secret_bearing(k) && v.len() >= 8)
        .collect();
    for (k, v) in env {
        if let Some((name, _)) = own.iter().find(|(_, secret)| v.contains(secret.as_str())) {
            return Some(format!("{k} carries the value of {name}"));
        }
    }
    None
}

fn nonzero(v: u32, default: u32) -> u32 {
    if v == 0 { default } else { v }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl Session {
    /// Persist the metadata (written whole, then renamed into place).
    async fn write_meta(&self) {
        let exited = self.exited.lock().await.clone().map(|e| ExitMeta {
            exit_code: e.exit_code,
            signal: e.signal,
            duration_ms: e.duration_ms,
            output_ref: e.output_ref,
            total_bytes: e.total_bytes,
            timed_out: e.timed_out,
            cancelled: e.cancelled,
            lost: self.lost.load(Ordering::SeqCst),
            retained_from: e.retained_from,
            sandbox_denied: e.sandbox_denied.as_ref().map(DeniedMeta::of),
        });
        let meta = SessionMeta {
            id: self.id.clone(),
            request_id: self.request_id.clone(),
            argv: self.argv.clone(),
            cwd: self.cwd.clone(),
            owner: self.owner.clone(),
            started_at_ms: self.started_at_ms,
            exited,
            generation: self.generation.load(Ordering::SeqCst),
            pty: self.pty.load(Ordering::SeqCst),
            rows: self.rows.load(Ordering::SeqCst),
            cols: self.cols.load(Ordering::SeqCst),
            process: self.process.lock().expect("process").clone(),
        };
        let tmp = self.meta_path.with_extension("json.tmp");
        if let Ok(bytes) = serde_json::to_vec(&meta)
            && std::fs::write(&tmp, bytes).is_ok()
        {
            let _ = std::fs::rename(&tmp, &self.meta_path);
        }
    }

    /// Record the process just started, durably.
    async fn started(&self, pid: u32) {
        self.pid.store(pid, Ordering::SeqCst);
        *self.process.lock().expect("process") = ProcessIdentity::of(pid);
        self.write_meta().await;
    }

    fn status(&self) -> &'static str {
        if self.running.load(Ordering::SeqCst) {
            "RUNNING"
        } else if self.lost.load(Ordering::SeqCst) {
            "LOST"
        } else {
            "EXITED"
        }
    }

    /// Append one record; returns the new data high-water mark.
    fn append(&self, tag: u8, data: &[u8]) -> u64 {
        let mut log = self.log.lock().expect("log");
        match log.append(tag, data) {
            Ok(new) => {
                self.data_bytes.store(new, Ordering::SeqCst);
                self.written.send_replace(new);
                new
            }
            Err(e) => {
                eprintln!("modbit-execd: session {}: output not stored: {e}", self.id);
                log.written()
            }
        }
    }

    /// The next piece of output at `cursor` (at most `CHUNK` bytes) or why
    /// there is none. With `coalesce` it runs on through consecutive records
    /// of one stream, so a log of many tiny PTY reads replays in full-size
    /// frames (a windowed attachment, PX-099); without it, it ends with the
    /// record, the boundaries the output was written in (QUAL-EV-0271). The segment table is read under
    /// the writer's lock; the bytes are read outside it, through the index,
    /// so a reader never re-reads the log and never blocks the writer.
    fn read_chunk(&self, cursor: u64, high: u64, coalesce: bool) -> std::io::Result<ReadOutcome> {
        let mut last = None;
        for _ in 0..4 {
            let (segments, _) = self.log.lock().expect("log").snapshot();
            let read = if coalesce {
                seglog::read_run(&self.log_dir, &self.id, &segments, high, cursor, CHUNK)
            } else {
                seglog::read_at(&self.log_dir, &self.id, &segments, high, cursor, CHUNK)
            };
            match read {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => last = Some(e),
                other => return other,
            }
        }
        Err(last.expect("loop ran"))
    }

    fn oldest_cursor(&self) -> u64 {
        self.log.lock().expect("log").oldest()
    }

    /// The session as the registry lists it.
    async fn info(&self) -> SessionInfo {
        let exited = self.exited.lock().await.clone();
        let holder = self
            .lease
            .lock()
            .expect("lease")
            .as_ref()
            .map(|l| l.holder.clone())
            .unwrap_or_default();
        SessionInfo {
            session_id: self.id.clone(),
            request_id: self.request_id.clone(),
            argv: self.argv.clone(),
            running: self.running.load(Ordering::SeqCst),
            bytes_so_far: self.data_bytes.load(Ordering::SeqCst),
            exit_code: exited.as_ref().and_then(|e| e.exit_code),
            status: self.status().into(),
            replay_generation: self.generation.load(Ordering::SeqCst),
            started_at_ms: self.started_at_ms,
            cwd: self.cwd.clone(),
            owner: self.owner.clone(),
            oldest_cursor: self.oldest_cursor(),
            pty: self.pty.load(Ordering::SeqCst),
            pty_rows: self.rows.load(Ordering::SeqCst),
            pty_cols: self.cols.load(Ordering::SeqCst),
            input_lease_holder: holder,
            duration_ms: exited.as_ref().map_or(0, |e| e.duration_ms),
            cancelled: exited.as_ref().is_some_and(|e| e.cancelled),
            timed_out: exited.as_ref().is_some_and(|e| e.timed_out),
            output_ref: exited
                .as_ref()
                .map(|e| e.output_ref.clone())
                .unwrap_or_default(),
            replay_window_bytes: self.replay_window_bytes,
            lost: self.lost.load(Ordering::SeqCst),
        }
    }

    /// Drop the input lease (the session ended, or its holder left).
    fn clear_lease(&self, only_conn: Option<u64>) {
        let mut lease = self.lease.lock().expect("lease");
        if only_conn.is_none_or(|c| lease.as_ref().is_some_and(|l| l.conn == c)) {
            *lease = None;
        }
    }

    /// Whether `requester` may act on this session: the host (empty) always,
    /// a task only on a session it owns.
    fn permits(&self, requester: &str) -> bool {
        requester.is_empty() || requester == self.owner
    }
}

fn not_owned(session_id: &str, requester: &str) -> ExecFrame {
    err_frame(
        session_id,
        "SESSION_NOT_OWNED",
        format!("session {session_id} belongs to another owner than `{requester}`"),
    )
}

/// The bounds a broker keeps (docs/21 "sliding replay window"). Disk per
/// session is at most `replay_window_bytes + segment_bytes`; finished
/// sessions are dropped by count and by age.
#[derive(Clone, Debug)]
pub struct Limits {
    /// Output kept replayable per session.
    pub replay_window_bytes: u64,
    /// Rotation size of the on-disk log.
    pub segment_bytes: u64,
    /// Finished sessions kept (oldest dropped first).
    pub retain_sessions: usize,
    /// Finished sessions older than this are dropped (`None` = never).
    pub retain_age: Option<Duration>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            replay_window_bytes: 64 * 1024 * 1024,
            segment_bytes: 4 * 1024 * 1024,
            retain_sessions: 256,
            retain_age: Some(Duration::from_secs(7 * 24 * 3600)),
        }
    }
}

/// Everything `run` needs.
pub struct Config {
    pub data_dir: PathBuf,
    pub orphan_grace: Option<Duration>,
    /// Notified when the Core this broker is tethered to is gone.
    pub tether_lost: Arc<tokio::sync::Notify>,
    /// The content-addressed object store `output_ref`s are sealed into
    /// (the Core's own store when the Core starts the broker).
    pub object_dir: PathBuf,
    pub limits: Limits,
}

struct Broker {
    data_dir: PathBuf,
    object_dir: PathBuf,
    limits: Limits,
    boot_secret: Vec<u8>,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    by_request: Mutex<HashMap<String, String>>,
    /// Held while a request is looked up, started and registered: two
    /// requests with one id start one process.
    starting: Mutex<()>,
    /// Authenticated connections right now (the orphan grace starts at 0).
    clients: AtomicUsize,
}

/// Decrements the client count when a connection ends.
struct ClientGuard(Arc<Broker>);

impl Drop for ClientGuard {
    fn drop(&mut self) {
        self.0.clients.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Rebuild the sessions a previous broker left on disk (M4.5, docs/54 fault
/// 12): every session with a log and metadata comes back — replayable from
/// its durable log by cursor; one that was still running when the previous
/// broker died is LOST (its exit unknown). Its process may have outlived that
/// broker; with no broker to read its output or cancel it, it is ended here,
/// when this is the `only` broker on the directory.
fn load_sessions(
    data_dir: &Path,
    object_dir: &Path,
    limits: &Limits,
    only: bool,
) -> Vec<Arc<Session>> {
    let dir = data_dir.join("sessions");
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return out;
    };
    for e in entries.flatten() {
        let path = e.path();
        if path.extension().and_then(|x| x.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_slice::<SessionMeta>(&bytes) else {
            continue;
        };
        let log = match SegLog::open(
            &dir,
            &meta.id,
            limits.replay_window_bytes,
            limits.segment_bytes,
        ) {
            Ok(Some(l)) => l,
            _ => continue,
        };
        let size = log.written();
        let (written, _) = watch::channel(size);
        let lost = meta.exited.is_none();
        let exited = match &meta.exited {
            Some(x) => ProcessExited {
                session_id: meta.id.clone(),
                exit_code: x.exit_code,
                signal: x.signal,
                duration_ms: x.duration_ms,
                output_ref: x.output_ref.clone(),
                total_bytes: x.total_bytes,
                timed_out: x.timed_out,
                cancelled: x.cancelled,
                retained_from: x.retained_from,
                sandbox_denied: x.sandbox_denied.as_ref().map(DeniedMeta::wire),
            },
            None => {
                #[cfg(unix)]
                if only
                    && let Some(p) = &meta.process
                    && p.is_running()
                {
                    eprintln!(
                        "modbit-execd: session {}: ending process {} a previous broker left running",
                        meta.id, p.pid
                    );
                    kill_group(p.pid);
                }
                #[cfg(not(unix))]
                let _ = only;
                // The process is gone with the previous broker: seal what the
                // log holds so the OutputRef and the replay still work.
                let (segments, _) = log.snapshot();
                let sealed = seglog::seal(&dir, &meta.id, &segments, object_dir);
                if let Err(e) = &sealed {
                    eprintln!(
                        "modbit-execd: session {}: sealing its output failed: {e}",
                        meta.id
                    );
                }
                let sealed = sealed.ok();
                ProcessExited {
                    session_id: meta.id.clone(),
                    exit_code: None,
                    signal: None,
                    duration_ms: 0,
                    output_ref: sealed.as_ref().map(|s| s.hash.clone()).unwrap_or_default(),
                    total_bytes: size,
                    timed_out: false,
                    cancelled: false,
                    retained_from: sealed.map_or(0, |s| s.retained_from),
                    sandbox_denied: None,
                }
            }
        };
        let session = Arc::new(Session {
            id: meta.id.clone(),
            request_id: meta.request_id.clone(),
            argv: meta.argv.clone(),
            cwd: meta.cwd.clone(),
            owner: meta.owner.clone(),
            written,
            running: AtomicBool::new(false),
            exited: Mutex::new(Some(exited)),
            stdin: Mutex::new(Stdin::Closed),
            killer: Mutex::new(None),
            job: tokio::sync::Mutex::new(None),
            cancelled: AtomicBool::new(meta.exited.as_ref().is_some_and(|x| x.cancelled)),
            data_bytes: AtomicU64::new(size),
            log: std::sync::Mutex::new(log),
            log_dir: dir.clone(),
            meta_path: path,
            started_at_ms: meta.started_at_ms,
            generation: AtomicU64::new(meta.generation),
            lost: AtomicBool::new(lost || meta.exited.as_ref().is_some_and(|x| x.lost)),
            confined: false,
            pty_master: std::sync::Mutex::new(None),
            pty: AtomicBool::new(meta.pty),
            rows: AtomicU32::new(meta.rows),
            cols: AtomicU32::new(meta.cols),
            lease: std::sync::Mutex::new(None),
            replay_window_bytes: limits.replay_window_bytes,
            pid: AtomicU32::new(0),
            process: std::sync::Mutex::new(None),
        });
        out.push(session);
    }
    out
}

/// The owner-only file a restarted Core reads to reattach to a broker that
/// survived it (docs/33: durable terminal resources are detached, not
/// killed).
pub fn ready_file(data_dir: &Path) -> PathBuf {
    data_dir.join("execd.ready")
}

fn write_owner_only(path: &Path, content: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("ready.tmp");
    std::fs::write(&tmp, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, path)
}

/// Hold the data directory for this broker's life; `false` when another live
/// broker holds it (or the file system cannot say).
fn hold_data_dir(data_dir: &Path) -> bool {
    let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(data_dir.join("execd.lock"))
    else {
        return false;
    };
    let held = file.try_lock().is_ok();
    // Dropping the handle would release the lock.
    std::mem::forget(file);
    held
}

/// Ctrl-C, or the termination signal.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Run until the listener fails, a shutdown signal, the tethered Core is gone, or — with an orphan grace — until
/// no Core has been connected for that long (docs/54 fault 11: a process
/// outlives a client disconnect, but not forever without an owner).
pub async fn run(config: Config) -> Result<()> {
    let Config {
        data_dir,
        orphan_grace,
        tether_lost,
        object_dir,
        mut limits,
    } = config;
    limits.replay_window_bytes = limits.replay_window_bytes.max(limits.segment_bytes);
    std::fs::create_dir_all(data_dir.join("sessions"))?;
    std::fs::create_dir_all(&object_dir)?;
    let boot_secret: Vec<u8> = (0..32).map(|_| rand::random::<u8>()).collect();
    let nonce = encode_hex(&(0..6).map(|_| rand::random::<u8>()).collect::<Vec<_>>());
    let endpoint =
        Endpoint::for_dir(&data_dir.join("execd"), &nonce).context("choosing endpoint")?;
    let mut sessions = HashMap::new();
    let mut by_request = HashMap::new();
    let only = hold_data_dir(&data_dir);
    for s in load_sessions(&data_dir, &object_dir, &limits, only) {
        by_request.insert(s.request_id.clone(), s.id.clone());
        sessions.insert(s.id.clone(), s);
    }
    let recovered = sessions.len();
    let broker = Arc::new(Broker {
        data_dir: data_dir.clone(),
        object_dir,
        limits,
        boot_secret: boot_secret.clone(),
        sessions: Mutex::new(sessions),
        by_request: Mutex::new(by_request),
        starting: Mutex::new(()),
        clients: AtomicUsize::new(0),
    });
    for s in broker.sessions.lock().await.values() {
        s.write_meta().await;
    }
    broker.prune_finished().await;
    let listener = Listener::bind(&endpoint)
        .await
        .context("binding endpoint")?;
    let ready = ReadyLine {
        endpoint: endpoint.clone(),
        boot_secret_hex: encode_hex(&boot_secret),
        protocol: (
            modbit_protocol::PROTOCOL_VERSION.major,
            modbit_protocol::PROTOCOL_VERSION.minor,
        ),
    }
    .render();
    write_owner_only(&ready_file(&data_dir), &ready).context("writing execd.ready")?;
    println!("{ready}");
    std::io::stdout().flush().ok();
    if recovered > 0 {
        eprintln!("modbit-execd: recovered {recovered} durable session(s) from disk");
    }
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    let grace = async {
        let Some(grace) = orphan_grace else {
            std::future::pending::<()>().await;
            return;
        };
        let mut idle_since: Option<Instant> = None;
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            if broker.clients.load(Ordering::SeqCst) > 0 {
                idle_since = None;
                continue;
            }
            let since = *idle_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= grace {
                return;
            }
        }
    };
    tokio::pin!(grace);
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let stream = accepted.context("accept")?;
                let b = Arc::clone(&broker);
                tokio::spawn(async move {
                    if let Err(e) = serve(b, stream).await {
                        eprintln!("modbit-execd: connection ended: {e}");
                    }
                });
            }
            () = &mut shutdown => break,
            () = tether_lost.notified() => break,
            () = &mut grace => {
                eprintln!("modbit-execd: no Core connected for the orphan grace; stopping");
                break;
            }
        }
    }
    // Nobody to report to: running processes are stopped and recorded as
    // cancelled, so a later broker serves their logs as exited, not lost.
    let running: Vec<Arc<Session>> = broker
        .sessions
        .lock()
        .await
        .values()
        .filter(|s| s.running.load(Ordering::SeqCst))
        .cloned()
        .collect();
    for s in &running {
        s.cancelled.store(true, Ordering::SeqCst);
        kill(s).await;
    }
    for s in &running {
        let deadline = Instant::now() + Duration::from_secs(3);
        while s.running.load(Ordering::SeqCst) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    let _ = std::fs::remove_file(ready_file(&data_dir));
    listener.cleanup();
    Ok(())
}

enum Listener {
    #[cfg(unix)]
    Unix(tokio::net::UnixListener, PathBuf),
    #[cfg(windows)]
    Pipe {
        name: String,
        next: std::sync::Mutex<Option<tokio::net::windows::named_pipe::NamedPipeServer>>,
    },
}

/// SECURITY_ATTRIBUTES granting the pipe to its owner, SYSTEM and
/// Administrators only (SDDL `D:P(A;;GRGW;;;OW)(A;;GRGW;;;SY)(A;;GRGW;;;BA)`),
/// the Windows analogue of the Unix socket's `0o600` (WIN-04). Built once and
/// leaked for the process's life: every pipe instance — the first one and
/// each replacement `accept` creates — carries the same descriptor.
#[cfg(windows)]
fn owner_only_pipe_attributes() -> *mut SECURITY_ATTRIBUTES {
    static ATTRS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let attrs = *ATTRS.get_or_init(|| {
        // The API reads a NUL-terminated wide string: the terminator is part
        // of the buffer, never assumed to follow it in memory.
        let sddl: Vec<u16> = "D:P(A;;GRGW;;;OW)(A;;GRGW;;;SY)(A;;GRGW;;;BA)"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut sd: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY exception (workspace `unsafe_code = "deny"`, as for job.rs):
        // one string-to-descriptor conversion of a NUL-terminated constant.
        #[allow(unsafe_code)]
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                1,
                &mut sd,
                std::ptr::null_mut(),
            )
        };
        assert!(
            ok != 0,
            "SDDL pipe descriptor: {}",
            std::io::Error::last_os_error()
        );
        Box::into_raw(Box::new(SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        })) as usize
    });
    attrs as *mut SECURITY_ATTRIBUTES
}

impl Listener {
    async fn bind(endpoint: &Endpoint) -> Result<Self> {
        #[cfg(unix)]
        {
            let path = endpoint.path();
            let _ = std::fs::remove_file(&path);
            let l = tokio::net::UnixListener::bind(&path)?;
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            Ok(Listener::Unix(l, path))
        }
        #[cfg(windows)]
        {
            // An explicit, owner-only descriptor (WIN-04): write goes to
            // the owner (OW: whatever account ends up owning the object),
            // SYSTEM and Administrators — and nobody else. Without this the
            // default token-derived DACL can grant broader groups.
            // SAFETY: the attributes pointer is a leaked, valid
            // SECURITY_ATTRIBUTES that outlives the server.
            #[allow(unsafe_code)]
            let first = unsafe {
                tokio::net::windows::named_pipe::ServerOptions::new()
                    .first_pipe_instance(true)
                    .create_with_security_attributes_raw(
                        &endpoint.0,
                        owner_only_pipe_attributes().cast(),
                    )
            }?;
            Ok(Listener::Pipe {
                name: endpoint.0.clone(),
                next: std::sync::Mutex::new(Some(first)),
            })
        }
    }

    async fn accept(&self) -> Result<BoxedStream> {
        #[cfg(unix)]
        {
            let Listener::Unix(l, _) = self;
            let (s, _) = l.accept().await?;
            Ok(Box::new(s))
        }
        #[cfg(windows)]
        {
            let Listener::Pipe { name, next } = self;
            let server = next.lock().unwrap().take().expect("pipe instance");
            server.connect().await?;
            // Every instance carries the owner-only descriptor, not only the
            // first (WIN-04).
            // SAFETY: the attributes pointer is the leaked, process-lifetime
            // SECURITY_ATTRIBUTES built by `owner_only_pipe_attributes`.
            #[allow(unsafe_code)]
            let replacement = unsafe {
                tokio::net::windows::named_pipe::ServerOptions::new()
                    .create_with_security_attributes_raw(name, owner_only_pipe_attributes().cast())
            }?;
            *next.lock().unwrap() = Some(replacement);
            Ok(Box::new(server))
        }
    }

    fn cleanup(&self) {
        #[cfg(unix)]
        {
            let Listener::Unix(_, path) = self;
            let _ = std::fs::remove_file(path);
        }
    }
}

fn err_frame(request_id: &str, code: &str, message: impl Into<String>) -> ExecFrame {
    ExecFrame {
        body: Some(Body::Error(ExecError {
            request_id: request_id.into(),
            code: code.into(),
            message: message.into(),
        })),
    }
}

async fn serve(broker: Arc<Broker>, mut stream: BoxedStream) -> Result<()> {
    // Handshake: boot secret, constant-time compare.
    let first = match read_message::<_, ExecFrame>(&mut stream).await {
        Ok(Some(f)) => f,
        Ok(None) => return Ok(()),
        Err(e) => {
            let _ = write_message(
                &mut stream,
                &err_frame("", "MALFORMED_FRAME", e.to_string()),
            )
            .await;
            return Ok(());
        }
    };
    let Some(Body::ClientHello(hello)) = first.body else {
        let _ = write_message(
            &mut stream,
            &err_frame("", "HANDSHAKE_REQUIRED", "first frame must be ClientHello"),
        )
        .await;
        return Ok(());
    };
    let presented = hello
        .auth
        .as_ref()
        .map(|a| a.boot_secret.as_slice())
        .unwrap_or(&[]);
    if presented.len() != broker.boot_secret.len()
        || !bool::from(presented.ct_eq(&broker.boot_secret))
    {
        let _ = write_message(
            &mut stream,
            &err_frame("", "UNAUTHENTICATED", "boot secret rejected"),
        )
        .await;
        return Ok(());
    }
    let ours = modbit_protocol::PROTOCOL_VERSION;
    let compatible = hello
        .hello
        .as_ref()
        .and_then(|h| h.protocol_version)
        .is_some_and(|v| v.major == ours.major);
    write_message(
        &mut stream,
        &ExecFrame {
            body: Some(Body::HelloAck(HelloAck {
                protocol_version: Some(ours),
                compatible,
                upgrade_required: !compatible,
                reason: if compatible {
                    String::new()
                } else {
                    "protocol major mismatch".into()
                },
                supported_command_types: vec![],
                // The broker's client is the Core; it negotiates no
                // ProtocolCapabilitySet (REQ-EV-0043 is the surface's).
                client_capabilities: vec![],
            })),
        },
    )
    .await?;
    if !compatible {
        return Ok(());
    }
    broker.clients.fetch_add(1, Ordering::SeqCst);
    let _guard = ClientGuard(Arc::clone(&broker));

    // One bounded outbound queue per connection; forwarders push, one task writes.
    let (tx, mut rx) = mpsc::channel::<ExecFrame>(256);
    let (mut reader, mut writer) = tokio::io::split(stream);
    let writer_task = tokio::spawn(async move {
        while let Some(f) = rx.recv().await {
            if write_message(&mut writer, &f).await.is_err() {
                break;
            }
        }
    });
    // PX-099: this connection's number (the input lease is held by a
    // connection), the acknowledgement channel of each windowed attachment it
    // made, and the sessions whose lease it holds (released when it ends).
    let conn_id = CONNECTIONS.fetch_add(1, Ordering::SeqCst);
    let mut acks: HashMap<String, (Arc<Session>, watch::Sender<u64>)> = HashMap::new();
    let mut leased: Vec<Arc<Session>> = Vec::new();
    loop {
        let frame = match read_message::<_, ExecFrame>(&mut reader).await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(FrameError::Io(_)) => break,
            Err(e) => {
                let _ = tx
                    .send(err_frame("", "MALFORMED_FRAME", e.to_string()))
                    .await;
                break;
            }
        };
        match frame.body {
            Some(Body::Exec(req)) => {
                let rid = req.request_id.clone();
                match broker.start(req).await {
                    Ok((session, replayed)) => {
                        let _ = tx
                            .send(ExecFrame {
                                body: Some(Body::Started(ExecStarted {
                                    request_id: rid,
                                    session_id: session.id.clone(),
                                    process_id: 0,
                                    replayed,
                                })),
                            })
                            .await;
                        let g = session.generation.load(Ordering::SeqCst);
                        spawn_forwarder(Arc::clone(&session), 0, tx.clone(), g, None);
                    }
                    Err(e) => {
                        let text = e.to_string();
                        let code = [
                            "SANDBOX_UNAVAILABLE",
                            "SESSION_NOT_OWNED",
                            "BATCH_ARGUMENT_REFUSED",
                        ]
                        .into_iter()
                        .find(|c| text.starts_with(c))
                        .unwrap_or("EXEC_FAILED");
                        let _ = tx.send(err_frame(&rid, code, text)).await;
                    }
                }
            }
            Some(Body::Attach(Attach {
                session_id,
                after_cursor,
                generation,
                requester,
                window_bytes,
                stall_ms,
                strict_cursor,
            })) => {
                match broker.sessions.lock().await.get(&session_id).cloned() {
                    Some(s) if !s.permits(&requester) => {
                        let _ = tx.send(not_owned(&session_id, &requester)).await;
                    }
                    Some(s) => {
                        // Terminal replay generation (docs/13): an older reader is
                        // refused; a newer one takes over and older attachments end.
                        let current = s.generation.load(Ordering::SeqCst);
                        let head = s.data_bytes.load(Ordering::SeqCst);
                        if generation != 0 && generation < current {
                            let _ = tx
                            .send(err_frame(
                                &session_id,
                                "STALE_GENERATION",
                                format!("attach generation {generation} is older than the session's {current}"),
                            ))
                            .await;
                        } else if strict_cursor && after_cursor > head {
                            // A cursor past the head names output that does not
                            // exist yet: the client's cursor is wrong, and waiting
                            // for it would hide that (PX-043).
                            let _ = tx
                            .send(err_frame(
                                &session_id,
                                "CURSOR_BEYOND_HEAD",
                                format!("cursor {after_cursor} is beyond the output head; head={head}"),
                            ))
                            .await;
                        } else {
                            if generation > current {
                                s.generation.store(generation, Ordering::SeqCst);
                                s.write_meta().await;
                                // Wake older forwarders so they notice and end.
                                s.written.send_modify(|_| {});
                            }
                            let mine = s.generation.load(Ordering::SeqCst);
                            let flow = if window_bytes > 0 {
                                let (ack_tx, ack_rx) = watch::channel(after_cursor);
                                // A second attach to the same session on this
                                // connection replaces the first's channel; its
                                // forwarder ends when the sender is dropped.
                                acks.insert(session_id.clone(), (Arc::clone(&s), ack_tx));
                                Some(Flow {
                                    window: window_bytes,
                                    stall: Duration::from_millis(if stall_ms == 0 {
                                        DEFAULT_STALL_MS
                                    } else {
                                        stall_ms
                                    }),
                                    acked: ack_rx,
                                })
                            } else {
                                None
                            };
                            spawn_forwarder(s, after_cursor, tx.clone(), mine, flow);
                        }
                    }
                    None => {
                        let _ = tx.send(err_frame("", "UNKNOWN_SESSION", session_id)).await;
                    }
                }
            }
            Some(Body::Ack(TerminalAck { session_id, cursor })) => {
                // The client consumed output up to `cursor`: the window
                // opens by that much. An acknowledgement beyond what exists
                // is clamped to the head, so a client cannot widen its own
                // window past the bytes there are.
                if let Some((s, ack_tx)) = acks.get(&session_id) {
                    let cursor = cursor.min(s.data_bytes.load(Ordering::SeqCst));
                    ack_tx.send_if_modified(|c| {
                        if cursor > *c {
                            *c = cursor;
                            true
                        } else {
                            false
                        }
                    });
                }
            }
            Some(Body::Stdin(WriteStdin {
                session_id,
                data,
                requester,
                want_ack,
                as_user,
            })) => {
                let found = broker.sessions.lock().await.get(&session_id).cloned();
                let Some(s) = found else {
                    let _ = tx.send(err_frame("", "UNKNOWN_SESSION", session_id)).await;
                    continue;
                };
                if !s.permits(&requester) {
                    let _ = tx.send(not_owned(&s.id, &requester)).await;
                    continue;
                }
                if data.len() > MAX_STDIN_BYTES {
                    let _ = tx
                        .send(err_frame(
                            &session_id,
                            "INPUT_TOO_LARGE",
                            format!(
                                "{} bytes exceed the {MAX_STDIN_BYTES}-byte bound of one write; nothing was written",
                                data.len()
                            ),
                        ))
                        .await;
                    continue;
                }
                // The owner lease (PX-099): a person's keystrokes only from
                // the connection that holds it; the agent's never while it
                // is held.
                let holder = s
                    .lease
                    .lock()
                    .expect("lease")
                    .as_ref()
                    .map(|l| (l.conn, l.holder.clone()));
                if as_user {
                    if !requester.is_empty() || holder.as_ref().is_none_or(|(c, _)| *c != conn_id) {
                        let _ = tx
                            .send(err_frame(
                                &session_id,
                                "LEASE_REQUIRED",
                                "user input is accepted only from the connection that holds the terminal's input lease",
                            ))
                            .await;
                        continue;
                    }
                } else if let Some((_, who)) = holder {
                    let _ = tx
                        .send(err_frame(
                            &session_id,
                            "INPUT_LEASED",
                            format!(
                                "the terminal's input lease is held by {who}; nothing was written"
                            ),
                        ))
                        .await;
                    continue;
                }
                if !s.running.load(Ordering::SeqCst) {
                    let _ = tx
                        .send(err_frame(
                            &session_id,
                            "SESSION_FINISHED",
                            "the session's process has ended; nothing was written",
                        ))
                        .await;
                    continue;
                }
                let mut guard = s.stdin.lock().await;
                // PX-099: the reply is read from here, so the cursor is where the
                // input lands, taken before the write. Read after it, a quick
                // program's echo and answer can already be counted and the
                // reader would wait past them for output that never comes.
                let landed_at = s.data_bytes.load(Ordering::SeqCst);
                let result = match &mut *guard {
                    Stdin::Pipe(w) => {
                        use tokio::io::AsyncWriteExt;
                        w.write_all(&data)
                            .await
                            .and(w.flush().await)
                            .map_err(|e| e.to_string())
                    }
                    Stdin::Pty(w) => w
                        .write_all(&data)
                        .and_then(|()| w.flush())
                        .map_err(|e| e.to_string()),
                    Stdin::Closed => Err("stdin is closed".into()),
                };
                drop(guard);
                match result {
                    Err(e) => {
                        let _ = tx.send(err_frame(&session_id, "STDIN_FAILED", e)).await;
                    }
                    Ok(()) if want_ack => {
                        let _ = tx
                            .send(ExecFrame {
                                body: Some(Body::StdinWritten(StdinWritten {
                                    session_id: session_id.clone(),
                                    bytes: data.len() as u64,
                                    cursor: landed_at,
                                })),
                            })
                            .await;
                    }
                    Ok(()) => {}
                }
            }
            Some(Body::Resize(TerminalResize {
                session_id,
                rows,
                cols,
                requester,
            })) => {
                let found = broker.sessions.lock().await.get(&session_id).cloned();
                let Some(s) = found else {
                    let _ = tx.send(err_frame("", "UNKNOWN_SESSION", session_id)).await;
                    continue;
                };
                let reply = if !s.permits(&requester) {
                    not_owned(&s.id, &requester)
                } else if !(1..=MAX_PTY_ROWS).contains(&rows) || !(1..=MAX_PTY_COLS).contains(&cols)
                {
                    err_frame(
                        &session_id,
                        "BAD_SIZE",
                        format!(
                            "{rows}x{cols} is outside 1..={MAX_PTY_ROWS} rows by 1..={MAX_PTY_COLS} columns"
                        ),
                    )
                } else if !s.pty.load(Ordering::SeqCst) {
                    err_frame(
                        &session_id,
                        "NOT_A_PTY",
                        "the session runs on pipes, not a PTY",
                    )
                } else {
                    match s.resize(rows, cols) {
                        Ok(()) => ExecFrame {
                            body: Some(Body::Resized(TerminalResized {
                                session_id: session_id.clone(),
                                rows,
                                cols,
                            })),
                        },
                        Err(why) => err_frame(&session_id, "RESIZE_FAILED", why),
                    }
                };
                let _ = tx.send(reply).await;
            }
            Some(Body::AcquireLease(AcquireTerminalLease {
                session_id,
                requester,
                holder,
                steal,
            })) => {
                let found = broker.sessions.lock().await.get(&session_id).cloned();
                let Some(s) = found else {
                    let _ = tx.send(err_frame("", "UNKNOWN_SESSION", session_id)).await;
                    continue;
                };
                let reply = if !s.permits(&requester) {
                    not_owned(&s.id, &requester)
                } else if !requester.is_empty() {
                    // The lease is a person's; only the host speaks for one.
                    err_frame(
                        &session_id,
                        "LEASE_NOT_PERMITTED",
                        "a task cannot take the person's input lease",
                    )
                } else if !s.running.load(Ordering::SeqCst) {
                    err_frame(
                        &session_id,
                        "SESSION_FINISHED",
                        "the session's process has ended",
                    )
                } else {
                    let who = if holder.is_empty() {
                        format!("user:conn-{conn_id}")
                    } else {
                        holder
                    };
                    let mut lease = s.lease.lock().expect("lease");
                    match lease.as_ref() {
                        Some(l) if l.conn != conn_id && !steal => err_frame(
                            &session_id,
                            "LEASE_HELD",
                            format!("the terminal's input lease is held by {}", l.holder),
                        ),
                        held => {
                            if let Some(old) = held.filter(|l| l.conn != conn_id) {
                                // Taken from another person: tell them.
                                let _ = old.notify.try_send(ExecFrame {
                                    body: Some(Body::LeaseState(TerminalLeaseState {
                                        session_id: session_id.clone(),
                                        held: false,
                                        holder: who.clone(),
                                    })),
                                });
                            }
                            *lease = Some(InputLease {
                                conn: conn_id,
                                holder: who.clone(),
                                notify: tx.clone(),
                            });
                            drop(lease);
                            if !leased.iter().any(|l| l.id == s.id) {
                                leased.push(Arc::clone(&s));
                            }
                            ExecFrame {
                                body: Some(Body::LeaseState(TerminalLeaseState {
                                    session_id: session_id.clone(),
                                    held: true,
                                    holder: who,
                                })),
                            }
                        }
                    }
                };
                let _ = tx.send(reply).await;
            }
            Some(Body::ReleaseLease(ReleaseTerminalLease {
                session_id,
                requester,
            })) => {
                let found = broker.sessions.lock().await.get(&session_id).cloned();
                let Some(s) = found else {
                    let _ = tx.send(err_frame("", "UNKNOWN_SESSION", session_id)).await;
                    continue;
                };
                if !s.permits(&requester) {
                    let _ = tx.send(not_owned(&s.id, &requester)).await;
                    continue;
                }
                s.clear_lease(Some(conn_id));
                let holder = s
                    .lease
                    .lock()
                    .expect("lease")
                    .as_ref()
                    .map(|l| l.holder.clone())
                    .unwrap_or_default();
                let _ = tx
                    .send(ExecFrame {
                        body: Some(Body::LeaseState(TerminalLeaseState {
                            session_id,
                            held: false,
                            holder,
                        })),
                    })
                    .await;
            }
            Some(Body::Cancel(Cancel {
                session_id,
                requester,
            })) => {
                let found = broker.sessions.lock().await.get(&session_id).cloned();
                if let Some(s) = found.as_ref().filter(|s| !s.permits(&requester)) {
                    let _ = tx.send(not_owned(&s.id, &requester)).await;
                } else if let Some(s) = found {
                    s.cancelled.store(true, Ordering::SeqCst);
                    kill(&s).await;
                } else {
                    let _ = tx.send(err_frame("", "UNKNOWN_SESSION", session_id)).await;
                }
            }
            Some(Body::ProbeSandbox(_)) => {
                let kind = review_sandbox::available();
                let _ = tx
                    .send(ExecFrame {
                        body: Some(Body::SandboxProbed(modbit_protocol::v1::SandboxProbed {
                            available: kind.is_some(),
                            kind: kind.unwrap_or_default().to_owned(),
                            detail: match kind {
                                Some("seatbelt") => "macOS sandbox-exec: no network; writes only under the worktree (not its .git or .modbit) and the temp dirs; credential stores unreadable".into(),
                                Some("seccomp-net") => "Linux seccomp filter: no network; writes are the lease's to confine; credential stores are NOT confined on this host (no filesystem mechanism)".into(),
                                _ => "no review sandbox on this host (macOS sandbox-exec or Linux seccomp required)".into(),
                            },
                        })),
                    })
                    .await;
            }
            Some(Body::List(ListSessions { requester })) => {
                let sessions = broker.sessions.lock().await;
                let mut list: Vec<SessionInfo> = Vec::new();
                // A task sees the sessions it owns; the host sees them all.
                for s in sessions.values().filter(|s| s.permits(&requester)) {
                    list.push(s.info().await);
                }
                list.sort_by(|a, b| a.session_id.cmp(&b.session_id));
                let _ = tx
                    .send(ExecFrame {
                        body: Some(Body::Sessions(SessionList { sessions: list })),
                    })
                    .await;
            }
            // PX-132: the listening sockets of the process trees of the
            // running sessions the requester may see, and only theirs.
            Some(Body::ListServices(ListServices { requester })) => {
                let running: Vec<(String, u32)> = {
                    let sessions = broker.sessions.lock().await;
                    sessions
                        .values()
                        .filter(|s| s.permits(&requester) && s.running.load(Ordering::SeqCst))
                        .map(|s| (s.id.clone(), s.pid.load(Ordering::SeqCst)))
                        .filter(|(_, pid)| *pid != 0)
                        .collect()
                };
                let scan = tokio::task::spawn_blocking(move || scan_services(&running))
                    .await
                    .unwrap_or_else(|e| Err(format!("scan task: {e}")));
                let frame = match scan {
                    Ok((listeners, scanned)) => SessionListeners {
                        listeners,
                        scanned_at_ms: now_ms(),
                        scanned_sessions: scanned,
                        scan_error: String::new(),
                    },
                    Err(e) => SessionListeners {
                        listeners: vec![],
                        scanned_at_ms: now_ms(),
                        scanned_sessions: 0,
                        scan_error: e,
                    },
                };
                let _ = tx
                    .send(ExecFrame {
                        body: Some(Body::ServiceListeners(frame)),
                    })
                    .await;
            }
            other => {
                let _ = tx
                    .send(err_frame("", "UNEXPECTED_FRAME", format!("{other:?}")))
                    .await;
                break;
            }
        }
    }
    // The connection is gone: so is every lease it held. The processes it
    // watched keep running (docs/33: a lost transport never ends one).
    for s in &leased {
        s.clear_lease(Some(conn_id));
    }
    drop(acks);
    drop(tx);
    // What is already queued is flushed, briefly. The writer is not waited for
    // beyond that: the forwarder of a session that prints nothing holds its
    // queue open, and a connection that never ends would keep the orphan grace
    // from ever starting (a person's idle shell, PX-048).
    let writer = writer_task.abort_handle();
    if tokio::time::timeout(Duration::from_secs(1), writer_task)
        .await
        .is_err()
    {
        writer.abort();
    }
    Ok(())
}

/// The listening sockets of the process trees of `running` sessions
/// (`(session id, root pid)`). The trees come from one process-table
/// snapshot; the sockets asked for are those of the tree's pids only, so a
/// listener of any other process is never seen, let alone attributed.
fn scan_services(
    running: &[(String, u32)],
) -> std::result::Result<(Vec<SessionListener>, u32), String> {
    if running.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let table = crate::listeners::process_table()?;
    let command_of: HashMap<u32, &str> =
        table.iter().map(|p| (p.pid, p.command.as_str())).collect();
    let mut owner_of: HashMap<u32, &str> = HashMap::new();
    let mut all = std::collections::HashSet::new();
    for (id, root) in running {
        for pid in crate::listeners::tree(&table, *root) {
            // A process belongs to the first tree that claims it (trees do
            // not overlap unless a session's group was joined by another).
            if owner_of.insert(pid, id.as_str()).is_none() {
                all.insert(pid);
            }
        }
    }
    let found = crate::listeners::listeners(&all)?;
    let mut out: Vec<SessionListener> = found
        .into_iter()
        .filter_map(|l| {
            let session_id = (*owner_of.get(&l.pid)?).to_owned();
            let command = command_of.get(&l.pid).copied().unwrap_or_default();
            Some(SessionListener {
                session_id,
                pid: l.pid,
                port: u32::from(l.port),
                address: l.address,
                command: crate::listeners::bounded(command),
                process_name: command
                    .split_whitespace()
                    .next()
                    .and_then(|c| c.rsplit(['/', '\\']).next())
                    .unwrap_or_default()
                    .to_owned(),
            })
        })
        .collect();
    out.sort_by(|a, b| {
        (a.session_id.as_str(), a.port, a.pid).cmp(&(b.session_id.as_str(), b.port, b.pid))
    });
    out.dedup_by(|a, b| {
        a.session_id == b.session_id && a.port == b.port && a.pid == b.pid && a.address == b.address
    });
    let scanned = u32::try_from(running.len()).unwrap_or(u32::MAX);
    Ok((out, scanned))
}

/// End the whole tree a session's command started (REQ-EV-0221): its job
/// (Windows), then its process group (Unix) or a `taskkill /T` walk of the
/// descendants (Windows, for a session the job could not confine). The
/// direct child is killed separately by the caller.
async fn kill_tree(s: &Arc<Session>, pid: u32) {
    if let Some(j) = s.job.lock().await.take() {
        j.terminate();
    }
    #[cfg(unix)]
    kill_group(pid);
    #[cfg(windows)]
    if pid != 0 {
        let _ = tokio::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .output()
            .await;
    }
}

async fn kill(s: &Arc<Session>) {
    // The job ends the whole tree at once, pipes and all (WIN-04); the child
    // kill below is then belt-and-braces. Taking the slot keeps it idempotent.
    if let Some(j) = s.job.lock().await.take() {
        j.terminate();
    }
    let mut k = s.killer.lock().await;
    match k.take() {
        Some(Killer::Child(child)) => {
            if let Some(c) = child.lock().await.as_mut() {
                // Kill the whole tree, or a grandchild keeps the output
                // pipes open and the exit is never observed (REQ-EV-0221
                // cancel): Windows by job-less tree kill, Unix by the
                // process group the child was started in.
                #[cfg(windows)]
                if let Some(pid) = c.id() {
                    let _ = tokio::process::Command::new("taskkill")
                        .args(["/T", "/F", "/PID", &pid.to_string()])
                        .output()
                        .await;
                }
                #[cfg(unix)]
                if let Some(pid) = c.id() {
                    kill_group(pid);
                }
                let _ = c.start_kill();
            }
        }
        Some(Killer::Pty(child)) => {
            // The PTY child is behind a std Mutex: the pid is taken without
            // holding the guard across the await below.
            let pid = child
                .lock()
                .expect("pty child")
                .as_ref()
                .and_then(|c| c.process_id());
            // The PTY made the child a session leader (Unix: its group is
            // its pid); on Windows a session the job could not confine is
            // walked with taskkill.
            if let Some(pid) = pid {
                kill_tree(s, pid).await;
            }
            if let Some(c) = child.lock().expect("pty child").as_mut() {
                let _ = c.kill();
            }
        }
        None => {}
    }
}

/// SIGKILL every process in the group a child was started in (Unix).
// SAFETY exception (workspace `unsafe_code = "deny"`, noted in Cargo.toml):
// one killpg call on a process group this broker created.
#[cfg(unix)]
#[allow(unsafe_code)]
fn kill_group(pid: u32) {
    // 0 is "no pid known": killpg(0) would signal this broker's own group.
    let Ok(pid) = i32::try_from(pid) else {
        return;
    };
    if pid <= 0 {
        return;
    }
    unsafe {
        libc::killpg(pid, libc::SIGKILL);
    }
}

/// Replay the log from `after_cursor` then follow live output until exit,
/// or until a newer attach generation supersedes this one. A cursor older
/// than the replay window ends the attachment with `CURSOR_EXPIRED` (the
/// oldest readable cursor is in the message); output is read through the
/// index one record piece at a time, so memory per attachment is one chunk.
///
/// With a [`Flow`] (PX-099) the attachment is windowed: at most `window`
/// bytes are pushed beyond the last acknowledgement. The rest stays in the
/// session's log on disk — nothing is buffered for a slow client — and the
/// forwarder waits for an `Ack`; with none for `stall` it ends the
/// attachment `ATTACH_STALLED`, naming the cursor to resume from, so the
/// client drops to cursor-pull instead of the broker holding it.
fn spawn_forwarder(
    s: Arc<Session>,
    after_cursor: u64,
    tx: mpsc::Sender<ExecFrame>,
    generation: u64,
    mut flow: Option<Flow>,
) {
    tokio::spawn(async move {
        let mut cursor = after_cursor;
        let coalesce = flow.is_some();
        let mut rx = s.written.subscribe();
        loop {
            if s.generation.load(Ordering::SeqCst) > generation {
                let _ = tx
                    .send(err_frame(
                        &s.id,
                        "STALE_GENERATION",
                        "a newer reader attached; this attachment ended",
                    ))
                    .await;
                return;
            }
            let high = *rx.borrow_and_update();
            while cursor < high {
                if let Some(f) = flow.as_mut() {
                    loop {
                        let acked = *f.acked.borrow_and_update();
                        if cursor.saturating_sub(acked) < f.window {
                            break;
                        }
                        match tokio::time::timeout(f.stall, f.acked.changed()).await {
                            Ok(Ok(())) => {}
                            // The connection (and its acknowledgements) is gone.
                            Ok(Err(_)) => return,
                            Err(_) => {
                                let _ = tx
                                    .send(err_frame(
                                        &s.id,
                                        "ATTACH_STALLED",
                                        format!(
                                            "no acknowledgement for {} ms with {} bytes unacknowledged; resume_cursor={acked}",
                                            f.stall.as_millis(),
                                            cursor.saturating_sub(acked)
                                        ),
                                    ))
                                    .await;
                                return;
                            }
                        }
                        if s.generation.load(Ordering::SeqCst) > generation {
                            break;
                        }
                    }
                    if s.generation.load(Ordering::SeqCst) > generation {
                        break;
                    }
                }
                let read = {
                    let s = Arc::clone(&s);
                    tokio::task::spawn_blocking(move || s.read_chunk(cursor, high, coalesce)).await
                };
                match read {
                    Ok(Ok(ReadOutcome::Chunk { tag, data })) => {
                        let len = data.len() as u64;
                        let frame = ExecFrame {
                            body: Some(Body::Output(OutputChunk {
                                session_id: s.id.clone(),
                                cursor,
                                stream: tag_name(tag).into(),
                                data,
                            })),
                        };
                        if tx.send(frame).await.is_err() {
                            return;
                        }
                        cursor += len;
                    }
                    Ok(Ok(ReadOutcome::Expired { oldest })) => {
                        let _ = tx
                            .send(err_frame(
                                &s.id,
                                "CURSOR_EXPIRED",
                                format!(
                                    "cursor {cursor} is older than the replay window; oldest_cursor={oldest}"
                                ),
                            ))
                            .await;
                        return;
                    }
                    Ok(Ok(ReadOutcome::End)) | Ok(Err(_)) | Err(_) => {
                        // A segment vanished mid-read (the session is being
                        // pruned, or the window moved on): report where the
                        // window is now rather than ending silently.
                        let oldest = s.oldest_cursor();
                        let _ = tx
                            .send(err_frame(
                                &s.id,
                                "CURSOR_EXPIRED",
                                format!(
                                    "cursor {cursor} is no longer readable; oldest_cursor={oldest}"
                                ),
                            ))
                            .await;
                        return;
                    }
                }
            }
            if !s.running.load(Ordering::SeqCst) && cursor >= *s.written.borrow() {
                if let Some(e) = s.exited.lock().await.clone() {
                    let _ = tx
                        .send(ExecFrame {
                            body: Some(Body::Exited(e)),
                        })
                        .await;
                }
                return;
            }
            tokio::select! {
                more = rx.changed() => if more.is_err() {
                    return;
                },
                // Nobody reads this connection any more.
                () = tx.closed() => return,
            }
        }
    });
}

/// The flow control of one windowed attachment (PX-099).
struct Flow {
    window: u64,
    stall: Duration,
    /// The cursor the client has acknowledged consuming.
    acked: watch::Receiver<u64>,
}

impl Session {
    /// Apply a new size to the PTY (PX-099): the kernel tells the child's
    /// foreground process group (SIGWINCH on Unix), and what the child reads
    /// afterwards is the new size.
    fn resize(&self, rows: u32, cols: u32) -> std::result::Result<(), String> {
        let master = self.pty_master.lock().expect("pty master");
        let Some(m) = master.as_ref() else {
            return Err("the PTY is closed (its process has ended)".into());
        };
        m.resize(portable_pty::PtySize {
            rows: u16::try_from(rows).unwrap_or(u16::MAX),
            cols: u16::try_from(cols).unwrap_or(u16::MAX),
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| e.to_string())?;
        self.rows.store(rows, Ordering::SeqCst);
        self.cols.store(cols, Ordering::SeqCst);
        Ok(())
    }
}

impl Broker {
    /// Start (or replay) a request.
    async fn start(self: &Arc<Self>, req: ExecRequest) -> Result<(Arc<Session>, bool)> {
        if req.request_id.is_empty() {
            anyhow::bail!("request_id is required");
        }
        let _starting = self.starting.lock().await;
        let existing = self.by_request.lock().await.get(&req.request_id).cloned();
        if let Some(id) = existing
            && let Some(s) = self.sessions.lock().await.get(&id).cloned()
        {
            // A retry replays the session, but only for its owner: a request
            // id is no handle on someone else's process.
            if !s.permits(&req.owner) {
                anyhow::bail!(
                    "SESSION_NOT_OWNED: request `{}` belongs to another owner",
                    req.request_id
                );
            }
            return Ok((s, true));
        }
        if req.argv.is_empty() {
            anyhow::bail!("argv is required");
        }
        let cwd = if req.cwd.is_empty() {
            std::env::current_dir()?
        } else {
            PathBuf::from(&req.cwd)
        };
        if !cwd.is_dir() {
            anyhow::bail!("cwd `{}` is not a directory", cwd.display());
        }
        // EPR-018 (docs/27 §9.5, docs/21 `review_isolated`): a review
        // process runs inside the disposable review environment — no
        // network, no inherited environment, no secret-looking variable,
        // writes confined to its worktree where the host can confine them —
        // or not at all: an unsupported host admits no review process.
        let confined = req.execution_profile == "review_isolated";
        let req = if confined {
            review_sandbox::wrap(req, &cwd)?
        } else {
            req
        };
        let id = encode_hex(&(0..8).map(|_| rand::random::<u8>()).collect::<Vec<_>>());
        let log_dir = self.data_dir.join("sessions");
        let meta_path = log_dir.join(format!("{id}.json"));
        let log = SegLog::create(
            &log_dir,
            &id,
            self.limits.replay_window_bytes,
            self.limits.segment_bytes,
        )?;
        let (written, _) = watch::channel(0u64);
        let session = Arc::new(Session {
            id: id.clone(),
            request_id: req.request_id.clone(),
            argv: req.argv.clone(),
            cwd: cwd.to_string_lossy().into_owned(),
            owner: req.owner.clone(),
            written,
            running: AtomicBool::new(true),
            exited: Mutex::new(None),
            stdin: Mutex::new(Stdin::Closed),
            killer: Mutex::new(None),
            job: tokio::sync::Mutex::new(None),
            cancelled: AtomicBool::new(false),
            data_bytes: AtomicU64::new(0),
            log: std::sync::Mutex::new(log),
            log_dir,
            meta_path,
            started_at_ms: now_ms(),
            generation: AtomicU64::new(0),
            lost: AtomicBool::new(false),
            confined,
            pty_master: std::sync::Mutex::new(None),
            pty: AtomicBool::new(req.pty),
            rows: AtomicU32::new(if req.pty {
                nonzero(req.pty_rows, DEFAULT_PTY_ROWS)
            } else {
                0
            }),
            cols: AtomicU32::new(if req.pty {
                nonzero(req.pty_cols, DEFAULT_PTY_COLS)
            } else {
                0
            }),
            lease: std::sync::Mutex::new(None),
            replay_window_bytes: self.limits.replay_window_bytes,
            pid: AtomicU32::new(0),
            process: std::sync::Mutex::new(None),
        });
        session.write_meta().await;
        let started = Instant::now();
        let stdin_open = req.stdin_mode == "open";
        let spawned = if req.pty {
            self.spawn_pty(Arc::clone(&session), &req, &cwd, started)
                .await
        } else {
            self.spawn_piped(Arc::clone(&session), &req, &cwd, stdin_open, started)
                .await
        };
        // A command that did not start is no session: neither spawn fails
        // once its process runs, so there is nothing to end, list or replay,
        // and a retry of the request tries again.
        if let Err(e) = spawned {
            session.log.lock().expect("log").remove_all();
            let _ = std::fs::remove_file(&session.meta_path);
            return Err(e);
        }
        self.sessions
            .lock()
            .await
            .insert(id.clone(), Arc::clone(&session));
        self.by_request
            .lock()
            .await
            .insert(req.request_id.clone(), id.clone());
        Ok((session, false))
    }

    async fn spawn_piped(
        self: &Arc<Self>,
        s: Arc<Session>,
        req: &ExecRequest,
        cwd: &Path,
        stdin_open: bool,
        started: Instant,
    ) -> Result<()> {
        if let Some(why) = leaks_own_secret(&req.env) {
            anyhow::bail!(
                "SECRET_IN_ENV: {why}; a command never carries a credential of this broker"
            );
        }
        let env = child_env(req);
        let mut cmd = tokio::process::Command::new(program_for(&req.argv[0], cwd, &env));
        cmd.args(&req.argv[1..])
            .current_dir(cwd)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        cmd.stdin(if stdin_open {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        });
        if !req.inherit_env {
            cmd.env_clear();
        }
        for (k, v) in env {
            match v {
                Some(v) => cmd.env(k, v),
                None => cmd.env_remove(k),
            };
        }
        cmd.kill_on_drop(true);
        // Its own process group, so a cancel ends what the command started
        // too (a shell's child, a test runner's workers): a grandchild left
        // alive would hold the output pipes and the exit would never be
        // observed (REQ-EV-0221; EPR-018 disposal).
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = cmd
            .spawn()
            .with_context(|| format!("spawning {:?}", req.argv))?;
        s.started(child.id().unwrap_or(0)).await;
        // Confine the tree this command is about to start (WIN-04): on
        // Windows every descendant dies with the session, by an explicit
        // terminate or by the kernel when the job handle closes; on Unix the
        // process group set above is the boundary and no job exists.
        #[cfg(windows)]
        if let Some(h) = child.raw_handle() {
            *s.job.lock().await = crate::job::confine(h);
        }
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        if let Some(stdin) = child.stdin.take() {
            *s.stdin.lock().await = Stdin::Pipe(stdin);
        }
        let child = Arc::new(Mutex::new(Some(child)));
        *s.killer.lock().await = Some(Killer::Child(Arc::clone(&child)));
        let pump = |s: Arc<Session>,
                    tag: u8,
                    mut r: Option<tokio::process::ChildStdout>,
                    mut e: Option<tokio::process::ChildStderr>| async move {
            use tokio::io::AsyncReadExt;
            let mut buf = vec![0u8; CHUNK];
            loop {
                let n = match (r.as_mut(), e.as_mut()) {
                    (Some(r), _) => r.read(&mut buf).await,
                    (_, Some(e)) => e.read(&mut buf).await,
                    _ => Ok(0),
                };
                match n {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        s.append(tag, &buf[..n]);
                    }
                }
            }
        };
        let p1 = tokio::spawn(pump(Arc::clone(&s), TAG_STDOUT, stdout, None));
        let p2 = tokio::spawn(pump(Arc::clone(&s), TAG_STDERR, None, stderr));
        let timeout = req.timeout_ms;
        let broker = Arc::clone(self);
        tokio::spawn(async move {
            let mut timed_out = false;
            // Poll without holding the child lock across the wait, so Cancel
            // can take the lock and kill the process at any time.
            let wait = async {
                loop {
                    let done = child
                        .lock()
                        .await
                        .as_mut()
                        .and_then(|c| c.try_wait().ok().flatten());
                    if let Some(st) = done {
                        return Some(st);
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(15)).await;
                }
            };
            let status = if timeout > 0 {
                match tokio::time::timeout(std::time::Duration::from_millis(timeout), wait).await {
                    Ok(st) => st,
                    Err(_) => {
                        timed_out = true;
                        // The whole tree ends, not only the direct child: a
                        // grandchild would hold the output pipes open and the
                        // exit would never be observed (REQ-EV-0221; WIN-04:
                        // the Windows arm cannot rely on the job alone, since
                        // a ConPTY child cannot be job-assigned on this host).
                        // The pid recorded at spawn, not `Child::id()`, which
                        // reads None once the child is reaped (kill_group
                        // ignores 0 either way).
                        kill_tree(&s, s.pid.load(Ordering::SeqCst)).await;
                        if let Some(c) = child.lock().await.as_mut() {
                            let _ = c.kill().await;
                        }
                        None
                    }
                }
            } else {
                wait.await
            };
            // The command is over: on Windows its job ends whatever it left
            // behind now, before the readers drain — a grandchild that
            // inherited the output pipes would otherwise hold them open and
            // the drain below (and so `finish`) would never be reached
            // (WIN-04). On Unix the process group's survivors are left as
            // before; a cancel or timeout already ended them.
            #[cfg(windows)]
            if let Some(j) = s.job.lock().await.take() {
                j.terminate();
            }
            // After a kill (cancel or timeout) a surviving grandchild may hold the
            // pipes: bound the reader wait so the exit is still reported.
            let abrupt = timed_out || s.cancelled.load(Ordering::SeqCst);
            if abrupt {
                let grace = std::time::Duration::from_secs(2);
                let _ = tokio::time::timeout(grace, p1).await;
                let _ = tokio::time::timeout(grace, p2).await;
            } else {
                let _ = p1.await;
                let _ = p2.await;
            }
            #[cfg(unix)]
            let signal = {
                use std::os::unix::process::ExitStatusExt;
                status.as_ref().and_then(|st| st.signal())
            };
            #[cfg(not(unix))]
            let signal: Option<i32> = None;
            broker
                .finish(
                    &s,
                    status.and_then(|st| st.code()),
                    signal,
                    timed_out,
                    started,
                )
                .await;
        });
        Ok(())
    }

    async fn spawn_pty(
        self: &Arc<Self>,
        s: Arc<Session>,
        req: &ExecRequest,
        cwd: &Path,
        started: Instant,
    ) -> Result<()> {
        if let Some(why) = leaks_own_secret(&req.env) {
            anyhow::bail!(
                "SECRET_IN_ENV: {why}; a command never carries a credential of this broker"
            );
        }
        let env = child_env(req);
        let program = program_for(&req.argv[0], cwd, &env);
        #[cfg(windows)]
        if let Some(why) = terminal_refusal(&program, &req.argv[1..]) {
            anyhow::bail!("{why}");
        }
        use portable_pty::{CommandBuilder, PtySize, native_pty_system};
        let pty = native_pty_system();
        let pair = pty
            .openpty(PtySize {
                rows: u16::try_from(nonzero(req.pty_rows, DEFAULT_PTY_ROWS)).unwrap_or(u16::MAX),
                cols: u16::try_from(nonzero(req.pty_cols, DEFAULT_PTY_COLS)).unwrap_or(u16::MAX),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| anyhow::anyhow!("openpty: {e}"))?;
        let mut cmd = CommandBuilder::new(program);
        cmd.args(&req.argv[1..]);
        cmd.cwd(cwd);
        if !req.inherit_env {
            cmd.env_clear();
        }
        for (k, v) in env {
            match v {
                Some(v) => cmd.env(k, v),
                None => cmd.env_remove(k),
            }
        }
        // Both ends of the terminal first: once the process runs nothing here
        // can fail and leave it behind with no session.
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| anyhow::anyhow!("pty reader: {e}"))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| anyhow::anyhow!("pty writer: {e}"))?;
        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| anyhow::anyhow!("spawn pty: {e}"))?;
        drop(pair.slave);
        s.started(child.process_id().unwrap_or(0)).await;
        // The ConPTY child's tree is confined exactly like a piped one:
        // a shell started under a PTY forks freely, and only the job ends
        // what it started on Windows (WIN-04; the Unix arm killpg's the
        // session group).
        #[cfg(windows)]
        if let Some(h) = child.as_raw_handle() {
            *s.job.lock().await = crate::job::confine(h);
        }
        *s.stdin.lock().await = Stdin::Pty(writer);
        let child = Arc::new(std::sync::Mutex::new(Some(child)));
        *s.killer.lock().await = Some(Killer::Pty(Arc::clone(&child)));
        let s_read = Arc::clone(&s);
        let reader_task = tokio::task::spawn_blocking(move || {
            let mut buf = vec![0u8; CHUNK];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        s_read.append(TAG_PTY, &buf[..n]);
                        // A Windows pseudo-console asks its terminal where the
                        // cursor is (DSR, `ESC [ 6 n`) and holds the child's
                        // input until it hears back. The broker is that
                        // terminal: it answers, top-left (PX-030 found the
                        // hang).
                        #[cfg(windows)]
                        if buf[..n].windows(4).any(|w| w == b"\x1b[6n")
                            && let Stdin::Pty(w) = &mut *s_read.stdin.blocking_lock()
                        {
                            let _ = w.write_all(b"\x1b[1;1R").and_then(|()| w.flush());
                        }
                    }
                }
            }
        });
        // Kept for `Resize`; released when the process ends (below).
        *s.pty_master.lock().expect("pty master") = Some(pair.master);
        let timeout = req.timeout_ms;
        let broker = Arc::clone(self);
        tokio::spawn(async move {
            let child_wait = Arc::clone(&child);
            let wait = tokio::task::spawn_blocking(move || {
                loop {
                    let done = child_wait
                        .lock()
                        .expect("pty child")
                        .as_mut()
                        .and_then(|c| c.try_wait().ok().flatten());
                    if let Some(st) = done {
                        return Some(st);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
            });
            let mut timed_out = false;
            let status = if timeout > 0 {
                match tokio::time::timeout(std::time::Duration::from_millis(timeout), wait).await {
                    Ok(st) => st.ok().flatten(),
                    Err(_) => {
                        timed_out = true;
                        // The whole tree ends, as at cancel (REQ-EV-0221).
                        kill_tree(&s, s.pid.load(Ordering::SeqCst)).await;
                        if let Some(c) = child.lock().expect("pty child").as_mut() {
                            let _ = c.kill();
                        }
                        None
                    }
                }
            } else {
                wait.await.ok().flatten()
            };
            // The process is gone: release every handle on the terminal so
            // its output reaches end-of-file. On Windows the pseudo-console
            // stays open while any end of it — the stdin writer included —
            // is held, and the reader would wait forever (PX-030 found it).
            //
            // Dropping the writer is not silent: portable-pty answers it
            // with a newline and the terminal's EOF character, and a
            // terminal can echo that newline back as a `\r\n` that is not the
            // command's output (seen on Linux under CPU load: a stray blank
            // line after the last line, in the log and in the sealed object).
            // So on Unix the writer is held until the reader has the
            // end-of-file and is dropped only then; a reader that never gets
            // there keeps the writer with it. Windows must release it first
            // or its reader never ends.
            let mut reader_task = reader_task;
            #[cfg(windows)]
            {
                *s.stdin.lock().await = Stdin::Closed;
                drop(s.pty_master.lock().expect("pty master").take());
            }
            #[cfg(not(windows))]
            let held_writer = {
                let w = std::mem::replace(&mut *s.stdin.lock().await, Stdin::Closed);
                drop(s.pty_master.lock().expect("pty master").take());
                w
            };
            // Output written after the exit is drained if it arrives at
            // once; a reader that never sees end-of-file does not hold the
            // exit record back.
            let drained = tokio::time::timeout(std::time::Duration::from_secs(5), &mut reader_task)
                .await
                .is_ok();
            #[cfg(not(windows))]
            if drained {
                drop(held_writer);
            } else {
                tokio::spawn(async move {
                    let _ = reader_task.await;
                    drop(held_writer);
                });
            }
            #[cfg(windows)]
            let _ = drained;
            let code = status.map(|st| st.exit_code() as i32);
            broker.finish(&s, code, None, timed_out, started).await;
        });
        Ok(())
    }

    /// Finalize: seal the retained output into the content-addressed object
    /// store (the Core's, when it started this broker) and record the exit.
    /// The object is the output the log still holds; `retained_from` is the
    /// cursor of its first byte, 0 when the window never dropped any.
    async fn finish(
        &self,
        s: &Arc<Session>,
        exit_code: Option<i32>,
        signal: Option<i32>,
        timed_out: bool,
        started: Instant,
    ) {
        // A finished session's tree is over: end any survivor the command
        // left behind (a detached grandchild) through the Windows job; on
        // Unix the group went down with the child (WIN-04, REQ-EV-0221).
        if let Some(j) = s.job.lock().await.take() {
            j.terminate();
        }
        // The log is final from here: the object sealed below is exactly what the registry lists afterwards. Output that a reader
        // delivers after this point (a reader that did not reach end-of-file in time) is not part of the record.
        let (segments, total) = {
            let mut log = s.log.lock().expect("log");
            log.freeze();
            log.snapshot()
        };
        // PX-152: a confined process that exited non-zero with the platform's
        // refusal in its output was refused by the sandbox. A command that
        // failed for its own reasons carries no such line and is never labelled.
        let sandbox_denied = match exit_code {
            Some(code) if s.confined && code != 0 && !timed_out => {
                let tail = seglog::tail(&s.log_dir, &s.id, &segments, 16 * 1024);
                review_sandbox::denial(code, &tail)
            }
            _ => None,
        };
        let sealed = {
            let (dir, id, root) = (s.log_dir.clone(), s.id.clone(), self.object_dir.clone());
            tokio::task::spawn_blocking(move || seglog::seal(&dir, &id, &segments, &root))
                .await
                .map_err(|e| std::io::Error::other(e.to_string()))
                .and_then(|r| r)
        };
        if let Err(e) = &sealed {
            eprintln!(
                "modbit-execd: session {}: sealing its output failed: {e}",
                s.id
            );
        }
        let sealed = sealed.ok();
        let exited = ProcessExited {
            session_id: s.id.clone(),
            exit_code,
            signal,
            duration_ms: started.elapsed().as_millis() as u64,
            output_ref: sealed.as_ref().map(|x| x.hash.clone()).unwrap_or_default(),
            total_bytes: total,
            timed_out,
            cancelled: s.cancelled.load(Ordering::SeqCst),
            retained_from: sealed.map_or(0, |x| x.retained_from),
            sandbox_denied,
        };
        *s.exited.lock().await = Some(exited);
        *s.stdin.lock().await = Stdin::Closed;
        s.clear_lease(None);
        s.running.store(false, Ordering::SeqCst);
        s.write_meta().await;
        // Wake forwarders so they deliver the exit.
        s.written.send_modify(|_| {});
        self.prune_finished().await;
    }

    /// Drop finished sessions beyond the retention policy: older than
    /// `retain_age`, then oldest first past `retain_sessions`. Their logs and
    /// metadata go; the sealed objects are the object store's to keep.
    async fn prune_finished(&self) {
        let mut finished: Vec<(i64, Arc<Session>)> = Vec::new();
        {
            let sessions = self.sessions.lock().await;
            for s in sessions.values() {
                if s.running.load(Ordering::SeqCst) {
                    continue;
                }
                let ended = match s.exited.lock().await.as_ref() {
                    Some(x) => s.started_at_ms + x.duration_ms as i64,
                    None => continue,
                };
                finished.push((ended, Arc::clone(s)));
            }
        }
        finished.sort_by_key(|(ended, _)| *ended);
        let now = now_ms();
        let age_ms = self.limits.retain_age.map(|a| a.as_millis() as i64);
        let excess = finished.len().saturating_sub(self.limits.retain_sessions);
        let victims: Vec<Arc<Session>> = finished
            .into_iter()
            .enumerate()
            .filter(|(i, (ended, _))| *i < excess || age_ms.is_some_and(|a| now - ended > a))
            .map(|(_, (_, s))| s)
            .collect();
        if victims.is_empty() {
            return;
        }
        {
            let mut sessions = self.sessions.lock().await;
            for v in &victims {
                sessions.remove(&v.id);
            }
        }
        {
            let mut by_request = self.by_request.lock().await;
            by_request.retain(|_, id| !victims.iter().any(|v| &v.id == id));
        }
        for v in victims {
            v.log.lock().expect("log").remove_all();
            let _ = std::fs::remove_file(&v.meta_path);
        }
    }
}

/// EPR-018: the host's review sandbox — a real OS confinement or none.
pub(crate) mod review_sandbox {
    use std::path::Path;
    use std::sync::OnceLock;

    use modbit_protocol::v1::ExecRequest;

    /// What this host can confine a review process with: `seatbelt`
    /// (macOS `sandbox-exec`: no network, writes only under the worktree
    /// and the temp dirs), `seccomp-net` (Linux seccomp filter installed by
    /// this broker re-executing itself as the launcher: no network; writes
    /// are the lease's to confine), or nothing.
    pub fn available() -> Option<&'static str> {
        static PROBE: OnceLock<Option<&'static str>> = OnceLock::new();
        *PROBE.get_or_init(probe)
    }

    fn probe() -> Option<&'static str> {
        if std::env::var_os("MODBIT_REVIEW_SANDBOX_DISABLE").is_some() {
            return None;
        }
        #[cfg(target_os = "macos")]
        {
            let ok = std::process::Command::new("/usr/bin/sandbox-exec")
                .args([
                    "-p",
                    "(version 1)(allow default)(deny network*)",
                    "/usr/bin/true",
                ])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            return ok.then_some("seatbelt");
        }
        #[cfg(target_os = "linux")]
        {
            // The launcher is this binary; the check is a process it started
            // failing to open an inet socket.
            let Ok(exe) = std::env::current_exe() else {
                return None;
            };
            let ok = std::process::Command::new(&exe)
                .arg("--review-sandbox-exec")
                .arg("--")
                .arg(&exe)
                .arg("--review-sandbox-selfcheck")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            return ok.then_some("seccomp-net");
        }
        #[allow(unreachable_code)]
        None
    }

    /// Whether an environment variable name looks like a credential.
    fn secret_like(key: &str) -> bool {
        let k = key.to_ascii_uppercase();
        [
            "KEY",
            "TOKEN",
            "SECRET",
            "PASSWORD",
            "PASSWD",
            "CREDENTIAL",
            "AUTH",
        ]
        .iter()
        .any(|m| k.contains(m))
            || k.starts_with("MODBIT_")
    }

    /// The typed code a sandbox refusal carries (PX-152).
    pub const DENIED_CODE: &str = "SANDBOX_DENIED";

    /// The user's credential stores a confined process cannot read (PX-150),
    /// relative to the home directory: keys, cloud-CLI and cluster
    /// configuration, the keychain directory and the forge CLI's token.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    const CREDENTIAL_STORES: &[&str] = &[
        ".ssh",
        ".aws",
        ".gnupg",
        "Library/Keychains",
        ".config/gcloud",
        ".azure",
        ".kube",
        ".oci",
        ".docker",
        ".config/gh",
        ".netrc",
    ];

    /// The `sandbox-exec` profile of the macOS review sandbox (PX-150). Every
    /// path is a parameter (`-D NAME=value`), never text in the profile, so a
    /// working directory with a quote, a backslash or a parenthesis in its name
    /// cannot rewrite the policy. The worktree is writable except its `.git`
    /// and `.modbit` (denied last, so a worktree that sits under a writable
    /// temp directory is still protected); the temp directories are writable; `/dev` is writable
    /// only for the nodes a build needs; the credential stores are not
    /// readable; there is no network.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(super) fn seatbelt_profile() -> String {
        let reads = CREDENTIAL_STORES
            .iter()
            .map(|d| format!("(subpath (string-append (param \"HOME\") \"/{d}\"))"))
            .collect::<Vec<_>>()
            .join(" ");
        format!(
            "(version 1)\
             (allow default)\
             (deny network*)\
             (deny file-write*)\
             (allow file-write* (require-all (subpath (param \"WORKTREE\")) \
                (require-not (subpath (string-append (param \"WORKTREE\") \"/.git\"))) \
                (require-not (subpath (string-append (param \"WORKTREE\") \"/.modbit\")))))\
             (allow file-write* (subpath \"/private/tmp\") (subpath \"/tmp\") (subpath (param \"USER_TMP\")))\
             (allow file-write* (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/tty\") \
                (literal \"/dev/dtracehelper\") (regex #\"^/dev/tty[a-z0-9]*$\") (regex #\"^/dev/fd/[0-9]+$\"))\
             (deny file-write* (subpath (string-append (param \"WORKTREE\") \"/.git\")) \
                (subpath (string-append (param \"WORKTREE\") \"/.modbit\")))\
             (deny file-read* {reads})"
        )
    }

    /// The request as the sandbox runs it, or why it cannot.
    pub fn wrap(req: ExecRequest, cwd: &Path) -> anyhow::Result<ExecRequest> {
        let Some(kind) = available() else {
            anyhow::bail!(
                "SANDBOX_UNAVAILABLE: this host has no review sandbox (macOS sandbox-exec or Linux seccomp); a review process cannot be admitted here"
            );
        };
        let mut req = req;
        // Deny-default environment: nothing inherited, nothing secret-like.
        req.inherit_env = false;
        req.env.retain(|k, _| !secret_like(k));
        let argv = std::mem::take(&mut req.argv);
        req.argv = match kind {
            "seatbelt" => {
                // The profile resolves symlinks before it matches, so the
                // parameters are the real paths.
                let real = |p: &Path| {
                    std::fs::canonicalize(p)
                        .unwrap_or_else(|_| p.to_path_buf())
                        .to_string_lossy()
                        .into_owned()
                };
                let home = std::env::var_os("HOME")
                    .map(|h| real(Path::new(&h)))
                    .unwrap_or_else(|| "/nonexistent-home".to_owned());
                let mut v = vec![
                    "/usr/bin/sandbox-exec".to_owned(),
                    "-D".to_owned(),
                    format!("WORKTREE={}", real(cwd)),
                    "-D".to_owned(),
                    format!("HOME={home}"),
                    "-D".to_owned(),
                    format!("USER_TMP={}", real(&std::env::temp_dir())),
                    "-p".to_owned(),
                    seatbelt_profile(),
                ];
                v.extend(argv);
                v
            }
            _ => {
                let exe = std::env::current_exe().map_err(|e| {
                    anyhow::anyhow!("SANDBOX_UNAVAILABLE: locating the launcher: {e}")
                })?;
                let mut v = vec![
                    exe.to_string_lossy().into_owned(),
                    "--review-sandbox-exec".to_owned(),
                    "--".to_owned(),
                ];
                v.extend(argv);
                v
            }
        };
        Ok(req)
    }

    /// Whether the output of a confined process that exited non-zero carries
    /// the platform's refusal (PX-152). Both confinements answer a refused
    /// operation with `EPERM`, which programs print as "Operation not
    /// permitted"; an ordinary failure (a test, a compiler, a missing file,
    /// a plain permission problem) does not print that. The excerpt is the
    /// refusing lines only, bounded, with nothing around them.
    pub fn denial(exit_code: i32, tail: &[u8]) -> Option<modbit_protocol::v1::SandboxDenied> {
        const MAX_LINES: usize = 3;
        const MAX_LINE_BYTES: usize = 200;
        let text = String::from_utf8_lossy(tail);
        let refusals: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|l| l.to_ascii_lowercase().contains("operation not permitted"))
            .collect();
        if refusals.is_empty() {
            return None;
        }
        let excerpt = refusals
            .iter()
            .take(MAX_LINES)
            .map(|l| {
                let mut end = l.len().min(MAX_LINE_BYTES);
                while !l.is_char_boundary(end) {
                    end -= 1;
                }
                l[..end].to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n");
        let lower = excerpt.to_ascii_lowercase();
        let operation = if lower.contains("socket") || lower.contains("connect") {
            "network"
        } else {
            ""
        };
        Some(modbit_protocol::v1::SandboxDenied {
            code: DENIED_CODE.to_owned(),
            exit_code,
            operation: operation.to_owned(),
            excerpt,
        })
    }
}

#[cfg(test)]
mod program_tests {
    use super::{ExecRequest, OsString, child_env, resolved_program, terminal_refusal};

    fn path_set(req: &ExecRequest) -> Option<OsString> {
        child_env(req)
            .into_iter()
            .rev()
            .find(|(k, _)| k == "PATH")
            .and_then(|(_, v)| v)
    }

    /// Windows' `Command` searches a child's `PATH` before the system
    /// directories only when that `PATH` was set on the command.
    #[test]
    fn the_search_path_is_set_on_the_command_whether_or_not_it_inherits() {
        let mut req = ExecRequest::default();
        for inherit in [false, true] {
            req.inherit_env = inherit;
            assert_eq!(path_set(&req), std::env::var_os("PATH"), "{inherit}");
        }
        req.env.insert("PATH".into(), "/its/own".into());
        assert_eq!(
            path_set(&req),
            Some("/its/own".into()),
            "the call's own wins"
        );
    }

    /// What starts is what the policy resolved: in the command's own `PATH`
    /// and directory, not in the broker's.
    #[test]
    fn the_program_started_is_the_one_the_policy_resolves() {
        let dir = tempfile::tempdir().unwrap();
        let exe = format!("tool{}", std::env::consts::EXE_SUFFIX);
        for d in ["a", "b"] {
            std::fs::create_dir(dir.path().join(d)).unwrap();
            std::fs::copy(
                std::env::current_exe().unwrap(),
                dir.path().join(d).join(&exe),
            )
            .unwrap();
        }
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        let env = [
            ("PATH".into(), Some(a.clone().into_os_string())),
            ("PATH".into(), Some(b.clone().into_os_string())),
        ];
        let run = |token: &str| resolved_program(token, &a, &env);
        let policy = |token: &str| {
            modbit_policy::runmode::resolve_program(
                token,
                &a.to_string_lossy(),
                &b.to_string_lossy(),
            )
        };
        assert_eq!(Some(run("tool")), policy("tool"));
        assert!(std::path::Path::new(&run("tool")).starts_with(&b));
        assert_eq!(Some(run("./tool")), policy("./tool"));
        assert!(std::path::Path::new(&run("./tool")).starts_with(&a));
        // Not on the `PATH`: the name as given, for the platform to answer.
        assert_eq!(policy("no-such-tool"), None);
        assert_eq!(run("no-such-tool"), "no-such-tool");
        // A path that names nothing stays under the command's directory.
        assert!(std::path::Path::new(&run("./gone")).starts_with(&a));
    }

    /// A batch file in a Windows terminal is run by `cmd.exe`, which reads
    /// its arguments again: one that would be more than text is refused, and
    /// so is a name that stands for no file, which the terminal's own search
    /// would take for another (`tool.v2` for `tool.cmd`).
    #[test]
    fn a_windows_terminal_hands_cmd_exe_nothing_it_would_act_on() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| {
            let p = dir.path().join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "x").unwrap();
            p.to_string_lossy().into_owned()
        };
        let refusal = |program: &str, args: &[&str]| {
            let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
            terminal_refusal(program, &args)
        };
        let batch = |program: &str, args: &[&str]| {
            refusal(program, args).is_some_and(|w| w.starts_with("BATCH_ARGUMENT_REFUSED"))
        };
        let ordinary = ["run", "build", "--", "a b", "--x=1", "@s/p@1.2"];
        // `npm.cmd. ` opens `npm.cmd` too: Windows drops dots and spaces there.
        for name in ["npm.CMD", "go.bat", "x.Cmd. .", "Program Files (x86)/y.cmd"] {
            let program = file(name);
            assert_eq!(refusal(&program, &ordinary), None, "{name}");
            for c in "&|<>^%!\"()\r\n".chars() {
                for arg in [format!("a{c}calc.exe"), format!("a {c} b"), c.to_string()] {
                    assert!(batch(&program, &["test", &arg]), "{name} {arg:?}");
                }
            }
        }
        // The path is on that line as well, in quotes only if it has a space.
        for name in ["r&d/npm.cmd", "r & d/npm.cmd", "%x%/npm.cmd", "a,b/npm.cmd"] {
            assert!(batch(&file(name), &["test"]), "{name}");
        }
        assert_eq!(refusal(&file("a, b/npm.cmd"), &["test"]), None);
        // A program gets its arguments from no shell.
        for name in ["r&d/tool.exe", "cmd/tool", "npm.cmd.exe"] {
            assert_eq!(
                refusal(&file(name), &["a&b", "%x%", "\"\n"]),
                None,
                "{name}"
            );
        }
        for gone in ["npm", "npm.v2"] {
            assert!(refusal(gone, &[]).is_some(), "{gone}");
            let path = dir.path().join(gone).to_string_lossy().into_owned();
            assert!(refusal(&path, &[]).is_some(), "{path}");
        }
    }
}
