//! How text output writes a stored name.
//!
//! A stored path is a sequence of directory-entry names, and on Linux and
//! macOS such a name can hold a line feed, an escape sequence, a DEL, a C1
//! control or a bidirectional control. Written raw, it forges lines and
//! Markdown structure in an agent's context, runs escape sequences in a
//! terminal, or reorders the text a reader sees. Every text output therefore
//! writes a stored path, and the name of a file node (the last segment of its
//! path), through [`escape_name`]. JSON output carries the stored name, and
//! symbol names, signatures, docstrings and source text are content, written
//! as they are.

use std::borrow::Cow;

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
/// a `\` ([`crate::project_path::stored_name`]), so an escaped form cannot be
/// read as another stored name.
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

/// The name text output shows for `node`. A file node is named after the last
/// segment of its stored path, so its name is escaped as the path is; a
/// symbol's name is content and is shown as stored.
pub fn node_name(node: &Node) -> Cow<'_, str> {
    escape_node_name(node.kind, &node.name)
}

/// [`node_name`] for the qualified name, which for a file node is its stored
/// path.
pub fn node_qualified_name(node: &Node) -> Cow<'_, str> {
    escape_node_name(node.kind, &node.qualified_name)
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
    fn only_a_file_node_has_its_names_escaped() {
        let file = node(NodeKind::File, "a\nb.ts", "src/a\nb.ts");
        assert_eq!(node_name(&file), "a\\u{000A}b.ts");
        assert_eq!(node_qualified_name(&file), "src/a\\u{000A}b.ts");
        let symbol = node(NodeKind::Function, "g\u{202e}h", "M::g\u{202e}h");
        assert!(matches!(node_name(&symbol), Cow::Borrowed("g\u{202e}h")));
        assert!(matches!(
            node_qualified_name(&symbol),
            Cow::Borrowed("M::g\u{202e}h")
        ));
        let plain = node(NodeKind::File, "b.ts", "src/b.ts");
        assert!(matches!(node_name(&plain), Cow::Borrowed("b.ts")));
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
