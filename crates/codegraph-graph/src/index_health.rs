//! What `codegraph status` and `codegraph_status` say about an index beyond
//! its counts: the indexed files whose symbols are missing, and the versions
//! that built it.
//!
//! The CLI and the MCP tool read the same stored rows and word the same
//! warnings, so the two cannot drift apart.

use codegraph_core::display::escape_name;
use codegraph_extract::engine::{MissingSymbols, missing_symbols};
use codegraph_store::{CURRENT_EXTRACTION_VERSION, EXTRACTION_VERSION_KEY, Store};

/// The `project_metadata` key of the CodeGraph version that built an index.
pub const INDEXED_WITH_VERSION_KEY: &str = "indexed_with_version";

/// Indexed files whose symbols are missing, grouped by what to do about them:
/// those whose content is current (upstream #2336), and those the index could
/// not read. Paths are sorted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilesMissingSymbols {
    /// Stored with no nodes and no recorded reason: the row was wiped, and a
    /// hash-based `sync` does not revisit it.
    pub needs_reindex: Vec<String>,
    /// A recorded parse failure left them without symbols.
    pub parse_errors: Vec<String>,
    /// The index could not read them, whatever their language.
    pub read_errors: Vec<String>,
}

impl FilesMissingSymbols {
    /// Classify the only rows that can be missing their symbols: those stored
    /// with no nodes or with recorded errors.
    pub fn of(store: &Store) -> rusqlite::Result<Self> {
        let mut health = Self::default();
        for file in store.files_without_nodes_or_with_errors()? {
            match missing_symbols(&file) {
                Some(MissingSymbols::NeedsReindex) => health.needs_reindex.push(file.path),
                Some(MissingSymbols::ParseError) => health.parse_errors.push(file.path),
                Some(MissingSymbols::ReadError) => health.read_errors.push(file.path),
                None => {}
            }
        }
        Ok(health)
    }

    /// One line per non-empty group: what is wrong, what to do, and up to
    /// three of the files, escaped. A hash-based `sync` does not revisit a row
    /// whose content is current, so a wiped row needs `codegraph index`.
    #[must_use]
    pub fn warnings(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let reindex = self.needs_reindex.len();
        if reindex > 0 {
            lines.push(format!(
                "{} {} symbols — run `codegraph index` to rebuild {}: {}",
                format_count(reindex),
                if reindex == 1 {
                    "file is missing its"
                } else {
                    "files are missing their"
                },
                if reindex == 1 { "it" } else { "them" },
                sample_paths(&self.needs_reindex)
            ));
        }
        let unparsed = self.parse_errors.len();
        if unparsed > 0 {
            lines.push(format!(
                "{} {} missing: {} — `codegraph files --json` shows the errors",
                format_count(unparsed),
                if unparsed == 1 {
                    "file could not be parsed, so its symbols are"
                } else {
                    "files could not be parsed, so their symbols are"
                },
                sample_paths(&self.parse_errors)
            ));
        }
        let unread = self.read_errors.len();
        if unread > 0 {
            lines.push(format!(
                "{} {} missing: {} — `codegraph files --json` shows the errors",
                format_count(unread),
                if unread == 1 {
                    "file could not be read, so its symbols are"
                } else {
                    "files could not be read, so their symbols are"
                },
                sample_paths(&self.read_errors)
            ));
        }
        lines
    }
}

/// The CodeGraph and extraction version an index records it was built with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexBuild {
    /// The CodeGraph version, when the index records one.
    pub version: Option<String>,
    /// The extraction version, when the index records a readable one.
    pub extraction_version: Option<u64>,
}

impl IndexBuild {
    pub fn of(store: &Store) -> rusqlite::Result<Self> {
        Ok(Self {
            version: store.get_project_metadata(INDEXED_WITH_VERSION_KEY)?,
            extraction_version: store
                .get_project_metadata(EXTRACTION_VERSION_KEY)?
                .and_then(|version| version.parse::<u64>().ok()),
        })
    }

    /// Whether a rebuild is recommended: the index holds files and records no
    /// extraction version, or one older than the running engine's.
    #[must_use]
    pub fn reindex_recommended(&self, has_files: bool) -> bool {
        has_files
            && self
                .extraction_version
                .is_none_or(|version| version < CURRENT_EXTRACTION_VERSION)
    }

    /// The engine that built the index, as upstream's
    /// `formatIndexBuildVersion` words it: `CodeGraph v<version> (extraction
    /// <n>)`, or `an earlier CodeGraph version (extraction <n>)` when the index
    /// records no version. The recorded version is escaped, so a value with a
    /// line break stays on its line.
    #[must_use]
    pub fn describe(&self) -> String {
        let extraction = self
            .extraction_version
            .map_or_else(|| "unknown".to_string(), |version| version.to_string());
        match self.version.as_deref() {
            None | Some("") => format!("an earlier CodeGraph version (extraction {extraction})"),
            Some(version) => format!(
                "CodeGraph v{} (extraction {extraction})",
                escape_name(version.strip_prefix('v').unwrap_or(version))
            ),
        }
    }
}

/// Up to three of `paths`, escaped, and how many more there are.
#[must_use]
pub fn sample_paths(paths: &[String]) -> String {
    let mut text = paths
        .iter()
        .take(3)
        .map(|path| escape_name(path))
        .collect::<Vec<_>>()
        .join(", ");
    if paths.len() > 3 {
        text.push_str(&format!(" (+{} more)", format_count(paths.len() - 3)));
    }
    text
}

/// `count` with a comma between each group of three digits, as the CLI
/// prints its counts.
fn format_count(count: usize) -> String {
    let digits = count.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(count: usize, prefix: &str) -> Vec<String> {
        (0..count).map(|n| format!("{prefix}{n}.ts")).collect()
    }

    #[test]
    fn a_healthy_index_has_no_warning() {
        assert!(FilesMissingSymbols::default().warnings().is_empty());
    }

    #[test]
    fn each_group_gets_one_line_in_the_singular_or_the_plural() {
        let one = FilesMissingSymbols {
            needs_reindex: paths(1, "w"),
            parse_errors: paths(1, "p"),
            read_errors: paths(1, "r"),
        };
        assert_eq!(
            one.warnings(),
            [
                "1 file is missing its symbols — run `codegraph index` to rebuild it: w0.ts",
                "1 file could not be parsed, so its symbols are missing: p0.ts — `codegraph files --json` shows the errors",
                "1 file could not be read, so its symbols are missing: r0.ts — `codegraph files --json` shows the errors",
            ]
        );
        let two = FilesMissingSymbols {
            needs_reindex: paths(2, "w"),
            parse_errors: paths(2, "p"),
            read_errors: paths(2, "r"),
        };
        assert_eq!(
            two.warnings(),
            [
                "2 files are missing their symbols — run `codegraph index` to rebuild them: w0.ts, w1.ts",
                "2 files could not be parsed, so their symbols are missing: p0.ts, p1.ts — `codegraph files --json` shows the errors",
                "2 files could not be read, so their symbols are missing: r0.ts, r1.ts — `codegraph files --json` shows the errors",
            ]
        );
    }

    #[test]
    fn a_line_names_three_files_escaped_and_counts_the_rest() {
        let mut read_errors = vec!["a\nb.ts".to_string()];
        read_errors.extend(paths(1_003, "r"));
        let line = FilesMissingSymbols {
            read_errors,
            ..FilesMissingSymbols::default()
        }
        .warnings()
        .remove(0);
        assert_eq!(
            line,
            format!(
                "1,004 files could not be read, so their symbols are missing: {}, r0.ts, r1.ts (+1,001 more) — `codegraph files --json` shows the errors",
                escape_name("a\nb.ts")
            )
        );
        assert!(!line.contains('\n'), "{line:?}");
    }

    #[test]
    fn counts_group_their_digits_in_threes() {
        for (count, text) in [
            (0, "0"),
            (7, "7"),
            (999, "999"),
            (1_000, "1,000"),
            (12_345, "12,345"),
            (1_234_567, "1,234,567"),
        ] {
            assert_eq!(format_count(count), text);
        }
    }

    #[test]
    fn a_build_is_described_as_upstream_words_it() {
        let build = |version: Option<&str>, extraction_version| IndexBuild {
            version: version.map(str::to_string),
            extraction_version,
        };
        assert_eq!(
            build(Some("0.57.1"), Some(24)).describe(),
            "CodeGraph v0.57.1 (extraction 24)"
        );
        assert_eq!(
            build(Some("v1.6.4"), Some(23)).describe(),
            "CodeGraph v1.6.4 (extraction 23)"
        );
        assert_eq!(
            build(None, Some(24)).describe(),
            "an earlier CodeGraph version (extraction 24)"
        );
        assert_eq!(
            build(Some(""), None).describe(),
            "an earlier CodeGraph version (extraction unknown)"
        );
        assert_eq!(
            build(Some("1.0\n**Running CodeGraph:** v9"), Some(24))
                .describe()
                .lines()
                .count(),
            1
        );
    }

    #[test]
    fn a_rebuild_is_recommended_for_an_older_or_unrecorded_extraction_only() {
        let build = |extraction_version| IndexBuild {
            version: None,
            extraction_version,
        };
        let current = CURRENT_EXTRACTION_VERSION;
        assert!(!build(Some(current)).reindex_recommended(true));
        assert!(!build(Some(current + 1)).reindex_recommended(true));
        assert!(build(Some(current - 1)).reindex_recommended(true));
        assert!(build(None).reindex_recommended(true));
        assert!(!build(None).reindex_recommended(false));
        assert!(!build(Some(current - 1)).reindex_recommended(false));
    }
}
