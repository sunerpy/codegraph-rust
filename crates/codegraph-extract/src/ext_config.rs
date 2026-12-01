//! Reader for the PROJECT-SCOPED `codegraph.json` extension overrides:
//! `{"extensions": {".x": "lua"}}`. Keys normalized (dot stripped, lowercased);
//! languages parse via `Language` serde names (unknown skipped).
//!
//! The file read is ALWAYS the caller-supplied current-root
//! [`IndexPaths::extension_config`](codegraph_core::IndexPaths::extension_config)
//! path: nothing here walks the directory tree, consults the process working
//! directory, or reads another project's `codegraph.json`. The parsed result is
//! an immutable [`ExtensionOverrides`] value that the caller threads through
//! [`crate::ExtractOptions`], so two projects served by ONE process cannot see
//! each other's overrides and no cache can go stale.
//!
//! Absence and malformed content stay tolerant (empty overrides, logged), which
//! is the documented opt-in contract: a project with no `codegraph.json` behaves
//! byte-identically to a build without the feature.
//!
//! The file's `lua` object (custom Lua module loaders, #1617) is kept as
//! written, whatever its shape, and validated by [`crate::lua_loaders`]: a
//! mistyped one never costs the file its `extensions`.

use codegraph_core::IndexPaths;
use codegraph_core::types::Language;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Deserialize)]
struct CodegraphJson {
    #[serde(default)]
    extensions: BTreeMap<String, String>,
    /// The `lua` object as written ([`crate::lua_loaders`]).
    #[serde(default)]
    lua: Option<serde_json::Value>,
}

/// One project's parsed extension overrides: lowercased dot-free extension →
/// language. Empty when the project declares none.
///
/// Deterministic: the backing map is ordered, and the value is immutable once
/// built, so every consumer of the same `Arc` observes identical bytes.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ExtensionOverrides {
    map: BTreeMap<String, Language>,
    /// The project root the scope's paths are relative to, which tells a
    /// Shopify theme's JSON templates apart from other JSON (W4-LIQ-01,
    /// upstream #2393); `None` where there is no project to look in.
    project_root: Option<PathBuf>,
    /// The file's `lua` object as written, `None` when it has none.
    lua: Option<serde_json::Value>,
}

impl ExtensionOverrides {
    /// No overrides — the zero-config default.
    #[must_use]
    pub fn empty() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Every override, in extension order: a stable identity for the scope a
    /// scan ran under.
    pub fn entries(&self) -> impl Iterator<Item = (&str, Language)> + '_ {
        self.map
            .iter()
            .map(|(extension, language)| (extension.as_str(), *language))
    }

    /// Load the overrides declared by ONE project's current index root.
    ///
    /// Reads exactly `paths.extension_config()`. A missing file yields empty
    /// overrides; an unreadable or malformed file is tolerated as empty and
    /// logged, matching the opt-in contract.
    #[must_use]
    pub fn load_for_paths(paths: &IndexPaths) -> Arc<Self> {
        let loaded = Self::load_from_file(&paths.extension_config());
        Arc::new(Self {
            map: loaded.map.clone(),
            project_root: Some(paths.project().to_path_buf()),
            lua: loaded.lua.clone(),
        })
    }

    /// These overrides, read for paths relative to `project_root`.
    #[must_use]
    pub fn with_project_root(&self, project_root: &Path) -> Arc<Self> {
        Arc::new(Self {
            map: self.map.clone(),
            project_root: Some(project_root.to_path_buf()),
            lua: self.lua.clone(),
        })
    }

    /// The project root the scope's paths are relative to, if any.
    #[must_use]
    pub fn project_root(&self) -> Option<&Path> {
        self.project_root.as_deref()
    }

    /// The file's `lua` object as written, for [`crate::lua_loaders`].
    #[must_use]
    pub fn lua_block(&self) -> Option<&serde_json::Value> {
        self.lua.as_ref()
    }

    /// Load overrides from an explicit `codegraph.json` path. Exposed so a
    /// caller that already resolved the file (or a test fixture) can supply it
    /// directly; the tolerance rules are identical to [`Self::load_for_paths`].
    #[must_use]
    pub fn load_from_file(config_path: &Path) -> Arc<Self> {
        let Ok(contents) = codegraph_core::source_file::read_regular_to_string(
            config_path,
            codegraph_core::source_file::CONFIG_READ_LIMIT,
        ) else {
            return Self::empty();
        };
        Arc::new(Self::parse(&contents, config_path))
    }

    fn parse(contents: &str, config_path: &Path) -> Self {
        let parsed: CodegraphJson = match serde_json::from_str(contents) {
            Ok(parsed) => parsed,
            Err(error) => {
                tracing::warn!(
                    target: "codegraph_extract::ext_config",
                    path = %config_path.display(),
                    %error,
                    "ignoring malformed codegraph.json"
                );
                return Self::default();
            }
        };

        let mut map = BTreeMap::new();
        for (raw_ext, raw_lang) in parsed.extensions {
            let ext = normalize_ext(&raw_ext);
            if ext.is_empty() {
                continue;
            }
            match parse_language(&raw_lang) {
                Some(language) => {
                    map.insert(ext, language);
                }
                None => {
                    tracing::warn!(
                        target: "codegraph_extract::ext_config",
                        extension = %raw_ext,
                        language = %raw_lang,
                        "ignoring unknown language in codegraph.json extensions"
                    );
                }
            }
        }
        Self {
            map,
            project_root: None,
            lua: parsed.lua,
        }
    }

    /// `true` when the project declared no usable override.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// The override language for `ext` (lowercased, no leading dot), if any.
    #[must_use]
    pub fn language_for(&self, ext: &str) -> Option<Language> {
        self.map.get(ext).copied()
    }
}

fn normalize_ext(raw: &str) -> String {
    raw.trim().trim_start_matches('.').to_ascii_lowercase()
}

fn parse_language(raw: &str) -> Option<Language> {
    let language: Language =
        serde_json::from_value(serde_json::Value::String(raw.to_string())).ok()?;
    if language == Language::Unknown {
        return None;
    }
    Some(language)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overrides(json: &str) -> ExtensionOverrides {
        ExtensionOverrides::parse(json, Path::new("codegraph.json"))
    }

    #[test]
    fn parses_normalized_keys_and_known_languages() {
        let parsed = overrides(r#"{"extensions":{".MyExt":"lua","X":"go"}}"#);
        assert_eq!(parsed.language_for("myext"), Some(Language::Lua));
        assert_eq!(parsed.language_for("x"), Some(Language::Go));
        assert!(!parsed.is_empty());
    }

    #[test]
    fn skips_unknown_languages_and_empty_keys() {
        let parsed = overrides(r#"{"extensions":{".foo":"klingon",".":"lua","  ":"go"}}"#);
        assert_eq!(parsed.language_for("foo"), None);
        assert!(parsed.is_empty());
    }

    #[test]
    fn malformed_json_yields_empty_overrides() {
        assert!(overrides("{ not json ").is_empty());
    }

    /// The `lua` object is kept as written, whatever its shape, beside the
    /// extensions: a mistyped one never makes the file malformed.
    #[test]
    fn a_mistyped_lua_block_keeps_the_extensions() {
        for lua in [
            r#""Require""#,
            r#"["Require"]"#,
            r#"{"loaderFunctions": "Require"}"#,
            r#"{"loaderFunctions": [1, {"x": null}], "moduleRoots": {"a": 1}}"#,
            r#"{"unknown": true}"#,
        ] {
            let parsed = overrides(&format!(r#"{{"extensions":{{".x":"lua"}},"lua":{lua}}}"#));
            assert_eq!(parsed.language_for("x"), Some(Language::Lua), "{lua}");
            assert_eq!(
                parsed.lua_block(),
                Some(&serde_json::from_str::<serde_json::Value>(lua).unwrap()),
                "{lua}"
            );
        }
        assert_eq!(
            overrides(r#"{"extensions":{".x":"lua"}}"#).lua_block(),
            None
        );
    }

    #[test]
    fn missing_file_yields_empty_overrides() {
        let missing = std::env::temp_dir().join(format!(
            "codegraph-ext-missing-{}-{}/codegraph.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        assert!(ExtensionOverrides::load_from_file(&missing).is_empty());
    }

    /// The reader consults the caller's current-root path only.
    #[test]
    fn load_for_paths_reads_only_the_current_root_config() {
        let project = std::env::temp_dir().join(format!(
            "codegraph-ext-scoped-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(project.join(".codegraph")).unwrap();
        std::fs::write(
            project.join(".codegraph/codegraph.json"),
            r#"{"extensions":{".zz":"go"}}"#,
        )
        .unwrap();
        let paths = IndexPaths::resolve(&project, None).expect("resolve paths");
        std::fs::create_dir_all(paths.current_root()).unwrap();
        std::fs::write(
            paths.extension_config(),
            r#"{"extensions":{".zz":"lua"},"lua":{"moduleRoots":["Script"]}}"#,
        )
        .unwrap();

        let loaded = ExtensionOverrides::load_for_paths(&paths);
        assert_eq!(loaded.language_for("zz"), Some(Language::Lua));
        let lua = serde_json::json!({"moduleRoots": ["Script"]});
        assert_eq!(loaded.lua_block(), Some(&lua));
        assert_eq!(
            loaded.with_project_root(&project).lua_block(),
            Some(&lua),
            "the scope's project root keeps the lua block"
        );

        let _ = std::fs::remove_dir_all(&project);
    }

    /// A `codegraph.json` that is a FIFO reads as absent, without waiting for a
    /// writer that never comes.
    #[cfg(unix)]
    #[test]
    fn a_fifo_config_yields_empty_overrides_without_blocking() {
        let project = std::env::temp_dir().join(format!(
            "codegraph-ext-fifo-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&project).unwrap();
        let paths = IndexPaths::resolve(&project, None).expect("resolve paths");
        std::fs::create_dir_all(paths.current_root()).unwrap();
        let fifo = paths.extension_config();
        crate::test_fifo::make_fifo(&fifo);

        let loaded = crate::test_fifo::returns_without_blocking(
            "ExtensionOverrides::load_for_paths",
            &fifo,
            move || ExtensionOverrides::load_for_paths(&paths),
        );
        assert!(loaded.is_empty());
        assert_eq!(loaded.lua_block(), None);

        let _ = std::fs::remove_dir_all(&project);
    }
}
