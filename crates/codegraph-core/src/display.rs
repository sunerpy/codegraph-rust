//! How text output writes a stored name.
//!
//! A stored path is a sequence of directory-entry names, and on Linux and
//! macOS such a name can hold a line feed, an escape sequence, a DEL, a C1
//! control or a bidirectional control. Written raw, it forges lines and
//! Markdown structure in an agent's context, runs escape sequences in a
//! terminal, or reorders the text a reader sees. Every text output therefore
//! writes a stored path, the name of a file node (the last segment of its
//! path) and any qualified name, which often holds the stored path, through
//! [`escape_name`], and an error or a warning that names a file of the
//! project writes its full path through [`escape_path`]. JSON output carries
//! the stored name, and symbol names, signatures, docstrings and source text
//! are content, written as they are. A path argument reads the escaped form
//! back ([`path_readings`]).

use std::borrow::Cow;
use std::path::Path;

use crate::types::{Node, NodeKind};

/// Whether text output writes `c` as `\u{XXXX}`: the C0 controls, DEL and the
/// C1 controls, the Arabic letter mark, the left-to-right and right-to-left
/// marks, the line and paragraph separators, and the bidirectional
/// embeddings, overrides and isolates.
fn is_escaped(c: char) -> bool {
    matches!(
        u32::from(c),
        0x00..=0x1F
            | 0x7F..=0x9F
            | 0x061C
            | 0x200E
            | 0x200F
            | 0x2028
            | 0x2029
            | 0x202A..=0x202E
            | 0x2066..=0x2069
    )
}

/// `name` as text output writes it: each code point of the escaped set (see
/// the module docs) becomes `\u{XXXX}`, four upper-case hex digits, and every
/// other one is kept. A name that holds none comes back borrowed, so an
/// ordinary name costs one scan and no allocation. A stored name never holds
/// a `\` ([`crate::project_path::stored_name`]), so [`unescape_name`] turns
/// the escaped form back into it. Read with each `\` as a path separator,
/// though, the same text names another path (`src/a\u{000A}b.ts` reads
/// `src/a/u{000A}b.ts`), so a path argument is resolved under both readings
/// ([`path_readings`]).
pub fn escape_name(name: &str) -> Cow<'_, str> {
    let Some(first) = name.find(is_escaped) else {
        return Cow::Borrowed(name);
    };
    let mut escaped = String::with_capacity(name.len() + 8);
    escaped.push_str(&name[..first]);
    for c in name[first..].chars() {
        if is_escaped(c) {
            // Every escaped code point is below U+10000: four digits hold it.
            escaped.push_str(&format!("\\u{{{:04X}}}", u32::from(c)));
        } else {
            escaped.push(c);
        }
    }
    Cow::Owned(escaped)
}

/// `path` as text output writes it: [`escape_name`] of the whole path. A
/// file or directory of the project has its stored path in its full one, so
/// an error or a warning that names it, say one that could not read it,
/// writes the path through this rather than [`Path::display`]. A path that
/// is not valid Unicode is shown first as [`Path::display`] shows it, with
/// U+FFFD for what does not decode. A path that holds nothing to escape
/// comes back borrowed.
pub fn escape_path(path: &Path) -> Cow<'_, str> {
    match path.to_string_lossy() {
        Cow::Borrowed(text) => escape_name(text),
        Cow::Owned(text) => Cow::Owned(escape_name(&text).into_owned()),
    }
}

/// The length of an escape: `\u{`, four hex digits and `}`.
const ESCAPE_LEN: usize = 8;

/// The code point an escape at the start of `text` stands for: one exactly
/// as [`escape_name`] writes it, four upper-case hex digits naming a code
/// point of the escaped set.
fn escape_at(text: &str) -> Option<char> {
    let body = text.strip_prefix("\\u{")?;
    let hex = body.get(..4)?;
    let upper_hex = hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F'));
    if !upper_hex || body.get(4..5) != Some("}") {
        return None;
    }
    let c = char::from_u32(u32::from_str_radix(hex, 16).ok()?)?;
    is_escaped(c).then_some(c)
}

/// The name an escaped form stands for: each escape exactly as
/// [`escape_name`] writes it becomes the code point it names, and the rest
/// is kept, any other `\` included. `unescape_name(&escape_name(name))` is
/// `name` for every name that holds no `\`, which every stored name is. A
/// text that holds no such escape comes back borrowed.
pub fn unescape_name(text: &str) -> Cow<'_, str> {
    let mut at = 0;
    let first = loop {
        let Some(found) = text[at..].find('\\') else {
            return Cow::Borrowed(text);
        };
        at += found;
        if escape_at(&text[at..]).is_some() {
            break at;
        }
        at += 1;
    };
    let mut name = String::with_capacity(text.len());
    name.push_str(&text[..first]);
    let mut rest = &text[first..];
    while let Some(found) = rest.find('\\') {
        name.push_str(&rest[..found]);
        rest = &rest[found..];
        if let Some(c) = escape_at(rest) {
            name.push(c);
            rest = &rest[ESCAPE_LEN..];
        } else {
            name.push('\\');
            rest = &rest[1..];
        }
    }
    name.push_str(rest);
    Cow::Owned(name)
}

/// The stored paths a path argument may stand for, which a reader may have
/// copied from text output. The first reading decodes the escapes of
/// [`escape_name`] ([`unescape_name`]). When the argument holds any, the
/// second takes it as written, where a `\` may be a path separator: on
/// Windows `src\a\u{202E}b.ts` is the native spelling of `src/a/u{202E}b.ts`.
/// A caller resolves each reading and answers with every file they name, so
/// neither reading silently stands for the other.
pub fn path_readings(arg: &str) -> impl Iterator<Item = Cow<'_, str>> {
    let decoded = unescape_name(arg);
    let written = matches!(decoded, Cow::Owned(_)).then_some(Cow::Borrowed(arg));
    std::iter::once(decoded).chain(written)
}

/// The name text output shows for `node`. A file node is named after the last
/// segment of its stored path, so its name is escaped as the path is; a
/// symbol's name is content and is shown as stored.
pub fn node_name(node: &Node) -> Cow<'_, str> {
    escape_node_name(node.kind, &node.name)
}

/// The qualified name text output shows for `node`, escaped whatever its
/// kind. A file node's is its stored path, and many others hold it: a Vue
/// or Svelte component's is `{path}::{name}`, a route's `{path}::route:{url}`
/// (a file-system router makes the URL of directory names), and CFML and
/// other framework nodes' start the same way. Which part came from a path is
/// not recorded, so the whole name is escaped. An ordinary name comes back
/// borrowed.
pub fn node_qualified_name(node: &Node) -> Cow<'_, str> {
    escape_name(&node.qualified_name)
}

/// [`node_name`] for a node known only by its kind and a name, as a summary
/// of one carries them: `name` is escaped when `kind` is a file and shown as
/// it is otherwise.
pub fn escape_node_name(kind: NodeKind, name: &str) -> Cow<'_, str> {
    if kind == NodeKind::File {
        escape_name(name)
    } else {
        Cow::Borrowed(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Language;

    /// The escaped set as runs of adjacent code points: U+2028-U+2029 and
    /// U+202A-U+202E make one run, so the code point either side of a run is
    /// never escaped.
    const ESCAPED: [(u32, u32); 6] = [
        (0x00, 0x1F),
        (0x7F, 0x9F),
        (0x061C, 0x061C),
        (0x200E, 0x200F),
        (0x2028, 0x202E),
        (0x2066, 0x2069),
    ];

    fn escaped(c: char) -> String {
        format!("\\u{{{:04X}}}", u32::from(c))
    }

    #[test]
    fn each_range_is_escaped_to_its_edges_and_no_further() {
        for (first, last) in ESCAPED {
            // U+0000 has no code point below it.
            let below = first.checked_sub(1).map(|code| (code, false));
            let edges = [(first, true), (last, true), (last + 1, false)];
            for (code, inside) in below.into_iter().chain(edges) {
                let c = char::from_u32(code).expect("no edge is a surrogate");
                let name = format!("a{c}b");
                let shown = escape_name(&name);
                if inside {
                    assert_eq!(shown, format!("a{}b", escaped(c)), "U+{code:04X}");
                } else {
                    assert!(matches!(shown, Cow::Borrowed(_)), "U+{code:04X}: {shown:?}");
                    assert_eq!(shown, name, "U+{code:04X}");
                }
            }
        }
    }

    #[test]
    fn the_escaped_set_is_exactly_the_listed_ranges() {
        let expected: Vec<u32> = ESCAPED
            .iter()
            .flat_map(|&(first, last)| first..=last)
            .collect();
        let found: Vec<u32> = (char::MIN..=char::MAX)
            .filter(|c| matches!(escape_name(c.encode_utf8(&mut [0; 4])), Cow::Owned(_)))
            .map(u32::from)
            .collect();
        assert_eq!(found, expected);
        assert_eq!(found.len(), 79);
    }

    #[test]
    fn an_escape_is_four_upper_case_hex_digits_in_braces() {
        for (name, shown) in [
            ("a\nb.ts", "a\\u{000A}b.ts"),
            ("c\u{1b}[2Jd.ts", "c\\u{001B}[2Jd.ts"),
            ("e\u{7f}f.ts", "e\\u{007F}f.ts"),
            ("g\u{202e}h.ts", "g\\u{202E}h.ts"),
            ("\u{0}\t\r", "\\u{0000}\\u{0009}\\u{000D}"),
            ("\u{9b}31m", "\\u{009B}31m"),
            ("日本\u{2066}語\u{2069}.ts", "日本\\u{2066}語\\u{2069}.ts"),
        ] {
            assert_eq!(escape_name(name), shown, "{name:?}");
        }
    }

    #[test]
    fn an_ordinary_name_is_borrowed() {
        for name in [
            "",
            "src/main.rs",
            "a b-c_d.e~f",
            "日本語/ファイル.ts",
            "café.py",
            "crab-🦀.rs",
            "\u{a0}\u{2010}\u{202f}\u{206a}",
        ] {
            let shown = escape_name(name);
            assert!(matches!(shown, Cow::Borrowed(_)), "{name:?}: {shown:?}");
            assert_eq!(shown, name);
        }
    }

    #[test]
    fn a_backslash_is_kept() {
        // No stored name holds one; whatever does is shown as it is.
        for name in ["a\\b", "a\\u{000A}b"] {
            assert!(matches!(escape_name(name), Cow::Borrowed(_)), "{name:?}");
        }
        assert_eq!(escape_name("a\\\nb"), "a\\\\u{000A}b");
    }

    #[test]
    fn a_path_is_escaped_whole_as_a_name_is() {
        for (path, shown) in [
            ("/p/src/c\u{1b}[2Jd.ts", "/p/src/c\\u{001B}[2Jd.ts"),
            ("/p/x\ny/a\u{202e}b.ts", "/p/x\\u{000A}y/a\\u{202E}b.ts"),
        ] {
            assert_eq!(escape_path(Path::new(path)), shown, "{path:?}");
        }
        for path in ["/p/src/日本語.ts", "C:\\p\\src\\a.ts", ""] {
            let shown = escape_path(Path::new(path));
            assert!(matches!(shown, Cow::Borrowed(_)), "{path:?}: {shown:?}");
            assert_eq!(shown, path);
        }
    }

    /// A Unix path need not be valid Unicode: it is shown as `Path::display`
    /// shows it, and what it holds of the escaped set is escaped all the same.
    #[cfg(unix)]
    #[test]
    fn a_path_that_is_not_unicode_is_shown_as_display_shows_it_escaped() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let path = Path::new(OsStr::from_bytes(b"/p/\xffa\x1bb\n.ts"));
        assert_eq!(path.display().to_string(), "/p/\u{fffd}a\u{1b}b\n.ts");
        assert_eq!(escape_path(path), "/p/\u{fffd}a\\u{001B}b\\u{000A}.ts");
        let plain = Path::new(OsStr::from_bytes(b"/p/\xffa.ts"));
        assert_eq!(escape_path(plain), "/p/\u{fffd}a.ts");
    }

    #[test]
    fn an_escaped_name_reads_back_as_the_name() {
        let mut names: Vec<String> = ESCAPED
            .iter()
            .flat_map(|&(first, last)| first..=last)
            .map(|code| format!("a{}b", char::from_u32(code).expect("a code point")))
            .collect();
        names.extend(
            [
                "src/a\nb.ts",
                "src/c\u{1b}[2Jd.ts",
                "\u{0}\t\r",
                "日本\u{2066}語\u{2069}.ts",
                "\u{7f}\u{9f}\u{61c}\u{200e}\u{2029}\u{202a}",
            ]
            .map(str::to_string),
        );
        for name in &names {
            let shown = escape_name(name);
            let read = unescape_name(&shown);
            assert!(matches!(read, Cow::Owned(_)), "{name:?}");
            assert_eq!(read, name.as_str(), "{shown}");
        }
        for name in [
            "",
            "src/main.rs",
            "日本語/ファイル.ts",
            "{u}0041",
            "u{000A}",
        ] {
            let read = unescape_name(name);
            assert!(matches!(read, Cow::Borrowed(_)), "{name:?}: {read:?}");
            assert_eq!(read, name);
        }
    }

    #[test]
    fn only_an_escape_as_escape_name_writes_it_is_decoded() {
        for text in [
            "a\\u{000a}b",
            "a\\u{00A}b",
            "a\\u{0000A}b",
            "a\\u{000A b",
            "a\\u{000A",
            "a\\u000Ab",
            "a\\x0Ab",
            "a\\U{000A}b",
            "a\\u{+00A}b",
            "a\\u{０００A}b",
            "a\\u{0041}b",
            "a\\u{0020}b",
            "a\\u{00A0}b",
            "a\\u{2010}b",
            "a\\u{202F}b",
            "a\\u{206A}b",
            "a\\u{D800}b",
            "src\\lib\\a.ts",
            "a\\",
            "\\\\",
        ] {
            let read = unescape_name(text);
            assert!(matches!(read, Cow::Borrowed(_)), "{text:?}: {read:?}");
            assert_eq!(read, text);
        }
        for (text, read) in [
            ("a\\\\u{000A}b", "a\\\nb"),
            ("\\u{000A}\\u{0041}", "\n\\u{0041}"),
            ("\\u{000a}\\u{000A}", "\\u{000a}\n"),
            ("x\\\\u{001B}\\u{001B}", "x\\\u{1b}\u{1b}"),
        ] {
            assert_eq!(unescape_name(text), read, "{text:?}");
        }
    }

    #[test]
    fn a_path_argument_reads_two_ways_only_when_it_holds_an_escape() {
        for arg in ["src/a.ts", "src\\lib\\a.ts", "src/a\\u{0041}b.ts"] {
            let readings: Vec<Cow<'_, str>> = path_readings(arg).collect();
            assert_eq!(readings, [arg], "{arg:?}");
            assert!(matches!(readings[0], Cow::Borrowed(_)), "{arg:?}");
        }
        let arg = "src\\a\\u{202E}b.ts";
        let readings: Vec<Cow<'_, str>> = path_readings(arg).collect();
        assert_eq!(readings, ["src\\a\u{202e}b.ts", arg]);
        assert!(matches!(readings[1], Cow::Borrowed(_)));
    }

    fn node(kind: NodeKind, name: &str, qualified_name: &str) -> Node {
        Node {
            id: format!("{}:0", kind.as_str()),
            kind,
            name: name.to_string(),
            qualified_name: qualified_name.to_string(),
            file_path: "src/a\nb.ts".to_string(),
            language: Language::TypeScript,
            start_line: 1,
            end_line: 1,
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

    #[test]
    fn only_a_file_node_has_its_name_escaped() {
        let file = node(NodeKind::File, "a\nb.ts", "src/a\nb.ts");
        assert_eq!(node_name(&file), "a\\u{000A}b.ts");
        assert_eq!(node_qualified_name(&file), "src/a\\u{000A}b.ts");
        let symbol = node(NodeKind::Function, "g\u{202e}h", "M::g\u{202e}h");
        assert!(matches!(node_name(&symbol), Cow::Borrowed("g\u{202e}h")));
        let plain = node(NodeKind::File, "b.ts", "src/b.ts");
        assert!(matches!(node_name(&plain), Cow::Borrowed("b.ts")));
    }

    #[test]
    fn every_qualified_name_is_escaped_as_a_path_is() {
        // A component's or a route's qualified name starts with its stored
        // path, and a route's ends in a path made of its directories.
        for (kind, qualified, shown) in [
            (
                NodeKind::Component,
                "src/x\ny/Button.vue::Button",
                "src/x\\u{000A}y/Button.vue::Button",
            ),
            (
                NodeKind::Route,
                "app/x\u{1b}y/route.ts::GET:/x\u{1b}y",
                "app/x\\u{001B}y/route.ts::GET:/x\\u{001B}y",
            ),
            (NodeKind::Function, "M::g\u{202e}h", "M::g\\u{202E}h"),
        ] {
            let named = node(kind, "n", qualified);
            assert_eq!(node_qualified_name(&named), shown, "{kind:?}");
        }
        let plain = node(NodeKind::Component, "Button", "src/b/Button.vue::Button");
        assert!(matches!(
            node_qualified_name(&plain),
            Cow::Borrowed("src/b/Button.vue::Button")
        ));
    }

    #[test]
    fn a_name_is_escaped_by_its_kind_alone() {
        assert_eq!(
            escape_node_name(NodeKind::File, "src/c\u{1b}[2Jd.ts"),
            "src/c\\u{001B}[2Jd.ts"
        );
        for kind in [NodeKind::Function, NodeKind::Module, NodeKind::Import] {
            assert!(
                matches!(escape_node_name(kind, "a\nb"), Cow::Borrowed("a\nb")),
                "{kind:?}"
            );
        }
    }
}
