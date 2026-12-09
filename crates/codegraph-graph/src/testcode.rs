//! Whether a symbol is test code: one answer for the surfaces that tell test
//! callers, implementors or uses apart from production ones. A port of
//! upstream `src/graph/test-code.ts` (#3265, #3343).
//!
//! Three readings, cheapest first:
//!
//! - the file path, by [`is_test_file`], the engine's wide predicate: tests,
//!   and the examples, samples, fixtures and benchmarks of a project's layout;
//! - the qualified name, by [`is_test_scope`]: a nested `Tests` class, a
//!   `tests` scope the extractor names;
//! - for Rust, the source. A `#[cfg(test)] mod tests { … }` lives inside
//!   `src/`, and the extractor mints no node for a module and prefixes no name
//!   declared in one, so only the source shows that a symbol is inside it. The
//!   same holds for the module's out-of-line form, `src/store/tests.rs` behind
//!   a `#[cfg(test)] mod tests;` in `src/store.rs`, which only the parent
//!   shows.
//!
//! The Rust readings parse a file with tree-sitter-rust. A module is a
//! `mod_item`, and its `cfg` an `attribute_item` before it (other attributes
//! and comments may sit between them). A test `cfg` is `#[cfg(test)]`, or
//! `#[cfg(all(…))]` with `test` as one of its conditions; `not(test)` is
//! neither. A symbol is inside a test module when its first line is below the
//! module's `mod` line and not below its closing brace, at any depth of items.
//! A module file is test code when a parent declares it at its top level under
//! a test `cfg` (`name.rs` or `name/mod.rs` by `mod name;` in `dir.rs`,
//! `dir/mod.rs`, `dir/lib.rs` or `dir/main.rs`), or plainly from a file that
//! is itself test code, at most [`MAX_MODULE_DEPTH`] parents up. Only a file
//! name Rust can declare is a module (`odd(name.rs` never is), and
//! `mod r#type;` loads `type.rs`. A `#[path]` declaration and one inside an
//! inline block are not followed.
//!
//! The caller supplies the reader. It hands back a project file's source only
//! when the file may be read: inside the project, and the same as the index
//! holds. A file it does not hand back, or one above [`MAX_PARSE_BYTES`], is
//! judged by its path and qualified name alone, never from other bytes.

use std::collections::HashMap;
use std::sync::LazyLock;

use codegraph_core::types::{Language, Node};
use codegraph_extract::lang::spec_for_language;
use regex::Regex;
use tree_sitter::{Node as SyntaxNode, Parser, Tree};

use crate::branch_guards::MAX_PARSE_BYTES;
use crate::dead_code::is_test_scope;
use crate::query::scoring::is_test_file;

/// How many parents up a plain `mod name;` chain is followed (upstream's
/// depth limit).
pub const MAX_MODULE_DEPTH: usize = 4;

/// A test `cfg` attribute, its whitespace removed: `#[cfg(test)]`, or `test`
/// as one condition of `#[cfg(all(…))]`.
static CFG_TEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^#\[cfg\((?:test\)|all\((?:.*,)?test[,)])").expect("cfg(test) pattern is valid")
});

/// `node` is test code. `read` hands back a project file's source when it may
/// be read; see the module docs. To judge several nodes, keep one
/// [`TestCode`], which reads and parses each file once.
pub fn is_test_code<S: AsRef<str>>(node: &Node, read: impl FnMut(&str) -> Option<S>) -> bool {
    TestCode::new(read).is_test_code(node)
}

/// `line` (1-based) of a Rust `source` is inside a module declared under a
/// test `cfg`.
pub fn in_cfg_test_module(source: &str, line: i64) -> bool {
    RustModules::of(source).is_some_and(|modules| modules.encloses(line))
}

/// `file_path` (project-relative, `/`-separated) is a Rust module file a
/// parent declares under a test `cfg`, read through `read`.
pub fn in_cfg_test_file<S: AsRef<str>>(
    file_path: &str,
    read: impl FnMut(&str) -> Option<S>,
) -> bool {
    TestCode::new(read).in_cfg_test_file(file_path)
}

/// The test-code reading over one reader: each file is read and parsed at
/// most once, and each node judged once, for as long as it is kept.
pub struct TestCode<R> {
    read: R,
    files: HashMap<String, Option<RustModules>>,
    verdicts: HashMap<String, bool>,
}

impl<R, S> TestCode<R>
where
    R: FnMut(&str) -> Option<S>,
    S: AsRef<str>,
{
    pub fn new(read: R) -> Self {
        Self {
            read,
            files: HashMap::new(),
            verdicts: HashMap::new(),
        }
    }

    /// `node` is test code (the module docs).
    pub fn is_test_code(&mut self, node: &Node) -> bool {
        if let Some(&verdict) = self.verdicts.get(&node.id) {
            return verdict;
        }
        let verdict = self.judge(node);
        self.verdicts.insert(node.id.clone(), verdict);
        verdict
    }

    /// `file_path` is a Rust module file a parent declares under a test
    /// `cfg` (the module docs).
    pub fn in_cfg_test_file(&mut self, file_path: &str) -> bool {
        self.declared_under_cfg_test(&file_path.replace('\\', "/"), 0)
    }

    fn judge(&mut self, node: &Node) -> bool {
        if is_test_file(&node.file_path) {
            return true;
        }
        if !node.qualified_name.is_empty() && is_test_scope(&node.qualified_name) {
            return true;
        }
        if node.language != Language::Rust {
            return false;
        }
        let path = node.file_path.replace('\\', "/");
        if self
            .modules(&path)
            .is_some_and(|modules| modules.encloses(node.start_line))
        {
            return true;
        }
        self.declared_under_cfg_test(&path, 0)
    }

    fn declared_under_cfg_test(&mut self, file_path: &str, depth: usize) -> bool {
        if depth > MAX_MODULE_DEPTH {
            return false;
        }
        let mut parts: Vec<&str> = file_path.split('/').collect();
        let base = parts.pop().unwrap_or_default();
        if !base.ends_with(".rs") || base == "lib.rs" || base == "main.rs" {
            return false;
        }
        let name = if base == "mod.rs" {
            parts.pop().unwrap_or_default()
        } else {
            &base[..base.len() - ".rs".len()]
        };
        if !is_identifier(name) || parts.is_empty() {
            return false;
        }
        let dir = parts.join("/");
        for owner in [
            format!("{dir}.rs"),
            format!("{dir}/mod.rs"),
            format!("{dir}/lib.rs"),
            format!("{dir}/main.rs"),
        ] {
            let declared = self
                .modules(&owner)
                .and_then(|modules| modules.declared.get(name).copied());
            match declared {
                Some(Declared::UnderCfgTest) => return true,
                Some(Declared::Plainly) if self.declared_under_cfg_test(&owner, depth + 1) => {
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    /// The modules of `path`, read and parsed on first use; `None` when the
    /// reader does not hand the file back, or it is too large or does not
    /// parse.
    fn modules(&mut self, path: &str) -> Option<&RustModules> {
        if !self.files.contains_key(path) {
            let found = (self.read)(path).and_then(|source| RustModules::of(source.as_ref()));
            self.files.insert(path.to_string(), found);
        }
        self.files.get(path).and_then(Option::as_ref)
    }
}

/// `^[A-Za-z_][A-Za-z0-9_]*$`: a name a `mod` declaration can carry.
fn is_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// How a file declares an out-of-line module at its top level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Declared {
    UnderCfgTest,
    Plainly,
}

/// What one Rust file says about its modules.
#[derive(Debug, Default)]
struct RustModules {
    /// `(mod line, closing-brace line)`, 1-based, of each inline module under
    /// a test `cfg`.
    test_blocks: Vec<(i64, i64)>,
    /// The out-of-line modules declared at the top level, by name; under a
    /// test `cfg` when any declaration of the name is.
    declared: HashMap<String, Declared>,
}

impl RustModules {
    /// The modules of `source`; `None` when it is above [`MAX_PARSE_BYTES`]
    /// or does not parse.
    fn of(source: &str) -> Option<Self> {
        if source.len() > MAX_PARSE_BYTES {
            return None;
        }
        let mut modules = Self::default();
        // No `mod` anywhere: no module to read, and no parse.
        if !source.contains("mod") {
            return Some(modules);
        }
        let tree = parse(source)?;
        let root = tree.root_node();
        let mut cursor = root.walk();
        // Items only: the file's own, and those of each inline module.
        let mut lists: Vec<SyntaxNode<'_>> = vec![root];
        while let Some(list) = lists.pop() {
            let items: Vec<SyntaxNode<'_>> = list.named_children(&mut cursor).collect();
            for item in items {
                if item.kind() != "mod_item" {
                    continue;
                }
                if let Some(body) = item.child_by_field_name("body") {
                    if closes_with(body, "}") && attributes_of(item, source).cfg_test {
                        modules.test_blocks.push((
                            item.start_position().row as i64 + 1,
                            item.end_position().row as i64 + 1,
                        ));
                    }
                    lists.push(body);
                } else if list.kind() == "source_file" && closes_with(item, ";") {
                    modules.record_declaration(item, source);
                }
            }
        }
        Some(modules)
    }

    fn record_declaration(&mut self, item: SyntaxNode<'_>, source: &str) {
        let attributes = attributes_of(item, source);
        // `#[path = "…"]` loads another file than `name.rs`.
        if attributes.path {
            return;
        }
        let Some(name) = item.child_by_field_name("name") else {
            return;
        };
        let name = &source[name.byte_range()];
        let name = name.strip_prefix("r#").unwrap_or(name);
        let declared = self
            .declared
            .entry(name.to_string())
            .or_insert(Declared::Plainly);
        if attributes.cfg_test {
            *declared = Declared::UnderCfgTest;
        }
    }

    fn encloses(&self, line: i64) -> bool {
        self.test_blocks
            .iter()
            .any(|&(first, last)| line > first && line <= last)
    }
}

fn parse(source: &str) -> Option<Tree> {
    let spec = spec_for_language(Language::Rust)?;
    let mut parser = Parser::new();
    parser
        .set_language(&spec.tree_sitter_language_for_source(source))
        .ok()?;
    parser.parse(source, None)
}

/// `node`'s last child is a real `token` (not one the parser made up to
/// recover), so its extent is where it truly ends.
fn closes_with(node: SyntaxNode<'_>, token: &str) -> bool {
    node.child(node.child_count().saturating_sub(1))
        .is_some_and(|last| last.kind() == token && !last.is_missing())
}

#[derive(Debug, Default, Clone, Copy)]
struct Attributes {
    cfg_test: bool,
    path: bool,
}

/// The attributes written right before `item`, comments between them
/// skipped.
fn attributes_of(item: SyntaxNode<'_>, source: &str) -> Attributes {
    let mut found = Attributes::default();
    let mut sibling = item.prev_sibling();
    while let Some(node) = sibling {
        match node.kind() {
            "attribute_item" => {
                let text: String = source[node.byte_range()]
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect();
                found.cfg_test |= CFG_TEST.is_match(&text);
                found.path |= text.starts_with("#[path=");
            }
            "line_comment" | "block_comment" => {}
            _ => break,
        }
        sibling = node.prev_sibling();
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn reader<'a>(files: &'a [(&'a str, &'a str)]) -> impl FnMut(&str) -> Option<&'a str> + 'a {
        move |path| {
            files
                .iter()
                .find(|(name, _)| *name == path)
                .map(|(_, source)| *source)
        }
    }

    fn rust_node(file_path: &str, start_line: i64) -> Node {
        Node {
            id: format!("function:{file_path}:{start_line}"),
            kind: codegraph_core::types::NodeKind::Function,
            name: "f".to_string(),
            qualified_name: "f".to_string(),
            file_path: file_path.to_string(),
            language: Language::Rust,
            start_line,
            end_line: start_line,
            start_column: 0,
            end_column: 0,
            docstring: None,
            signature: None,
            visibility: None,
            is_exported: false,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        }
    }

    // Upstream `rust-cfg-test-file.test.ts`.

    #[test]
    fn reads_the_parent_of_name_rs_and_name_mod_rs_alike() {
        let files = [(
            "src/store.rs",
            "pub fn a() {}\n\n#[cfg(test)]\nmod tests;\n",
        )];
        assert!(in_cfg_test_file("src/store/tests.rs", reader(&files)));
        assert!(in_cfg_test_file("src/store/tests/mod.rs", reader(&files)));
    }

    #[test]
    fn reads_a_mod_rs_or_crate_root_parent() {
        let mod_rs = [(
            "src/store/mod.rs",
            "#[cfg(test)]\n#[allow(unused)]\npub(crate) mod tests;\n",
        )];
        assert!(in_cfg_test_file("src/store/tests.rs", reader(&mod_rs)));
        let lib_rs = [(
            "src/lib.rs",
            "#[cfg(all(test, feature = \"x\"))]\nmod tests;\n",
        )];
        assert!(in_cfg_test_file("src/tests.rs", reader(&lib_rs)));
    }

    #[test]
    fn follows_a_plain_module_down_from_a_test_module_file() {
        let files = [
            ("src/store.rs", "#[cfg(test)]\nmod tests;\n"),
            ("src/store/tests/mod.rs", "mod fixtures;\n"),
        ];
        assert!(in_cfg_test_file(
            "src/store/tests/fixtures.rs",
            reader(&files)
        ));
    }

    #[test]
    fn is_not_fooled_by_a_plain_a_not_test_or_a_nested_declaration() {
        let plain = [("src/store.rs", "mod tests;\n")];
        assert!(!in_cfg_test_file("src/store/tests.rs", reader(&plain)));
        let not_test = [("src/store.rs", "#[cfg(not(test))]\nmod real;\n")];
        assert!(!in_cfg_test_file("src/store/real.rs", reader(&not_test)));
        let nested = [(
            "src/store.rs",
            "mod inner {\n    #[cfg(test)]\n    mod tests;\n}\n",
        )];
        assert!(!in_cfg_test_file("src/store/tests.rs", reader(&nested)));
        let other = [("src/store.rs", "#[cfg(test)]\nmod tests;\nmod other;\n")];
        assert!(!in_cfg_test_file("src/store/other.rs", reader(&other)));
        assert!(!in_cfg_test_file("src/lib.rs", reader(&[])));
    }

    // Upstream `rust-test-file-names.test.ts`.

    #[test]
    fn a_file_named_like_no_identifier_is_no_module() {
        for odd in [
            "src/store/odd(name.rs",
            "src/store/x).rs",
            "src/store/[x.rs",
            "src/store/+x.rs",
            "src/store/a.b.rs",
            "src/store/my-mod/mod.rs",
        ] {
            // No parent is even read for it.
            let reads = RefCell::new(0);
            let read = |_: &str| {
                *reads.borrow_mut() += 1;
                Some("#[cfg(test)]\nmod tests;\n")
            };
            assert!(!in_cfg_test_file(odd, read), "{odd}");
            assert_eq!(reads.into_inner(), 0, "{odd}");
        }
    }

    #[test]
    fn reads_a_raw_identifier_declaration() {
        let files = [("src/store.rs", "#[cfg(test)]\nmod r#type;\n")];
        assert!(in_cfg_test_file("src/store/type.rs", reader(&files)));
    }

    // The rest of the rules.

    #[test]
    fn follows_four_plain_parents_and_no_fifth() {
        let four = [
            ("src/m.rs", "#[cfg(test)]\nmod t;\n"),
            ("src/m/t.rs", "mod a;\n"),
            ("src/m/t/a.rs", "mod b;\n"),
            ("src/m/t/a/b.rs", "mod c;\n"),
            ("src/m/t/a/b/c.rs", "mod x;\n"),
        ];
        assert!(in_cfg_test_file("src/m/t/a/b/c/x.rs", reader(&four)));
        let five = [
            ("src/m.rs", "#[cfg(test)]\nmod t;\n"),
            ("src/m/t.rs", "mod a;\n"),
            ("src/m/t/a.rs", "mod b;\n"),
            ("src/m/t/a/b.rs", "mod c;\n"),
            ("src/m/t/a/b/c.rs", "mod d;\n"),
            ("src/m/t/a/b/c/d.rs", "mod x;\n"),
        ];
        assert!(in_cfg_test_file("src/m/t/a/b/c/d.rs", reader(&five)));
        assert!(!in_cfg_test_file("src/m/t/a/b/c/d/x.rs", reader(&five)));
    }

    #[test]
    fn a_path_declaration_is_not_followed() {
        let files = [(
            "src/store.rs",
            "#[cfg(test)]\n#[path = \"other.rs\"]\nmod tests;\n",
        )];
        assert!(!in_cfg_test_file("src/store/tests.rs", reader(&files)));
    }

    #[test]
    fn a_line_inside_an_inline_test_module_is_test_code() {
        let source = concat!(
            "pub fn a() {}\n",                                 // 1
            "#[cfg(test)]\n",                                  // 2
            "#[allow(unused)]\n",                              // 3
            "// helpers below\n",                              // 4
            "mod tests {\n",                                   // 5
            "    fn b() {}\n",                                 // 6
            "    mod deeper {\n",                              // 7
            "        fn c() {}\n",                             // 8
            "    }\n",                                         // 9
            "}\n",                                             // 10
            "pub fn d() {}\n",                                 // 11
            "#[cfg(all(feature = \"x\", test))] mod more {\n", // 12
            "    fn e() {}\n",                                 // 13
            "}\n",                                             // 14
            "mod outer {\n",                                   // 15
            "    #[cfg(test)]\n",                              // 16
            "    mod inner {\n",                               // 17
            "        fn f() {}\n",                             // 18
            "    }\n",                                         // 19
            "}\n",                                             // 20
        );
        for (line, inside) in [
            (1, false),
            (5, false),
            (6, true),
            (8, true),
            (10, true),
            (11, false),
            (13, true),
            (15, false),
            (18, true),
            (20, false),
        ] {
            assert_eq!(in_cfg_test_module(source, line), inside, "line {line}");
        }
    }

    #[test]
    fn a_not_test_module_or_a_test_function_is_no_test_module() {
        let source = concat!(
            "#[cfg(not(test))]\n",
            "mod real {\n",
            "    fn a() {}\n",
            "}\n",
            "#[cfg(test)]\n",
            "fn helper() {\n",
            "    let x = 1;\n",
            "}\n",
            "#[cfg(any(test, feature = \"x\"))]\n",
            "mod either {\n",
            "    fn b() {}\n",
            "}\n",
        );
        for line in 1..=12 {
            assert!(!in_cfg_test_module(source, line), "line {line}");
        }
    }

    #[test]
    fn a_module_whose_braces_do_not_close_is_no_test_module() {
        let source = "#[cfg(test)]\nmod tests {\n    fn a() {}\n";
        assert!(!in_cfg_test_module(source, 3));
    }

    #[test]
    fn a_source_above_the_parse_limit_is_judged_by_path() {
        let mut source = String::from("#[cfg(test)]\nmod tests {\n    fn a() {}\n}\n");
        assert!(in_cfg_test_module(&source, 3));
        source.push_str(&"// pad\n".repeat(MAX_PARSE_BYTES / 7 + 1));
        assert!(source.len() > MAX_PARSE_BYTES);
        assert!(!in_cfg_test_module(&source, 3));
        let mut parent = String::from("#[cfg(test)]\nmod tests;\n");
        parent.push_str(&"// pad\n".repeat(MAX_PARSE_BYTES / 7 + 1));
        let files = [("src/store.rs", parent.as_str())];
        assert!(!in_cfg_test_file("src/store/tests.rs", reader(&files)));
    }

    #[test]
    fn is_test_code_reads_the_path_the_qualified_name_and_the_rust_source() {
        let mut example = rust_node("examples/demo/src/main.rs", 1);
        assert!(is_test_code(&example, reader(&[])));
        example.file_path = "src/main.rs".to_string();
        example.qualified_name = "Widget::tests::helper".to_string();
        assert!(is_test_code(&example, reader(&[])));

        let files = [
            (
                "src/store.rs",
                "pub fn a() {}\n#[cfg(test)]\nmod tests;\n#[cfg(test)]\nmod inline {\n    fn b() {}\n}\n",
            ),
            ("src/store/tests.rs", "fn c() {}\n"),
        ];
        assert!(!is_test_code(&rust_node("src/store.rs", 1), reader(&files)));
        assert!(is_test_code(&rust_node("src/store.rs", 6), reader(&files)));
        assert!(is_test_code(
            &rust_node("src/store/tests.rs", 1),
            reader(&files)
        ));
        // Unread files are judged by path alone.
        assert!(!is_test_code(&rust_node("src/store.rs", 6), reader(&[])));
        assert!(!is_test_code(
            &rust_node("src/store/tests.rs", 1),
            reader(&[])
        ));
        // Only Rust reads its source.
        let mut python = rust_node("src/store.rs", 6);
        python.language = Language::Python;
        assert!(!is_test_code(&python, reader(&files)));
    }

    #[test]
    fn one_reading_reads_and_parses_each_file_once() {
        let files = [
            (
                "src/store.rs",
                "pub fn a() {}\n#[cfg(test)]\nmod tests;\n#[cfg(test)]\nmod inline {\n    fn b() {}\n    fn c() {}\n}\n",
            ),
            ("src/store/tests.rs", "fn d() {}\nfn e() {}\n"),
        ];
        let reads = RefCell::new(Vec::<String>::new());
        let mut tests = TestCode::new(|path: &str| {
            reads.borrow_mut().push(path.to_string());
            reader(&files)(path)
        });
        for (path, line, test) in [
            ("src/store.rs", 1, false),
            ("src/store.rs", 6, true),
            ("src/store.rs", 7, true),
            ("src/store/tests.rs", 1, true),
            ("src/store/tests.rs", 2, true),
        ] {
            assert_eq!(
                tests.is_test_code(&rust_node(path, line)),
                test,
                "{path}:{line}"
            );
        }
        let mut reads = reads.into_inner();
        let all = reads.len();
        reads.sort();
        reads.dedup();
        assert_eq!(all, reads.len(), "a file read twice: {reads:?}");
    }

    /// This module is production code, so the engine's test predicates must
    /// not read its file as a test. A file they match is ranked down and left
    /// out of explore, and the resolver's test-suite rule, which needs
    /// `is_test_path`, drops a production file's references into it, so
    /// `callers TestCode` would find none.
    #[test]
    fn this_module_file_is_no_test_to_the_engine() {
        let own = file!().replace('\\', "/");
        assert!(own.ends_with(".rs"), "{own}");
        assert!(!is_test_file(&own), "scoring::is_test_file({own})");
        assert!(
            !codegraph_core::file_class::is_test_path(&own),
            "file_class::is_test_path({own})"
        );
    }
}
