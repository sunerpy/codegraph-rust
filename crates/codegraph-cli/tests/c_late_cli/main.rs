//! CLI tests of the C-late batch, in one test binary: on Windows every test
//! binary is linked on its own, so the batch's test files are modules of one
//! target instead of one binary each.

mod call_sites;
mod cycles;
#[cfg(unix)]
mod db_open_errors;
mod deprioritize_rules;
mod git_hardening;
mod implementations;
mod live_sync_stream;
mod local_only;
mod projectpath_proxied;
mod projectpath_walk;
mod qualified_lookup;
mod read_in_place;
mod reads_during_writes;
mod status_coverage;
#[cfg(windows)]
mod unc_spellings;
mod walk_support;
mod worktree_notice;
