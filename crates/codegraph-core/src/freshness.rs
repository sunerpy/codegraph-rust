//! Whether a file on disk still holds what the index recorded for it.
//!
//! A [`FileRecord`] keeps the file's size, its mtime in whole milliseconds and
//! the sha256 of what indexing hashed: its text within the size limit, or the
//! size stamp of a file over it ([`SourceText::hash_input`]). The same size
//! and mtime mean the file is unchanged, with no read, as the sync fast path
//! decides ([`stat_matches`]). After a mismatch only the hash decides
//! ([`source_matches`]), so a file rewritten with the same bytes is still the
//! one the index holds. The MCP views and the CLI's `callers`, `callees` and
//! `impact` judge a file with these two checks.

use std::fs::Metadata;
use std::time::UNIX_EPOCH;

use crate::node_id::hash_content;
use crate::source_file::SourceText;
use crate::types::FileRecord;

/// `metadata`'s mtime in whole milliseconds since the Unix epoch, the unit a
/// file record keeps; `None` when the platform reports none, or one before
/// the epoch.
pub fn modified_millis(metadata: &Metadata) -> Option<i64> {
    let since_epoch = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(since_epoch.as_millis() as i64)
}

/// Whether `metadata` shows the size and millisecond mtime `record` keeps.
pub fn stat_matches(record: &FileRecord, metadata: &Metadata) -> bool {
    record.size == metadata.len() as i64
        && modified_millis(metadata).is_some_and(|mtime| mtime == record.modified_at)
}

/// Whether `source` hashes to the content hash `record` keeps. A file that is
/// not source (an MPEG transport stream named `.ts`) has nothing to hash and
/// never matches.
pub fn source_matches(record: &FileRecord, source: &SourceText) -> bool {
    source
        .hash_input()
        .is_some_and(|input| hash_content(&input) == record.content_hash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source_file::oversize_stamp;
    use crate::types::Language;
    use std::fs::{self, File};
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "cg-core-freshness-{label}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn record(metadata: &Metadata, hashed: &str) -> FileRecord {
        FileRecord {
            path: "src/a.ts".to_string(),
            content_hash: hash_content(hashed),
            language: Language::TypeScript,
            size: metadata.len() as i64,
            modified_at: modified_millis(metadata).expect("an mtime"),
            indexed_at: 0,
            node_count: 0,
            errors: Vec::new(),
            generated: false,
        }
    }

    #[test]
    fn the_same_size_and_millisecond_mtime_match_without_a_read() {
        let scratch = Scratch::new("stat");
        let path = scratch.0.join("a.ts");
        fs::write(&path, "export const a = 1;\n").unwrap();
        let metadata = fs::metadata(&path).unwrap();
        // The hash plays no part: the record's is of other text.
        let indexed = record(&metadata, "something else");
        assert!(stat_matches(&indexed, &metadata));

        let mut grown = indexed.clone();
        grown.size += 1;
        assert!(!stat_matches(&grown, &metadata));
        let mut touched = indexed.clone();
        touched.modified_at += 1;
        assert!(!stat_matches(&touched, &metadata));

        let later = SystemTime::now() + Duration::from_secs(5);
        File::options()
            .write(true)
            .open(&path)
            .and_then(|file| file.set_modified(later))
            .unwrap();
        assert!(!stat_matches(&indexed, &fs::metadata(&path).unwrap()));
    }

    #[test]
    fn the_hash_of_the_text_or_the_size_stamp_decides_after_a_mismatch() {
        let scratch = Scratch::new("hash");
        let path = scratch.0.join("a.ts");
        let text = "export const a = 1;\n";
        fs::write(&path, text).unwrap();
        let indexed = record(&fs::metadata(&path).unwrap(), text);
        assert!(source_matches(
            &indexed,
            &SourceText::Text(text.to_string())
        ));
        assert!(!source_matches(
            &indexed,
            &SourceText::Text("export const a = 2;\n".to_string())
        ));
        assert!(!source_matches(&indexed, &SourceText::MpegTransportStream));

        let mut oversize = indexed.clone();
        oversize.content_hash = hash_content(&oversize_stamp(4096));
        assert!(source_matches(&oversize, &SourceText::Oversize(4096)));
        assert!(!source_matches(&oversize, &SourceText::Oversize(4097)));
    }
}
