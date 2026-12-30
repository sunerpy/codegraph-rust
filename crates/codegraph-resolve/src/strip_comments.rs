//! Per-language comment stripper for the [`FrameworkResolver`] extension point's
//! route extractors.
//!
//! Ports `upstream resolution/strip-comments.ts`. Comment characters
//! and string-literal contents are replaced with spaces (NOT removed) so source
//! byte offsets — and therefore line numbers — are preserved (`strip-comments.ts:1-24`).
//!
//! Consumed by the NestJS [`FrameworkResolver`]'s decorator-over-source scanning
//! ([`crate::frameworks::nestjs`]).
//!
//! [`FrameworkResolver`]: crate::framework::FrameworkResolver

/// Languages whose comment syntax the stripper understands
/// (`CommentLang`, `strip-comments.ts:26-36`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommentLang {
    Python,
    JavaScript,
    TypeScript,
    Php,
    Ruby,
    Java,
    CSharp,
    Swift,
    Go,
    Rust,
    /// C and C++ (upstream's `c` / `cpp`).
    Cpp,
    /// Erlang (upstream's `erlang`, #1169).
    Erlang,
}

/// Replace comments + string literals with spaces, preserving offsets.
///
/// Ports `stripCommentsForRegex` (`strip-comments.ts:38-59`).
pub fn strip_comments_for_regex(content: &str, lang: CommentLang) -> String {
    match lang {
        CommentLang::Python => strip_python(content),
        CommentLang::Erlang => strip_erlang(content),
        CommentLang::Ruby => strip_ruby(content),
        CommentLang::Rust => strip_rust(content),
        CommentLang::Php => strip_php(content),
        CommentLang::Go => strip_go(content),
        // allowSingleQuoteStrings only for JS/TS (strip-comments.ts:55).
        CommentLang::JavaScript | CommentLang::TypeScript => strip_c_style(content, true),
        CommentLang::Java | CommentLang::CSharp | CommentLang::Swift | CommentLang::Cpp => {
            strip_c_style(content, false)
        }
    }
}

/// `stripErlang` (upstream `strip-comments.ts`, #1169): `%` starts a line
/// comment unless it sits in a `"string"`, a `'quoted atom'` or the
/// character literal `$%`; strings and quoted atoms stay (a callback's name
/// can be a quoted atom), and only the comment becomes spaces.
fn strip_erlang(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = chars.clone();
    let n = chars.len();
    let mut i = 0;
    while i < n {
        let c = chars[i];
        if c == '"' || c == '\'' {
            i += 1;
            while i < n && chars[i] != c {
                if chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                i += 1;
            }
            if i < n {
                i += 1;
            }
            continue;
        }
        // A character literal (`$x`, `$\n`, `$%`): the next character, or
        // escape, is data.
        if c == '$' {
            i += 1;
            if i < n && chars[i] == '\\' {
                i += 1;
            }
            i += 1;
            continue;
        }
        if c == '%' {
            let mut end = i;
            while end < n && chars[end] != '\n' {
                end += 1;
            }
            blank_range(&mut out, &chars, i, end);
            i = end;
            continue;
        }
        i += 1;
    }
    out.into_iter().collect()
}

/// Replace `[start, end)` with spaces, keeping newlines so line numbers stay
/// valid (`blankRange`, `strip-comments.ts:65-69`).
fn blank_range(buf: &mut [char], src: &[char], start: usize, end: usize) {
    for (i, slot) in buf.iter_mut().enumerate().take(end).skip(start) {
        *slot = if src[i] == '\n' { '\n' } else { ' ' };
    }
}

/// `stripPython` (`strip-comments.ts:73-131`).
fn strip_python(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = chars.clone();
    let n = chars.len();
    let mut i = 0;
    while i < n {
        let c = chars[i];
        let c2 = chars.get(i + 1).copied().unwrap_or('\0');
        let c3 = chars.get(i + 2).copied().unwrap_or('\0');

        // Triple-quoted string.
        if (c == '"' || c == '\'') && c2 == c && c3 == c {
            let quote = c;
            let start = i;
            i += 3;
            while i < n {
                if chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if chars[i] == quote
                    && chars.get(i + 1).copied() == Some(quote)
                    && chars.get(i + 2).copied() == Some(quote)
                {
                    i += 3;
                    break;
                }
                i += 1;
            }
            blank_range(&mut out, &chars, start, i);
            continue;
        }

        // Single-line string.
        if c == '"' || c == '\'' {
            let quote = c;
            i += 1;
            while i < n && chars[i] != quote {
                if chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if chars[i] == '\n' {
                    break;
                }
                i += 1;
            }
            if i < n && chars[i] == quote {
                i += 1;
            }
            continue;
        }

        // Line comment.
        if c == '#' {
            let start = i;
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            blank_range(&mut out, &chars, start, i);
            continue;
        }

        i += 1;
    }
    out.into_iter().collect()
}

/// `stripRuby` (`strip-comments.ts:135-209`).
fn strip_ruby(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = chars.clone();
    let n = chars.len();
    let mut i = 0;
    let mut at_line_start = true;
    while i < n {
        let c = chars[i];

        // =begin / =end block comments at start of line.
        if at_line_start && c == '=' && starts_with(&chars, i, "=begin") {
            let start = i;
            i += "=begin".len();
            while i < n {
                if chars[i] == '\n' {
                    let mut j = i + 1;
                    while j < n && (chars[j] == ' ' || chars[j] == '\t') {
                        j += 1;
                    }
                    if starts_with(&chars, j, "=end") {
                        i = j + "=end".len();
                        while i < n && chars[i] != '\n' {
                            i += 1;
                        }
                        break;
                    }
                }
                i += 1;
            }
            blank_range(&mut out, &chars, start, i);
            at_line_start = i > 0 && chars[i - 1] == '\n';
            continue;
        }

        // String literals.
        if c == '"' || c == '\'' {
            let quote = c;
            i += 1;
            while i < n && chars[i] != quote {
                if chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if chars[i] == '\n' {
                    break;
                }
                i += 1;
            }
            if i < n && chars[i] == quote {
                i += 1;
            }
            at_line_start = false;
            continue;
        }

        // Line comment.
        if c == '#' {
            let start = i;
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            blank_range(&mut out, &chars, start, i);
            at_line_start = false;
            continue;
        }

        if c == '\n' {
            at_line_start = true;
            i += 1;
            continue;
        }
        if c == ' ' || c == '\t' {
            i += 1;
            continue;
        }
        at_line_start = false;
        i += 1;
    }
    out.into_iter().collect()
}

/// `stripCStyle` (`strip-comments.ts:213-261`), read over bytes: every
/// delimiter it looks for is ASCII, which no byte of a multi-byte character
/// equals, so it decides what reading characters decides, and a blanked
/// range becomes one space per character, its newlines kept. A character
/// array of the text took four bytes a character twice over: a JS/TS
/// function scan strips the function's code up to each reference in it, and
/// typescript-large's `createTypeChecker` is three megabytes (W4d end).
fn strip_c_style(src: &str, allow_single_quote_strings: bool) -> String {
    strip_c_style_blanking(src, allow_single_quote_strings, Blanking::Characters)
}

/// [`strip_comments_for_regex`] for JavaScript and TypeScript with each
/// comment BYTE but a newline a space (W7-09d): the result keeps every byte
/// offset of `content`, so an offset found in it indexes `content` as well.
/// The character-for-character blanking keeps character counts instead,
/// which differ from byte offsets past a comment holding non-ASCII text.
pub(crate) fn strip_js_comments_keeping_offsets(content: &str) -> String {
    strip_c_style_blanking(content, true, Blanking::Bytes)
}

/// [`strip_comments_for_regex`] for Java (and the Kotlin a Spring resolver
/// reads the same way, upstream `stripCommentsForRegex(content, 'java')`)
/// with each comment BYTE but a newline a space (W7-19c), as
/// [`strip_js_comments_keeping_offsets`] blanks JavaScript: a double-quoted
/// string stays and a single quote opens none.
pub(crate) fn strip_java_comments_keeping_offsets(content: &str) -> String {
    strip_c_style_blanking(content, false, Blanking::Bytes)
}

/// [`strip_comments_for_regex`] for Python with each blanked BYTE but a
/// newline a space (W7-19b), the way [`strip_js_comments_keeping_offsets`]
/// blanks JavaScript: a triple-quoted string and a `#` comment become
/// spaces, a one-line string stays, and every byte offset of `content` is
/// an offset of the result. The scan is `strip_python`'s, byte by byte:
/// every byte it looks for is ASCII, and a backslash skips the whole
/// character after it.
pub(crate) fn strip_python_comments_keeping_offsets(content: &str) -> String {
    let bytes = content.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut copied = 0;
    // The offset just past the character that starts at `at`.
    let next_char = |at: usize| at + content[at..].chars().next().map_or(1, char::len_utf8);
    let mut i = 0;
    while i < n {
        let c = bytes[i];
        // Triple-quoted string.
        if (c == b'"' || c == b'\'') && bytes.get(i + 1) == Some(&c) && bytes.get(i + 2) == Some(&c)
        {
            let start = i;
            i += 3;
            while i < n {
                if bytes[i] == b'\\' && i + 1 < n {
                    i = next_char(i + 1);
                    continue;
                }
                if bytes[i] == c && bytes.get(i + 1) == Some(&c) && bytes.get(i + 2) == Some(&c) {
                    i += 3;
                    break;
                }
                i = next_char(i);
            }
            blank_into(&mut out, content, &mut copied, start, i, Blanking::Bytes);
            continue;
        }
        // One-line string.
        if c == b'"' || c == b'\'' {
            i += 1;
            while i < n && bytes[i] != c {
                if bytes[i] == b'\\' && i + 1 < n {
                    i = next_char(i + 1);
                    continue;
                }
                if bytes[i] == b'\n' {
                    break;
                }
                i = next_char(i);
            }
            if i < n && bytes[i] == c {
                i += 1;
            }
            continue;
        }
        // Line comment.
        if c == b'#' {
            let start = i;
            while i < n && bytes[i] != b'\n' {
                i = next_char(i);
            }
            blank_into(&mut out, content, &mut copied, start, i, Blanking::Bytes);
            continue;
        }
        i = next_char(i);
    }
    out.push_str(&content[copied..]);
    out
}

/// [`strip_comments_for_regex`] for PHP with each blanked BYTE but a newline
/// a space (W7-19d), the way [`strip_js_comments_keeping_offsets`] blanks
/// JavaScript: a `/* */` comment and a `//` or `#` comment to the end of its
/// line become spaces, a `'`, `"` or `` ` `` string stays and ends at a
/// newline, and every byte offset of `content` is an offset of the result.
/// The scan is `strip_php`'s, byte by byte: every byte it looks for is
/// ASCII, and a backslash skips the whole character after it.
pub(crate) fn strip_php_comments_keeping_offsets(content: &str) -> String {
    let bytes = content.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut copied = 0;
    // The offset just past the character that starts at `at`.
    let next_char = |at: usize| at + content[at..].chars().next().map_or(1, char::len_utf8);
    let mut i = 0;
    while i < n {
        let c = bytes[i];
        let c2 = bytes.get(i + 1).copied().unwrap_or(0);
        if c == b'/' && c2 == b'*' {
            let start = i;
            i += 2;
            while i < n && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                i = next_char(i);
            }
            if i < n {
                i += 2;
            }
            blank_into(&mut out, content, &mut copied, start, i, Blanking::Bytes);
            continue;
        }
        if (c == b'/' && c2 == b'/') || c == b'#' {
            let start = i;
            while i < n && bytes[i] != b'\n' {
                i = next_char(i);
            }
            blank_into(&mut out, content, &mut copied, start, i, Blanking::Bytes);
            continue;
        }
        if c == b'"' || c == b'\'' || c == b'`' {
            i += 1;
            while i < n && bytes[i] != c {
                if bytes[i] == b'\\' && i + 1 < n {
                    i = next_char(i + 1);
                    continue;
                }
                if bytes[i] == b'\n' {
                    break;
                }
                i = next_char(i);
            }
            if i < n && bytes[i] == c {
                i += 1;
            }
            continue;
        }
        i = next_char(i);
    }
    out.push_str(&content[copied..]);
    out
}

/// [`strip_comments_for_regex`] for Ruby with each blanked BYTE but a
/// newline a space (W7-19e), the way [`strip_js_comments_keeping_offsets`]
/// blanks JavaScript: a `=begin` … `=end` block at the start of a line and a
/// `#` comment to the end of its line become spaces, a `'` or `"` string
/// stays and ends at a newline, and every byte offset of `content` is an
/// offset of the result. The scan is `strip_ruby`'s, byte by byte: every
/// byte it looks for is ASCII, and a backslash skips the whole character
/// after it.
pub(crate) fn strip_ruby_comments_keeping_offsets(content: &str) -> String {
    let bytes = content.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut copied = 0;
    // The offset just past the character that starts at `at`.
    let next_char = |at: usize| at + content[at..].chars().next().map_or(1, char::len_utf8);
    let mut i = 0;
    let mut at_line_start = true;
    while i < n {
        let c = bytes[i];
        // `=begin` / `=end` block comments at the start of a line.
        if at_line_start && c == b'=' && bytes[i..].starts_with(b"=begin") {
            let start = i;
            i += "=begin".len();
            while i < n {
                if bytes[i] == b'\n' {
                    let mut j = i + 1;
                    while j < n && (bytes[j] == b' ' || bytes[j] == b'\t') {
                        j += 1;
                    }
                    if bytes[j..].starts_with(b"=end") {
                        i = j + "=end".len();
                        while i < n && bytes[i] != b'\n' {
                            i = next_char(i);
                        }
                        break;
                    }
                }
                i = next_char(i);
            }
            blank_into(&mut out, content, &mut copied, start, i, Blanking::Bytes);
            at_line_start = i > 0 && bytes[i - 1] == b'\n';
            continue;
        }
        // String literals.
        if c == b'"' || c == b'\'' {
            i += 1;
            while i < n && bytes[i] != c {
                if bytes[i] == b'\\' && i + 1 < n {
                    i = next_char(i + 1);
                    continue;
                }
                if bytes[i] == b'\n' {
                    break;
                }
                i = next_char(i);
            }
            if i < n && bytes[i] == c {
                i += 1;
            }
            at_line_start = false;
            continue;
        }
        // Line comment.
        if c == b'#' {
            let start = i;
            while i < n && bytes[i] != b'\n' {
                i = next_char(i);
            }
            blank_into(&mut out, content, &mut copied, start, i, Blanking::Bytes);
            at_line_start = false;
            continue;
        }
        if c == b'\n' {
            at_line_start = true;
            i += 1;
            continue;
        }
        if c == b' ' || c == b'\t' {
            i += 1;
            continue;
        }
        at_line_start = false;
        i = next_char(i);
    }
    out.push_str(&content[copied..]);
    out
}

/// [`strip_comments_for_regex`] for Rust with each blanked BYTE but a
/// newline a space (W7-19h), the way [`strip_js_comments_keeping_offsets`]
/// blanks JavaScript: a `/* */` comment, the nested ones in it counted, and
/// a `//` comment to the end of its line become spaces, a `"` string stays
/// across lines, a `'` literal (a lifetime too, as upstream reads it) stays
/// to the next `'` or the end of its line, and every byte offset of
/// `content` is an offset of the result. The scan is `strip_rust`'s, byte by
/// byte: every byte it looks for is ASCII, and a backslash skips the byte
/// after it, the first of its character; any more are bytes no delimiter
/// equals.
pub(crate) fn strip_rust_comments_keeping_offsets(content: &str) -> String {
    let bytes = content.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut copied = 0;
    let mut i = 0;
    while i < n {
        let c = bytes[i];
        let c2 = bytes.get(i + 1).copied().unwrap_or(0);
        if c == b'/' && c2 == b'*' {
            let start = i;
            i += 2;
            let mut depth = 1;
            while i < n && depth > 0 {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            blank_into(&mut out, content, &mut copied, start, i, Blanking::Bytes);
            continue;
        }
        if c == b'/' && c2 == b'/' {
            let start = i;
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            blank_into(&mut out, content, &mut copied, start, i, Blanking::Bytes);
            continue;
        }
        if c == b'"' || c == b'\'' {
            i += 1;
            while i < n && bytes[i] != c {
                if bytes[i] == b'\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if c == b'\'' && bytes[i] == b'\n' {
                    break;
                }
                i += 1;
            }
            if i < n && bytes[i] == c {
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    out.push_str(&content[copied..]);
    out
}

/// [`strip_comments_for_regex`] for Go with each blanked BYTE but a newline
/// a space (W7-19i), the way [`strip_js_comments_keeping_offsets`] blanks
/// JavaScript: a `/* */` comment and a `//` comment to the end of its line
/// become spaces, a `"` string and a `'` rune (each ending at a newline) and
/// a backtick raw string stay, and every byte offset of `content` is an
/// offset of the result. The scan is `strip_go`'s, byte by byte: every byte
/// it looks for is ASCII, and a backslash skips the whole character after
/// it.
pub(crate) fn strip_go_comments_keeping_offsets(content: &str) -> String {
    let bytes = content.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut copied = 0;
    // The offset just past the character that starts at `at`.
    let next_char = |at: usize| at + content[at..].chars().next().map_or(1, char::len_utf8);
    let mut i = 0;
    while i < n {
        let c = bytes[i];
        let c2 = bytes.get(i + 1).copied().unwrap_or(0);
        // Block comment.
        if c == b'/' && c2 == b'*' {
            let start = i;
            i += 2;
            while i < n && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                i = next_char(i);
            }
            if i < n {
                i += 2;
            }
            blank_into(&mut out, content, &mut copied, start, i, Blanking::Bytes);
            continue;
        }
        // Line comment.
        if c == b'/' && c2 == b'/' {
            let start = i;
            while i < n && bytes[i] != b'\n' {
                i = next_char(i);
            }
            blank_into(&mut out, content, &mut copied, start, i, Blanking::Bytes);
            continue;
        }
        // Raw string: kept, with no escapes.
        if c == b'`' {
            i += 1;
            while i < n && bytes[i] != b'`' {
                i = next_char(i);
            }
            if i < n {
                i += 1;
            }
            continue;
        }
        // String or rune: kept, up to a newline.
        if c == b'"' || c == b'\'' {
            i += 1;
            while i < n && bytes[i] != c {
                if bytes[i] == b'\\' && i + 1 < n {
                    i = next_char(i + 1);
                    continue;
                }
                if bytes[i] == b'\n' {
                    break;
                }
                i = next_char(i);
            }
            if i < n && bytes[i] == c {
                i += 1;
            }
            continue;
        }
        i = next_char(i);
    }
    out.push_str(&content[copied..]);
    out
}

/// How a comment's text is blanked: one space per character, or per byte.
#[derive(Clone, Copy)]
enum Blanking {
    Characters,
    Bytes,
}

fn strip_c_style_blanking(
    src: &str,
    allow_single_quote_strings: bool,
    blanking: Blanking,
) -> String {
    let bytes = src.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    // Bytes of `src` before this one are in `out`.
    let mut copied = 0;
    let mut i = 0;
    while i < n {
        let c = bytes[i];
        let c2 = bytes.get(i + 1).copied().unwrap_or(0);

        // Block comment.
        if c == b'/' && c2 == b'*' {
            let start = i;
            i += 2;
            while i < n && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                i += 1;
            }
            if i < n {
                i += 2;
            }
            blank_into(&mut out, src, &mut copied, start, i, blanking);
            continue;
        }

        // Line comment.
        if c == b'/' && c2 == b'/' {
            let start = i;
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            blank_into(&mut out, src, &mut copied, start, i, blanking);
            continue;
        }

        // String literals.
        if c == b'"' || (allow_single_quote_strings && c == b'\'') || c == b'`' {
            let quote = c;
            i += 1;
            while i < n && bytes[i] != quote {
                // The escaped character's first byte; any more are bytes no
                // delimiter equals.
                if bytes[i] == b'\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if quote != b'`' && bytes[i] == b'\n' {
                    break;
                }
                i += 1;
            }
            if i < n && bytes[i] == quote {
                i += 1;
            }
            continue;
        }

        i += 1;
    }
    out.push_str(&src[copied..]);
    out
}

/// Copy `src[*copied..start]` to `out`, then `src[start..end]` with each
/// character (or byte) but a newline as a space ([`blank_range`] over a
/// string).
fn blank_into(
    out: &mut String,
    src: &str,
    copied: &mut usize,
    start: usize,
    end: usize,
    blanking: Blanking,
) {
    out.push_str(&src[*copied..start]);
    match blanking {
        Blanking::Characters => out.extend(
            src[start..end]
                .chars()
                .map(|c| if c == '\n' { '\n' } else { ' ' }),
        ),
        Blanking::Bytes => out.extend(
            src[start..end]
                .bytes()
                .map(|b| if b == b'\n' { '\n' } else { ' ' }),
        ),
    }
    *copied = end;
}

/// `stripPhp` (`strip-comments.ts:265-321`).
fn strip_php(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = chars.clone();
    let n = chars.len();
    let mut i = 0;
    while i < n {
        let c = chars[i];
        let c2 = chars.get(i + 1).copied().unwrap_or('\0');

        if c == '/' && c2 == '*' {
            let start = i;
            i += 2;
            while i < n && !(chars[i] == '*' && chars.get(i + 1).copied() == Some('/')) {
                i += 1;
            }
            if i < n {
                i += 2;
            }
            blank_range(&mut out, &chars, start, i);
            continue;
        }

        if c == '/' && c2 == '/' {
            let start = i;
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            blank_range(&mut out, &chars, start, i);
            continue;
        }

        if c == '#' {
            let start = i;
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            blank_range(&mut out, &chars, start, i);
            continue;
        }

        if c == '"' || c == '\'' || c == '`' {
            let quote = c;
            i += 1;
            while i < n && chars[i] != quote {
                if chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if chars[i] == '\n' {
                    break;
                }
                i += 1;
            }
            if i < n && chars[i] == quote {
                i += 1;
            }
            continue;
        }

        i += 1;
    }
    out.into_iter().collect()
}

/// `stripGo` (`strip-comments.ts:325-394`).
fn strip_go(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = chars.clone();
    let n = chars.len();
    let mut i = 0;
    while i < n {
        let c = chars[i];
        let c2 = chars.get(i + 1).copied().unwrap_or('\0');

        if c == '/' && c2 == '*' {
            let start = i;
            i += 2;
            while i < n && !(chars[i] == '*' && chars.get(i + 1).copied() == Some('/')) {
                i += 1;
            }
            if i < n {
                i += 2;
            }
            blank_range(&mut out, &chars, start, i);
            continue;
        }

        if c == '/' && c2 == '/' {
            let start = i;
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            blank_range(&mut out, &chars, start, i);
            continue;
        }

        // Raw string with backticks — keep contents (the upstream does not blank them).
        if c == '`' {
            i += 1;
            while i < n && chars[i] != '`' {
                i += 1;
            }
            if i < n {
                i += 1;
            }
            continue;
        }

        if c == '"' {
            i += 1;
            while i < n && chars[i] != '"' {
                if chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if chars[i] == '\n' {
                    break;
                }
                i += 1;
            }
            if i < n && chars[i] == '"' {
                i += 1;
            }
            continue;
        }

        if c == '\'' {
            i += 1;
            while i < n && chars[i] != '\'' {
                if chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if chars[i] == '\n' {
                    break;
                }
                i += 1;
            }
            if i < n && chars[i] == '\'' {
                i += 1;
            }
            continue;
        }

        i += 1;
    }
    out.into_iter().collect()
}

/// `stripRust` (`strip-comments.ts:398-469`) — nested block comments.
fn strip_rust(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = chars.clone();
    let n = chars.len();
    let mut i = 0;
    while i < n {
        let c = chars[i];
        let c2 = chars.get(i + 1).copied().unwrap_or('\0');

        // Nested block comment.
        if c == '/' && c2 == '*' {
            let start = i;
            i += 2;
            let mut depth = 1;
            while i < n && depth > 0 {
                if chars[i] == '/' && chars.get(i + 1).copied() == Some('*') {
                    depth += 1;
                    i += 2;
                } else if chars[i] == '*' && chars.get(i + 1).copied() == Some('/') {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            blank_range(&mut out, &chars, start, i);
            continue;
        }

        if c == '/' && c2 == '/' {
            let start = i;
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            blank_range(&mut out, &chars, start, i);
            continue;
        }

        if c == '"' {
            i += 1;
            while i < n && chars[i] != '"' {
                if chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                i += 1;
            }
            if i < n && chars[i] == '"' {
                i += 1;
            }
            continue;
        }

        if c == '\'' {
            i += 1;
            while i < n && chars[i] != '\'' {
                if chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if chars[i] == '\n' {
                    break;
                }
                i += 1;
            }
            if i < n && chars[i] == '\'' {
                i += 1;
            }
            continue;
        }

        i += 1;
    }
    out.into_iter().collect()
}

fn starts_with(chars: &[char], at: usize, needle: &str) -> bool {
    let nch: Vec<char> = needle.chars().collect();
    if at + nch.len() > chars.len() {
        return false;
    }
    chars[at..at + nch.len()] == nch[..]
}

/// Blank the contents of `'…'`, `"…"` and `` `…` `` literals with spaces,
/// keeping the quotes and every newline (`blankStringContents`,
/// `strip-comments.ts`, upstream v1.6.1).
///
/// A quote inside a JS regex literal is data, not the start of a string: a
/// `/` that follows expression-start punctuation or keyword skips to that
/// regex's closing `/` on the same line. Single- and double-quoted literals
/// stop at an unterminated line end; templates span lines. Run it after
/// [`strip_comments_for_regex`], so a quote inside a comment cannot open a
/// literal. Like that stripper it replaces character for character, so the
/// composed view keeps every line's character offsets.
pub fn blank_string_contents(text: &str) -> String {
    // Read over bytes, as [`strip_c_style`]: the delimiters are ASCII, and a
    // blanked character is one space whatever its length. The character and
    // offset arrays took sixteen bytes a character, and module facts blank
    // whole files, typescript-large's three-megabyte checker among them.
    let bytes = text.as_bytes();
    let n = bytes.len();
    let char_len = |at: usize| text[at..].chars().next().map_or(1, char::len_utf8);
    let mut out = String::with_capacity(n);
    // Bytes of `text` before this one are in `out`.
    let mut copied = 0;
    let mut i = 0;
    while i < n {
        let c = bytes[i];
        if c == b'/' && regex_literal_may_start(&text[..i]) {
            let mut end = i + 1;
            let mut in_class = false;
            while end < n && bytes[end] != b'\n' {
                match bytes[end] {
                    b'\\' => {
                        end += 2;
                        continue;
                    }
                    b'[' => in_class = true,
                    b']' => in_class = false,
                    b'/' if !in_class => break,
                    _ => {}
                }
                end += 1;
            }
            if end < n && bytes[end] == b'/' {
                i = end + 1;
                continue;
            }
        }
        if c == b'"' || c == b'\'' || c == b'`' {
            let quote = c;
            i += 1;
            out.push_str(&text[copied..i]);
            while i < n && bytes[i] != quote {
                if bytes[i] == b'\\' && i + 1 < n {
                    // The backslash and the character it escapes, a newline
                    // included.
                    out.push_str("  ");
                    i += 1 + char_len(i + 1);
                    continue;
                }
                if quote != b'`' && bytes[i] == b'\n' {
                    break;
                }
                out.push(if bytes[i] == b'\n' { '\n' } else { ' ' });
                i += char_len(i);
            }
            copied = i;
            if i < n && bytes[i] == quote {
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    out.push_str(&text[copied..]);
    out
}

/// [`blank_string_contents`] read over bytes, with the contents of each
/// regex literal blanked too, as upstream's `jsScopeFile` blanks them (B-TS7):
/// each blanked byte but a newline becomes a space, so every byte offset of
/// `text` is an offset of the result, and a bracket in `")"`, `` `${s})` ``
/// or `/\)/` pairs with nothing. Run it after
/// [`strip_js_comments_keeping_offsets`].
///
/// With the result comes whether it blanked a `{` or `}` where JSX text
/// reads as a literal: a regular expression opened right after a `<` (a
/// closing tag's `/`) or whose text starts with `>` (a self-closing tag's
/// `/>`; no regular expression is written either way), a quoted string
/// that runs to its line's end (an apostrophe in JSX text), or any regular
/// expression or quoted string whose braces do not pair by count.
pub(crate) fn blank_js_literals_keeping_offsets(text: &str) -> (String, bool) {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let char_len = |at: usize| text[at..].chars().next().map_or(1, char::len_utf8);
    let hides_brace =
        |from: usize, to: usize| bytes[from..to].iter().any(|b| matches!(b, b'{' | b'}'));
    let unpaired = |from: usize, to: usize| {
        bytes[from..to].iter().fold(0isize, |open, b| match b {
            b'{' => open + 1,
            b'}' => open - 1,
            _ => open,
        }) != 0
    };
    let mut hides_jsx_braces = false;
    let mut out = String::with_capacity(n);
    // Bytes of `text` before this one are in `out`.
    let mut copied = 0;
    let mut i = 0;
    while i < n {
        let c = bytes[i];
        if c == b'/' && regex_literal_may_start(&text[..i]) {
            let mut end = i + 1;
            let mut in_class = false;
            while end < n && bytes[end] != b'\n' {
                match bytes[end] {
                    b'\\' => {
                        end += 2;
                        continue;
                    }
                    b'[' => in_class = true,
                    b']' => in_class = false,
                    b'/' if !in_class => break,
                    _ => {}
                }
                end += 1;
            }
            if end < n && bytes[end] == b'/' {
                hides_jsx_braces |= (((i > 0 && bytes[i - 1] == b'<')
                    || bytes.get(i + 1) == Some(&b'>'))
                    && hides_brace(i + 1, end))
                    || unpaired(i + 1, end);
                blank_into(&mut out, text, &mut copied, i + 1, end, Blanking::Bytes);
                i = end + 1;
                continue;
            }
        }
        if c == b'"' || c == b'\'' || c == b'`' {
            let quote = c;
            i += 1;
            let start = i;
            while i < n && bytes[i] != quote {
                if bytes[i] == b'\\' && i + 1 < n {
                    // The backslash and the character it escapes, a newline
                    // included.
                    i += 1 + char_len(i + 1);
                    continue;
                }
                if quote != b'`' && bytes[i] == b'\n' {
                    break;
                }
                i += char_len(i);
            }
            hides_jsx_braces |= quote != b'`'
                && ((bytes.get(i) != Some(&quote) && hides_brace(start, i)) || unpaired(start, i));
            blank_into(&mut out, text, &mut copied, start, i, Blanking::Bytes);
            if i < n && bytes[i] == quote {
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    out.push_str(&text[copied..]);
    (out, hides_jsx_braces)
}

/// Whether a `/` whose preceding text is `before` opens a regex literal:
/// upstream tests `(?:^|[=(:,)!&|?;{}\[\]+*%~^<>-]|\b(?:return|…))\s*$`
/// against the 32 characters before it, where `^` is the start of that window.
fn regex_literal_may_start(before: &str) -> bool {
    const KEYWORDS: [&str; 14] = [
        "return",
        "throw",
        "case",
        "yield",
        "await",
        "else",
        "do",
        "typeof",
        "void",
        "delete",
        "new",
        "in",
        "of",
        "instanceof",
    ];
    let window_start = before
        .char_indices()
        .rev()
        .nth(31)
        .map_or(0, |(offset, _)| offset);
    let window = &before[window_start..];
    let trimmed = window.trim_end_matches(char::is_whitespace);
    let Some(last) = trimmed.chars().next_back() else {
        return true;
    };
    if "=(:,)!&|?;{}[]+*%~^<>-".contains(last) {
        return true;
    }
    KEYWORDS.iter().any(|keyword| {
        trimmed.strip_suffix(keyword).is_some_and(|head| {
            !head
                .chars()
                .next_back()
                .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The character-array `blankStringContents` [`blank_string_contents`]
    /// replaced, kept as its oracle.
    fn blank_string_contents_chars(text: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        let mut out = chars.clone();
        let n = chars.len();
        // Byte offset of each char, for the regex-start look-behind window.
        let offsets: Vec<usize> = text.char_indices().map(|(offset, _)| offset).collect();
        let mut i = 0;
        while i < n {
            let c = chars[i];
            if c == '/' && regex_literal_may_start(&text[..offsets[i]]) {
                let mut end = i + 1;
                let mut in_class = false;
                while end < n && chars[end] != '\n' {
                    match chars[end] {
                        '\\' => {
                            end += 2;
                            continue;
                        }
                        '[' => in_class = true,
                        ']' => in_class = false,
                        '/' if !in_class => break,
                        _ => {}
                    }
                    end += 1;
                }
                if end < n && chars[end] == '/' {
                    i = end + 1;
                    continue;
                }
            }
            if c == '"' || c == '\'' || c == '`' {
                let quote = c;
                i += 1;
                while i < n && chars[i] != quote {
                    if chars[i] == '\\' && i + 1 < n {
                        out[i] = ' ';
                        out[i + 1] = ' ';
                        i += 2;
                        continue;
                    }
                    if quote != '`' && chars[i] == '\n' {
                        break;
                    }
                    if chars[i] != '\n' {
                        out[i] = ' ';
                    }
                    i += 1;
                }
                if i < n && chars[i] == quote {
                    i += 1;
                }
                continue;
            }
            i += 1;
        }
        out.into_iter().collect()
    }

    /// The character-array `stripCStyle` [`strip_c_style`] replaced, kept as
    /// its oracle.
    fn strip_c_style_chars(src: &str, allow_single_quote_strings: bool) -> String {
        let chars: Vec<char> = src.chars().collect();
        let mut out = chars.clone();
        let n = chars.len();
        let mut i = 0;
        while i < n {
            let c = chars[i];
            let c2 = chars.get(i + 1).copied().unwrap_or('\0');

            // Block comment.
            if c == '/' && c2 == '*' {
                let start = i;
                i += 2;
                while i < n && !(chars[i] == '*' && chars.get(i + 1).copied() == Some('/')) {
                    i += 1;
                }
                if i < n {
                    i += 2;
                }
                blank_range(&mut out, &chars, start, i);
                continue;
            }

            // Line comment.
            if c == '/' && c2 == '/' {
                let start = i;
                while i < n && chars[i] != '\n' {
                    i += 1;
                }
                blank_range(&mut out, &chars, start, i);
                continue;
            }

            // String literals.
            if c == '"' || (allow_single_quote_strings && c == '\'') || c == '`' {
                let quote = c;
                i += 1;
                while i < n && chars[i] != quote {
                    if chars[i] == '\\' && i + 1 < n {
                        i += 2;
                        continue;
                    }
                    if quote != '`' && chars[i] == '\n' {
                        break;
                    }
                    i += 1;
                }
                if i < n && chars[i] == quote {
                    i += 1;
                }
                continue;
            }

            i += 1;
        }
        out.into_iter().collect()
    }

    /// The byte stripper and string blanker write what the character ones
    /// did: comments and strings around multi-byte characters, an escaped multi-byte
    /// character, unterminated comments and strings, CRLF, and every file of
    /// the extraction fixtures and of this crate's sources.
    #[test]
    fn c_style_bytes_strip_as_the_character_version_did() {
        let samples = [
            "",
            "/",
            "/*",
            "//",
            "a /* é ü */ b // ß\nc",
            "x = \"é // not\"; // ü\ny = 'ç /* no */'; /* open é",
            "s = \"\\é\"; t = '\\'; u = `\\`",
            "`multi\nline é // kept`\n// gone ü",
            "a\r\n// cr é\r\nb /* x\r\n y */ c",
            "unterminated \"string é\nnext // c",
            "tail \\",
            "q = '\\é' // ü",
            "😀 /* 😀 */ \"😀\" // 😀",
        ];
        let blank_samples = [
            "x = 'é\\ü' + \"a\\\nb\" + `t\né ${y}`;",
            "r = /[\"']é/g; s = 'q'; t = a / b / 'c';",
            "return /é\\/'/.test(s) && 'ü'",
            "'unterminated é\nnext 'x'",
            "`open template é",
            "s = '\\",
            "😀 '😀' \"😀\\😀\" `😀`",
        ];
        for sample in samples.iter().chain(&blank_samples) {
            for quotes in [true, false] {
                assert_eq!(
                    strip_c_style(sample, quotes),
                    strip_c_style_chars(sample, quotes),
                    "{sample:?}"
                );
            }
            assert_eq!(
                blank_string_contents(sample),
                blank_string_contents_chars(sample),
                "{sample:?}"
            );
        }
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut dirs = vec![
            manifest.join("src"),
            manifest.join("tests"),
            manifest.join("../codegraph-extract/tests/fixtures"),
            manifest.join("../codegraph-bench/fixtures"),
        ];
        let mut compared = 0;
        while let Some(dir) = dirs.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    dirs.push(path);
                } else if let Ok(text) = std::fs::read_to_string(&path) {
                    for quotes in [true, false] {
                        assert_eq!(
                            strip_c_style(&text, quotes),
                            strip_c_style_chars(&text, quotes),
                            "{}",
                            path.display()
                        );
                    }
                    let code = strip_c_style(&text, true);
                    assert_eq!(
                        blank_string_contents(&code),
                        blank_string_contents_chars(&code),
                        "{}",
                        path.display()
                    );
                    assert_eq!(
                        blank_string_contents(&text),
                        blank_string_contents_chars(&text),
                        "{}",
                        path.display()
                    );
                    compared += 1;
                }
            }
        }
        assert!(compared > 50, "{compared}");
    }

    #[test]
    fn blank_string_contents_keeps_quotes_newlines_and_code() {
        let input = "import a from \"./a\";\nconst t = `x\nimport fake from \"fake\";\n`;\nf('b');";
        assert_eq!(
            blank_string_contents(input),
            "import a from \"   \";\nconst t = ` \n                        \n`;\nf(' ');"
        );
    }

    #[test]
    fn blank_string_contents_skips_quotes_inside_regex_literals() {
        // The `'` inside the regex is data; the literal after it is blanked.
        let input = "const r = /it's/; const s = 'x';";
        assert_eq!(
            blank_string_contents(input),
            "const r = /it's/; const s = ' ';"
        );
        // Division is not a regex: `a / b` keeps scanning for literals.
        assert_eq!(blank_string_contents("x = a / b + 'q'"), "x = a / b + ' '");
        // A keyword opens an expression, so `return /'/` is a regex.
        assert_eq!(
            blank_string_contents("return /'/.test(s)"),
            "return /'/.test(s)"
        );
    }

    #[test]
    fn blank_string_contents_stops_single_quotes_at_line_end() {
        assert_eq!(blank_string_contents("'abc\nd'e'"), "'   \nd' '");
        assert_eq!(blank_string_contents("\"é\\\"ü\" x"), "\"    \" x");
    }

    #[test]
    fn python_blanks_comment_preserves_offsets() {
        // strip-comments.ts:9-11 worked example.
        let input = "x = 1  # path('/fake/', V)\n real = 2";
        let out = strip_comments_for_regex(input, CommentLang::Python);
        assert_eq!(out, "x = 1                     \n real = 2");
        // Newlines preserved → same number of lines.
        assert_eq!(out.lines().count(), input.lines().count());
    }

    #[test]
    fn rust_strips_nested_block_comments() {
        let input = "let a = 1; /* outer /* inner */ still */ let b = 2;";
        let out = strip_comments_for_regex(input, CommentLang::Rust);
        assert!(out.starts_with("let a = 1; "));
        assert!(out.trim_end().ends_with("let b = 2;"));
        assert!(!out.contains("inner"));
    }

    /// The blanking always keeps the same length and preserves `\n` positions,
    /// so line counts and byte offsets are stable across every language.
    fn assert_offsets_preserved(input: &str, out: &str) {
        assert_eq!(out.chars().count(), input.chars().count());
        let in_nl: Vec<usize> = input
            .char_indices()
            .filter(|(_, c)| *c == '\n')
            .map(|(i, _)| i)
            .collect();
        let out_nl: Vec<usize> = out
            .char_indices()
            .filter(|(_, c)| *c == '\n')
            .map(|(i, _)| i)
            .collect();
        assert_eq!(in_nl, out_nl);
    }

    #[test]
    fn python_triple_quoted_string_blanked() {
        let input = "a = 1\nx = \"\"\"multi\nline # not comment\n\"\"\"\nb = 2";
        let out = strip_comments_for_regex(input, CommentLang::Python);
        assert_offsets_preserved(input, &out);
        assert!(out.starts_with("a = 1\n"));
        assert!(out.trim_end().ends_with("b = 2"));
        assert!(!out.contains("multi"));
        assert!(!out.contains("not comment"));
        assert_eq!(out.lines().count(), input.lines().count());
    }

    #[test]
    fn python_triple_quoted_single_quotes_and_escapes() {
        let input = "x = '''a\\'''b'''c";
        let out = strip_comments_for_regex(input, CommentLang::Python);
        assert_offsets_preserved(input, &out);
        assert!(out.ends_with('c'));
    }

    #[test]
    fn python_single_line_string_with_hash_inside() {
        let input = "url = \"http://x#frag\"  # real comment";
        let out = strip_comments_for_regex(input, CommentLang::Python);
        assert_offsets_preserved(input, &out);
        // The `#frag` inside the string is not treated as a comment; the string
        // itself is kept intact (single-line strings are NOT blanked in python).
        assert!(out.contains("http://x#frag"));
        // The trailing real comment IS blanked.
        assert!(!out.contains("real comment"));
    }

    #[test]
    fn python_string_escape_and_unterminated() {
        let input = "s = \"esc\\\"still\ncode = 1";
        let out = strip_comments_for_regex(input, CommentLang::Python);
        assert_offsets_preserved(input, &out);
        assert!(out.contains("code = 1"));
    }

    #[test]
    fn python_single_quote_string_kept() {
        let input = "a = 'literal' # c";
        let out = strip_comments_for_regex(input, CommentLang::Python);
        assert!(out.contains("'literal'"));
        assert!(!out.contains("# c") || out.contains("   "));
    }

    #[test]
    fn ruby_begin_end_block_comment_blanked() {
        let input = "x = 1\n=begin\nthis is\na comment\n=end\ny = 2";
        let out = strip_comments_for_regex(input, CommentLang::Ruby);
        assert_offsets_preserved(input, &out);
        assert!(out.starts_with("x = 1\n"));
        assert!(out.trim_end().ends_with("y = 2"));
        assert!(!out.contains("this is"));
        assert!(!out.contains("comment"));
    }

    #[test]
    fn ruby_begin_end_indented_end() {
        let input = "=begin\ndoc\n  =end\nreal = 3";
        let out = strip_comments_for_regex(input, CommentLang::Ruby);
        assert_offsets_preserved(input, &out);
        assert!(out.contains("real = 3"));
        assert!(!out.contains("doc"));
    }

    #[test]
    fn ruby_line_comment_and_string() {
        let input = "name = \"foo#bar\" # trailing";
        let out = strip_comments_for_regex(input, CommentLang::Ruby);
        assert_offsets_preserved(input, &out);
        assert!(out.contains("\"foo#bar\""));
        assert!(!out.contains("trailing"));
    }

    #[test]
    fn ruby_string_escape_and_newline_break() {
        let input = "a = 'x\\'y'\nb = \"unterminated\nc = 1";
        let out = strip_comments_for_regex(input, CommentLang::Ruby);
        assert_offsets_preserved(input, &out);
        assert!(out.contains("c = 1"));
    }

    #[test]
    fn ruby_whitespace_before_hash_not_line_start() {
        // A `#` not at line start after code is still a line comment.
        let input = "  code # note";
        let out = strip_comments_for_regex(input, CommentLang::Ruby);
        assert!(out.contains("code"));
        assert!(!out.contains("note"));
    }

    #[test]
    fn js_block_and_line_comments() {
        let input = "let a = 1; /* block */ let b = 2; // line\nlet c = 3;";
        let out = strip_comments_for_regex(input, CommentLang::JavaScript);
        assert_offsets_preserved(input, &out);
        assert!(!out.contains("block"));
        assert!(!out.contains("line"));
        assert!(out.contains("let c = 3;"));
    }

    #[test]
    fn js_template_literal_multiline_skipped_not_treated_as_comment() {
        let input = "const t = `line1\nline2 // not comment`;\nx = 1";
        let out = strip_comments_for_regex(input, CommentLang::TypeScript);
        assert_offsets_preserved(input, &out);
        // String literals are SKIPPED (advanced past) but not blanked, so the
        // template body survives; the point is the inner `//` is not a comment.
        assert!(out.contains("not comment"));
        assert!(out.contains("x = 1"));
    }

    #[test]
    fn js_single_quote_allowed() {
        let input = "let s = 'a//b'; // c";
        let out = strip_comments_for_regex(input, CommentLang::JavaScript);
        assert_offsets_preserved(input, &out);
        assert!(!out.contains("c"));
    }

    /// W7-09d: blanked byte for byte, a comment holding non-ASCII text keeps
    /// every byte offset after it, where blanking it character for character
    /// keeps only the character count.
    #[test]
    fn js_comments_blanked_byte_for_byte_keep_byte_offsets() {
        let input = "// the app’s routes — é\nconst a = '// no'; /* ü */ b;\n";
        let out = strip_js_comments_keeping_offsets(input);
        assert_eq!(out.len(), input.len());
        assert_eq!(out.find("const"), input.find("const"));
        assert_eq!(out.find(" b;"), input.find(" b;"));
        let first_line = input.find('\n').unwrap();
        assert_eq!(out[..first_line], " ".repeat(first_line));
        assert!(out.contains("'// no'"));
        assert!(!out.contains('ü'));
    }

    /// W7-19b: the Python twin blanks what `strip_python` blanks, one space
    /// per byte, so on ASCII text the two agree and past non-ASCII text in a
    /// comment or a docstring every byte offset still holds.
    #[test]
    fn python_comments_blanked_byte_for_byte_keep_byte_offsets() {
        for ascii in [
            "x = 1  # note\ny = 'a # b'\n",
            "def f():\n    \"\"\"doc\n    more\"\"\"\n    return \"x\"\n",
            "s = 'it\\'s' # c\nt = '''a\\''' b'''\n",
            "u = 'open\n# next\n",
            "\"\"\"never closed\n# x\n",
            "x = '\\\n# not a comment\n",
        ] {
            assert_eq!(
                strip_python_comments_keeping_offsets(ascii),
                strip_comments_for_regex(ascii, CommentLang::Python),
                "{ascii:?}"
            );
        }
        let input = "# café — ü 😀\npath('/x', v)  # é\n\"\"\"日本\"\"\"\nurl('/y', w)\n";
        let out = strip_python_comments_keeping_offsets(input);
        assert_eq!(out.len(), input.len());
        assert_eq!(out.find("path"), input.find("path"));
        assert_eq!(out.find("url"), input.find("url"));
        assert!(!out.contains('é') && !out.contains('日') && !out.contains('😀'));
        assert_eq!(out.matches('\n').count(), input.matches('\n').count());
        // A backslash in a string skips the whole character after it.
        let escaped = "s = 'a\\é' # c\n";
        assert_eq!(
            strip_python_comments_keeping_offsets(escaped).find('#'),
            None
        );
        assert!(strip_python_comments_keeping_offsets(escaped).starts_with("s = 'a\\é'"));
    }

    /// W7-19d: the PHP twin blanks what `strip_php` blanks, one space per
    /// byte: on ASCII text the two agree, and past non-ASCII text in a
    /// comment every byte offset still holds.
    #[test]
    fn php_comments_blanked_byte_for_byte_keep_byte_offsets() {
        for ascii in [
            "<?php\n// Route::prefix('old')->group(function () {\nRoute::get('kept', [X::class, 'y']);\n",
            "<?php\n/* a\n b */ Route::get('/a', 'C@m'); # tail\n",
            "<?php\n$s = \"it\\\"s // not\"; $t = 'a # b'; $u = `ls # x`;\n",
            "<?php\n$open = 'never closed\n// next\n",
            "<?php\n/* never closed\nRoute::get('x');\n",
            "<?php\n#[Attribute]\nfunction f() {}\n",
            "<?php\n$e = 'a\\\n// after\n",
        ] {
            assert_eq!(
                strip_php_comments_keeping_offsets(ascii),
                strip_comments_for_regex(ascii, CommentLang::Php),
                "{ascii:?}"
            );
        }
        let input = "<?php\n// café — ü 😀\nRoute::get('/é', 'C@m'); /* 日本 */ Route::post('/x', 'D@n');\n";
        let out = strip_php_comments_keeping_offsets(input);
        assert_eq!(out.len(), input.len());
        assert_eq!(out.find("Route::get"), input.find("Route::get"));
        assert_eq!(out.find("Route::post"), input.find("Route::post"));
        // A string keeps its text; a comment's goes.
        assert!(out.contains("'/é'"));
        assert!(!out.contains('ü') && !out.contains('日') && !out.contains('😀'));
        assert_eq!(out.matches('\n').count(), input.matches('\n').count());
        // A backslash in a string skips the whole character after it.
        let escaped = "<?php $s = 'a\\é' # c\n";
        let out = strip_php_comments_keeping_offsets(escaped);
        assert_eq!(out.find('#'), None);
        assert!(out.starts_with("<?php $s = 'a\\é'"));
    }

    /// W7-19e: the Ruby twin blanks what `strip_ruby` blanks, one space per
    /// byte: on ASCII text the two agree, and past non-ASCII text in a
    /// comment every byte offset still holds.
    #[test]
    fn ruby_comments_blanked_byte_for_byte_keep_byte_offsets() {
        for ascii in [
            "# get '/fake', to: 'fake#index'\nget '/real', to: 'real#index' # tail\n",
            "=begin\nget '/a', to: 'b#c'\n  =end trailing\nget '/d'\n",
            "  =begin\nx\n=end\ny = 1\n",
            "\t=begin\nget '/a', to: 'b#c'\n\t=end\nget '/d', to: 'e#f'\n",
            " \t =begin\nx\n=end\n",
            "x = 1 =begin\n=end\n",
            "s = \"a # b\"; t = 'c # d' # e\n",
            "s = \"it\\\"s # not\" # yes\n",
            "open = 'never closed\n# next\n",
            "=begin\nnever closed\n",
            "e = 'a\\\n# after\n",
        ] {
            assert_eq!(
                strip_ruby_comments_keeping_offsets(ascii),
                strip_comments_for_regex(ascii, CommentLang::Ruby),
                "{ascii:?}"
            );
        }
        let input =
            "# café — ü 😀\nget '/é', to: 'a#b' # 日本\n=begin\nünïcode 😀\n=end\nresources :x\n";
        let out = strip_ruby_comments_keeping_offsets(input);
        assert_eq!(out.len(), input.len());
        assert_eq!(out.find("get"), input.find("get"));
        assert_eq!(out.find("resources"), input.find("resources"));
        // A string keeps its text; a comment's goes.
        assert!(out.contains("'/é'") && out.contains("'a#b'"));
        assert!(!out.contains('ü') && !out.contains('日') && !out.contains('😀'));
        assert_eq!(out.matches('\n').count(), input.matches('\n').count());
        // A backslash in a string skips the whole character after it.
        let escaped = "s = 'a\\é' # c\n";
        let out = strip_ruby_comments_keeping_offsets(escaped);
        assert_eq!(out.find('#'), None);
        assert!(out.starts_with("s = 'a\\é'"));
    }

    /// `stripped`, a character-for-character stripping of `input`, with each
    /// character it blanked a space per byte of it.
    fn blanked_by_bytes(input: &str, stripped: &str) -> String {
        let mut out = String::with_capacity(input.len());
        for (original, kept) in input.chars().zip(stripped.chars()) {
            if kept == original {
                out.push(original);
            } else {
                assert_eq!(kept, ' ', "{input:?}");
                out.extend(std::iter::repeat_n(' ', original.len_utf8()));
            }
        }
        out
    }

    /// W7-19h: the Rust twin blanks what `strip_rust` blanks, one space per
    /// byte: on ASCII text the two agree, and on any text each character
    /// `strip_rust` blanks is a space per byte of it.
    #[test]
    fn rust_comments_blanked_byte_for_byte_keep_byte_offsets() {
        for ascii in [
            "// .route(\"/fake\", get(fake_handler))\nlet app = Router::new().route(\"/real\", get(list_users));\n",
            "/* outer /* inner .route(\"/x\", get(x)) */ still */ let b = 2;",
            "let s = \"a//b /* c */\"; // trailing\nlet x = 1;",
            "let s = \"multi\nline // kept\"; // gone\n",
            "let c = 'x'; let s = \"esc\\\"y\"; // note",
            "fn f<'a>(x: &'a str) // not a comment\n// a comment\n",
            "let c = 'a\nlet x = 1; // c\n",
            "code /* open /* nested\nlet s = \"open",
            "let e = '\\''; // c\n",
            "let s = \"a\\\n// kept\"; // gone\n",
            "x /* a */ y /**/ z /*/ w */ v\n",
            "",
        ] {
            assert_eq!(
                strip_rust_comments_keeping_offsets(ascii),
                strip_comments_for_regex(ascii, CommentLang::Rust),
                "{ascii:?}"
            );
        }
        for input in [
            "// caf\u{e9} \u{2014} \u{fc} \u{1F600}\nlet s = \"/\u{e9} // \u{e9}\"; /* \u{65e5}\u{672c} /* \u{1F600} */ \u{fc} */ let t = '\u{e9}';\n",
            "fn f<'\u{e9}>(x: &'\u{e9} str) // \u{e9}\n// \u{1F600}\n",
            "let s = \"a\\\u{e9}\" // c\n",
            "/* never closed \u{1F600}\n",
        ] {
            let out = strip_rust_comments_keeping_offsets(input);
            assert_eq!(out.len(), input.len(), "{input:?}");
            assert_eq!(
                out,
                blanked_by_bytes(input, &strip_comments_for_regex(input, CommentLang::Rust)),
                "{input:?}"
            );
        }
        // A string keeps its text; a comment's goes.
        let input = "let s = \"/\u{e9}\"; // \u{e9}\n";
        let out = strip_rust_comments_keeping_offsets(input);
        assert_eq!(out.matches('\u{e9}').count(), 1);
        assert_eq!(out.find("let"), input.find("let"));
    }

    /// W7-19i: the Go twin blanks what `strip_go` blanks, one space per
    /// byte: on ASCII text the two agree, and on any text each character is
    /// kept or blanked by both, a string's, a raw string's and a rune's
    /// characters kept, a comment's blanked, an unclosed one's to the end.
    #[test]
    fn go_comments_blanked_byte_for_byte_keep_byte_offsets() {
        for ascii in [
            "r.GET(\"/a\", h) // tail\n/* r.POST(\"/b\", h) */\nr.PUT(\"/c\", h)\n",
            "s := \"it\\\"s // not\"; t := 'x'; u := `raw // kept\n/* also kept */`\n",
            "open := \"never closed\n// next\n",
            "/* never closed\nr.GET(\"/x\", h)\n",
            "e := \"a\\\n// after\n",
            "r := '\\'' // c\n",
            // A rune holding a quote or a backtick opens no string.
            "q := '\"' // c\n",
            "b := '`' // c\n",
            "x := `never closed\n// in the raw string\n",
        ] {
            assert_eq!(
                strip_go_comments_keeping_offsets(ascii),
                strip_comments_for_regex(ascii, CommentLang::Go),
                "{ascii:?}"
            );
        }
        // Each character of `source` as the byte-blanked text holds it: kept,
        // or a space when its bytes were blanked.
        let per_character = |source: &str, blanked: &str| -> String {
            source
                .char_indices()
                .map(|(at, ch)| {
                    let width = ch.len_utf8();
                    let kept = &blanked.as_bytes()[at..at + width];
                    if kept == &source.as_bytes()[at..at + width] {
                        ch
                    } else {
                        assert!(kept.iter().all(|&byte| byte == b' '), "{source:?} at {at}");
                        ' '
                    }
                })
                .collect()
        };
        for input in [
            "// café — ü 😀\nr.GET(\"/é\", h) /* 日本 */ r.POST(\"/x\", g)\n",
            "s := \"é // not\" // ü\nt := `😀 /* raw */`\n",
            "c := 'é' /* 😀\n */ x\n",
            "/* 日本 never closed\nr.GET(\"/x\", h)\n",
            "e := \"a\\é\" // c\n",
        ] {
            let out = strip_go_comments_keeping_offsets(input);
            assert_eq!(out.len(), input.len(), "{input:?}");
            assert_eq!(out.matches('\n').count(), input.matches('\n').count());
            assert_eq!(
                per_character(input, &out),
                strip_comments_for_regex(input, CommentLang::Go),
                "{input:?}"
            );
        }
        let out = strip_go_comments_keeping_offsets(
            "// café — ü 😀\nr.GET(\"/é\", h) /* 日本 */ r.POST(\"/x\", g)\n",
        );
        assert!(out.starts_with(&" ".repeat("// café — ü 😀".len())));
        assert!(out.contains("r.GET(\"/é\", h)") && out.contains("r.POST(\"/x\", g)"));
        assert!(!out.contains('日'));
    }

    #[test]
    fn java_single_quote_not_a_string() {
        // For Java, single quotes are NOT string delimiters (char literal path
        // is not enabled), so a `'` is a plain char in the scan.
        let input = "char c = 'x'; // note";
        let out = strip_comments_for_regex(input, CommentLang::Java);
        assert_offsets_preserved(input, &out);
        assert!(!out.contains("note"));
    }

    #[test]
    fn c_style_unterminated_block_comment() {
        let input = "code /* never closed";
        let out = strip_comments_for_regex(input, CommentLang::CSharp);
        assert_offsets_preserved(input, &out);
        assert!(out.starts_with("code "));
        assert!(!out.contains("never"));
    }

    #[test]
    fn c_style_string_escape_and_double_quote() {
        let input = "let s = \"esc\\\"quote\"; // trailing";
        let out = strip_comments_for_regex(input, CommentLang::Swift);
        assert_offsets_preserved(input, &out);
        assert!(!out.contains("trailing"));
    }

    #[test]
    fn php_all_comment_styles() {
        let input = "<?php\n$a = 1; // slash\n$b = 2; # hash\n/* block */ $c = 3;";
        let out = strip_comments_for_regex(input, CommentLang::Php);
        assert_offsets_preserved(input, &out);
        assert!(!out.contains("slash"));
        assert!(!out.contains("hash"));
        assert!(!out.contains("block"));
        assert!(out.contains("$c = 3;"));
    }

    #[test]
    fn php_string_and_backtick() {
        let input = "$s = \"a#b\"; $t = `cmd`; # c";
        let out = strip_comments_for_regex(input, CommentLang::Php);
        assert_offsets_preserved(input, &out);
        assert!(out.contains("\"a#b\""));
        assert!(!out.contains("# c") || out.trim_end().ends_with("`;"));
    }

    #[test]
    fn php_unterminated_block_and_escape() {
        let input = "$x = \"esc\\\"y\";\n/* open";
        let out = strip_comments_for_regex(input, CommentLang::Php);
        assert_offsets_preserved(input, &out);
        assert!(!out.contains("open"));
    }

    #[test]
    fn php_string_newline_break() {
        let input = "$s = 'unterminated\n$y = 1";
        let out = strip_comments_for_regex(input, CommentLang::Php);
        assert_offsets_preserved(input, &out);
        assert!(out.contains("$y = 1"));
    }

    #[test]
    fn go_raw_string_backtick_kept() {
        // Go raw strings (backticks) are NOT blanked — contents preserved.
        let input = "s := `raw // not comment`\nx := 1";
        let out = strip_comments_for_regex(input, CommentLang::Go);
        assert_offsets_preserved(input, &out);
        assert!(out.contains("raw // not comment"));
        assert!(out.contains("x := 1"));
    }

    #[test]
    fn go_block_line_and_double_string() {
        let input = "/* b */ s := \"a//b\" // trailing\nx := 1";
        let out = strip_comments_for_regex(input, CommentLang::Go);
        assert_offsets_preserved(input, &out);
        assert!(!out.contains(" b "));
        assert!(!out.contains("trailing"));
        assert!(out.contains("x := 1"));
    }

    #[test]
    fn go_rune_single_quote_literal() {
        let input = "r := 'x' // note";
        let out = strip_comments_for_regex(input, CommentLang::Go);
        assert_offsets_preserved(input, &out);
        assert!(!out.contains("note"));
    }

    #[test]
    fn go_string_escapes_and_unterminated() {
        let input = "s := \"esc\\\"y\"\nt := 'a\\'b'\nu := \"open\nv := 1";
        let out = strip_comments_for_regex(input, CommentLang::Go);
        assert_offsets_preserved(input, &out);
        assert!(out.contains("v := 1"));
    }

    #[test]
    fn go_unterminated_backtick_and_rune() {
        let input = "s := `open\nr := 'z";
        let out = strip_comments_for_regex(input, CommentLang::Go);
        assert_offsets_preserved(input, &out);
    }

    #[test]
    fn rust_line_comment_and_string() {
        let input = "let s = \"a//b\"; // trailing\nlet x = 1;";
        let out = strip_comments_for_regex(input, CommentLang::Rust);
        assert_offsets_preserved(input, &out);
        assert!(out.contains("\"a//b\""));
        assert!(!out.contains("trailing"));
        assert!(out.contains("let x = 1;"));
    }

    #[test]
    fn rust_char_literal_and_escape() {
        let input = "let c = 'x'; let s = \"esc\\\"y\"; // note";
        let out = strip_comments_for_regex(input, CommentLang::Rust);
        assert_offsets_preserved(input, &out);
        assert!(!out.contains("note"));
    }

    #[test]
    fn rust_unterminated_block_and_string() {
        let input = "code /* open /* nested\nlet s = \"open";
        let out = strip_comments_for_regex(input, CommentLang::Rust);
        assert_offsets_preserved(input, &out);
        assert!(out.starts_with("code "));
    }

    #[test]
    fn rust_char_newline_break() {
        let input = "let c = 'a\nlet x = 1;";
        let out = strip_comments_for_regex(input, CommentLang::Rust);
        assert_offsets_preserved(input, &out);
        assert!(out.contains("let x = 1;"));
    }

    #[test]
    fn empty_input_all_langs() {
        for lang in [
            CommentLang::Python,
            CommentLang::Ruby,
            CommentLang::JavaScript,
            CommentLang::TypeScript,
            CommentLang::Php,
            CommentLang::Java,
            CommentLang::CSharp,
            CommentLang::Swift,
            CommentLang::Go,
            CommentLang::Rust,
        ] {
            assert_eq!(strip_comments_for_regex("", lang), "");
        }
    }

    /// W7-24d: Erlang's `%` comments become spaces; a string, a quoted atom
    /// and a `$%` character literal stay, and every offset holds (upstream
    /// `stripErlang`).
    #[test]
    fn w724d_strip_erlang_keeps_strings_atoms_and_char_literals() {
        let src = "f() -> \"%s\", '%a', $%, ok. % trailing note\n-callback g() -> ok. %% doc\n";
        let out = strip_comments_for_regex(src, CommentLang::Erlang);
        let expected = src
            .replace("% trailing note", &" ".repeat(15))
            .replace("%% doc", &" ".repeat(6));
        assert_eq!(out, expected);
    }

    #[test]
    fn comment_lang_derives() {
        let a = CommentLang::Rust;
        let b = a;
        assert_eq!(a, b);
        assert_ne!(CommentLang::Go, CommentLang::Rust);
        assert!(format!("{a:?}").contains("Rust"));
    }
}
