//! Where a JS/TS name is bound around a call, read from the calling file's
//! text (B-TS7).
//!
//! [`JsScopeFile`] is the calling file with its comments and the contents of
//! its string, template and regex literals blanked byte for byte, read once
//! per file in time and memory linear in the file's length, and only for a
//! file of at most [`MAX_SCOPE_FILE`] bytes that is no minified bundle
//! (upstream `jsScopeFile`). A Vue, Svelte or Astro component keeps only
//! its script code.
//!
//! The readers answer from the calling file alone: an edit of it re-extracts
//! and re-resolves it, so sync needs no lane of its own.

use std::sync::Arc;

use crate::types::ResolutionContext;

/// The largest file read (upstream `jsScopeFile`'s 1,000,000 characters): a
/// bigger one keeps the readings the rules had before.
pub(crate) const MAX_SCOPE_FILE: usize = 1_000_000;

/// How far back a reader looks for the bracket a `)` closes (upstream's
/// 2,000 characters for the list a name sits in).
const MAX_BACK: usize = 2000;

#[cfg(test)]
thread_local! {
    /// The steps the readers have taken on this thread ([`step!`]).
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts `$n` steps, in a test build only: each byte a reader looks at.
/// The tests bound the steps by the input, so work that grows faster than
/// its input fails them however loaded the machine is.
macro_rules! step {
    ($n:expr) => {
        #[cfg(test)]
        STEPS.with(|steps| steps.set(steps.get().saturating_add($n)));
    };
}

/// An ASCII word character or `$` (JS `[\w$]`).
pub(crate) fn is_js_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

/// Whether `before` ends, past trailing whitespace, with one of `words` as a
/// whole word.
fn ends_with_word(before: &str, words: &[&str]) -> bool {
    let before = before.trim_end();
    words.iter().any(|word| {
        before
            .strip_suffix(word)
            .is_some_and(|head| !head.bytes().next_back().is_some_and(is_js_word_byte))
    })
}

/// Whether the `(` at `open` follows `if`, `while`, `for` (or `for await`),
/// `switch` or `with`: a statement's head, after which a statement starts.
pub(crate) fn is_control_head(text: &str, open: usize) -> bool {
    let before = text[..open].trim_end();
    if ends_with_word(before, &["if", "while", "for", "switch", "with"]) {
        return true;
    }
    before
        .strip_suffix("await")
        .is_some_and(|head| ends_with_word(head, &["for"]))
}

/// A JS/TS file's code for the scope readers (module docs).
#[derive(Debug)]
pub(crate) struct JsScopeFile {
    code: String,
}

impl JsScopeFile {
    /// The scope file of `source` (of `file_path`), or `None` past
    /// [`MAX_SCOPE_FILE`] bytes.
    pub(crate) fn read(file_path: &str, source: &str) -> Option<Self> {
        if source.len() > MAX_SCOPE_FILE {
            return None;
        }
        step!(source.len());
        let script = script_only(file_path, source);
        let stripped = crate::strip_comments::strip_js_comments_keeping_offsets(
            script.as_deref().unwrap_or(source),
        );
        let code = crate::strip_comments::blank_js_literals_keeping_offsets(&stripped);
        Some(Self { code })
    }

    /// The blanked code: every byte offset of the source is one of it.
    pub(crate) fn code(&self) -> &str {
        &self.code
    }
}

/// The file's code for the readers when it is a component: only its script
/// code, every other byte a space (newlines kept), so a template's text
/// opens no string. `None` for a script file, read whole.
fn script_only(file_path: &str, source: &str) -> Option<String> {
    let lower = file_path.to_ascii_lowercase();
    let astro = lower.ends_with(".astro");
    if !(astro || lower.ends_with(".vue") || lower.ends_with(".svelte")) {
        return None;
    }
    let mut keep: Vec<(usize, usize)> =
        codegraph_extract::embedded::sfc_script_elements_any_case(source)
            .filter_map(|element| element.body)
            .map(|(start, body)| (start, start + body.len()))
            .collect();
    if astro && let Some(frontmatter) = astro_frontmatter(source) {
        keep.push(frontmatter);
    }
    keep.sort_unstable();
    let blank = |out: &mut String, text: &str| {
        out.extend(
            text.bytes()
                .map(|byte| if byte == b'\n' { '\n' } else { ' ' }),
        );
    };
    let mut out = String::with_capacity(source.len());
    let mut copied = 0;
    for (start, end) in keep {
        if start < copied {
            continue;
        }
        blank(&mut out, &source[copied..start]);
        out.push_str(&source[start..end]);
        copied = end;
    }
    blank(&mut out, &source[copied..]);
    Some(out)
}

/// The byte range of an Astro file's `---`-fenced frontmatter, between its
/// fences: the first non-blank line is `---`, and so is a later one.
fn astro_frontmatter(source: &str) -> Option<(usize, usize)> {
    let mut offset = 0;
    let mut open = None;
    for line in source.split_inclusive('\n') {
        let trimmed = line.trim();
        let next = offset + line.len();
        match open {
            None if trimmed.is_empty() => {}
            None if trimmed == "---" => open = Some(next),
            None => return None,
            Some(start) if trimmed == "---" => return Some((start, offset)),
            Some(_) => {}
        }
        offset = next;
    }
    None
}

/// The scope file of `file_path` through its source facts, read once; `None`
/// for a file too large, minified or unreadable.
pub(crate) fn scope_file(
    file_path: &str,
    context: &dyn ResolutionContext,
) -> Option<Arc<JsScopeFile>> {
    if crate::resolver::is_minified_script(file_path, context) {
        return None;
    }
    let facts = context.source_facts(file_path)?;
    facts.js_scope_file(|source| JsScopeFile::read(file_path, source))
}

/// Whether the `)` at byte `close` closes the head of an `if`, `while`, `for`
/// (`for await`) or `with`, so the name right after it starts the
/// statement's braceless body (B-TS7, upstream #2592): the `(` it closes,
/// read back over the blanked code, follows the keyword. A `)` whose `(` is
/// not found within [`MAX_BACK`] bytes closes none.
pub(crate) fn closes_statement_head(file: &JsScopeFile, close: usize) -> bool {
    let code = file.code();
    let bytes = code.as_bytes();
    if bytes.get(close) != Some(&b')') {
        return false;
    }
    let mut depth = 0usize;
    let floor = close.saturating_sub(MAX_BACK);
    let mut i = close;
    while i > floor {
        i -= 1;
        step!(1);
        match bytes[i] {
            b')' | b']' | b'}' => depth += 1,
            b'(' | b'[' | b'{' => {
                if depth == 0 {
                    return bytes[i] == b'(' && is_control_head(code, i);
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps() -> usize {
        STEPS.with(std::cell::Cell::get)
    }

    fn reset() {
        STEPS.with(|steps| steps.set(0));
    }

    /// Every `)` followed by a space in `source`, and whether it closes a
    /// statement's head.
    fn heads(file_path: &str, source: &str) -> Vec<bool> {
        let file = JsScopeFile::read(file_path, source).unwrap();
        source
            .match_indices(") ")
            .map(|(at, _)| closes_statement_head(&file, at))
            .collect()
    }

    #[test]
    fn a_statement_head_closes_at_its_keywords_paren() {
        let source = "if (xs.length > 0 &&\n    open) setOpen(false);\nif (s === \")\") setOpen(true);\nif (/\\)/.test(s)) setOpen(false);\nif (`${s})` === s) a();\nfor await (const x of src) setOpen(x);\nwhile (f(x)) g();\nwith (o) h();\n";
        assert_eq!(heads("a.ts", source), [true; 7]);
    }

    #[test]
    fn a_call_or_a_parenthesized_receiver_is_no_head() {
        let source =
            "(make()) .run();\nfoo(a) b();\niff (a) c();\n// if (a) d();\nx = '(' ) e();\n";
        assert_eq!(heads("a.ts", source), [false; 5]);
    }

    #[test]
    fn a_component_is_read_for_its_script_only() {
        let source = "<template><p>Don't `wait` (</p></template>\n<script setup lang=\"ts\">\nif (open) close();\n</script>\n";
        assert_eq!(heads("a.vue", source), [true]);
        let file = JsScopeFile::read("a.vue", source).unwrap();
        assert!(!file.code().contains("Don"));
        assert_eq!(file.code().len(), source.len());
        let astro = "\n---\nif (a) b();\n---\n<p>it's (</p>\n";
        assert_eq!(heads("a.astro", astro), [true]);
    }

    /// The reader's steps are bounded by its input: a file of `n` lines,
    /// each a braceless call, takes steps linear in `n`.
    #[test]
    fn the_head_reader_takes_steps_linear_in_the_file() {
        let line = "function f(x) { if (x && (y || z)) helper(); }\n";
        let measure = |n: usize| {
            let source = line.repeat(n);
            reset();
            let file = JsScopeFile::read("a.ts", &source).unwrap();
            for (at, _) in source.match_indices(") helper") {
                assert!(closes_statement_head(&file, at));
            }
            steps()
        };
        let small = measure(200);
        let large = measure(2000);
        assert!(
            large <= small * 11,
            "steps grew faster than the file: {small} for 200 lines, {large} for 2000"
        );
    }
}
