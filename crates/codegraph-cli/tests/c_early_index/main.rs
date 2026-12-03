//! Index, project-root and stored-name tests of the C-early batch, in one test
//! binary: on Windows every test binary is linked on its own, so the batch's
//! test files are modules of a few targets instead of one binary each.

#[cfg(unix)]
mod control_char_names;
mod database_binding;
mod init_lifecycle;
mod sensitive_roots;
mod skipped_summary;
#[cfg(unix)]
mod unreadable_source;
