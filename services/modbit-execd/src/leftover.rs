//! The processes a broker that died left running (docs/54 fault 12).
//!
//! A session's process is in a group of its own, so it survives a broker that
//! is killed or crashes. The next broker ends it, but a pid alone does not say
//! whose process it is: the system reuses pids. A process is identified by its
//! pid and the start time the system gives it, and one that does not match, or
//! that the platform cannot answer for, is left alone.

use serde::{Deserialize, Serialize};

/// One process, told apart from a later one with the same pid.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessIdentity {
    pub pid: u32,
    /// The system's start time for it, opaque: only ever compared.
    pub started: String,
}

impl ProcessIdentity {
    /// The running process `pid`, when it leads its own process group (every
    /// session's process does).
    #[must_use]
    pub fn of(pid: u32) -> Option<Self> {
        if pid == 0 {
            return None;
        }
        Some(Self {
            pid,
            started: group_leader_start(pid)?,
        })
    }

    /// Whether that same process is still running.
    #[must_use]
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn is_running(&self) -> bool {
        Self::of(self.pid).as_ref() == Some(self)
    }
}

// SAFETY exception (workspace `unsafe_code = "deny"`, noted in Cargo.toml):
// one proc_pidinfo call into a zeroed plain-data struct of the size passed.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn group_leader_start(pid: u32) -> Option<String> {
    let size = i32::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let read = unsafe {
        libc::proc_pidinfo(
            i32::try_from(pid).ok()?,
            libc::PROC_PIDTBSDINFO,
            0,
            std::ptr::from_mut(&mut info).cast(),
            size,
        )
    };
    (read == size && info.pbi_pgid == pid)
        .then(|| format!("{}.{:06}", info.pbi_start_tvsec, info.pbi_start_tvusec))
}

#[cfg(target_os = "linux")]
fn group_leader_start(pid: u32) -> Option<String> {
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let ticks = parse_stat(&stat, pid)?;
    Some(format!("{}:{ticks}", boot.trim()))
}

/// Windows ends a session's tree with the broker (its job object), and no
/// other platform is asked.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn group_leader_start(_pid: u32) -> Option<String> {
    None
}

/// The start time (field 22, clock ticks since boot) of a `/proc/<pid>/stat`
/// whose process leads its group and is not a zombie. The command name is in
/// parentheses and may hold anything, so fields count from the last `)`.
#[cfg(any(target_os = "linux", test))]
fn parse_stat(stat: &str, pid: u32) -> Option<u64> {
    let (_, rest) = stat.rsplit_once(')')?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let state = *fields.first()?;
    let group: u32 = fields.get(2)?.parse().ok()?;
    if state == "Z" || group != pid {
        return None;
    }
    fields.get(19)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stat_line_is_read_past_a_hostile_command_name() {
        let stat = "42 (a) b (c) S 1 42 42 0 -1 4194304 1 2 3 4 5 6 7 8 20 0 1 0 98765 1 2 3";
        assert_eq!(parse_stat(stat, 42), Some(98765));
        assert_eq!(parse_stat(stat, 41), None, "not the leader of its group");
        assert_eq!(parse_stat(&stat.replace(" S ", " Z "), 42), None);
        assert_eq!(parse_stat("42 (x) S 1", 42), None);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_process_is_identified_until_it_ends_and_never_by_its_pid_alone() {
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .expect("sleep");
        let id = ProcessIdentity::of(child.id()).expect("identified");
        let reused = ProcessIdentity {
            started: "another start".into(),
            ..id.clone()
        };
        let (running, mistaken) = (id.is_running(), reused.is_running());
        child.kill().expect("kill");
        child.wait().expect("wait");
        assert!(running);
        assert!(!mistaken, "the same pid with another start is not it");
        assert!(!id.is_running());
        assert_eq!(ProcessIdentity::of(0), None);
    }
}
