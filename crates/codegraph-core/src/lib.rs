//! codegraph-core crate

pub mod collation;
pub mod config;
pub mod containment;
pub mod deprioritize;
pub mod display;
pub mod errors;
pub mod file_class;
pub mod freshness;
pub mod generated_header;
pub mod index_paths;
pub mod logger;
pub mod managed_file;
pub mod node_id;
pub mod project_path;
pub mod root_guard;
pub mod source_file;
#[cfg(all(test, unix))]
mod test_fifo;
pub mod traits;
pub mod types;
pub mod wsl;

pub use errors::{CodeGraphError, Result};
pub use index_paths::{IndexPaths, IndexPathsError};
