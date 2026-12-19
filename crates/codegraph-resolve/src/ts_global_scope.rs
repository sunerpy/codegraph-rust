//! Where a TypeScript or JavaScript file declares into the global scope
//! (upstream `scanGlobalScope` in `ambient-modules.ts`, `e97012eb` #2726),
//! and the supertypes a module can name without importing them.
//!
//! A script, a file with no top-level `import` or `export`, declares its top
//! level into the global scope; any file does so with the body of a
//! `declare global { … }` block. A module's own declarations, a namespace's
//! members and a `declare module` block's body are not global. A supertype
//! an ES module names bare without importing it is therefore its own
//! declaration or a global one: vscode's `extends Omit<…>` is TypeScript's
//! `Omit`, never `quickInput.ts`'s `export type Omit`.
//!
//! The scan reads tokens, never a tree: words, string and template literals,
//! regex literals and punctuation, each with the brace depth outside it, so a
//! brace in a string, a template, a regex or a comment moves nothing.

use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

use codegraph_core::types::Node;
use regex::Regex;

use crate::types::{RefView, ResolutionContext};

/// Where one file declares into the global scope.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct GlobalScopeScan {
    /// No top-level `import` or `export`, and no CommonJS export: the file's
    /// top level is the global scope.
    pub script: bool,
    /// `(line, column)` of every word at the global scope, 1-based lines and
    /// byte columns as a node's start is recorded: at a script's top level,
    /// and directly inside `declare global { … }`. A declaration starts at
    /// one of these exactly when it is a global one (its keyword:
    /// `interface`, `type`, `class`, `abstract`, `enum`, `function`, …).
    global_words: HashSet<(i64, i64)>,
}

impl GlobalScopeScan {
    /// The scan of `source` (`scanGlobalScope`; a CommonJS script's top
    /// level counts as its own, as upstream's `tsGlobalScope` reads it).
    pub(crate) fn of(source: &str) -> Self {
        let mut scan = scan_global_scope(source);
        if scan.script && crate::name_matcher::cjs_export_marker().is_match(source) {
            scan = Self::default();
        }
        scan
    }

    /// Whether a declaration starting at `line`/`column` is a global one.
    fn declares_globally_at(&self, line: i64, column: i64) -> bool {
        self.global_words.contains(&(line, column))
    }
}

/// A TypeScript or JavaScript source file, read as such (`TS_JS_FILE`, an
/// SFC's markup is not one).
fn is_ts_js_file(path: &str) -> bool {
    static TS_JS_FILE: OnceLock<Regex> = OnceLock::new();
    TS_JS_FILE
        .get_or_init(|| Regex::new(r"(?i)\.[cm]?[jt]sx?$").expect("ts/js file"))
        .is_match(path)
}

/// The global-scope scan of `file`, read once per file; `None` when the file
/// is unreadable.
fn global_scope_of(file: &str, context: &dyn ResolutionContext) -> Option<Arc<GlobalScopeScan>> {
    context
        .source_facts(file)
        .map(|facts| facts.ts_global_scope())
}

/// Whether `reference` is a supertype written as a bare name its ES module
/// doesn't import (upstream `isTsBareSupertype`).
fn is_bare_supertype(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    static NAME: OnceLock<Regex> = OnceLock::new();
    crate::types::is_inheritance_ref(reference.reference_kind)
        && crate::name_matcher::is_js_family(reference.language)
        && is_ts_js_file(&reference.file_path)
        && NAME
            .get_or_init(|| Regex::new(r"^[A-Za-z_$][0-9A-Za-z_$]*$").expect("bare name"))
            .is_match(&reference.reference_name)
        && !context
            .get_import_mappings(&reference.file_path, reference.language)
            .iter()
            .any(|mapping| mapping.local_name == reference.reference_name)
        && global_scope_of(&reference.file_path, context).is_some_and(|scan| !scan.script)
}

/// Whether `candidate` may be what a bare supertype in `reference`'s module
/// names (upstream `isTsSupertypeInScope`): a declaration of the module's
/// own, one in a file that is no TS/JS source or cannot be read, or a global
/// one.
fn is_in_scope(candidate: &Node, reference: &RefView, context: &dyn ResolutionContext) -> bool {
    candidate.file_path == reference.file_path
        || !is_ts_js_file(&candidate.file_path)
        || global_scope_of(&candidate.file_path, context).is_none_or(|scan| {
            scan.declares_globally_at(candidate.start_line, candidate.start_column)
        })
}

/// The `candidates` a supertype `reference` writes can mean: all of them,
/// unless it is a bare name its ES module doesn't import, which means only
/// the module's own declaration or a global one, never another module's or
/// a namespace's (upstream #2726). The scope is read per file here; the
/// whole-project global scope table replaces this body later, behind the
/// same entry.
pub(crate) fn ts_global_type_candidates(
    reference: &RefView,
    candidates: Vec<Arc<Node>>,
    context: &dyn ResolutionContext,
) -> Vec<Arc<Node>> {
    // Read only when a candidate is in another file: it scans the file.
    if !candidates
        .iter()
        .any(|candidate| candidate.file_path != reference.file_path)
        || !is_bare_supertype(reference, context)
    {
        return candidates;
    }
    candidates
        .into_iter()
        .filter(|candidate| is_in_scope(candidate, reference, context))
        .collect()
}

/// Whether `candidate`, in another file, is out of reach of a supertype
/// `reference` writes as a bare name its ES module doesn't import: neither
/// the module's own declaration nor a global one. The fallback that guesses
/// one candidate by its name in any case rejects it (upstream `matchFuzzy`,
/// #2726), as [`ts_global_type_candidates`] keeps exact matching from it.
pub(crate) fn is_out_of_scope_bare_supertype(
    candidate: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    candidate.file_path != reference.file_path
        && is_bare_supertype(reference, context)
        && !is_in_scope(candidate, reference, context)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Word,
    String,
    Template,
    Punct,
}

/// One token: its kind, its text (a string's contents, a template's or a
/// regex's nothing), its 1-based line, byte column and the brace depth
/// outside it (both braces of a block carry the depth the block sits at).
#[derive(Debug, Clone, Copy)]
struct Token<'s> {
    kind: Kind,
    text: &'s str,
    line: i64,
    column: i64,
    depth: usize,
}

/// Keywords after which a `/` starts a regex literal rather than a division.
const REGEX_AFTER_WORDS: [&str; 14] = [
    "return",
    "typeof",
    "case",
    "do",
    "else",
    "in",
    "of",
    "instanceof",
    "new",
    "delete",
    "void",
    "throw",
    "yield",
    "await",
];

fn is_word_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte == b'$' || byte >= 0x80
}

fn is_word_char(byte: u8) -> bool {
    is_word_start(byte) || byte.is_ascii_digit()
}

/// Every token of `source` (upstream `tokenize`), in order.
fn tokenize(source: &str) -> Vec<Token<'_>> {
    let bytes = source.as_bytes();
    let n = bytes.len();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    let mut line = 1i64;
    let mut line_start = 0usize;
    let mut depth = 0usize;
    // The brace depth at each open `${`: the `}` that brings depth back to
    // it ends the expression.
    let mut templates: Vec<usize> = Vec::new();
    // Whether a `/` here would start a regex: after an operator, a keyword
    // or nothing.
    let mut regex_allowed = true;

    // A template literal's text from `i` up to its closing backtick or a `${`.
    let template_text = |i: &mut usize,
                         line: &mut i64,
                         line_start: &mut usize,
                         templates: &mut Vec<usize>,
                         depth: usize| {
        while *i < n {
            let c = bytes[*i];
            if c == b'\\' {
                if bytes.get(*i + 1) == Some(&b'\n') {
                    *line += 1;
                    *line_start = *i + 2;
                }
                *i += 2;
                continue;
            }
            if c == b'`' {
                *i += 1;
                return;
            }
            if c == b'$' && bytes.get(*i + 1) == Some(&b'{') {
                templates.push(depth);
                *i += 2;
                return;
            }
            if c == b'\n' {
                *line += 1;
                *line_start = *i + 1;
            }
            *i += 1;
        }
    };

    while i < n {
        let c = bytes[i];
        if c == b'\n' {
            line += 1;
            line_start = i + 1;
            i += 1;
            continue;
        }
        if matches!(c, b' ' | b'\t' | b'\r') {
            i += 1;
            continue;
        }
        // U+FEFF and U+00A0 are white space too.
        let rest = source.get(i..).unwrap_or("");
        if let Some(space) = ['\u{feff}', '\u{a0}']
            .into_iter()
            .find(|&space| rest.starts_with(space))
        {
            i += space.len_utf8();
            continue;
        }
        let column = (i - line_start) as i64;
        if c == b'/' {
            let next = bytes.get(i + 1).copied();
            if next == Some(b'/') {
                while i < n && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if next == Some(b'*') {
                i += 2;
                while i < n && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                    if bytes[i] == b'\n' {
                        line += 1;
                        line_start = i + 1;
                    }
                    i += 1;
                }
                i = (i + 2).min(n);
                continue;
            }
            if regex_allowed {
                // A regex literal ends at an unescaped `/` outside a
                // character class, or at the line's end.
                i += 1;
                let mut in_class = false;
                while i < n {
                    let r = bytes[i];
                    if r == b'\n' {
                        break;
                    }
                    if r == b'\\' {
                        i += 1;
                    } else if r == b'[' {
                        in_class = true;
                    } else if r == b']' {
                        in_class = false;
                    } else if r == b'/' && !in_class {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                i = i.min(n);
                while i < n && is_word_char(bytes[i]) {
                    i += 1;
                }
                regex_allowed = false;
                tokens.push(Token {
                    kind: Kind::Template,
                    text: "",
                    line,
                    column,
                    depth,
                });
                continue;
            }
        }
        if c == b'\'' || c == b'"' {
            let mut j = i + 1;
            while j < n {
                let s = bytes[j];
                if s == c || s == b'\n' {
                    break;
                }
                if s == b'\\' {
                    j += 2;
                    continue;
                }
                j += 1;
            }
            let end = j.min(n);
            // Escapes are kept as written: only the words of the scan count.
            let text = source.get(i + 1..end).unwrap_or("");
            i = if j < n && bytes[j] == c { j + 1 } else { end };
            regex_allowed = false;
            tokens.push(Token {
                kind: Kind::String,
                text,
                line,
                column,
                depth,
            });
            continue;
        }
        if c == b'`' {
            i += 1;
            template_text(&mut i, &mut line, &mut line_start, &mut templates, depth);
            regex_allowed = false;
            tokens.push(Token {
                kind: Kind::Template,
                text: "",
                line,
                column,
                depth,
            });
            continue;
        }
        if c == b'{' {
            tokens.push(Token {
                kind: Kind::Punct,
                text: "{",
                line,
                column,
                depth,
            });
            depth += 1;
            i += 1;
            regex_allowed = true;
            continue;
        }
        if c == b'}' {
            i += 1;
            if templates.last() == Some(&depth) {
                // The end of a template literal's `${…}`: its text resumes.
                templates.pop();
                template_text(&mut i, &mut line, &mut line_start, &mut templates, depth);
                regex_allowed = false;
                continue;
            }
            depth = depth.saturating_sub(1);
            tokens.push(Token {
                kind: Kind::Punct,
                text: "}",
                line,
                column,
                depth,
            });
            regex_allowed = true;
            continue;
        }
        if is_word_start(c) {
            let mut j = i + 1;
            while j < n && is_word_char(bytes[j]) {
                j += 1;
            }
            let word = source.get(i..j).unwrap_or("");
            i = j;
            regex_allowed = REGEX_AFTER_WORDS.contains(&word);
            tokens.push(Token {
                kind: Kind::Word,
                text: word,
                line,
                column,
                depth,
            });
            continue;
        }
        if c.is_ascii_digit() {
            while i < n && (is_word_char(bytes[i]) || bytes[i] == b'.') {
                i += 1;
            }
            regex_allowed = false;
            continue;
        }
        let width = rest.chars().next().map_or(1, char::len_utf8);
        let text = source.get(i..i + width).unwrap_or("");
        i += width;
        regex_allowed = c != b')' && c != b']';
        tokens.push(Token {
            kind: Kind::Punct,
            text,
            line,
            column,
            depth,
        });
    }
    tokens
}

/// Whether `tokens` hold a top-level `import` or `export` statement
/// (upstream `scanAmbientModules`' `script`, negated): an `export` word at
/// the top level, or an `import` that is no expression (`import(…)`,
/// `import.meta`) and no namespace alias (`import x = N.y`).
fn has_module_syntax(tokens: &[Token<'_>]) -> bool {
    for (index, token) in tokens.iter().enumerate() {
        if token.depth != 0 || token.kind != Kind::Word {
            continue;
        }
        match token.text {
            "export" => return true,
            "import" => {
                // Decided by the first token unless it is a name, then by
                // whether `=` follows, then by what does.
                let following = &tokens[index + 1..];
                let first = following.first();
                if first.is_some_and(|t| t.kind == Kind::Punct && matches!(t.text, "(" | ".")) {
                    continue;
                }
                let alias = first.is_some_and(|t| t.kind == Kind::Word)
                    && following.get(1).is_some_and(|t| t.text == "=")
                    && following
                        .get(2)
                        .is_some_and(|t| t.kind == Kind::Word && t.text != "require");
                if !alias {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// [`GlobalScopeScan`] of `source`, before the CommonJS rule
/// (`scanGlobalScope`).
fn scan_global_scope(source: &str) -> GlobalScopeScan {
    let tokens = tokenize(source);
    let script = !has_module_syntax(&tokens);
    let mut global_words = HashSet::new();
    // 1: `declare`, 2: `declare global`.
    let mut declare = 0u8;
    let mut in_global = false;
    for token in &tokens {
        if in_global {
            if token.kind == Kind::Punct && token.text == "}" && token.depth == 0 {
                in_global = false;
            } else if token.kind == Kind::Word && token.depth == 1 {
                global_words.insert((token.line, token.column));
            }
            continue;
        }
        if token.depth != 0 {
            declare = 0;
            continue;
        }
        if token.kind == Kind::Word {
            if script {
                global_words.insert((token.line, token.column));
            }
            declare = if token.text == "declare" {
                1
            } else if declare == 1 && token.text == "global" {
                2
            } else {
                0
            };
            continue;
        }
        if token.kind == Kind::Punct && token.text == "{" && declare == 2 {
            in_global = true;
        }
        declare = 0;
    }
    GlobalScopeScan {
        script,
        global_words,
    }
}

#[cfg(test)]
mod tests {
    use super::{GlobalScopeScan, scan_global_scope};

    fn words(scan: &GlobalScopeScan) -> Vec<(i64, i64)> {
        let mut words: Vec<_> = scan.global_words.iter().copied().collect();
        words.sort_unstable();
        words
    }

    /// A script's top-level words are global, a block's are not.
    #[test]
    fn a_scripts_top_level_is_the_global_scope() {
        let scan = scan_global_scope("interface Shape {\n  id: string;\n}\ntype T = 1;\n");
        assert!(scan.script);
        assert!(scan.declares_globally_at(1, 0));
        assert!(scan.declares_globally_at(4, 0));
        assert!(!scan.declares_globally_at(2, 2));
    }

    /// A module's top level is not; `declare global`'s body is, at its own
    /// depth only.
    #[test]
    fn a_modules_declare_global_body_is_the_global_scope() {
        let scan = scan_global_scope(
            "export const a = 1;\ndeclare global {\n  interface Window {\n    a: string;\n  }\n}\ninterface Own {}\n",
        );
        assert!(!scan.script);
        assert_eq!(words(&scan), [(3, 2), (3, 12)]);
    }

    /// A namespace's and a `declare module` block's members are not global,
    /// in a script either.
    #[test]
    fn a_namespace_or_module_block_is_no_global_scope() {
        let scan = scan_global_scope(
            "declare namespace Fig {\n  type Function = () => void;\n}\ndeclare module 'lib' {\n  interface Options {}\n}\n",
        );
        assert!(scan.script);
        assert!(scan.declares_globally_at(1, 0));
        assert!(!scan.declares_globally_at(2, 2));
        assert!(!scan.declares_globally_at(5, 2));
    }

    /// An `import(…)` expression, `import.meta` and a namespace alias leave a
    /// file a script; an import statement, `import x = require(…)` and an
    /// `export` make it a module. A brace or a keyword in a string, a
    /// template, a regex or a comment moves nothing.
    #[test]
    fn module_syntax_is_a_top_level_import_or_export_statement() {
        for script in [
            "const m = import('./m');\n",
            "const u = import.meta.url;\n",
            "import Alias = Outer.Inner;\n",
            "const s = 'export {';\nconst t = `${'}'} export`;\nconst r = /export {/;\n// export\n/* import x from 'y' */\n",
            "function f() {\n  export;\n}\n",
        ] {
            assert!(scan_global_scope(script).script, "{script}");
        }
        for module in [
            "import { a } from './a';\n",
            "import x = require('x');\n",
            "export {};\n",
            "import './side-effect';\n",
        ] {
            assert!(!scan_global_scope(module).script, "{module}");
        }
    }

    /// A CommonJS script's top level is its own.
    #[test]
    fn a_commonjs_script_is_no_global_scope() {
        let scan = GlobalScopeScan::of("class Base {}\nmodule.exports = Base;\n");
        assert!(!scan.script);
        assert!(!scan.declares_globally_at(1, 0));
    }

    /// Columns are bytes, as a node's start column is; CRLF line ends count
    /// one line each.
    #[test]
    fn positions_are_lines_and_byte_columns() {
        let scan = scan_global_scope("const é = 1; interface A {}\r\ninterface B {}\r\n");
        assert!(scan.declares_globally_at(1, 14));
        assert!(scan.declares_globally_at(2, 0));
    }
}
