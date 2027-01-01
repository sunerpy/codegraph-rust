//! Parameter-based override selection (#2820). This is declaration-to-declaration
//! matching, not call-site overload resolution: an override repeats the base's
//! parameter list. Only the base's generic parameters can stand for other types.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::OnceLock;

use anyhow::Result;
use codegraph_core::types::{Language, Node};
use regex::Regex;

use super::View;
use crate::type_parameters::{collect_declared_parameters, is_declaration_kind};

pub(super) fn compares(language: Language) -> bool {
    matches!(
        language,
        Language::Java | Language::Kotlin | Language::Scala | Language::CSharp
    )
}

#[derive(Clone)]
enum Parameters {
    Known(Rc<Vec<String>>),
    // A readable declaration whose syntax we cannot compare, or another
    // language: it can still match where no stronger candidate exists.
    Unknown,
    // Source missing, changed since extraction, or an invalid stored position.
    // The View records the failed read. Do not turn it into dispatch evidence.
    Unavailable,
}

#[derive(Default)]
pub(super) struct Filter {
    parameters: HashMap<String, Parameters>,
    scopes: HashMap<String, Rc<HashSet<String>>>,
    declarations: HashMap<String, Rc<Vec<Node>>>,
    declared: HashMap<String, HashSet<String>>,
}

impl Filter {
    pub(super) fn select<'n>(
        &mut self,
        view: &View<'_>,
        base: &Node,
        methods: &[&'n Node],
    ) -> Result<Vec<&'n Node>> {
        let want = match self.types(view, base) {
            Parameters::Known(want) => want,
            Parameters::Unavailable => return Ok(Vec::new()),
            Parameters::Unknown => return Ok(methods.to_vec()),
        };
        let (mut same, mut maybe) = (Vec::new(), Vec::new());
        'method: for &method in methods {
            let have = match self.types(view, method) {
                Parameters::Known(have) => have,
                Parameters::Unknown => {
                    maybe.push(method);
                    continue;
                }
                Parameters::Unavailable => continue,
            };
            if have.len() != want.len() {
                continue;
            }
            if method.language != base.language {
                maybe.push(method);
                continue;
            }
            let mut exact = true;
            for (a, b) in want.iter().zip(have.iter()) {
                if a == b {
                    continue;
                }
                if loose(a, base.language) != loose(b, base.language)
                    && !generic_fit(a, self.scope(view, base)?.as_ref(), b)
                {
                    continue 'method;
                }
                exact = false;
            }
            if exact {
                same.push(method);
            } else {
                maybe.push(method);
            }
        }
        // Preserve the declaration order inside a group. A proven match
        // takes precedence over every candidate known only by count or erasure.
        Ok(if same.is_empty() { maybe } else { same })
    }

    fn types(&mut self, view: &View<'_>, method: &Node) -> Parameters {
        self.parameters
            .entry(method.id.clone())
            .or_insert_with(|| {
                let language = method.language;
                let list = if language == Language::CSharp {
                    match declaration_until(view, method, |text| {
                        let code = crate::csharp_scopes::blank_non_code(text);
                        csharp_list(&code, &method.name).map(str::to_owned)
                    }) {
                        Ok(list) => list,
                        Err(()) => return Parameters::Unavailable,
                    }
                } else {
                    method
                        .signature
                        .as_deref()
                        .and_then(|s| sig_list(s.trim(), language))
                        .map(str::to_owned)
                };
                list.and_then(|s| types_in(&s, language))
                    .map_or(Parameters::Unknown, |v| Parameters::Known(Rc::new(v)))
            })
            .clone()
    }

    fn scope(&mut self, view: &View<'_>, base: &Node) -> Result<Rc<HashSet<String>>> {
        if let Some(scope) = self.scopes.get(&base.id) {
            return Ok(scope.clone());
        }
        let file = if let Some(hit) = self.declarations.get(&base.file_path) {
            hit.clone()
        } else {
            let list = Rc::new(view.nodes_in_file(&base.file_path)?);
            self.declarations
                .insert(base.file_path.clone(), list.clone());
            list
        };
        let mut scope = HashSet::new();
        for n in file.iter().filter(|n| {
            is_declaration_kind(n.kind)
                && n.start_line <= base.start_line
                && n.end_line >= base.start_line
                && (n.start_line < base.start_line || n.start_column <= base.start_column)
                && (n.end_line > base.start_line || n.end_column >= base.start_column)
        }) {
            let names = self.declared.entry(n.id.clone()).or_insert_with(|| {
                let mut names = HashSet::new();
                // Stop once the declaration is complete. A change to an
                // unrelated method body must not invalidate this pass.
                let mut last = String::new();
                let read = declaration_until(view, n, |text| {
                    let code = match n.language {
                        Language::CSharp => crate::csharp_scopes::blank_non_code(text),
                        _ => crate::strip_comments::blank_string_contents(
                            &crate::strip_comments::strip_java_comments_keeping_offsets(text),
                        ),
                    };
                    // Annotation arguments may contain braces and even the
                    // declaration's name; they are not a declaration head.
                    let unannotated;
                    let head = if n.language == Language::CSharp {
                        skip_attributes(code.trim_start())?
                    } else {
                        unannotated = without_annotations(&code)?;
                        unannotated.trim_start()
                    };
                    let end = head.find(['{', ';']).unwrap_or(head.len());
                    last = head[..end].to_owned();
                    let at = identifier_at(&last, &n.name)?;
                    let after = last[at + n.name.len()..].trim_start();
                    // Do not stop at the declaration name alone: its type
                    // parameter list may start on the next line.
                    let complete = if let Some(&b @ (b'<' | b'[')) = after.as_bytes().first() {
                        matching(after, 0, b, if b == b'<' { b'>' } else { b']' }).is_some()
                    } else {
                        !after.is_empty() || end < head.len()
                    };
                    complete.then_some(())
                });
                if read.is_ok() {
                    collect_declared_parameters(&last.replace('\n', " "), &n.name, &mut names);
                }
                names
            });
            scope.extend(names.iter().cloned());
        }
        let scope = Rc::new(scope);
        self.scopes.insert(base.id.clone(), scope.clone());
        Ok(scope)
    }
}

/// Read at most the first 40 declaration lines. Tree-sitter stores UTF-8 byte
/// columns on these declarations; the UTF-16 column disambiguating some node
/// IDs is not the position stored on a node.
/// Each exact slice (missing or drifted included) is recorded for incremental reuse.
fn declaration_until<T>(
    view: &View<'_>,
    n: &Node,
    mut accept: impl FnMut(&str) -> Option<T>,
) -> Result<Option<T>, ()> {
    if n.start_line < 1 || n.end_line < n.start_line {
        return Err(());
    }
    let mut text = String::new();
    for i in n.start_line..=n.end_line.min(n.start_line.saturating_add(39)) {
        let line = view.text_lines(&n.file_path, i, i).ok_or(())?;
        let start = if i == n.start_line {
            byte_column(&line, n.start_column).ok_or(())?
        } else {
            0
        };
        let end = if i == n.end_line {
            byte_column(&line, n.end_column).ok_or(())?
        } else {
            line.len()
        };
        if i != n.start_line {
            text.push('\n');
        }
        text.push_str(line.get(start..end).ok_or(())?);
        if let Some(value) = accept(&text) {
            return Ok(Some(value));
        }
    }
    Ok(None)
}

fn byte_column(line: &str, column: i64) -> Option<usize> {
    let byte = usize::try_from(column).ok()?;
    // This rejects past-the-end offsets and splits inside a UTF-8 code point.
    line.is_char_boundary(byte).then_some(byte)
}

fn word(c: char) -> bool {
    c == '_' || c == '$' || c.is_alphanumeric()
}
fn identifier_at(text: &str, name: &str) -> Option<usize> {
    (!name.is_empty())
        .then(|| {
            text.match_indices(name)
                .map(|(i, _)| i)
                .find(|&i| !text[..i].ends_with(word) && !text[i + name.len()..].starts_with(word))
        })
        .flatten()
}

fn skip_attributes(mut head: &str) -> Option<&str> {
    while head.starts_with('[') {
        head = head[matching(head, 0, b'[', b']')? + 1..].trim_start();
    }
    Some(head)
}

fn csharp_list<'a>(code: &'a str, name: &str) -> Option<&'a str> {
    let mut head = skip_attributes(code.trim_start())?;
    while let Some(at) = identifier_at(head, name) {
        if head[..at].contains(['{', ';']) {
            return None;
        }
        head = head[at + name.len()..].trim_start();
        if head.starts_with('<') {
            head = head[matching(head, 0, b'<', b'>')? + 1..].trim_start();
        }
        if head.starts_with('(') {
            return Some(&head[1..matching(head, 0, b'(', b')')?]);
        }
    }
    None
}

fn sig_list(sig: &str, lang: Language) -> Option<&str> {
    if lang == Language::Scala && sig.starts_with(':') {
        return Some("");
    }
    if lang == Language::Java {
        let mut i = 0;
        let b = sig.as_bytes();
        while i < b.len() {
            if matches!(b[i], b'\'' | b'"') {
                i = quoted(b, i);
            } else if b[i] == b'(' {
                let end = matching(sig, i, b'(', b')')?;
                if end + 1 == b.len() {
                    return Some(&sig[i + 1..end]);
                }
                i = end + 1;
            } else {
                i += 1;
            }
        }
        None
    } else if matches!(lang, Language::Kotlin | Language::Scala) && sig.starts_with('(') {
        Some(&sig[1..matching(sig, 0, b'(', b')')?])
    } else {
        None
    }
}

fn quoted(b: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    while i < b.len() {
        if b[i] == b[start] {
            return i + 1;
        }
        i += if b[i] == b'\\' { 2 } else { 1 };
    }
    b.len()
}
fn matching(s: &str, start: usize, open: u8, close: u8) -> Option<usize> {
    let b = s.as_bytes();
    let mut d = 0usize;
    let mut i = start;
    while i < b.len() {
        let c = b[i];
        if matches!(c, b'\'' | b'"') {
            i = quoted(b, i);
            continue;
        }
        if c == open {
            d += 1;
        } else if c == close && !(close == b'>' && i > 0 && matches!(b[i - 1], b'-' | b'=')) {
            d = d.checked_sub(1)?;
            if d == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// Locate a top-level delimiter without mistaking generic type arguments or
/// a default expression's nested argument list for the enclosing parameters.
fn top(s: &str, delimiter: u8) -> Option<usize> {
    let b = s.as_bytes();
    let (mut depth, mut angles, mut i) = (0usize, 0usize, 0usize);
    while i < b.len() {
        let c = b[i];
        if matches!(c, b'\'' | b'"') {
            i = quoted(b, i);
            continue;
        }
        if depth == 0
            && angles == 0
            && c == delimiter
            && !(c == b'=' && b.get(i + 1) == Some(&b'>'))
        {
            return Some(i);
        }
        match c {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            b'<' if i > 0
                && (b[i - 1].is_ascii_alphanumeric()
                    || matches!(b[i - 1], b'_' | b'$' | b'?' | b']' | b'>'))
                && !matches!(b.get(i + 1), Some(b'<' | b'=')) =>
            {
                angles += 1
            }
            b'>' if i > 0 && !matches!(b[i - 1], b'-' | b'=') => angles = angles.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
    None
}

fn types_in(mut list: &str, lang: Language) -> Option<Vec<String>> {
    let mut out = Vec::new();
    while !list.trim().is_empty() {
        let end = top(list, b',').unwrap_or(list.len());
        let raw = list[..end].trim();
        let t = one_parameter(raw, lang)?;
        if let Some(t) = t {
            out.push(normalize(&t, lang));
        }
        list = list.get(end + 1..).unwrap_or_default();
    }
    Some(out)
}

fn without_annotations(s: &str) -> Option<String> {
    static NAME: OnceLock<Regex> = OnceLock::new();
    let re = NAME.get_or_init(|| {
        Regex::new(r"@\s*[\w$]+(?:\s*:\s*[\w$]+)?(?:\s*\.\s*[\w$]+)*").expect("annotation name")
    });
    let mut text = s;
    let mut out = String::new();
    while let Some(m) = re.find(text) {
        out.push_str(&text[..m.start()]);
        out.push(' ');
        text = &text[m.end()..];
        let rest = text.trim_start();
        if rest.starts_with('(') {
            text = &rest[matching(rest, 0, b'(', b')')? + 1..];
        }
    }
    out.push_str(text);
    Some(out)
}

fn one_parameter(s: &str, lang: Language) -> Option<Option<String>> {
    if lang == Language::CSharp {
        let p = skip_attributes(s)?;
        let p = p[..top(p, b'=').unwrap_or(p.len())].trim_end();
        let cut = p.rfind(char::is_whitespace)?;
        let name = p[cut..].trim().trim_start_matches('@');
        if name.is_empty() || !name.chars().all(word) {
            return None;
        }
        let mut ty = p[..cut].trim();
        while let Some((m, rest)) = ty.split_once(char::is_whitespace) {
            if !matches!(m, "this" | "params" | "scoped") {
                break;
            }
            ty = rest.trim_start();
        }
        return (!ty.is_empty()).then(|| Some(ty.to_owned()));
    }
    let p = without_annotations(s)?;
    if lang == Language::Java {
        static JAVA: OnceLock<Regex> = OnceLock::new();
        static FINAL: OnceLock<Regex> = OnceLock::new();
        let text = FINAL
            .get_or_init(|| Regex::new(r"\bfinal\b").unwrap())
            .replace_all(&p, " ");
        let pat = JAVA
            .get_or_init(|| Regex::new(r"(?s)^(.*?)([\p{L}_$][\w$]*)((?:\s*\[\s*\])*)$").unwrap());
        let m = pat.captures(text.trim())?;
        if &m[2] == "this" {
            return Some(None);
        }
        if m[1].trim().is_empty() {
            return None;
        }
        return Some(Some(format!("{}{}", &m[1], &m[3])));
    }
    let colon = top(&p, b':')?;
    let ty = &p[colon + 1..];
    let ty = ty[..top(ty, b'=').unwrap_or(ty.len())].trim();
    if ty.is_empty() {
        return None;
    }
    let vararg = p[..colon].split_whitespace().any(|w| w == "vararg");
    Some(Some(if vararg {
        format!("vararg {ty}")
    } else {
        ty.to_owned()
    }))
}

fn normalize(s: &str, lang: Language) -> String {
    static TOKENS: OnceLock<Regex> = OnceLock::new();
    let re = TOKENS.get_or_init(|| Regex::new(r"[\w$]+|::|\.\.\.|[^\s]").unwrap());
    let tokens: Vec<_> = re.find_iter(s).map(|m| m.as_str()).collect();
    let mut result = String::new();
    let mut i = 0;
    while let Some(&t) = tokens.get(i) {
        if t.starts_with(word)
            && matches!(tokens.get(i + 1), Some(&"." | &"::"))
            && tokens.get(i + 2).is_some_and(|s| s.starts_with(word))
        {
            i += 2;
            continue;
        }
        if t.starts_with(word) && result.ends_with(word) {
            result.push(' ');
        }
        result.push_str(match (lang, t) {
            (Language::Java, "...") => "[]",
            (Language::CSharp, ty) => bcl(ty),
            _ => t,
        });
        i += 1;
    }
    result
}
fn bcl(t: &str) -> &str {
    match t {
        "String" => "string",
        "Object" => "object",
        "Boolean" => "bool",
        "Byte" => "byte",
        "SByte" => "sbyte",
        "Char" => "char",
        "Decimal" => "decimal",
        "Double" => "double",
        "Single" => "float",
        "Int16" => "short",
        "UInt16" => "ushort",
        "Int32" => "int",
        "UInt32" => "uint",
        "Int64" => "long",
        "UInt64" => "ulong",
        "IntPtr" => "nint",
        "UIntPtr" => "nuint",
        _ => t,
    }
}

fn loose(s: &str, lang: Language) -> String {
    let (open, close) = if lang == Language::Scala {
        ('[', ']')
    } else {
        ('<', '>')
    };
    let mut depth = 0usize;
    s.chars()
        .filter(|&c| {
            if c == open {
                depth += 1;
                false
            } else if c == close && depth > 0 {
                depth -= 1;
                false
            } else {
                depth == 0 && c != '?'
            }
        })
        .collect()
}

/// Only whole base parameter names become wildcards. Match at most 200 UTF-16
/// units per type; longer spellings retain a possible match only if the base
/// actually mentions a parameter. Rust's regex engine does not backtrack.
fn generic_fit(a: &str, names: &HashSet<String>, b: &str) -> bool {
    if names.is_empty() {
        return false;
    }
    static IDENT: OnceLock<Regex> = OnceLock::new();
    let re = IDENT.get_or_init(|| Regex::new(r"[\w$]+").unwrap());
    let mut last = 0;
    let mut pattern = String::from("^");
    for m in re.find_iter(a).filter(|m| names.contains(m.as_str())) {
        if a.encode_utf16().count() > 200 || b.encode_utf16().count() > 200 {
            return true;
        }
        pattern.push_str(&regex::escape(&a[last..m.start()]));
        pattern.push_str(".+");
        last = m.end();
    }
    if last == 0 {
        return false;
    }
    pattern.push_str(&regex::escape(&a[last..]));
    pattern.push('$');
    Regex::new(&pattern).is_ok_and(|r| r.is_match(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameter_spelling_keeps_modifiers_and_nested_lists() {
        assert_eq!(types_in("@Named(id=\"x,)(\") final java.util.List<@Tag String> lines, byte data[], String... tail, A this",Language::Java).unwrap(),["List<String>","byte[]","String[]"]);
        assert_eq!(types_in("@param:Named(\"x,\") vararg x: kotlin.String, f: (Int, Long) -> Boolean = fn(1, 2)", Language::Kotlin).unwrap(),["vararg String","(Int,Long)->Boolean"]);
        assert_eq!(
            types_in(
                "f: => Unit, x: Map[String, List[Int]] = Map.empty",
                Language::Scala
            )
            .unwrap(),
            ["=>Unit", "Map[String,List[Int]]"]
        );
        assert_eq!(types_in("[A(1,2)] scoped ref readonly System.IntPtr @value, params global::System.UIntPtr[] values",Language::CSharp).unwrap(),["ref readonly nint","nuint[]"]);
    }

    #[test]
    fn csharp_parameters_start_at_the_declaration_not_the_attribute_string_or_neighbour() {
        let text = r#"/* ☀🧪 */ void Earlier() {} [A(@"""Read(int)""", '\'')] object IFace.Read<T>(ref T data) => Read();"#;
        let pos = text.find("[A(").unwrap();
        assert_ne!(pos, text[..pos].encode_utf16().count());
        let rest = &text[byte_column(text, pos as i64).unwrap()..];
        let code = crate::csharp_scopes::blank_non_code(rest);
        assert_eq!(csharp_list(&code, "Read"), Some("ref T data"));
        assert!(byte_column("🧪", 1).is_none());
        assert!(byte_column("x", 2).is_none());
    }

    #[test]
    fn base_generics_are_identifiers_and_length_bounded() {
        let scope = HashSet::from(["T".to_owned()]);
        assert!(generic_fit("T[]", &scope, "String[]"));
        assert!(!generic_fit("AT[]", &scope, "String[]"));
        assert!(!generic_fit("T[]", &scope, "String"));
        assert!(generic_fit("T[]", &scope, &"x".repeat(201)));
        assert!(!generic_fit("AT", &scope, &"x".repeat(201)));
    }
}
