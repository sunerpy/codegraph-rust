pub mod binding_facts;
pub mod case_folded;
pub mod cfml_heads;
pub mod class_heads;
pub mod control_inputs;
pub mod cpp_dependents;
pub mod cpp_member_rows;
pub mod cpp_namespace_rows;
pub mod csharp_surfaces;
mod dart_chains;
pub mod dart_heads;
pub mod dart_libraries;
pub mod drupal_refs;
mod git;
pub mod git_pending;
pub mod go_heads;
mod godot_addons;
pub mod java_heads;
mod js_module_retry;
pub mod kotlin_surfaces;
pub mod laravel_routes;
mod link_state;
pub mod lua_modules;
pub mod member_surfaces;
mod migrate;
pub mod module_surfaces;
mod navigation;
pub mod objc_heads;
#[cfg(target_os = "macos")]
mod open_file_limit;
pub mod php_heads;
pub mod play_routes;
mod policy;
pub mod r_bindings;
pub mod rails_routes;
pub mod resolved_refs;
pub mod rn_bridges;
mod route_modules;
pub mod ruby_heads;
pub mod rust_crate_roots;
pub mod rust_modules;
pub mod rust_receivers;
pub mod scala_surfaces;
pub mod shopify_themes;
pub mod solidity_heads;
pub mod swift_heads;
mod sync;
pub mod terraform_wiring;
#[cfg(all(test, unix, feature = "test-hooks"))]
#[path = "../../codegraph-core/src/test_fifo.rs"]
mod test_fifo;
mod ts_typed_dependents;
pub mod vapor_routes;
mod watcher;
mod worktree;

#[cfg(feature = "test-hooks")]
pub use cpp_dependents::budget::test_hooks as cpp_lane_hooks;
pub use git::{
    DEFAULT_SYNC_HOOKS, GitHookName, GitHookResult, GitTracking, git_command, git_tracks,
    hide_console_window, install_git_sync_hooks, is_git_repo, is_sync_hook_installed,
    remove_git_sync_hooks,
};
#[cfg(feature = "test-hooks")]
pub use git_pending::test_hooks as git_pending_hooks;
pub use git_pending::{GIT_PENDING_KEY, GitIndexCapture, PendingSource, scope_fingerprint};
pub use link_state::{FOLLOWED_LINKS_KEY, record_followed_links};
pub use policy::{
    CODEGRAPH_NO_WATCH, WatchPolicy, live_services_refusal_reason, too_broad_root_reason,
    watch_disabled_reason,
};
pub use sync::{
    OutdatedUpgrade, PendingChanges, SyncCancellation, SyncEscalation, SyncNotices, SyncOutcome,
    SyncRebuild, SyncTimings, pending_full_inventory, pending_project_changes,
    pending_project_changes_detailed, sync_changed_paths, sync_project_once,
    sync_project_once_cancellable, sync_project_once_with_progress,
    sync_project_once_with_progress_timed, upgrade_outdated_index_once,
};
pub use watcher::{
    CODEGRAPH_WATCH_SENTINEL_MS, LOCK_RECOVERY_INTERVAL, PendingFile, ProjectWatcher, WatchHealth,
    WatchOptions, start_serve_watcher, watch_health, watch_options_for_project,
};
#[cfg(feature = "test-hooks")]
pub use watcher::{WatchHealthGuard, register_watch_health_for_tests};
pub use worktree::{
    GitBoundary, Reader, WorktreeIndexMismatch, borrowed_worktree, git_boundary_below,
    worktree_mismatch_notice, worktree_mismatch_warning,
};

/// Test-only: the ONE process-wide environment lock for this crate.
///
/// `HOME`, `CODEGRAPH_NO_WATCH`, and `CODEGRAPH_FORCE_WATCH` are process-global,
/// and `cargo test` runs this crate's unit tests as threads of ONE process. The
/// `policy` tests mutate all three; the `watcher` tests call
/// `ProjectWatcher::start`, which READS them through `watch_disabled_reason` and
/// returns `Ok(None)` when they say "don't watch". A watcher test that does not
/// hold this lock can therefore observe another test's `CODEGRAPH_NO_WATCH=1`
/// and get `None` back. Both sides must go through [`test_env::env_guard`].
#[cfg(test)]
pub(crate) mod test_env {
    use std::ffi::{OsStr, OsString};
    use std::sync::{Mutex, MutexGuard};

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    pub(crate) struct EnvGuard {
        _lock: MutexGuard<'static, ()>,
        saved: Vec<(String, Option<OsString>)>,
        expected: Vec<(String, Option<OsString>)>,
    }

    pub(crate) fn env_guard() -> EnvGuard {
        EnvGuard {
            _lock: ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()),
            saved: Vec::new(),
            expected: Vec::new(),
        }
    }

    impl EnvGuard {
        fn remember(&mut self, key: &str) {
            if !self.saved.iter().any(|(k, _)| k == key) {
                self.saved.push((key.to_string(), std::env::var_os(key)));
            }
        }

        fn expect(&mut self, key: &str, value: Option<OsString>) {
            match self.expected.iter_mut().find(|(k, _)| k == key) {
                Some(slot) => slot.1 = value,
                None => self.expected.push((key.to_string(), value)),
            }
        }

        pub(crate) fn set(&mut self, key: &str, value: impl AsRef<OsStr>) -> &mut Self {
            let value = value.as_ref().to_os_string();
            self.remember(key);
            // SAFETY: ENV_LOCK is held for this guard's whole lifetime, so no
            // other test thread of this crate reads or writes env concurrently.
            unsafe { std::env::set_var(key, &value) };
            self.expect(key, Some(value));
            self.assert_intact();
            self
        }

        pub(crate) fn remove(&mut self, key: &str) -> &mut Self {
            self.remember(key);
            // SAFETY: as in `set` — serialized by ENV_LOCK.
            unsafe { std::env::remove_var(key) };
            self.expect(key, None);
            self.assert_intact();
            self
        }

        /// Panic if a variable this guard wrote changed underneath it — the
        /// escape detector for an unlocked env mutation elsewhere.
        pub(crate) fn assert_intact(&self) {
            for (key, want) in &self.expected {
                assert_eq!(
                    &std::env::var_os(key),
                    want,
                    "env var {key} changed underneath this guard: another test \
                     mutated process-global env without holding the shared lock"
                );
            }
        }

        pub(crate) fn home_key() -> &'static str {
            if cfg!(windows) { "USERPROFILE" } else { "HOME" }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in self.saved.drain(..).rev() {
                match value {
                    // SAFETY: still holding ENV_LOCK; single-threaded here.
                    Some(v) => unsafe { std::env::set_var(&key, v) },
                    None => unsafe { std::env::remove_var(&key) },
                }
            }
        }
    }
}
