//! Portable "has this process exited" probe for the CLI daemon tests.
//!
//! A SIGKILL'd child of a long-lived test harness lingers as a zombie until
//! the harness reaps it (which it often never does), and signal-0 liveness
//! (`is_process_alive`) reports a zombie as alive. For teardown a zombie is
//! functionally dead: it runs no code and holds nothing but its pid slot. So
//! the tests ask for the process state and treat a zombie the same as gone.
//!
//! Linux reads the state field of `/proc/<pid>/stat`. Other Unix systems
//! (macOS has no `/proc`) run `ps -o stat= -p <pid>`: exit status 1 means no
//! such process, and a state starting with `Z` is a zombie. Neither probe
//! guesses: a live pid whose state cannot be read panics instead of passing
//! as exited, which would let a test skip its checks and leak a daemon.
//!
//! `daemon_spawn.rs`, `daemon_idle.rs`, `daemon_single_watcher.rs`,
//! `daemon_sweep.rs`, `daemon_stale_wal_recovery.rs` and `proxy_e2e.rs`
//! include this file through `#[path]`; each uses only part of it.
#![allow(dead_code)]

use std::process::Command;

use codegraph_daemon::is_process_alive;

/// What a pid is right now, as far as a test's teardown cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessState {
    /// The process exists and is not a zombie (running, sleeping, stopped).
    Running,
    /// The process has exited but its parent has not reaped it yet.
    Zombie,
    /// No process has this pid.
    Gone,
}

/// The state of `pid`, read with this platform's probe.
pub fn process_state(pid: u32) -> ProcessState {
    if !is_process_alive(pid) {
        return ProcessState::Gone;
    }
    #[cfg(target_os = "linux")]
    {
        proc_state(pid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        ps_state(pid)
    }
}

/// True once `pid` has exited, whether or not it has been reaped.
pub fn process_is_gone_or_zombie(pid: u32) -> bool {
    process_state(pid) != ProcessState::Running
}

/// The Linux probe: the state letter after the `)` that closes the command
/// name in `/proc/<pid>/stat`.
#[cfg(target_os = "linux")]
pub fn proc_state(pid: u32) -> ProcessState {
    let path = format!("/proc/{pid}/stat");
    match std::fs::read_to_string(&path) {
        Ok(stat) => {
            let state = stat
                .rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().next())
                .unwrap_or_else(|| panic!("no state field in {path}: {stat:?}"));
            if state == "Z" {
                ProcessState::Zombie
            } else {
                ProcessState::Running
            }
        }
        // The entry disappears when the process is reaped. A pid that still
        // answers signal 0 must have a readable entry.
        Err(_) if !is_process_alive(pid) => ProcessState::Gone,
        Err(error) => panic!("cannot read {path} for live pid {pid}: {error}"),
    }
}

/// The probe for Unix systems without `/proc`. Compiled everywhere so the
/// Linux tests check it against `/proc`.
pub fn ps_state(pid: u32) -> ProcessState {
    let output = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap_or_else(|error| panic!("run `ps` to read the state of pid {pid}: {error}"));
    match output.status.code() {
        Some(0) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let state = stdout.trim();
            assert!(
                !state.is_empty(),
                "`ps -o stat= -p {pid}` succeeded without printing a state"
            );
            if state.starts_with('Z') {
                ProcessState::Zombie
            } else {
                ProcessState::Running
            }
        }
        Some(1) => ProcessState::Gone,
        _ => panic!(
            "`ps -o stat= -p {pid}` failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    }
}
