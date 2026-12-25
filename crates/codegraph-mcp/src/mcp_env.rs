//! What the MCP front ends read from the environment for the answers they
//! give, once per process: the rmcp handler and the hand-rolled server call
//! these, the CLI's own commands never do. A daemon reads them in its own
//! process, so every session it serves gets the value the daemon started
//! with; a session proxied to it reads its own answer cap only for the
//! refusals it gives itself ([`crate::tool_error_call_result`]), and never
//! reads the node id mode.

use std::ffi::OsStr;
use std::sync::OnceLock;

use crate::engine::{AnswerOptions, DEFAULT_MCP_ANSWER_BYTES};

/// The variable that overrides [`DEFAULT_MCP_ANSWER_BYTES`].
pub(crate) const MAX_OUTPUT_BYTES_ENV: &str = "CODEGRAPH_MCP_MAX_OUTPUT_BYTES";

/// The smallest answer cap the variable may set.
const OUTPUT_CAP_MIN: usize = 4_096;

/// The largest answer cap the variable may set.
const OUTPUT_CAP_MAX: usize = 1_048_576;

/// The answer cap `raw`, the variable's value, sets: unset is the default;
/// a whole number of bytes from [`OUTPUT_CAP_MIN`] to [`OUTPUT_CAP_MAX`],
/// surrounding spaces aside, is that cap. Anything else, an empty value
/// included, is the warning a session prints before it uses the default.
fn parse_output_cap(raw: Option<&OsStr>) -> Result<usize, String> {
    let Some(raw) = raw else {
        return Ok(DEFAULT_MCP_ANSWER_BYTES);
    };
    raw.to_str()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|cap| (OUTPUT_CAP_MIN..=OUTPUT_CAP_MAX).contains(cap))
        .ok_or_else(|| {
            format!(
                "[CodeGraph MCP] {MAX_OUTPUT_BYTES_ENV}={raw:?} is not a whole number of bytes from {OUTPUT_CAP_MIN} to {OUTPUT_CAP_MAX}; using {DEFAULT_MCP_ANSWER_BYTES}."
            )
        })
}

/// The most bytes of text an MCP tool answer of this process holds, its
/// notices included ([`crate::engine::cap_answer`]): read from
/// [`MAX_OUTPUT_BYTES_ENV`] the first time it is asked for. A value it cannot
/// use is said once on stderr, and the default applies.
pub(crate) fn output_cap() -> usize {
    static CAP: OnceLock<usize> = OnceLock::new();
    *CAP.get_or_init(
        || match parse_output_cap(std::env::var_os(MAX_OUTPUT_BYTES_ENV).as_deref()) {
            Ok(cap) => cap,
            Err(warning) => {
                eprintln!("{warning}");
                DEFAULT_MCP_ANSWER_BYTES
            }
        },
    )
}

/// The variable that says which symbol lines of an MCP answer name their
/// node id ([`NodeIds`]).
pub(crate) const NODE_IDS_ENV: &str = "CODEGRAPH_MCP_NODE_IDS";

/// Which symbol lines of an MCP answer end with ` · id: <id>`, the node id
/// `codegraph_node` takes as its `symbol` ([`NODE_IDS_ENV`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeIds {
    /// No line: what the CLI's answers name, and `off`.
    Off,
    /// The line of a symbol whose name the same answer shows for another
    /// symbol too, or more than one symbol of the index carries, files,
    /// imports and parameters aside: the default, `ambiguous`.
    Ambiguous,
    /// Every symbol line: `all`.
    All,
}

/// The mode `raw`, the variable's value, sets: unset is
/// [`NodeIds::Ambiguous`]; `off`, `ambiguous` and `all`, in lower case and
/// nothing around them, are their modes. Anything else is the warning a
/// session prints before it uses the default.
fn parse_node_ids(raw: Option<&OsStr>) -> Result<NodeIds, String> {
    let Some(raw) = raw else {
        return Ok(NodeIds::Ambiguous);
    };
    match raw.to_str() {
        Some("off") => Ok(NodeIds::Off),
        Some("ambiguous") => Ok(NodeIds::Ambiguous),
        Some("all") => Ok(NodeIds::All),
        _ => Err(format!(
            "[CodeGraph MCP] {NODE_IDS_ENV}={raw:?} is not off, ambiguous or all; using ambiguous."
        )),
    }
}

/// Which symbol lines of this process's MCP answers name their node id:
/// read from [`NODE_IDS_ENV`] the first time it is asked for. A value it
/// cannot use is said once on stderr, and [`NodeIds::Ambiguous`] applies.
pub(crate) fn node_ids() -> NodeIds {
    static IDS: OnceLock<NodeIds> = OnceLock::new();
    *IDS.get_or_init(
        || match parse_node_ids(std::env::var_os(NODE_IDS_ENV).as_deref()) {
            Ok(ids) => ids,
            Err(warning) => {
                eprintln!("{warning}");
                NodeIds::Ambiguous
            }
        },
    )
}

/// How this process's MCP answers fit their front end: [`output_cap`] bytes
/// and [`node_ids`].
pub(crate) fn answer_options() -> AnswerOptions {
    AnswerOptions {
        node_ids: node_ids(),
        ..AnswerOptions::mcp(output_cap())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(raw: &str) -> Result<usize, String> {
        parse_output_cap(Some(OsStr::new(raw)))
    }

    #[test]
    fn an_unset_variable_is_the_default() {
        assert_eq!(parse_output_cap(None), Ok(45_000));
    }

    #[test]
    fn a_whole_number_of_bytes_in_range_is_the_cap() {
        assert_eq!(parse("20000"), Ok(20_000));
        assert_eq!(parse(" 20000\n"), Ok(20_000));
        assert_eq!(parse("4096"), Ok(4_096));
        assert_eq!(parse("1048576"), Ok(1_048_576));
    }

    #[test]
    fn anything_else_is_a_warning_naming_the_value_and_the_default() {
        for raw in [
            "abc", "", "   ", "4095", "1048577", "-1", "20000.5", "20 000",
        ] {
            assert!(parse(raw).is_err(), "{raw:?} was taken");
        }
        assert_eq!(
            parse("abc"),
            Err("[CodeGraph MCP] CODEGRAPH_MCP_MAX_OUTPUT_BYTES=\"abc\" is not a whole number of bytes from 4096 to 1048576; using 45000.".to_string())
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_value_that_is_not_utf8_is_a_warning() {
        use std::os::unix::ffi::OsStrExt;
        assert!(parse_output_cap(Some(OsStr::from_bytes(b"20\xff00"))).is_err());
    }

    fn ids(raw: &str) -> Result<NodeIds, String> {
        parse_node_ids(Some(OsStr::new(raw)))
    }

    #[test]
    fn node_ids_mode_is_ambiguous_unless_the_variable_names_another() {
        assert_eq!(parse_node_ids(None), Ok(NodeIds::Ambiguous));
        assert_eq!(ids("off"), Ok(NodeIds::Off));
        assert_eq!(ids("ambiguous"), Ok(NodeIds::Ambiguous));
        assert_eq!(ids("all"), Ok(NodeIds::All));
    }

    #[test]
    fn node_ids_mode_it_cannot_use_is_a_warning_naming_the_value() {
        for raw in ["", "ALL", "Off", " all", "all ", "none", "true", "1"] {
            assert!(ids(raw).is_err(), "{raw:?} was taken");
        }
        assert_eq!(
            ids("ALL"),
            Err("[CodeGraph MCP] CODEGRAPH_MCP_NODE_IDS=\"ALL\" is not off, ambiguous or all; using ambiguous.".to_string())
        );
    }

    #[cfg(unix)]
    #[test]
    fn node_ids_a_value_that_is_not_utf8_is_a_warning() {
        use std::os::unix::ffi::OsStrExt;
        assert!(parse_node_ids(Some(OsStr::from_bytes(b"al\xffl"))).is_err());
    }
}
