//! The lexical views upstream's C and Objective-C pre-parse passes read
//! (`maskCppRawStrings`, `maskCppCommentsAndLiterals` and `maskCppCode` in
//! `c-cpp.ts`), each one forward scan over the bytes, so a pass ported from
//! upstream reads comments, literals and directives where upstream does.
//!
//! The scans keep every byte offset: a byte they hide becomes a space, a
//! `0x01` or a `0x00`, and a line break stays. Each byte is read a bounded
//! number of times (a raw string's closer is compared at each `)` of its
//! body, at most 18 bytes), so the time is linear in the text, and the memory
//! is one copy of it.

// The steps the pre-parse passes of this family take on this thread, in a
// test build only (`step`).
#[cfg(test)]
thread_local! {
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts `n` steps of a pre-parse pass, in a test build only; other builds
/// compile nothing. A pass counts each byte or line it reads and each byte
/// it writes, so a test that bounds a text's steps by its length fails on a
/// reading that grows faster than the text, however loaded the machine is.
#[inline(always)]
pub(crate) fn step(n: usize) {
    #[cfg(test)]
    STEPS.with(|steps| steps.set(steps.get().saturating_add(n)));
    #[cfg(not(test))]
    let _ = n;
}

/// The steps counted on this thread since the last call, which resets them.
#[cfg(test)]
pub(crate) fn take_steps() -> usize {
    STEPS.with(|steps| steps.replace(0))
}

pub(crate) fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// The end of the block comment whose body starts at `at` (past its `*/`, or
/// the text's end).
fn block_comment_end(src: &[u8], mut at: usize) -> usize {
    while at < src.len() {
        step(1);
        if src[at] == b'*' && src.get(at + 1) == Some(&b'/') {
            return at + 2;
        }
        at += 1;
    }
    src.len()
}

/// The end of the literal whose quote `quote` is at `open`: past its closing
/// quote, or the text's end (upstream's `(?:\\[\s\S]|[^"\\])*(?:"|$)`, which
/// runs past a line break).
fn quoted_end(src: &[u8], open: usize, quote: u8) -> usize {
    let mut at = open + 1;
    while at < src.len() {
        step(1);
        match src[at] {
            b'\\' => at += 2,
            byte if byte == quote => return at + 1,
            _ => at += 1,
        }
    }
    src.len()
}

/// The length of the encoding prefix (`u8`, `L`, `u`, `U` or none) at `at`
/// that `quote` follows, if one does.
fn prefixed(src: &[u8], at: usize, quote: &[u8]) -> Option<usize> {
    [&b"u8"[..], b"L", b"u", b"U", b""]
        .into_iter()
        .find(|prefix| src[at..].starts_with(prefix) && src[at + prefix.len()..].starts_with(quote))
        .map(<[u8]>::len)
}

/// Whether a token starting at `at` starts at a word boundary.
fn word_boundary_before(src: &[u8], at: usize) -> bool {
    at == 0 || !is_word(src[at - 1])
}

/// The character literal starting at `at` (upstream's
/// `(?<!\w)(?:u8|[LuU])?'…`): its quote, if one starts there.
fn char_literal_quote(src: &[u8], at: usize) -> Option<usize> {
    if !word_boundary_before(src, at) {
        return None;
    }
    prefixed(src, at, b"'").map(|length| at + length)
}

/// The raw string opening at `at` (upstream's
/// `\b(?:u8|[LuU])?R"([^ \t\v\f\r\n()\\]{0,16})\(`): its end, past its
/// `)delim"` closer or at the text's end.
pub(super) fn raw_string_end(src: &[u8], at: usize) -> Option<usize> {
    if !word_boundary_before(src, at) {
        return None;
    }
    let quote = prefixed(src, at, b"R\"").map(|length| at + length + 1)?;
    let mut delim_end = quote + 1;
    while delim_end < src.len()
        && delim_end - (quote + 1) < 16
        && !matches!(
            src[delim_end],
            b' ' | b'\t' | 0x0b | 0x0c | b'\r' | b'\n' | b'(' | b')' | b'\\'
        )
    {
        delim_end += 1;
    }
    if src.get(delim_end) != Some(&b'(') {
        return None;
    }
    let delim = &src[quote + 1..delim_end];
    let mut at = delim_end + 1;
    while at < src.len() {
        step(1);
        if src[at] == b')'
            && src[at + 1..].starts_with(delim)
            && src.get(at + 1 + delim.len()) == Some(&b'"')
        {
            step(delim.len());
            return Some(at + delim.len() + 2);
        }
        at += 1;
    }
    Some(src.len())
}

/// The raw string literals of `src`, as byte spans (upstream
/// `maskCppRawStrings`'s scan: comments and ordinary literals are skipped,
/// so an `R"(` inside one opens nothing).
pub(crate) fn raw_string_spans(src: &[u8]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    if !src.windows(2).any(|pair| pair == b"R\"") {
        return spans;
    }
    let mut at = 0usize;
    while at < src.len() {
        step(1);
        let byte = src[at];
        if byte == b'/' && src.get(at + 1) == Some(&b'/') {
            while at < src.len() && !matches!(src[at], b'\r' | b'\n') {
                step(1);
                at += 1;
            }
            continue;
        }
        if byte == b'/' && src.get(at + 1) == Some(&b'*') {
            at = block_comment_end(src, at + 2);
            continue;
        }
        // Only these bytes can start a raw string or a literal.
        if matches!(byte, b'R' | b'u' | b'L' | b'U')
            && let Some(end) = raw_string_end(src, at)
        {
            spans.push((at, end));
            at = end;
            continue;
        }
        if byte == b'"' {
            at = quoted_end(src, at, b'"');
            continue;
        }
        if matches!(byte, b'\'' | b'u' | b'L' | b'U')
            && let Some(quote) = char_literal_quote(src, at)
        {
            at = quoted_end(src, quote, b'\'');
            continue;
        }
        at += 1;
    }
    spans
}

/// `source` with its raw string literals hidden from the line scans, line
/// breaks kept (upstream `maskCppRawStrings`), and the way back.
pub(crate) struct RawStrings {
    spans: Vec<(usize, usize)>,
}

impl RawStrings {
    /// The masked text, each raw string's bytes `0x00` but its line breaks,
    /// and the spans to restore; `None` when `source` has no raw string.
    pub(crate) fn mask(source: &str) -> Option<(String, Self)> {
        let spans = raw_string_spans(source.as_bytes());
        if spans.is_empty() {
            return None;
        }
        let mut bytes = source.as_bytes().to_vec();
        for &(start, end) in &spans {
            for byte in &mut bytes[start..end] {
                step(1);
                if !matches!(*byte, b'\n' | b'\r') {
                    *byte = 0;
                }
            }
        }
        let masked = String::from_utf8(bytes).ok()?;
        Some((masked, Self { spans }))
    }

    /// `blanked` (a pass's output over the masked text) with each raw string
    /// byte the pass left `0x00` back as `original` wrote it.
    pub(crate) fn restore(&self, original: &str, blanked: String) -> String {
        if blanked.len() != original.len() {
            return original.to_string();
        }
        let mut bytes = blanked.into_bytes();
        for &(start, end) in &self.spans {
            for (byte, &was) in bytes[start..end]
                .iter_mut()
                .zip(&original.as_bytes()[start..end])
            {
                step(1);
                if *byte == 0 {
                    *byte = was;
                }
            }
        }
        String::from_utf8(bytes).unwrap_or_else(|_| original.to_string())
    }
}

/// Run `pass` over `source` with its raw strings masked, then restore them.
pub(crate) fn with_raw_strings_masked(source: &str, pass: impl FnOnce(&str) -> String) -> String {
    match RawStrings::mask(source) {
        None => pass(source),
        Some((masked, raw)) => {
            let out = pass(&masked);
            if out == masked {
                return source.to_string();
            }
            raw.restore(source, out)
        }
    }
}

/// What [`scan_comments_and_literals`] found a byte to be.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lexeme {
    Comment,
    Literal,
}

/// Every comment and string or character literal of `src` (upstream
/// `CPP_COMMENT_OR_LITERAL_RE`): a line comment goes on past a `\` that ends
/// its line, a block comment or a literal left open runs to the text's end,
/// and a `'` after a word character opens no literal (`1'000`). `mark` is
/// called with each one's span and kind.
fn scan_comments_and_literals(src: &[u8], mut mark: impl FnMut(usize, usize, Lexeme)) {
    let mut at = 0usize;
    while at < src.len() {
        step(1);
        let byte = src[at];
        if byte == b'/' && src.get(at + 1) == Some(&b'/') {
            let start = at;
            at += 2;
            while at < src.len() {
                step(1);
                match src[at] {
                    b'\\' if src.get(at + 1) == Some(&b'\n') => at += 2,
                    b'\\' if src.get(at + 1) == Some(&b'\r') && src.get(at + 2) == Some(&b'\n') => {
                        at += 3
                    }
                    b'\r' | b'\n' => break,
                    _ => at += 1,
                }
            }
            mark(start, at, Lexeme::Comment);
            continue;
        }
        if byte == b'/' && src.get(at + 1) == Some(&b'*') {
            let end = block_comment_end(src, at + 2);
            mark(at, end, Lexeme::Comment);
            at = end;
            continue;
        }
        if byte == b'"' {
            let end = quoted_end(src, at, b'"');
            mark(at, end, Lexeme::Literal);
            at = end;
            continue;
        }
        if matches!(byte, b'\'' | b'u' | b'L' | b'U')
            && let Some(quote) = char_literal_quote(src, at)
        {
            let end = quoted_end(src, quote, b'\'');
            mark(at, end, Lexeme::Literal);
            at = end;
            continue;
        }
        at += 1;
    }
}

/// `src` with comments and string or character literals as spaces, line
/// breaks kept (upstream `maskCppCommentsAndLiterals`).
pub(crate) fn comments_and_literals(src: &[u8]) -> Vec<u8> {
    let mut out = src.to_vec();
    scan_comments_and_literals(src, |start, end, _| {
        for byte in &mut out[start..end] {
            step(1);
            if !matches!(*byte, b'\n' | b'\r') {
                *byte = b' ';
            }
        }
    });
    out
}

/// Whether a line starts at `at` for a JavaScript multiline `^`: at the
/// text's start or after `\n`, `\r`, U+2028 or U+2029.
fn js_line_start(src: &[u8], at: usize) -> bool {
    at == 0
        || matches!(src[at - 1], b'\n' | b'\r')
        || (at >= 3
            && src[at - 3] == 0xE2
            && src[at - 2] == 0x80
            && matches!(src[at - 1], 0xA8 | 0xA9))
}

/// The code the macro scans read (upstream `maskCppCode`): comments are
/// spaces, a literal keeps its place as `0x01` bytes, and a preprocessor
/// directive with its `\` continuations is spaces, line breaks kept.
pub(crate) fn code(src: &[u8]) -> Vec<u8> {
    let mut out = src.to_vec();
    scan_comments_and_literals(src, |start, end, lexeme| {
        let fill = if lexeme == Lexeme::Comment {
            b' '
        } else {
            0x01
        };
        for byte in &mut out[start..end] {
            step(1);
            if !matches!(*byte, b'\n' | b'\r') {
                *byte = fill;
            }
        }
    });
    // `^[ \t]*#(?:\\\r?\n|[^\r\n])*` with the `m` flag, over the masked text.
    let mut at = 0usize;
    while at < out.len() {
        step(1);
        if !js_line_start(&out, at) {
            at += 1;
            continue;
        }
        let mut hash = at;
        while matches!(out.get(hash), Some(b' ' | b'\t')) {
            hash += 1;
        }
        if out.get(hash) != Some(&b'#') {
            at = hash.max(at + 1);
            continue;
        }
        let mut end = hash + 1;
        while end < out.len() {
            step(1);
            match out[end] {
                b'\\' if out.get(end + 1) == Some(&b'\n') => end += 2,
                b'\\' if out.get(end + 1) == Some(&b'\r') && out.get(end + 2) == Some(&b'\n') => {
                    end += 3
                }
                b'\r' | b'\n' => break,
                _ => end += 1,
            }
        }
        for byte in &mut out[at..end] {
            if !matches!(*byte, b'\n' | b'\r') {
                *byte = b' ';
            }
        }
        at = end;
    }
    out
}

/// Blank `bytes[range]` to spaces, line breaks kept.
pub(crate) fn blank(bytes: &mut [u8], range: std::ops::Range<usize>) {
    for byte in &mut bytes[range] {
        step(1);
        if !matches!(*byte, b'\n' | b'\r') {
            *byte = b' ';
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(bytes: Vec<u8>) -> String {
        String::from_utf8(bytes).expect("utf-8")
    }

    #[test]
    fn comments_and_literals_mask_like_upstream() {
        let src = "a /* b\n c */ d // e \\\n f\ng \"h\\\"i\" 1'000 'j' u8'k' x'l'\n";
        assert_eq!(
            text(comments_and_literals(src.as_bytes())),
            "a     \n      d       \n  \ng        1'000           x'l'\n"
        );
        // An open literal runs to the end, past its line.
        assert_eq!(
            text(comments_and_literals(b"x = \"open\nint y;")),
            "x =      \n      "
        );
    }

    #[test]
    fn code_masks_directives_with_their_continuations() {
        let src = "#define A \\\n  b\n  # if X\nint c = \"#d\";\n";
        assert_eq!(
            text(code(src.as_bytes())),
            "           \n   \n        \nint c = \u{1}\u{1}\u{1}\u{1};\n"
        );
        // A lone `\r` starts a line, as JavaScript's multiline `^` reads it.
        assert_eq!(text(code(b"#x\r#y\rint z;")), "  \r  \rint z;");
    }

    /// Every scan takes steps in proportion to the text, however its
    /// comments, literals, raw strings and directives nest or stay open.
    #[test]
    fn the_scans_take_steps_in_proportion_to_the_text() {
        let unit = "R\"x( a )y )x\" /* b \" */ \"c /* \" // d \\\n#e \\\n f u8'g' h'i\n";
        for repeat in [1usize, 100, 2_000] {
            let src = unit.repeat(repeat);
            let len = src.len();
            take_steps();
            let spans = raw_string_spans(src.as_bytes());
            assert_eq!(spans.len(), repeat);
            assert!(take_steps() <= 4 * len + 16, "raw strings over {len} bytes");
            comments_and_literals(src.as_bytes());
            assert!(take_steps() <= 4 * len + 16, "comments over {len} bytes");
            code(src.as_bytes());
            assert!(take_steps() <= 6 * len + 16, "code over {len} bytes");
            let open = format!("{src}R\"(never closed");
            take_steps();
            raw_string_spans(open.as_bytes());
            assert!(take_steps() <= 4 * open.len() + 16, "an open raw string");
        }
    }

    #[test]
    fn raw_strings_are_found_past_comments_and_literals() {
        let src = "f(R\"T(a ) b\n)T\") /* R\"(x */ \"R\\\"(y\" xR\"(z)\";\n";
        assert_eq!(raw_string_spans(src.as_bytes()), vec![(2, 15)]);
        let (masked, raw) = RawStrings::mask(src).expect("a raw string");
        assert_eq!(masked.len(), src.len());
        assert!(
            masked.starts_with("f(\0\0\0\0\0\0\0\0\0\n\0\0\0)"),
            "{masked:?}"
        );
        assert_eq!(raw.restore(src, masked.clone()), src);
        // A raw string left open runs to the end.
        assert_eq!(raw_string_spans(b"x = R\"(open"), vec![(4, 11)]);
    }
}
