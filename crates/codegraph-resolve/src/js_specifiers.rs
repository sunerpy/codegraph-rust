//! The ES-module statements the import resolver reads from a JS-family
//! file's text: `import … from` (upstream `ES_IMPORT_RE`), `export … *
//! from` and `export { … } from` (`WILDCARD_REEXPORT_RE`,
//! `NAMED_REEXPORT_RE`), and the `{ … }` specifier lists of both
//! (`splitSpecifierList`, `parseSpecifier`), at `461a5d87` (upstream #1955,
//! #2837 and the ES2022, JSDoc `@import`, Flow `typeof` and `defer` forms
//! that file's tests pin).
//!
//! Upstream's regexes lean on look-behind and look-ahead, which the `regex`
//! crate leaves out, so each statement is read by a small scanner instead:
//! from each `import` or `export` keyword it reads the statement's parts in
//! the regex's order and gives up at the first part that does not fit. The
//! scan is linear in the text: each keyword's reading stops at the first
//! character no part can take, a whitespace run is read at most twice (a
//! default binding is retried without it, and `type` is read once as a
//! modifier and once as a name), and a `{ … }` list stops at the first
//! brace, so lists never overlap (the reason upstream's list is `[^{}]+`).

use std::sync::OnceLock;

use regex::Regex;

#[cfg(test)]
thread_local! {
    /// The bytes the scanner has looked at on this thread ([`step!`]).
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts `$n` bytes looked at, in a test build only, so a test bounds the
/// scan by its input however loaded the machine is.
macro_rules! step {
    ($n:expr) => {
        #[cfg(test)]
        STEPS.with(|steps| steps.set(steps.get().saturating_add($n)));
    };
}

/// One `import` statement's bindings, as written.
pub(crate) struct EsImport<'a> {
    /// The default binding (`import X from`).
    pub default: Option<&'a str>,
    /// The `{ … }` list, its JSDoc ` * ` prefixes and comments not yet
    /// stripped ([`specifier_list`]).
    pub named: Option<&'a str>,
    /// `import * as ns`'s `ns`.
    pub namespace: Option<&'a str>,
    /// The module specifier.
    pub source: &'a str,
    /// Whether the statement is a JSDoc `@import` tag.
    pub jsdoc: bool,
}

/// One `export … from` statement.
pub(crate) enum EsReExport<'a> {
    /// `export [type] * from`, or `export [type] * as ns from` when
    /// `namespace` is set (a string name unquoted).
    Star {
        namespace: Option<String>,
        source: &'a str,
    },
    /// `export [type] { … } from`, its list as written.
    Named { list: &'a str, source: &'a str },
}

/// A JavaScript identifier at the start of `text`: an `ID_Start` letter,
/// `$` or `_`, then `ID_Continue`, `$`, ZWNJ or ZWJ (upstream `JS_IDENT`).
fn identifier(text: &str) -> Option<&str> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let found = RE
        .get_or_init(|| {
            Regex::new(r"^[$_\p{ID_Start}][$\x{200C}\x{200D}\p{ID_Continue}]*")
                .expect("JS identifier")
        })
        .find(text)
        .map(|m| m.as_str());
    step!(1 + found.map_or(0, str::len));
    found
}

/// Whether `c` continues an identifier (upstream's `[$\p{ID_Continue}]`
/// look-arounds; ZWNJ and ZWJ too where `JS_IDENT` reads them).
fn continues_identifier(c: char) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let mut buf = [0u8; 4];
    c == '$'
        || c == '\u{200C}'
        || c == '\u{200D}'
        || RE
            .get_or_init(|| Regex::new(r"^\p{ID_Continue}$").expect("ID_Continue"))
            .is_match(c.encode_utf8(&mut buf))
}

/// The byte offset past the whitespace at `at`.
fn skip_ws(text: &str, at: usize) -> usize {
    let skipped = text[at..].len() - text[at..].trim_start().len();
    step!(1 + skipped);
    at + skipped
}

/// Whether the keyword at `at` stands alone: no identifier character (nor,
/// before it, a `.`) touches it on either side.
fn is_word_at(text: &str, at: usize, word: &str) -> bool {
    text[at..].starts_with(word)
        && !text[..at]
            .chars()
            .next_back()
            .is_some_and(|c| c == '.' || continues_identifier(c))
        && !text[at + word.len()..]
            .chars()
            .next()
            .is_some_and(continues_identifier)
}

/// The word `word` at `at`, with no identifier character after it; the
/// offset past it.
fn keyword(text: &str, at: usize, word: &str) -> Option<usize> {
    let end = at + word.len();
    (text[at..].starts_with(word) && !text[end..].chars().next().is_some_and(continues_identifier))
        .then_some(end)
}

/// `from \s* ['"]source['"]` at `at`: the source and the offset past it.
fn from_clause(text: &str, at: usize) -> Option<(&str, usize)> {
    if !text[at..].starts_with("from") {
        return None;
    }
    let quote_at = skip_ws(text, at + 4);
    let quote = text[quote_at..].chars().next()?;
    if quote != '\'' && quote != '"' {
        return None;
    }
    let start = quote_at + 1;
    let len = text[start..].find(['\'', '"']);
    step!(len.unwrap_or(text.len() - start));
    let len = len?;
    (len > 0).then(|| (&text[start..start + len], start + len + 1))
}

/// A `{ … }` list at `at`: its inside, up to the first brace, which must
/// close it, and the offset past the whitespace after it.
fn braced_list(text: &str, at: usize) -> Option<(&str, usize)> {
    if !text[at..].starts_with('{') {
        return None;
    }
    let start = at + 1;
    let len = text[start..].find(['{', '}']);
    step!(len.unwrap_or(text.len() - start));
    let len = len?;
    (len > 0 && text[start + len..].starts_with('}'))
        .then(|| (&text[start..start + len], skip_ws(text, start + len + 1)))
}

/// Every `import … from '…'` of `content`, in order (upstream `ES_IMPORT_RE`).
pub(crate) fn es_imports(content: &str) -> Vec<EsImport<'_>> {
    let mut out = Vec::new();
    step!(content.len());
    for (at, _) in content.match_indices("import") {
        if content[..at]
            .chars()
            .next_back()
            .is_some_and(|c| c == '.' || continues_identifier(c))
        {
            continue;
        }
        let after = at + 6;
        let next = content[after..].chars().next();
        let body = match next {
            Some('{' | '*') => after,
            Some(c) if c.is_whitespace() => skip_ws(content, after),
            _ => continue,
        };
        if let Some(import) = import_body(content, body) {
            out.push(EsImport {
                jsdoc: content[..at].ends_with('@'),
                ..import
            });
        }
    }
    out
}

/// The statement after `import` and its whitespace, at `at`.
fn import_body(text: &str, at: usize) -> Option<EsImport<'_>> {
    // A modifier — TypeScript `type`, Flow `typeof`, or `defer` (`import
    // defer * as ns`) — is followed directly by `{`/`*`, or by whitespace and
    // a name that is not `from`: `import type from '…'` is a default import
    // NAMED `type`.
    for modifier in ["typeof", "type", "defer"] {
        let Some(end) = keyword(text, at, modifier) else {
            continue;
        };
        let next = skip_ws(text, end);
        let takes = text[next..].starts_with(['{', '*'])
            || (next > end
                && keyword(text, next, "from").is_none()
                && identifier(&text[next..]).is_some());
        if takes && let Some(import) = bindings(text, next) {
            return Some(import);
        }
        break;
    }
    bindings(text, at)
}

/// `[Default][, ]{ … }|* as ns from '…'` at `at`, with a default binding if
/// one fits, else without.
fn bindings(text: &str, at: usize) -> Option<EsImport<'_>> {
    if let Some(name) = identifier(&text[at..]) {
        let end = at + name.len();
        // A default binding is never followed by `{`: the `${` of a code
        // generator's `` `import ${name} from '${src}'` `` is no binding.
        if !text[end..].starts_with('{') {
            let mut rest = skip_ws(text, end);
            if text[rest..].starts_with(',') {
                rest = skip_ws(text, rest + 1);
            }
            if let Some(import) = after_default(text, rest, Some(name)) {
                return Some(import);
            }
        }
    }
    after_default(text, at, None)
}

fn after_default<'a>(
    text: &'a str,
    mut at: usize,
    default: Option<&'a str>,
) -> Option<EsImport<'a>> {
    let mut named = None;
    if let Some((list, next)) = braced_list(text, at) {
        named = Some(list);
        at = next;
    }
    let mut namespace = None;
    if text[at..].starts_with('*') {
        let as_at = skip_ws(text, at + 1);
        let end = keyword(text, as_at, "as")?;
        let name_at = skip_ws(text, end);
        if name_at == end {
            return None;
        }
        let name = identifier(&text[name_at..])?;
        namespace = Some(name);
        at = skip_ws(text, name_at + name.len());
    }
    let (source, _) = from_clause(text, at)?;
    Some(EsImport {
        default,
        named,
        namespace,
        source,
        jsdoc: false,
    })
}

/// Every `export … from '…'` of `content`, the wildcard and namespace forms
/// first, then the named ones, each in order (upstream's two `matchAll`
/// passes).
pub(crate) fn es_re_exports(content: &str) -> Vec<EsReExport<'_>> {
    let mut stars = Vec::new();
    let mut named = Vec::new();
    step!(content.len());
    for (at, _) in content.match_indices("export") {
        if !is_word_at(content, at, "export") {
            continue;
        }
        let mut body = skip_ws(content, at + 6);
        if let Some(end) = keyword(content, body, "type") {
            body = skip_ws(content, end);
        }
        if content[body..].starts_with('*') {
            if let Some(star) = star_body(content, skip_ws(content, body + 1)) {
                stars.push(star);
            }
        } else if let Some((list, next)) = braced_list(content, body)
            && let Some((source, _)) = from_clause(content, next)
        {
            named.push(EsReExport::Named { list, source });
        }
    }
    stars.extend(named);
    stars
}

/// `[as ns|"ns"] from '…'` after `export *`.
fn star_body(text: &str, at: usize) -> Option<EsReExport<'_>> {
    let mut namespace = None;
    let mut at = at;
    if let Some(end) = keyword(text, at, "as") {
        let name_at = skip_ws(text, end);
        if let Some(name) = string_literal(&text[name_at..]) {
            namespace = Some(unquote(name));
            at = skip_ws(text, name_at + name.len());
        } else if name_at > end
            && let Some(name) = identifier(&text[name_at..])
        {
            namespace = Some(name.to_string());
            at = skip_ws(text, name_at + name.len());
        } else {
            return None;
        }
    }
    let (source, _) = from_clause(text, at)?;
    Some(EsReExport::Star { namespace, source })
}

/// A quoted string at the start of `text`, escapes included (upstream
/// `JS_STRING`): no line break inside.
fn string_literal(text: &str) -> Option<&str> {
    let quote = text.chars().next().filter(|c| *c == '"' || *c == '\'')?;
    let mut escaped = false;
    for (i, c) in text.char_indices().skip(1) {
        match c {
            '\n' => return None,
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            _ if c == quote => return Some(&text[..=i]),
            _ => {}
        }
    }
    None
}

/// A `{ … }` list ready to split: a JSDoc `@import`'s ` * ` line prefixes
/// dropped, and its comments, when it holds a `/` (most lists hold none).
pub(crate) fn specifier_list(list: &str, jsdoc: bool) -> String {
    let list = if jsdoc {
        without_jsdoc_prefixes(list)
    } else {
        list.to_string()
    };
    if list.contains('/') {
        crate::import_resolver::strip_js_comments(&list)
    } else {
        list
    }
}

/// A multi-line JSDoc `@import { … }` list without its ` * ` line prefixes
/// (upstream `withoutJsDocPrefixes`: `^[ \t]*\*(?!/)` per line).
fn without_jsdoc_prefixes(list: &str) -> String {
    let mut out = String::with_capacity(list.len());
    for (i, line) in list.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let rest = line.trim_start_matches([' ', '\t']);
        match rest.strip_prefix('*') {
            Some(after) if !after.starts_with('/') => out.push_str(after),
            _ => out.push_str(line),
        }
    }
    out
}

/// A comment-free specifier list split on the commas between specifiers,
/// not those in a string name (`"a,b" as c`).
pub(crate) fn split_specifier_list(list: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut quote: Option<char> = None;
    let mut chars = list.char_indices();
    while let Some((i, c)) = chars.next() {
        match quote {
            Some(_) if c == '\\' => {
                chars.next();
            }
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == ',' => {
                out.push(&list[start..i]);
                start = i + 1;
            }
            None => {}
        }
    }
    out.push(&list[start..]);
    out
}

/// A specifier's name, an identifier or a string name, at the start of
/// `text`.
fn specifier_name(text: &str) -> Option<&str> {
    string_literal(text).or_else(|| identifier(text))
}

/// One specifier — `a`, `a as b`, `"a-b" as c`, and each with TypeScript's
/// inline `type` modifier or Flow's `typeof` — as the name it takes from
/// the module and the name it binds (upstream `parseSpecifier`). `type`
/// alone, or `type as t`, is a specifier NAMED `type`. `None` for anything
/// else.
pub(crate) fn parse_specifier(raw: &str) -> Option<(String, String)> {
    let item = raw.trim();
    // With the modifier first, as the regex's optional group tries it.
    for modifier in ["typeof", "type"] {
        if let Some(end) = keyword(item, 0, modifier) {
            let rest = &item[end..];
            let trimmed = rest.trim_start();
            if trimmed.len() < rest.len()
                && let Some(parsed) = alias_or_plain(trimmed)
            {
                return Some(parsed);
            }
            break;
        }
    }
    alias_or_plain(item)
}

/// `NAME as NAME` or `NAME`, the whole of `item`.
fn alias_or_plain(item: &str) -> Option<(String, String)> {
    let imported = specifier_name(item)?;
    let rest = &item[imported.len()..];
    if rest.is_empty() {
        let name = unquote(imported);
        return Some((name.clone(), name));
    }
    let as_at = skip_ws(rest, 0);
    if as_at == 0 {
        return None;
    }
    let end = keyword(rest, as_at, "as")?;
    let local_at = skip_ws(rest, end);
    if local_at == end {
        return None;
    }
    let local = specifier_name(&rest[local_at..])?;
    (local_at + local.len() == rest.len()).then(|| (unquote(imported), unquote(local)))
}

/// A string-named specifier without its quotes, escapes decoded (upstream
/// `unquoteSpecifier`: `\u{…}`, `\uXXXX`, `\xXX`, the one-letter escapes, and
/// any other escaped character as itself); any other name as it is.
pub(crate) fn unquote(name: &str) -> String {
    let Some(inner) = name
        .strip_prefix(['"', '\''])
        .and_then(|rest| rest.get(..rest.len().saturating_sub(1)))
    else {
        return name.to_string();
    };
    let chars: Vec<char> = inner.chars().collect();
    let hex_run = |from: usize, max: usize| {
        chars[from..]
            .iter()
            .take(max)
            .take_while(|c| c.is_ascii_hexdigit())
            .count()
    };
    let mut out = String::with_capacity(inner.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '\\' || i + 1 == chars.len() {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let esc = chars[i + 1];
        let digits = match esc {
            'u' if chars.get(i + 2) == Some(&'{') => {
                let run = hex_run(i + 3, usize::MAX);
                (run > 0 && chars.get(i + 3 + run) == Some(&'}')).then_some((i + 3, run, run + 3))
            }
            'u' => (hex_run(i + 2, 4) == 4).then_some((i + 2, 4, 5)),
            'x' => (hex_run(i + 2, 2) == 2).then_some((i + 2, 2, 3)),
            _ => None,
        };
        if let Some((from, len, consumed)) = digits {
            let hex: String = chars[from..from + len].iter().collect();
            match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                Some(decoded) => out.push(decoded),
                None => out.extend(&chars[i + 1..i + 1 + consumed]),
            }
            i += 1 + consumed;
            continue;
        }
        out.push(match esc {
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            'b' => '\u{8}',
            'f' => '\u{c}',
            'v' => '\u{b}',
            '0' => '\0',
            other => other,
        });
        i += 2;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_split_keeps_commas_in_string_names() {
        assert_eq!(
            split_specifier_list(r#" "a,b" as c, 'it\'s' as e, d "#),
            [r#" "a,b" as c"#, r#" 'it\'s' as e"#, " d "]
        );
    }

    #[test]
    fn a_specifier_reads_its_modifier_only_before_a_name() {
        let parsed = |raw: &str| parse_specifier(raw);
        assert_eq!(parsed("type"), Some(("type".into(), "type".into())));
        assert_eq!(parsed("type as kind"), Some(("type".into(), "kind".into())));
        assert_eq!(
            parsed("type Cfg as Config"),
            Some(("Cfg".into(), "Config".into()))
        );
        assert_eq!(
            parsed("typeof Foo as Bar"),
            Some(("Foo".into(), "Bar".into()))
        );
        assert_eq!(parsed("*   createStore"), None);
        assert_eq!(parsed("a b"), None);
    }

    #[test]
    fn escapes_in_a_string_name_are_decoded() {
        assert_eq!(unquote(r#""\u0041""#), "A");
        assert_eq!(unquote(r#""\u{1F600}x""#), "\u{1F600}x");
        assert_eq!(unquote(r#""\x41\u0042""#), "AB");
        assert_eq!(unquote(r#""a\nb""#), "a\nb");
        assert_eq!(unquote(r#""\q""#), "q");
        assert_eq!(unquote("plain"), "plain");
    }

    /// The bytes the scanner looks at reading `content`, both passes.
    fn steps_of(content: &str) -> usize {
        STEPS.with(|steps| steps.set(0));
        es_imports(content);
        es_re_exports(content);
        STEPS.with(std::cell::Cell::get)
    }

    /// Long whitespace runs after `import` (upstream's "stays fast on long
    /// whitespace"), keywords back to back, unclosed lists and statements
    /// cut off before their source: the scan looks at each byte a bounded
    /// number of times.
    #[test]
    fn the_scan_is_linear_in_its_input() {
        let shapes: [fn(usize) -> String; 6] = [
            |n| {
                format!(
                    "import type{}\n// we import them{}",
                    " ".repeat(n),
                    "\n".repeat(n)
                )
            },
            |n| "import ".repeat(n),
            |n| "import { a, ".repeat(n),
            |n| "export { a ".repeat(n),
            |n| "import a, b from ".repeat(n),
            |n| "export * as ".repeat(n),
        ];
        for (i, shape) in shapes.iter().enumerate() {
            let small = shape(1_000);
            let large = shape(10_000);
            let (a, b) = (steps_of(&small), steps_of(&large));
            assert!(
                b <= 12 * large.len(),
                "shape {i}: {b} steps for {} bytes",
                large.len()
            );
            assert!(b <= 12 * a, "shape {i}: {a} -> {b} steps for 10x the input");
        }
        assert!(es_imports(&shapes[0](40_000)).is_empty());
    }
}
