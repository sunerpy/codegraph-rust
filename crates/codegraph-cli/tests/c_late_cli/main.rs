//! CLI tests of the C-late batch, in one test binary: on Windows every test
//! binary is linked on its own, so the batch's test files are modules of one
//! target instead of one binary each.

mod deprioritize_rules;
mod reads_during_writes;
