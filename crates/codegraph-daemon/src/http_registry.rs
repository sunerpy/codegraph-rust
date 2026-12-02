//! Global, addr-keyed registry for background HTTP MCP servers.
//!
//! Unlike the per-project stdio daemon (keyed by `.codegraph/daemon.pid` under
//! the project root), an HTTP MCP server started with `serve --http` is keyed
//! by its BIND ADDRESS: in global mode (no `--path`) one server spans many
//! projects, so its lifecycle cannot live inside any single `.codegraph/`. This
//! module owns a GLOBAL state directory with one JSON file per running server,
//! plus liveness-gated self-healing (a dead pid's entry is pruned on read).
//! A live pid is not proof either: once its server is gone the OS can give the
//! pid to another program, so what the OS says the process is decides whether
//! it is the server an entry registered ([`entry_holder`]).
//!
//! Registry directory resolution (dependency-light, no `dirs` crate):
//!   1. `CODEGRAPH_HTTP_REGISTRY_DIR` (explicit override — used by tests and
//!      power users);
//!   2. `XDG_STATE_HOME/codegraph/http` when `XDG_STATE_HOME` is set;
//!   3. `$HOME/.local/state/codegraph/http` (unix / XDG fallback);
//!   4. `%LOCALAPPDATA%\codegraph\http` (windows), falling back to `USERPROFILE`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::lock::what_it_runs;
use crate::process::is_process_alive;
use crate::process_identity::{
    BootStart, HolderKind, ProcessDescription, ServerRole, classify, describe, lookup_budget,
};

/// Explicit override for the registry directory (highest precedence). Tests set
/// this to an isolated temp dir so they never touch a developer's real state.
pub const CODEGRAPH_HTTP_REGISTRY_DIR: &str = "CODEGRAPH_HTTP_REGISTRY_DIR";

/// Bind mode of a running HTTP MCP server: `pinned` (started with `--path`,
/// one project) or `global` (no `--path`, per-call `projectPath`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HttpMode {
    Pinned,
    Global,
}

impl HttpMode {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            HttpMode::Pinned => "pinned",
            HttpMode::Global => "global",
        }
    }
}

/// One registry record — the on-disk `<addr-sanitized>.json` payload describing
/// a single running HTTP MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpServerInfo {
    pub pid: u32,
    pub addr: String,
    pub mode: HttpMode,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub project: Option<String>,
    /// Epoch milliseconds when the server started.
    pub started_at: u64,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub log_file: Option<String>,
    /// Linux: the `boot_id` of the boot the server's process started in. With
    /// [`Self::start_ticks`] it places the start on the boot clock, which
    /// setting the wall clock does not move ([`Self::with_process_start`]).
    /// Absent on other systems and in entries older builds wrote.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub boot_id: Option<String>,
    /// Linux: the clock ticks after that boot when the server's process
    /// started.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub start_ticks: Option<u64>,
}

impl HttpServerInfo {
    /// The entry with where its server's process start sits on the boot
    /// clock, as the OS reports it for `pid` now (Linux; nothing elsewhere).
    /// A server's entry is written moments after its process started, while
    /// that process holds the pid, so the start read is the server's own.
    #[must_use]
    pub fn with_process_start(mut self) -> Self {
        let start = describe(self.pid, lookup_budget()).and_then(|known| known.boot_start);
        self.boot_id = start.as_ref().map(|start| start.boot_id.clone());
        self.start_ticks = start.map(|start| start.ticks);
        self
    }

    /// Where the entry says its server's process start sits on the boot
    /// clock, when it says.
    fn boot_start(&self) -> Option<BootStart> {
        Some(BootStart {
            boot_id: self.boot_id.clone()?,
            ticks: self.start_ticks?,
        })
    }
}

/// Resolve the global registry directory (see module docs for precedence).
/// Does NOT create it — call [`ensure_registry_dir`] for that.
#[must_use]
pub fn registry_dir() -> PathBuf {
    if let Some(explicit) = std::env::var_os(CODEGRAPH_HTTP_REGISTRY_DIR) {
        let raw = PathBuf::from(explicit);
        if !raw.as_os_str().is_empty() {
            return raw;
        }
    }
    base_state_dir().join("codegraph").join("http")
}

#[cfg(unix)]
fn base_state_dir() -> PathBuf {
    if let Some(xdg) = non_empty_env("XDG_STATE_HOME") {
        return PathBuf::from(xdg);
    }
    if let Some(home) = non_empty_env("HOME") {
        return PathBuf::from(home).join(".local").join("state");
    }
    // Last resort: a temp-dir bucket so we never write to `/`.
    std::env::temp_dir().join("codegraph-state")
}

#[cfg(windows)]
fn base_state_dir() -> PathBuf {
    if let Some(local) = non_empty_env("LOCALAPPDATA") {
        return PathBuf::from(local);
    }
    if let Some(profile) = non_empty_env("USERPROFILE") {
        return PathBuf::from(profile).join("AppData").join("Local");
    }
    std::env::temp_dir().join("codegraph-state")
}

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|value| !value.is_empty())
}

/// Create the registry directory (idempotent) and return it.
pub fn ensure_registry_dir() -> Result<PathBuf> {
    let dir = registry_dir();
    fs::create_dir_all(&dir)
        .with_context(|| format!("creating HTTP registry dir {}", dir.display()))?;
    Ok(dir)
}

/// Sanitize a bind address into a filesystem-safe stem: `:` and `/` (and any
/// other separator) become `_`, so `0.0.0.0:12025` → `0.0.0.0_12025` and
/// `[::1]:8111` → `[__1]_8111`. Deterministic and reversible-enough for humans.
#[must_use]
pub fn sanitize_addr(addr: &str) -> String {
    addr.chars()
        .map(|c| match c {
            ':' | '/' | '\\' => '_',
            other => other,
        })
        .collect()
}

/// Absolute path of the registry file for `addr` under `dir`.
#[must_use]
pub fn registry_file(dir: &Path, addr: &str) -> PathBuf {
    dir.join(format!("{}.json", sanitize_addr(addr)))
}

/// Current epoch milliseconds (0 on a pre-1970 clock, never panics).
#[must_use]
pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Write (create/overwrite) the registry entry for `info.addr`. Creates the
/// registry dir if needed. Atomic-ish: writes a temp file then renames over the
/// final path so a concurrent reader never sees a partial record.
pub fn write_entry(info: &HttpServerInfo) -> Result<PathBuf> {
    let dir = ensure_registry_dir()?;
    let path = registry_file(&dir, &info.addr);
    let payload = format!("{}\n", serde_json::to_string_pretty(info)?);
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    fs::write(&tmp, &payload).with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, &path).with_context(|| format!("publishing {}", path.display()))?;
    Ok(path)
}

/// Read a single registry entry by addr, if present and parseable.
#[must_use]
pub fn read_entry(addr: &str) -> Option<HttpServerInfo> {
    let path = registry_file(&registry_dir(), addr);
    read_entry_file(&path)
}

fn read_entry_file(path: &Path) -> Option<HttpServerInfo> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str::<HttpServerInfo>(raw.trim()).ok()
}

/// List EVERY registry entry (live or stale) without pruning. Sorted by addr for
/// deterministic output.
#[must_use]
pub fn list_entries() -> Vec<HttpServerInfo> {
    let dir = registry_dir();
    let Ok(read) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out: Vec<HttpServerInfo> = read
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "json"))
        .filter_map(|p| read_entry_file(&p))
        .collect();
    out.sort_by(|a, b| a.addr.cmp(&b.addr));
    out
}

/// Prune every registry entry whose pid is no longer alive (self-heal). Returns
/// the addrs that were pruned. A live entry is never touched.
pub fn prune_dead() -> Vec<String> {
    let dir = registry_dir();
    let Ok(read) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut pruned = Vec::new();
    for path in read
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "json"))
    {
        match read_entry_file(&path) {
            Some(info) if is_process_alive(info.pid) => {}
            Some(info) => {
                if fs::remove_file(&path).is_ok() {
                    pruned.push(info.addr);
                }
            }
            None => {
                // Unparseable/corrupt file: remove it so it stops shadowing a
                // future healthy entry for the same addr.
                let _ = fs::remove_file(&path);
            }
        }
    }
    pruned.sort();
    pruned
}

/// List entries after pruning dead ones — the canonical "what is running now".
#[must_use]
pub fn live_entries() -> Vec<HttpServerInfo> {
    prune_dead();
    list_entries()
}

/// Return the LIVE entry bound to `addr`, pruning it first if its pid is dead.
/// `None` means no live server currently holds `addr`.
#[must_use]
pub fn live_entry_for(addr: &str) -> Option<HttpServerInfo> {
    let info = read_entry(addr)?;
    if is_process_alive(info.pid) {
        Some(info)
    } else {
        remove_entry(addr);
        None
    }
}

/// Remove the registry entry for `addr` (best-effort; a missing file is already
/// the desired end state). Returns true when a file was removed.
pub fn remove_entry(addr: &str) -> bool {
    let path = registry_file(&registry_dir(), addr);
    fs::remove_file(path).is_ok()
}

/// How much later than its entry's `started_at` a server's process may have
/// started and still be that server, for an entry or a process off the boot
/// clock. Every entry is written after its server's process started; the
/// slack covers start times the OS reports in whole seconds (`ps`, and
/// Linux's boot time) and small clock adjustments.
pub const START_SLACK: Duration = Duration::from_secs(2);

/// What the live process an entry names is, as [`entry_holder`] judged it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryHolder {
    /// The server the entry registered, as far as the OS shows: a CodeGraph
    /// HTTP server whose start, when both the entry and the OS place it on
    /// the boot clock, is the one the entry recorded, and otherwise, when the
    /// OS reports its start time, no later than [`START_SLACK`] after the
    /// entry's `started_at`.
    Server,
    /// Provably not the server the entry registered.
    NotServer(NotServer),
    /// The OS said nothing about the process. Never evidence either way.
    Unknown,
}

/// Why the process an entry names is not the server the entry registered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotServer {
    /// It runs another program, or CodeGraph in a role other than an HTTP
    /// server. `runs` is what the OS says it runs, printable, when it says.
    OtherProgram { runs: Option<String> },
    /// It runs a CodeGraph HTTP server that started at `started_at` (epoch
    /// milliseconds; 0 when the OS gives no time), later than the entry's
    /// server did: in another boot, at another tick of the same boot, or past
    /// the slack after the entry's `started_at`.
    StartedLater { started_at: u64 },
}

/// What the live process `info` names is: what the OS says about it, within
/// [`lookup_budget`], judged against the entry.
#[must_use]
pub fn entry_holder(info: &HttpServerInfo) -> EntryHolder {
    judge_entry(info, describe(info.pid, lookup_budget()).as_ref())
}

/// [`entry_holder`] for a process the OS described as `description`.
fn judge_entry(info: &HttpServerInfo, description: Option<&ProcessDescription>) -> EntryHolder {
    match classify(description, ServerRole::Http) {
        HolderKind::Unknown => EntryHolder::Unknown,
        HolderKind::Other => EntryHolder::NotServer(NotServer::OtherProgram {
            runs: description.and_then(what_it_runs),
        }),
        HolderKind::CodeGraphServer => {
            let started = description.and_then(|known| known.started_at);
            let later = match (
                info.boot_start(),
                description.and_then(|known| known.boot_start.as_ref()),
            ) {
                // One boot and one tick are one process; the wall clock, which
                // Linux's start times are derived from, has no say.
                (Some(recorded), Some(running)) => recorded != *running,
                _ => started_past_slack(info, started),
            };
            if later {
                EntryHolder::NotServer(NotServer::StartedLater {
                    started_at: started.map_or(0, millis_since_epoch),
                })
            } else {
                EntryHolder::Server
            }
        }
    }
}

/// Whether `started`, when the OS reports it, is later than [`START_SLACK`]
/// after the entry's `started_at`.
fn started_past_slack(info: &HttpServerInfo, started: Option<SystemTime>) -> bool {
    let latest = UNIX_EPOCH
        .checked_add(Duration::from_millis(info.started_at))
        .and_then(|recorded| recorded.checked_add(START_SLACK));
    matches!((started, latest), (Some(started), Some(latest)) if started > latest)
}

/// `time` in epoch milliseconds (0 before 1970).
fn millis_since_epoch(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}

/// The entries of servers that may be running: [`live_entries`] without those
/// whose process is provably not the server they registered
/// ([`EntryHolder::NotServer`]). Such an entry stays on disk until
/// `http stop` removes it; one whose process the OS says nothing about is kept
/// in the list.
#[must_use]
pub fn running_entries() -> Vec<HttpServerInfo> {
    running_among(live_entries(), entry_holder)
}

/// The `entries` that `judge` does not find provably held by another process.
fn running_among(
    entries: Vec<HttpServerInfo>,
    judge: impl Fn(&HttpServerInfo) -> EntryHolder,
) -> Vec<HttpServerInfo> {
    entries
        .into_iter()
        .filter(|info| !matches!(judge(info), EntryHolder::NotServer(_)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    // The registry dir is process-global env state; serialize env-mutating tests.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct TempRegistry {
        dir: PathBuf,
        _guard: MutexGuard<'static, ()>,
        prev: Option<std::ffi::OsString>,
    }

    impl TempRegistry {
        fn new(label: &str) -> Self {
            let guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = std::env::temp_dir().join(format!(
                "cg-http-reg-{label}-{}-{}",
                std::process::id(),
                now_millis()
            ));
            fs::create_dir_all(&dir).unwrap();
            let prev = std::env::var_os(CODEGRAPH_HTTP_REGISTRY_DIR);
            // SAFETY: guarded by ENV_LOCK; single-threaded within the guard.
            unsafe { std::env::set_var(CODEGRAPH_HTTP_REGISTRY_DIR, &dir) };
            Self {
                dir,
                _guard: guard,
                prev,
            }
        }
    }

    impl Drop for TempRegistry {
        fn drop(&mut self) {
            // SAFETY: guarded by ENV_LOCK for the guard's lifetime.
            unsafe {
                match &self.prev {
                    Some(v) => std::env::set_var(CODEGRAPH_HTTP_REGISTRY_DIR, v),
                    None => std::env::remove_var(CODEGRAPH_HTTP_REGISTRY_DIR),
                }
            }
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn sample(addr: &str, pid: u32, mode: HttpMode) -> HttpServerInfo {
        HttpServerInfo {
            pid,
            addr: addr.to_string(),
            mode,
            project: None,
            started_at: 1_700_000_000_000,
            version: "0.0.0-test".to_string(),
            log_file: Some("/tmp/x.log".to_string()),
            boot_id: None,
            start_ticks: None,
        }
    }

    #[test]
    fn sanitize_addr_replaces_colon_and_slash() {
        assert_eq!(sanitize_addr("0.0.0.0:12025"), "0.0.0.0_12025");
        assert_eq!(sanitize_addr("127.0.0.1:8111"), "127.0.0.1_8111");
        assert_eq!(sanitize_addr("[::1]:8111"), "[__1]_8111");
        assert_eq!(sanitize_addr("a/b\\c:1"), "a_b_c_1");
    }

    #[test]
    fn registry_file_uses_sanitized_stem_and_json_ext() {
        let dir = Path::new("/state/http");
        assert_eq!(
            registry_file(dir, "0.0.0.0:12025"),
            Path::new("/state/http/0.0.0.0_12025.json")
        );
    }

    #[test]
    fn registry_dir_honors_explicit_override() {
        let _reg = TempRegistry::new("dir-override");
        let dir = registry_dir();
        assert!(
            dir.ends_with(_reg.dir.file_name().unwrap()),
            "explicit CODEGRAPH_HTTP_REGISTRY_DIR must win: {}",
            dir.display()
        );
    }

    #[test]
    fn http_server_info_roundtrips_through_json() {
        let info = HttpServerInfo {
            pid: 4242,
            addr: "127.0.0.1:19001".to_string(),
            mode: HttpMode::Pinned,
            project: Some("/home/u/proj".to_string()),
            started_at: 1_700_000_000_123,
            version: "1.2.3".to_string(),
            log_file: Some("/state/http/127.0.0.1_19001.log".to_string()),
            boot_id: Some("0b5d4a4e-4b38-4f4e-9a49-3c7f0e9b8f10".to_string()),
            start_ticks: Some(123_456),
        };
        let json = serde_json::to_string(&info).unwrap();
        assert!(
            json.contains("\"mode\":\"pinned\""),
            "mode lowercases: {json}"
        );
        assert!(
            json.contains("\"bootId\":\"0b5d4a4e-4b38-4f4e-9a49-3c7f0e9b8f10\"")
                && json.contains("\"startTicks\":123456"),
            "the boot clock fields are camelCase: {json}"
        );
        let back: HttpServerInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(info, back);
    }

    /// An entry an older build wrote has no boot clock fields, and one off
    /// the boot clock writes none.
    #[test]
    fn an_entry_without_boot_clock_fields_reads_and_writes_without_them() {
        let older =
            r#"{"pid":7,"addr":"127.0.0.1:1","mode":"global","startedAt":1,"version":"0.56.2"}"#;
        let info: HttpServerInfo = serde_json::from_str(older).unwrap();
        assert_eq!((info.boot_id.as_deref(), info.start_ticks), (None, None));
        let json = serde_json::to_string(&info).unwrap();
        assert!(
            !json.contains("bootId") && !json.contains("startTicks"),
            "{json}"
        );
    }

    #[test]
    fn global_mode_serializes_lowercase() {
        let info = sample("0.0.0.0:9", 1, HttpMode::Global);
        let json = serde_json::to_string(&info).unwrap();
        assert!(json.contains("\"mode\":\"global\""), "{json}");
    }

    #[test]
    fn write_then_read_roundtrips() {
        let _reg = TempRegistry::new("write-read");
        let info = sample("127.0.0.1:19001", std::process::id(), HttpMode::Pinned);
        write_entry(&info).unwrap();
        let back = read_entry("127.0.0.1:19001").expect("entry present after write");
        assert_eq!(back, info);
    }

    #[test]
    fn prune_removes_dead_pid_entry_keeps_live() {
        let _reg = TempRegistry::new("prune");
        // Live: our own pid.
        let live = sample("127.0.0.1:19001", std::process::id(), HttpMode::Pinned);
        write_entry(&live).unwrap();
        // Dead: pid 0 is never alive on unix/windows liveness checks. Use a very
        // high unlikely-to-exist pid too for belt-and-suspenders.
        let dead = sample("127.0.0.1:19002", pick_dead_pid(), HttpMode::Global);
        write_entry(&dead).unwrap();

        let pruned = prune_dead();
        assert!(
            pruned.contains(&"127.0.0.1:19002".to_string()),
            "dead entry must be pruned: {pruned:?}"
        );
        assert!(
            read_entry("127.0.0.1:19002").is_none(),
            "dead entry file must be gone"
        );
        assert!(
            read_entry("127.0.0.1:19001").is_some(),
            "live entry must survive prune"
        );
    }

    #[test]
    fn live_entry_for_prunes_dead_and_returns_none() {
        let _reg = TempRegistry::new("live-for");
        let dead = sample("127.0.0.1:19003", pick_dead_pid(), HttpMode::Global);
        write_entry(&dead).unwrap();
        assert!(
            live_entry_for("127.0.0.1:19003").is_none(),
            "a dead entry must not be reported as a live conflict"
        );
        assert!(
            read_entry("127.0.0.1:19003").is_none(),
            "live_entry_for must have pruned the dead entry"
        );
    }

    #[test]
    fn live_entry_for_returns_live() {
        let _reg = TempRegistry::new("live-yes");
        let live = sample("127.0.0.1:19004", std::process::id(), HttpMode::Pinned);
        write_entry(&live).unwrap();
        let got = live_entry_for("127.0.0.1:19004").expect("live entry reported");
        assert_eq!(got.pid, std::process::id());
    }

    #[test]
    fn list_entries_sorted_by_addr() {
        let _reg = TempRegistry::new("list-sorted");
        write_entry(&sample(
            "127.0.0.1:19010",
            std::process::id(),
            HttpMode::Global,
        ))
        .unwrap();
        write_entry(&sample(
            "127.0.0.1:19002",
            std::process::id(),
            HttpMode::Global,
        ))
        .unwrap();
        let addrs: Vec<String> = list_entries().into_iter().map(|i| i.addr).collect();
        assert_eq!(addrs, vec!["127.0.0.1:19002", "127.0.0.1:19010"]);
    }

    #[test]
    fn remove_entry_deletes_file() {
        let _reg = TempRegistry::new("remove");
        write_entry(&sample(
            "127.0.0.1:19005",
            std::process::id(),
            HttpMode::Pinned,
        ))
        .unwrap();
        assert!(remove_entry("127.0.0.1:19005"));
        assert!(read_entry("127.0.0.1:19005").is_none());
    }

    /// A pid that is (almost certainly) not alive: try a very high pid; if by
    /// cosmic chance it is alive, fall back to 0 which liveness always rejects.
    fn pick_dead_pid() -> u32 {
        let candidate = 4_000_000_000u32;
        if is_process_alive(candidate) {
            0
        } else {
            candidate
        }
    }

    #[test]
    fn http_mode_as_str_matches_lowercase_variants() {
        assert_eq!(HttpMode::Pinned.as_str(), "pinned");
        assert_eq!(HttpMode::Global.as_str(), "global");
    }

    #[test]
    fn now_millis_is_nonzero_and_monotonic_enough() {
        let a = now_millis();
        assert!(a > 0);
        let b = now_millis();
        assert!(b >= a);
    }

    #[test]
    fn read_entry_absent_addr_returns_none() {
        let _reg = TempRegistry::new("read-absent");
        assert!(read_entry("127.0.0.1:65000").is_none());
    }

    #[test]
    fn live_entries_prunes_dead_and_returns_only_live() {
        let _reg = TempRegistry::new("live-entries");
        write_entry(&sample(
            "127.0.0.1:19020",
            std::process::id(),
            HttpMode::Pinned,
        ))
        .unwrap();
        write_entry(&sample(
            "127.0.0.1:19021",
            pick_dead_pid(),
            HttpMode::Global,
        ))
        .unwrap();
        let live = live_entries();
        let addrs: Vec<String> = live.into_iter().map(|i| i.addr).collect();
        assert_eq!(addrs, vec!["127.0.0.1:19020".to_string()]);
    }

    #[test]
    fn prune_dead_removes_unparseable_files() {
        let reg = TempRegistry::new("prune-corrupt");
        let corrupt = reg.dir.join("garbage.json");
        fs::write(&corrupt, b"{ not valid json").unwrap();
        prune_dead();
        assert!(!corrupt.exists(), "corrupt registry file must be removed");
    }

    #[test]
    fn list_entries_empty_when_registry_dir_missing() {
        let _reg = TempRegistry::new("list-empty");
        let _ = fs::remove_dir_all(&_reg.dir);
        assert!(list_entries().is_empty());
        assert!(prune_dead().is_empty());
    }

    #[test]
    fn remove_entry_missing_returns_false() {
        let _reg = TempRegistry::new("remove-missing");
        assert!(!remove_entry("127.0.0.1:65001"));
    }

    #[test]
    fn ensure_registry_dir_creates_the_directory() {
        let _reg = TempRegistry::new("ensure-dir");
        let _ = fs::remove_dir_all(&_reg.dir);
        let dir = ensure_registry_dir().unwrap();
        assert!(dir.exists());
    }

    #[test]
    fn registry_dir_ignores_empty_override_env() {
        let guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var_os(CODEGRAPH_HTTP_REGISTRY_DIR);
        // SAFETY: guarded by ENV_LOCK; single-threaded within the guard.
        unsafe { std::env::set_var(CODEGRAPH_HTTP_REGISTRY_DIR, "") };
        let dir = registry_dir();
        assert!(
            dir.ends_with("http"),
            "empty override falls back: {}",
            dir.display()
        );
        // SAFETY: guarded by ENV_LOCK.
        unsafe {
            match prev {
                Some(v) => std::env::set_var(CODEGRAPH_HTTP_REGISTRY_DIR, v),
                None => std::env::remove_var(CODEGRAPH_HTTP_REGISTRY_DIR),
            }
        }
        drop(guard);
    }

    /// When the entries of the judgement tests say their server started.
    const RECORDED: u64 = 1_700_000_000_000;

    /// What a background HTTP server runs (`spawn_detached_http`).
    const HTTP_SERVER: &[&str] = &[
        "/usr/local/bin/codegraph",
        "serve",
        "--http",
        "--http-addr",
        "127.0.0.1:19030",
    ];

    /// An entry recorded at [`RECORDED`], naming a pid that is not this
    /// process's: judging an entry never checks the pid's liveness.
    fn recorded() -> HttpServerInfo {
        let pid = std::process::id().wrapping_add(1).max(1);
        let mut info = sample("127.0.0.1:19030", pid, HttpMode::Global);
        info.started_at = RECORDED;
        info
    }

    /// What the OS says about the process `info` names.
    fn described(
        info: &HttpServerInfo,
        exe: &str,
        argv: Option<&[&str]>,
        started_at: Option<u64>,
    ) -> ProcessDescription {
        ProcessDescription {
            pid: info.pid,
            exe_name: Some(exe.to_string()),
            command_line: argv.map(|argv| {
                crate::process_identity::CommandLine::Argv(
                    argv.iter()
                        .map(|argument| (*argument).to_string())
                        .collect(),
                )
            }),
            short_name: None,
            started_at: started_at.map(|millis| UNIX_EPOCH + Duration::from_millis(millis)),
            boot_start: None,
        }
    }

    #[test]
    fn a_codegraph_http_server_that_started_before_its_entry_is_the_server() {
        let info = recorded();
        for started in [Some(RECORDED - 10_000), Some(RECORDED), None] {
            let description = described(&info, "codegraph", Some(HTTP_SERVER), started);
            assert_eq!(
                judge_entry(&info, Some(&description)),
                EntryHolder::Server,
                "started at {started:?}"
            );
        }
    }

    #[test]
    fn a_server_that_started_later_than_its_entry_allows_is_another_process() {
        let info = recorded();
        let slack = u64::try_from(START_SLACK.as_millis()).unwrap();
        let within = described(
            &info,
            "codegraph",
            Some(HTTP_SERVER),
            Some(RECORDED + slack),
        );
        assert_eq!(judge_entry(&info, Some(&within)), EntryHolder::Server);
        let later = RECORDED + slack + 1;
        let reused = EntryHolder::NotServer(NotServer::StartedLater { started_at: later });
        let after = described(&info, "codegraph", Some(HTTP_SERVER), Some(later));
        assert_eq!(judge_entry(&info, Some(&after)), reused);
        // Windows reports no arguments, so any codegraph process passes for
        // an HTTP server there; its start time still tells it from the one
        // the entry registered.
        let windows = described(&info, "codegraph.exe", None, Some(later));
        assert_eq!(judge_entry(&info, Some(&windows)), reused);
    }

    /// A boot id for the judgement tests.
    const BOOT: &str = "6f1d3c1e-2d6b-4a55-8f3e-1b2a3c4d5e6f";

    /// `description` placed on the boot clock at `ticks` of `boot`.
    fn on_the_boot_clock(
        mut description: ProcessDescription,
        boot: &str,
        ticks: u64,
    ) -> ProcessDescription {
        description.boot_start = Some(BootStart {
            boot_id: boot.to_string(),
            ticks,
        });
        description
    }

    /// [`recorded`], with its server's start at tick 4200 of [`BOOT`].
    fn recorded_on_the_boot_clock() -> HttpServerInfo {
        let mut info = recorded();
        info.boot_id = Some(BOOT.to_string());
        info.start_ticks = Some(4_200);
        info
    }

    /// When the entry and the OS both place the start on the boot clock, the
    /// boot and the tick decide. A wall clock set an hour forward since the
    /// server registered, which moves the start time Linux reports, leaves it
    /// the server; another tick or another boot is another process.
    #[test]
    fn a_start_on_the_boot_clock_is_judged_by_its_boot_and_tick() {
        let info = recorded_on_the_boot_clock();
        let judged = |boot: &str, ticks: u64, started: u64| {
            let running = described(&info, "codegraph", Some(HTTP_SERVER), Some(started));
            judge_entry(&info, Some(&on_the_boot_clock(running, boot, ticks)))
        };
        assert_eq!(
            judged(BOOT, 4_200, RECORDED + 3_600_000),
            EntryHolder::Server
        );
        assert_eq!(judged(BOOT, 4_200, RECORDED), EntryHolder::Server);
        let later = EntryHolder::NotServer(NotServer::StartedLater {
            started_at: RECORDED,
        });
        assert_eq!(judged(BOOT, 4_201, RECORDED), later);
        assert_eq!(judged("another-boot", 4_200, RECORDED), later);
        let untimed = on_the_boot_clock(
            described(&info, "codegraph", Some(HTTP_SERVER), None),
            BOOT,
            9_000,
        );
        assert_eq!(
            judge_entry(&info, Some(&untimed)),
            EntryHolder::NotServer(NotServer::StartedLater { started_at: 0 })
        );
    }

    /// An entry or a process off the boot clock is judged by the wall clock:
    /// an entry an older build wrote, or a system with no boot clock.
    #[test]
    fn an_entry_or_a_process_off_the_boot_clock_is_judged_by_the_wall_clock() {
        let late = RECORDED + u64::try_from(START_SLACK.as_millis()).unwrap() + 1;
        let later = EntryHolder::NotServer(NotServer::StartedLater { started_at: late });
        let older = recorded();
        let running = on_the_boot_clock(
            described(&older, "codegraph", Some(HTTP_SERVER), Some(late)),
            BOOT,
            4_200,
        );
        assert_eq!(judge_entry(&older, Some(&running)), later);
        let stamped = recorded_on_the_boot_clock();
        let off_clock = described(&stamped, "codegraph", Some(HTTP_SERVER), Some(late));
        assert_eq!(judge_entry(&stamped, Some(&off_clock)), later);
        let on_time = described(&stamped, "codegraph", Some(HTTP_SERVER), Some(RECORDED));
        assert_eq!(judge_entry(&stamped, Some(&on_time)), EntryHolder::Server);
    }

    /// The OS's own answers on Linux: an entry this process registered with
    /// its start on the boot clock stays its server though its `startedAt` is
    /// years older than the process, as a wall clock set forward since the
    /// registration makes it look. Without those fields the same entry is a
    /// server that started later.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn a_linux_entry_on_the_boot_clock_outlasts_a_wall_clock_set_forward() {
        let mut stamped =
            sample("127.0.0.1:19050", std::process::id(), HttpMode::Global).with_process_start();
        assert!(
            stamped.boot_id.is_some() && stamped.start_ticks.is_some(),
            "{stamped:?}"
        );
        stamped.started_at = RECORDED;
        assert_eq!(entry_holder(&stamped), EntryHolder::Server);
        let unstamped = HttpServerInfo {
            boot_id: None,
            start_ticks: None,
            ..stamped
        };
        assert!(
            matches!(
                entry_holder(&unstamped),
                EntryHolder::NotServer(NotServer::StartedLater { .. })
            ),
            "{:?}",
            entry_holder(&unstamped)
        );
    }

    /// Other systems register no start on the boot clock.
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    #[test]
    fn other_systems_register_no_start_on_the_boot_clock() {
        let stamped =
            sample("127.0.0.1:19051", std::process::id(), HttpMode::Global).with_process_start();
        assert_eq!((stamped.boot_id, stamped.start_ticks), (None, None));
    }

    #[test]
    fn a_pid_that_runs_another_program_or_role_is_not_the_server() {
        let info = recorded();
        let sleeper = described(&info, "sleep", Some(&["sleep", "300"]), Some(RECORDED));
        assert_eq!(
            judge_entry(&info, Some(&sleeper)),
            EntryHolder::NotServer(NotServer::OtherProgram {
                runs: Some("sleep 300".to_string())
            })
        );
        let daemon_argv: &[&str] = &["codegraph", "serve", "--mcp", "--path", "/p"];
        let daemon = described(&info, "codegraph", Some(daemon_argv), Some(RECORDED));
        assert_eq!(
            judge_entry(&info, Some(&daemon)),
            EntryHolder::NotServer(NotServer::OtherProgram {
                runs: Some("codegraph serve --mcp --path /p".to_string())
            })
        );
    }

    #[test]
    fn a_pid_the_os_says_nothing_about_is_unknown() {
        assert_eq!(judge_entry(&recorded(), None), EntryHolder::Unknown);
    }

    #[test]
    fn an_entry_dated_past_what_the_clock_holds_is_judged_without_overflow() {
        let mut info = recorded();
        info.started_at = u64::MAX;
        let description = described(&info, "codegraph", Some(HTTP_SERVER), Some(RECORDED));
        assert_eq!(judge_entry(&info, Some(&description)), EntryHolder::Server);
    }

    #[test]
    fn only_a_pid_provably_held_by_another_process_leaves_the_running_list() {
        let entries = ["127.0.0.1:1", "127.0.0.1:2", "127.0.0.1:3", "127.0.0.1:4"]
            .map(|addr| sample(addr, 7, HttpMode::Global))
            .to_vec();
        let running = running_among(entries, |info| match info.addr.as_str() {
            "127.0.0.1:1" => EntryHolder::Server,
            "127.0.0.1:2" => EntryHolder::Unknown,
            "127.0.0.1:3" => EntryHolder::NotServer(NotServer::OtherProgram { runs: None }),
            _ => EntryHolder::NotServer(NotServer::StartedLater { started_at: 1 }),
        });
        let addrs: Vec<&str> = running.iter().map(|info| info.addr.as_str()).collect();
        assert_eq!(addrs, ["127.0.0.1:1", "127.0.0.1:2"]);
    }

    /// A live process that is not CodeGraph, ended when dropped.
    struct Unrelated(std::process::Child);

    impl Unrelated {
        fn start() -> Self {
            #[cfg(unix)]
            let mut command = std::process::Command::new("sleep");
            #[cfg(unix)]
            command.arg("60");
            #[cfg(windows)]
            let mut command = std::process::Command::new("ping");
            #[cfg(windows)]
            command.args(["-n", "60", "127.0.0.1"]);
            let child = command
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("start an unrelated process");
            Self(child)
        }
    }

    impl Drop for Unrelated {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn running_entries_leave_out_a_pid_given_to_another_process_and_keep_its_entry() {
        let _reg = TempRegistry::new("running");
        let unrelated = Unrelated::start();
        // This process, as a server registered just now.
        let mut server = sample("127.0.0.1:19040", std::process::id(), HttpMode::Global);
        server.started_at = now_millis();
        write_entry(&server).unwrap();
        // Another program at the pid of a gone server.
        let mut other = sample("127.0.0.1:19041", unrelated.0.id(), HttpMode::Global);
        other.started_at = now_millis();
        write_entry(&other).unwrap();
        // An entry recorded long before this process started.
        let older = sample("127.0.0.1:19042", std::process::id(), HttpMode::Global);
        write_entry(&older).unwrap();

        assert_eq!(entry_holder(&server), EntryHolder::Server);
        assert!(
            matches!(
                entry_holder(&other),
                EntryHolder::NotServer(NotServer::OtherProgram { runs: Some(_) })
            ),
            "{:?}",
            entry_holder(&other)
        );
        assert!(
            matches!(
                entry_holder(&older),
                EntryHolder::NotServer(NotServer::StartedLater { .. })
            ),
            "{:?}",
            entry_holder(&older)
        );
        let addrs: Vec<String> = running_entries().into_iter().map(|i| i.addr).collect();
        assert_eq!(addrs, ["127.0.0.1:19040"]);
        assert_eq!(read_entry("127.0.0.1:19041"), Some(other));
        assert_eq!(read_entry("127.0.0.1:19042"), Some(older));
    }
}
