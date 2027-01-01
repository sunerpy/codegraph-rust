//! Foundation's enum macros, read as the enums they declare (upstream #2694
//! `rewriteFoundationEnumMacros`), for Objective-C, C and C++.

use std::sync::OnceLock;

use regex::bytes::Regex;

use super::c_mask;

/// Rewrite a Foundation enum macro as the enum it declares, in place:
/// `typedef NS_ENUM(NSInteger, SDImageCacheType) {` becomes
/// `        enum               SDImageCacheType  {`. The parser reads the
/// macro as a broken typedef, so the enum and every value in it were missing
/// and a junk type alias stood in their place. `NS_ENUM`, `NS_OPTIONS`,
/// `NS_CLOSED_ENUM`, `NS_ERROR_ENUM`, `CF_ENUM`, `CF_OPTIONS` and
/// `CF_CLOSED_ENUM` share the shape, with an optional `typedef` before them.
/// The `typedef`, the rest of the macro's name, its parentheses and its first
/// argument (the underlying type, or an `NS_ERROR_ENUM`'s domain) become
/// spaces, so every byte offset stays.
///
/// Matched on the code with comments, literals, raw strings and directives
/// masked ([`c_mask::code`]): the macro's own `#define` and a comment that
/// spells the shape are left alone. A macro whose first argument holds a
/// character other than ASCII is left as written: spaces for it would move
/// the UTF-16 column of the code after it, which the walker reads from the
/// rewritten text.
///
/// Linear: one mask of the text and one regex pass over it (the `regex`
/// crate matches in time linear in the text), then each match's bytes are
/// written once.
pub(crate) fn rewrite_foundation_enum_macros(source: &str) -> String {
    static GATE: OnceLock<Regex> = OnceLock::new();
    static MACRO: OnceLock<Regex> = OnceLock::new();
    let gate = GATE.get_or_init(|| {
        Regex::new(r"(?-u)\b(?:NS|CF)_[A-Z_]*(?:ENUM|OPTIONS)\s*\(").expect("foundation enum gate")
    });
    if !gate.is_match(source.as_bytes()) {
        return source.to_string();
    }
    let pattern = MACRO.get_or_init(|| {
        Regex::new(
            r"(?-u)\b(?:(typedef)(\s+))?(NS_ENUM|NS_OPTIONS|NS_CLOSED_ENUM|NS_ERROR_ENUM|CF_ENUM|CF_OPTIONS|CF_CLOSED_ENUM)(\s*)\(([^(),]*),(\s*)([A-Za-z_][0-9A-Za-z_]*)(\s*)\)",
        )
        .expect("foundation enum macro")
    });
    let bytes = source.as_bytes();
    let spans = c_mask::raw_string_spans(bytes);
    let mut scanned = bytes.to_vec();
    for &(start, end) in &spans {
        c_mask::blank(&mut scanned, start..end);
    }
    let code = c_mask::code(&scanned);
    let mut out: Option<Vec<u8>> = None;
    for found in pattern.captures_iter(&code) {
        let group = |index: usize| found.get(index).map_or(0..0, |group| group.range());
        let whole = group(0);
        c_mask::step(whole.len());
        let macro_name = group(3);
        let open = macro_name.end + group(4).len();
        let first_argument_end = group(5).end + 1;
        let close = group(8).end;
        // Spaces for a character other than ASCII would move the UTF-16
        // column of the code after it.
        if !bytes[open..first_argument_end].is_ascii() {
            continue;
        }
        let out = out.get_or_insert_with(|| bytes.to_vec());
        if let Some(typedef) = found.get(1) {
            c_mask::blank(out, typedef.range());
        }
        out[macro_name.start..macro_name.start + 4].copy_from_slice(b"enum");
        c_mask::blank(out, macro_name.start + 4..macro_name.end);
        // `(`, the first argument and the `,`.
        c_mask::blank(out, open..first_argument_end);
        c_mask::blank(out, close..close + 1);
    }
    match out {
        Some(out) => String::from_utf8(out).unwrap_or_else(|_| source.to_string()),
        None => source.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every macro of the family, with and without `typedef`, an
    /// `NS_ERROR_ENUM`'s domain, a forward declaration and blanks over lines.
    #[test]
    fn rewrites_every_macro_of_the_family() {
        for (source, name) in [
            ("NS_OPTIONS(NSUInteger, Opts) {", "Opts"),
            ("typedef NS_CLOSED_ENUM(NSInteger, A) {", "A"),
            ("typedef NS_ERROR_ENUM(MyDomain, E) {", "E"),
            ("typedef CF_OPTIONS(CFOptionFlags, F) {", "F"),
            ("typedef CF_CLOSED_ENUM(CFIndex, G) {", "G"),
            ("typedef NS_ENUM(NSInteger, Fwd);", "Fwd"),
            ("typedef NS_ENUM(\n  NSInteger,\r\n  H\n) {", "H"),
        ] {
            let out = rewrite_foundation_enum_macros(source);
            assert_eq!(out.len(), source.len(), "{source:?}");
            let macro_at = source.find(['N', 'C']).expect("a macro");
            assert_eq!(&out[macro_at..macro_at + 4], "enum", "{out:?}");
            let name_at = source.rfind(name).expect("the name");
            assert_eq!(&out[name_at..name_at + name.len()], name, "{out:?}");
            let close = source.rfind(')').expect("the macro's `)`");
            for (at, (was, now)) in source.bytes().zip(out.bytes()).enumerate() {
                let want = if (macro_at..macro_at + 4).contains(&at) {
                    b"enum"[at - macro_at]
                } else if (name_at..name_at + name.len()).contains(&at)
                    || at > close
                    || matches!(was, b'\n' | b'\r')
                {
                    was
                } else {
                    b' '
                };
                assert_eq!(now, want, "byte {at} of {source:?}: {out:?}");
            }
        }
        // Not the family: a longer name, a macro ending a word, three
        // arguments.
        for source in [
            "typedef MY_NS_ENUM(NSInteger, X) {",
            "typedef NS_ENUMS(NSInteger, X) {",
            "typedef NS_ENUM(NSInteger, X, Y) {",
        ] {
            assert_eq!(rewrite_foundation_enum_macros(source), source, "{source:?}");
        }
    }

    /// A raw string spelling the shape is a literal, and an argument that
    /// holds a character other than ASCII is left as written.
    #[test]
    fn leaves_literals_and_non_ascii_arguments_alone() {
        for source in [
            "auto s = R\"(typedef NS_ENUM(NSInteger, X) {)\";\n",
            "typedef NS_ENUM(NSInteger /* é */, Mode) {\n",
        ] {
            assert_eq!(rewrite_foundation_enum_macros(source), source, "{source:?}");
        }
    }

    /// The rewrite takes steps in proportion to the text, matches or not.
    #[test]
    fn takes_steps_in_proportion_to_the_text() {
        for unit in [
            "typedef NS_ENUM(NSInteger, Mode) {\n  A,\n};\n",
            "NS_ENUM(a NS_ENUM(b NS_ENUM(\n",
        ] {
            let source = unit.repeat(2_000);
            c_mask::take_steps();
            let out = rewrite_foundation_enum_macros(&source);
            assert_eq!(out.len(), source.len());
            let steps = c_mask::take_steps();
            assert!(
                steps <= 8 * source.len() + 64,
                "{steps} steps for {} bytes",
                source.len()
            );
        }
    }

    #[test]
    fn rewrites_in_place_and_leaves_the_define_and_comments_alone() {
        let source = "#define NS_ENUM(_type, _name) enum _name : _type _name; enum _name : _type\n// typedef NS_ENUM(NSInteger, InAComment) {\ntypedef NS_ENUM(NSInteger, SDImageCacheType) {\n    SDImageCacheTypeNone,\n};\n";
        let out = rewrite_foundation_enum_macros(source);
        assert_eq!(out.len(), source.len());
        assert_eq!(
            out.split('\n').collect::<Vec<_>>(),
            [
                "#define NS_ENUM(_type, _name) enum _name : _type _name; enum _name : _type",
                "// typedef NS_ENUM(NSInteger, InAComment) {",
                "        enum               SDImageCacheType  {",
                "    SDImageCacheTypeNone,",
                "};",
                "",
            ]
        );
    }
}
