//! Method values on untyped Python module globals (upstream #2291 a, #2332).
//!
//! `thread_pool_exec(settings.conn.fetch, …)` passes a method of a module
//! global that has no static type: `conn = None`, rebound by `global conn;
//! conn = Backend()` in a setup function. Its type is the set of classes its
//! module assigns to it, at module scope or in a function that declares it
//! `global`, joined by what other production modules write to it
//! (`settings.conn = Backend()`). One class resolves to its own method;
//! several bind to the nearest declaration they all inherit, as a base-typed
//! receiver does.
//!
//! A wrong callback edge is worse than none, so the type is unknown when any
//! binding of the global is not a whole constructor call (a factory, a
//! conditional, a tuple target, `for` / `with` / an import, a star import, a
//! namespace-dict write, an annotation the constructor contradicts) or a
//! production write cannot be placed on one module; the caller or a function
//! around it binding the name itself (a parameter, any assignment, a loop, a
//! comprehension, `as`, a `case` pattern, a lambda parameter) is not the
//! global; and a test that installs a double sees no production type.
//! Everything is read from the comment-free code, statement by statement
//! with continuation lines joined; answers are memoised per pass in the
//! files' [`SourceFacts`].

pub(crate) mod builtins;
pub(crate) mod scope;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};
use regex::Regex;

use crate::import_resolver::resolve_via_import;
use crate::member_value::{python_bases, python_derives_from, python_members, python_ref_class};
use crate::source_facts::{LineIndex, SourceFacts};
use crate::types::{ImportMapping, RefView, ResolutionContext};

/// How one statement binds a name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Binding {
    /// `global name`.
    Global,
    /// `name = value`, `name: T = value` or `name: T`.
    Assign {
        line: i64,
        annotation: Option<String>,
        value: String,
    },
    /// An import of the name, keyed by where it comes from (`a:x` for `from
    /// a import x`, `a.b:*` for `import a.b as x`).
    Import(String),
    /// Any other binding: a tuple target, a loop, `with … as`, a lambda, …
    Other,
}

/// What one pass over a Python file's code finds for every name.
#[derive(Debug)]
pub(crate) struct PythonFileScan {
    /// Per line: does it start a statement (bracket depth 0, no `\`
    /// continuation)?
    statements: Vec<bool>,
    scopes: OnceLock<Arc<scope::Scopes>>,
    /// A negative filter only. A possible binding still needs the full
    /// scopes to determine the value at its assignment.
    attribute_targets: OnceLock<HashSet<String>>,
    builtins: OnceLock<builtins::Bindings>,
    /// Per line: inside a top-level `if __name__ == "__main__":` block, which
    /// is script code, not module state.
    script: Vec<bool>,
}

/// One file's answers for one name.
#[derive(Debug, Default)]
pub(crate) struct NameScan {
    import_keys: OnceLock<BTreeSet<String>>,
    global_bindings: OnceLock<Vec<Binding>>,
}

/// One module global's answers.
#[derive(Debug, Default)]
pub(crate) struct GlobalMemo {
    own_writes: OnceLock<Option<Vec<GlobalWrite>>>,
    external: OnceLock<ExternalWrites>,
    /// [`external_writes`] without the test files ([`production_writes`]).
    production: OnceLock<ExternalWrites>,
    classes: OnceLock<Option<Vec<Arc<Node>>>>,
    /// The one class every binding of the global constructs, for a call
    /// through it ([`constructed_class`]).
    constructed: OnceLock<Option<Arc<Node>>>,
    /// Where the functions of the global's file bind its name themselves
    /// ([`CallScopes`]), by span of the file's [`CallGlobals`].
    scopes: OnceLock<CallScopes>,
    /// The names the constructed class assigns as attributes
    /// ([`class_attributes`]).
    attributes: OnceLock<BTreeSet<String>>,
    /// The constructed class's supertypes as their files bind them
    /// ([`CallSupertypes`]), `None` where a file cannot tell a name's class.
    supertypes: OnceLock<Option<CallSupertypes>>,
    /// What a call through the global reaches, per member name.
    calls: std::sync::Mutex<HashMap<String, Option<Arc<Node>>>>,
}

/// A class a write assigns to a global, as spelled in the file that wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GlobalWrite {
    /// The constructor reads names in the scope of this write.
    line: i64,
    type_name: String,
    file: String,
}

/// What other files write to a module global.
#[derive(Debug, Default)]
struct ExternalWrites {
    writes: Vec<GlobalWrite>,
    /// A production write that is not a constructor call, or that may land
    /// on another module.
    unknown: bool,
    /// Test files that install a double: a reference in one of them
    /// resolves nothing through the global.
    writers: BTreeSet<String>,
}

/// Python files by the words they spell after `.`, `'` or `"` (upstream
/// #2332 `pythonWriteCandidates`), so that a global's write scan reads only
/// the files that can write it. Read lazily: while a pass asks about at most
/// [`MENTION_SCANS`] modules' writers, each module's name is looked for in
/// the files' text and only the files holding it are read further; past
/// that, or once a question needs every file's words, they are indexed once
/// ([`SpelledWords`]). Both give the same files.
#[derive(Debug, Default)]
pub struct PythonWriteIndex {
    files: Vec<String>,
    words: OnceLock<SpelledWords>,
    /// Per module name, the files whose code holds it as a word, found by
    /// a search of each file's text.
    mentioning: std::sync::Mutex<HashMap<String, Arc<Vec<usize>>>>,
}

/// How many module names a pass looks for in the files' text before it
/// indexes their words instead ([`PythonWriteIndex`]).
const MENTION_SCANS: usize = 8;

/// Every Python file's words: those spelled after `.`, `'` or `"`, and those
/// naming a module.
#[derive(Debug, Default)]
struct SpelledWords {
    spelled: HashMap<String, Vec<usize>>,
    /// The files that write through `__dict__`, whose statements may spell
    /// a name anywhere: every word they hold.
    dict: Vec<(usize, Vec<String>)>,
    /// Per module name (a file's stem, a package's folder), the files whose
    /// code holds it as a word: a file can import a module only by spelling
    /// its name ([`PythonWriteIndex::importer_candidates`]).
    mentions: HashMap<String, Vec<usize>>,
}

impl PythonWriteIndex {
    /// The project's Python files, in path order; their text is read when
    /// a question needs it.
    pub fn build<C: ResolutionContext + ?Sized>(context: &C) -> Self {
        let mut files: Vec<String> = context
            .get_all_files_shared()
            .iter()
            .filter(|file| file.ends_with(".py") || file.ends_with(".pyi"))
            .cloned()
            .collect();
        files.sort();
        Self {
            files,
            ..Self::default()
        }
    }

    /// Every file's words, indexed once, in one pass over each file's
    /// bytes: its words (runs of `[0-9A-Za-z_]`), those right after `.`,
    /// `'` or `"` spelled, and those naming a module mentioned. A word is
    /// looked up among the module names only when its length and first
    /// byte are a module name's.
    fn words(&self, context: &dyn ResolutionContext) -> &SpelledWords {
        self.words.get_or_init(|| {
            let files = &self.files;
            let mut spelled: HashMap<String, Vec<usize>> = HashMap::new();
            let mut dict = Vec::new();
            let mut stems: Vec<&str> = files.iter().filter_map(|file| module_name(file)).collect();
            stems.sort_unstable();
            stems.dedup();
            let mut stem_lengths = [false; 256];
            let mut stem_starts = [false; 256];
            for stem in &stems {
                stem_lengths[stem.len().min(255)] = true;
                stem_starts[usize::from(stem.as_bytes()[0])] = true;
            }
            let mut mentions: HashMap<String, Vec<usize>> = HashMap::new();
            for (at, file) in files.iter().enumerate() {
                let source = context
                    .read_file_shared(file)
                    .unwrap_or_else(|| Arc::from(""));
                let mut names: Vec<&str> = Vec::new();
                let mut mentioned: Vec<&str> = Vec::new();
                let bytes = source.as_bytes();
                let mut index = 0;
                while index < bytes.len() {
                    if !is_word_byte(bytes[index]) {
                        index += 1;
                        continue;
                    }
                    let start = index;
                    while index < bytes.len() && is_word_byte(bytes[index]) {
                        index += 1;
                    }
                    // Word bytes are ASCII, so the run is a `str` of its own.
                    let word = &source[start..index];
                    if start > 0 && matches!(bytes[start - 1], b'.' | b'\'' | b'"') {
                        names.push(word);
                    }
                    if stem_lengths[word.len().min(255)]
                        && stem_starts[usize::from(bytes[start])]
                        && stems.binary_search(&word).is_ok()
                    {
                        mentioned.push(word);
                    }
                }
                names.sort_unstable();
                names.dedup();
                mentioned.sort_unstable();
                mentioned.dedup();
                for stem in mentioned {
                    mentions.entry(stem.to_string()).or_default().push(at);
                }
                if names.binary_search(&"__dict__").is_ok() {
                    let words: BTreeSet<&str> = source
                        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                        .filter(|word| !word.is_empty())
                        .collect();
                    dict.push((at, words.into_iter().map(str::to_string).collect()));
                }
                for name in names {
                    spelled.entry(name.to_string()).or_default().push(at);
                }
            }
            drop(stems);
            SpelledWords {
                spelled,
                dict,
                mentions,
            }
        })
    }

    /// The files whose code holds the module name `stem` as a word, in path
    /// order: found by a search of each file's text while at most
    /// [`MENTION_SCANS`] names have been, else `None`.
    fn mentioning(&self, stem: &str, context: &dyn ResolutionContext) -> Option<Arc<Vec<usize>>> {
        {
            let memo = self
                .mentioning
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(found) = memo.get(stem) {
                return Some(Arc::clone(found));
            }
            if memo.len() >= MENTION_SCANS {
                return None;
            }
        }
        let found: Arc<Vec<usize>> = Arc::new(
            (0..self.files.len())
                .filter(|&at| {
                    context
                        .read_file_shared(&self.files[at])
                        .is_some_and(|text| holds_word(&text, stem))
                })
                .collect(),
        );
        self.mentioning
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(stem.to_string())
            .or_insert_with(|| Arc::clone(&found));
        Some(found)
    }

    /// The files that can write a module global named `name` of the module
    /// `module_file` from production code, in path order: the
    /// [`Self::candidates`] that also spell the module's name, since a
    /// production write goes through an import of the module, and an import
    /// spells the module's name. While few modules are asked about, the
    /// files spelling the module's name are found first and only they are
    /// read for `name`; otherwise the smaller of the two indexed lists is
    /// walked and the other searched, so a global costs no more than the
    /// files that spell both. A name or module name of other characters
    /// falls back to every candidate.
    fn importer_candidates(
        &self,
        name: &str,
        module_file: &str,
        context: &dyn ResolutionContext,
    ) -> Vec<String> {
        let Some(stem) = module_name(module_file).filter(|_| is_ascii_word(name)) else {
            return self.candidates(name, context);
        };
        // The module is one of the files, so its name is one the index
        // records mentions of.
        if self.words.get().is_none()
            && self
                .files
                .binary_search_by(|file| file.as_str().cmp(module_file))
                .is_ok()
            && let Some(mentioning) = self.mentioning(stem, context)
        {
            // A file the index lists: it spells `name` after `.`, `'` or
            // `"`, or writes through `__dict__` and holds `name` in a word.
            return mentioning
                .iter()
                .filter(|&&at| {
                    context
                        .read_file_shared(&self.files[at])
                        .is_some_and(|text| {
                            spells_after_quote_or_dot(&text, name)
                                || (spells_after_quote_or_dot(&text, "__dict__")
                                    && text.contains(name))
                        })
                })
                .map(|&at| self.files[at].clone())
                .collect();
        }
        let words = self.words(context);
        let spelled: &[usize] = words.spelled.get(name).map_or(&[], Vec::as_slice);
        let mentions: &[usize] = words.mentions.get(stem).map_or(&[], Vec::as_slice);
        let (walk, search) = if spelled.len() <= mentions.len() {
            (spelled, mentions)
        } else {
            (mentions, spelled)
        };
        let mut hits: BTreeSet<usize> = walk
            .iter()
            .copied()
            .filter(|at| search.binary_search(at).is_ok())
            .collect();
        for (at, words) in &words.dict {
            if words.iter().any(|word| word.contains(name))
                && words
                    .binary_search_by(|word| word.as_str().cmp(stem))
                    .is_ok()
            {
                hits.insert(*at);
            }
        }
        hits.into_iter().map(|at| self.files[at].clone()).collect()
    }

    /// The files that can write a module global named `name`, in path
    /// order.
    fn candidates(&self, name: &str, context: &dyn ResolutionContext) -> Vec<String> {
        if !is_ascii_word(name) {
            return self
                .files
                .iter()
                .filter(|file| {
                    context
                        .read_file_shared(file)
                        .is_some_and(|text| text.contains(name))
                })
                .cloned()
                .collect();
        }
        let words = self.words(context);
        let mut hits: BTreeSet<usize> = words
            .spelled
            .get(name)
            .into_iter()
            .flatten()
            .copied()
            .collect();
        // A word-only name is in the text exactly when it is in one of its
        // words.
        for (at, words) in &words.dict {
            if words.iter().any(|word| word.contains(name)) {
                hits.insert(*at);
            }
        }
        hits.into_iter().map(|at| self.files[at].clone()).collect()
    }
}

/// Whether `text` holds the ASCII word `word` as a whole word: no word byte
/// (`[0-9A-Za-z_]`) on either side.
fn holds_word(text: &str, word: &str) -> bool {
    let bytes = text.as_bytes();
    text.match_indices(word).any(|(at, _)| {
        at.checked_sub(1)
            .is_none_or(|before| !is_word_byte(bytes[before]))
            && bytes
                .get(at + word.len())
                .is_none_or(|&after| !is_word_byte(after))
    })
}

/// Whether `text` spells the ASCII word `word` right after `.`, `'` or `"`,
/// as a whole word.
fn spells_after_quote_or_dot(text: &str, word: &str) -> bool {
    let bytes = text.as_bytes();
    text.match_indices(word).any(|(at, _)| {
        at.checked_sub(1)
            .is_some_and(|before| matches!(bytes[before], b'.' | b'\'' | b'"'))
            && bytes
                .get(at + word.len())
                .is_none_or(|&after| !is_word_byte(after))
    })
}

/// The name a Python module file is imported by: its stem, or for a
/// package's `__init__` its folder's name; `None` when that is no ASCII word.
fn module_name(file: &str) -> Option<&str> {
    let stem = file
        .strip_suffix(".py")
        .or_else(|| file.strip_suffix(".pyi"))?;
    let (folder, base) = match stem.rsplit_once('/') {
        Some((folder, base)) => (Some(folder), base),
        None => (None, stem),
    };
    let name = if base == "__init__" {
        folder?.rsplit('/').next()?
    } else {
        base
    };
    is_ascii_word(name).then_some(name)
}

fn is_ascii_word(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// A file's comment-free code by line (upstream `pythonMemberLines`).
struct Lines<'a> {
    code: &'a str,
    index: &'a LineIndex,
}

impl<'a> Lines<'a> {
    fn of(facts: &'a SourceFacts) -> Self {
        let (code, index) = facts.python_comment_free();
        Self { code, index }
    }

    fn len(&self) -> usize {
        self.index.line_count()
    }

    fn get(&self, index: usize) -> &'a str {
        if index < self.len() {
            self.index.line(self.code, index)
        } else {
            ""
        }
    }
}

fn file_scan(facts: &SourceFacts) -> Arc<PythonFileScan> {
    facts.python_file_scan(|facts| {
        let lines = Lines::of(facts);
        PythonFileScan {
            statements: statement_starts(&lines),
            scopes: OnceLock::new(),
            attribute_targets: OnceLock::new(),
            builtins: OnceLock::new(),
            script: main_block_lines(&lines),
        }
    })
}

/// Per line: does it start a statement? String contents are skipped.
fn statement_starts(lines: &Lines<'_>) -> Vec<bool> {
    let mut starts = Vec::with_capacity(lines.len());
    let mut depth = 0usize;
    let mut continued = false;
    for index in 0..lines.len() {
        let line = lines.get(index).as_bytes();
        starts.push(depth == 0 && !continued);
        let mut quote = 0u8;
        let mut at = 0;
        while at < line.len() {
            let c = line[at];
            if quote != 0 {
                if c == b'\\' {
                    at += 1;
                } else if c == quote {
                    quote = 0;
                }
            } else if c == b'"' || c == b'\'' {
                quote = c;
            } else if matches!(c, b'(' | b'[' | b'{') {
                depth += 1;
            } else if matches!(c, b')' | b']' | b'}') {
                depth = depth.saturating_sub(1);
            }
            at += 1;
        }
        continued = lines.get(index).trim_end().ends_with('\\');
    }
    starts
}

/// Per line: inside a top-level `if __name__ == "__main__":` block (the
/// guard line too when its body follows on it).
fn main_block_lines(lines: &Lines<'_>) -> Vec<bool> {
    static GUARD: OnceLock<Regex> = OnceLock::new();
    let guard = GUARD.get_or_init(|| {
        Regex::new(
            r#"^if\s+(?:__name__\s*==\s*(?:'__main__'|"__main__")|(?:'__main__'|"__main__")\s*==\s*__name__)\s*:"#,
        )
        .expect("main guard")
    });
    let mut inside = vec![false; lines.len()];
    for index in 0..lines.len() {
        let line = lines.get(index);
        let Some(found) = guard.find(line) else {
            continue;
        };
        if !line[found.end()..].trim().is_empty() {
            inside[index] = true;
        }
        let mut next = index + 1;
        while next < lines.len()
            && !lines
                .get(next)
                .chars()
                .next()
                .is_some_and(|c| !c.is_whitespace())
        {
            inside[next] = true;
            next += 1;
        }
    }
    inside
}

/// The statement starting at line `index`, with its continuation lines.
fn statement_at(lines: &Lines<'_>, scan: &PythonFileScan, index: usize) -> String {
    let mut text = lines.get(index).to_string();
    if scan.statements.get(index).copied().unwrap_or(false) {
        let mut next = index + 1;
        while next < lines.len() && !scan.statements.get(next).copied().unwrap_or(true) {
            text.push('\n');
            text.push_str(lines.get(next));
            next += 1;
        }
    }
    text
}

/// Line indexes that belong to `scope` itself (`None`: the module), not to a
/// def or class nested in it.
fn own_lines(
    scope: Option<&Node>,
    file: &str,
    line_count: usize,
    context: &dyn ResolutionContext,
) -> Vec<usize> {
    let from = scope.map_or(1, |scope| scope.start_line.max(1) as usize);
    let to = scope.map_or(line_count, |scope| {
        (scope.end_line.max(0) as usize).min(line_count)
    });
    if to < from {
        return Vec::new();
    }
    let mut nested = vec![false; to - from + 1];
    for node in context.get_nodes_in_file_shared(file) {
        if !matches!(
            node.kind,
            NodeKind::Function | NodeKind::Method | NodeKind::Class
        ) || scope.is_some_and(|scope| scope.id == node.id)
        {
            continue;
        }
        let (start, end) = (
            node.start_line.max(0) as usize,
            node.end_line.max(0) as usize,
        );
        if start < from
            || end > to
            || scope.is_some_and(|scope| node.start_line <= scope.start_line)
        {
            continue;
        }
        for slot in &mut nested[start - from..=end - from] {
            *slot = true;
        }
    }
    (from..=to)
        .filter(|line| !nested[line - from])
        .map(|line| line - 1)
        .collect()
}

/// `a = b = value` split at its top-level assignment operators.
struct Assignment {
    targets: Vec<String>,
    value: String,
    augmented: bool,
}

/// The assignment `line` makes, or `None` when it assigns nothing.
fn assignment(line: &str) -> Option<Assignment> {
    let bytes = line.as_bytes();
    let mut targets = Vec::new();
    let mut depth = 0i64;
    let mut quote = 0u8;
    let mut start = 0usize;
    let mut augmented = false;
    let mut at = 0usize;
    while at < bytes.len() {
        let c = bytes[at];
        if quote != 0 {
            if c == b'\\' {
                at += 1;
            } else if c == quote {
                quote = 0;
            }
            at += 1;
            continue;
        }
        match c {
            b'"' | b'\'' => quote = c,
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b'=' if depth == 0 => {
                let prev = at.checked_sub(1).map(|i| bytes[i]);
                if bytes.get(at + 1) == Some(&b'=') {
                    // `==`
                    at += 2;
                    continue;
                }
                // `!=` and the walrus; `<=` and `>=` (but `<<=`, `>>=`
                // assign).
                if matches!(prev, Some(b'!' | b':'))
                    || (matches!(prev, Some(b'<' | b'>'))
                        && at.checked_sub(2).map(|i| bytes[i]) != prev)
                {
                    at += 1;
                    continue;
                }
                let head = &line[start..at];
                let op = ["//", "**", ">>", "<<"]
                    .into_iter()
                    .find(|op| head.ends_with(op))
                    .map(str::len)
                    .or_else(|| {
                        head.ends_with(['-', '+', '*', '/', '%', '&', '|', '^', '@'])
                            .then_some(1)
                    });
                if op.is_some() {
                    augmented = true;
                }
                targets.push(head[..head.len() - op.unwrap_or(0)].to_string());
                start = at + 1;
            }
            _ => {}
        }
        at += 1;
    }
    (!targets.is_empty()).then(|| Assignment {
        targets,
        value: line[start..].to_string(),
        augmented,
    })
}

/// Whether `text` holds `name` as a binding target: not after a word
/// character or `.`, and not followed by `.` or `[` (upstream
/// `(?<![\w.])name\b(?!\s*[.\[])`).
fn has_word(text: &str, name: &str) -> bool {
    let bytes = text.as_bytes();
    text.match_indices(name).any(|(at, _)| {
        let end = at + name.len();
        at.checked_sub(1)
            .is_none_or(|before| !is_word_byte(bytes[before]) && bytes[before] != b'.')
            && bytes.get(end).is_none_or(|&after| !is_word_byte(after))
            && !text[end..].trim_start().starts_with(['.', '['])
    })
}

/// The patterns that read how a statement binds one name. Each is compiled
/// the first time a text it can match is asked about (compiling one costs
/// far more than most scans that ask), and a text that lacks what the
/// pattern needs (`:` for an annotation, `:=` or `as` and a blank for a
/// walrus or an `as`) is answered without it.
struct NamePatterns<'n> {
    name: &'n str,
    escaped: String,
    annotated_target: OnceLock<Option<Regex>>,
    annotated_line: OnceLock<Option<Regex>>,
    walrus_or_as: OnceLock<Option<Regex>>,
}

impl<'n> NamePatterns<'n> {
    fn new(name: &'n str) -> Self {
        Self {
            name,
            escaped: regex::escape(name),
            annotated_target: OnceLock::new(),
            annotated_line: OnceLock::new(),
            walrus_or_as: OnceLock::new(),
        }
    }

    /// `name: Type` as a whole assignment target, its type.
    fn annotated_target<'t>(&self, target: &'t str) -> Option<regex::Captures<'t>> {
        if !target.starts_with(self.name) || !target.contains(':') {
            return None;
        }
        self.annotated_target
            .get_or_init(|| {
                let n = &self.escaped;
                Regex::new(&format!(r#"^{n}\s*:\s*["']?([0-9A-Za-z_.]+)["']?$"#)).ok()
            })
            .as_ref()?
            .captures(target)
    }

    /// `name: Type` as a whole line, its type.
    fn annotated_line<'t>(&self, line: &'t str) -> Option<regex::Captures<'t>> {
        if !line.contains(self.name) || !line.contains(':') {
            return None;
        }
        self.annotated_line
            .get_or_init(|| {
                let n = &self.escaped;
                Regex::new(&format!(r#"^\s*{n}\s*:\s*["']?([0-9A-Za-z_.]+)["']?\s*$"#)).ok()
            })
            .as_ref()?
            .captures(line)
    }

    /// `name :=` or `as name` in `line`.
    fn walrus_or_as(&self, line: &str) -> bool {
        if !line.contains(self.name)
            || !(line.contains(":=") || line.contains("as ") || line.contains("as\t"))
        {
            return false;
        }
        self.walrus_or_as
            .get_or_init(|| {
                let n = &self.escaped;
                Regex::new(&format!(r"(?-u:\b){n}[ \t]*:=|(?-u:\b)as[ \t]+{n}(?-u:\b)")).ok()
            })
            .as_ref()
            .is_some_and(|pattern| pattern.is_match(line))
    }
}

/// A parameter of one name in a function's header (`(self, name: T = 1)`,
/// `*name`, `**name`), compiled the first time a header spelling the name
/// is asked about.
struct ParameterPattern<'n> {
    name: &'n str,
    compiled: OnceLock<Option<Regex>>,
}

impl<'n> ParameterPattern<'n> {
    fn new(name: &'n str) -> Self {
        Self {
            name,
            compiled: OnceLock::new(),
        }
    }

    fn matches(&self, header: &str) -> bool {
        header.contains(self.name)
            && self
                .compiled
                .get_or_init(|| {
                    Regex::new(&format!(
                        r"[(,]\s*\*{{0,2}}{}\s*[:=,)]",
                        regex::escape(self.name)
                    ))
                    .ok()
                })
                .as_ref()
                .is_some_and(|pattern| pattern.is_match(header))
    }
}

/// Every way the statement starting at line `index` binds the name, read
/// across its continuation lines. Only statement lines can assign or
/// import; any line can bind through `as`, a loop, a lambda or the walrus
/// (upstream `pythonLineBindings`).
fn line_bindings(
    lines: &Lines<'_>,
    scan: &PythonFileScan,
    index: usize,
    patterns: &NamePatterns<'_>,
) -> Vec<Binding> {
    static IMPORT: OnceLock<Regex> = OnceLock::new();
    static PART: OnceLock<Regex> = OnceLock::new();
    static DECLARED: OnceLock<Regex> = OnceLock::new();
    static CASE: OnceLock<Regex> = OnceLock::new();
    static DEL: OnceLock<Regex> = OnceLock::new();
    let name = patterns.name;
    let statement = scan.statements.get(index).copied().unwrap_or(false);
    let line = statement_at(lines, scan, index);
    let mut out = Vec::new();
    // An import statement can name the name on a continuation line: `from x
    // import (\n    name,\n)`.
    let import = IMPORT.get_or_init(|| {
        Regex::new(r"(?s)^\s*(?:from\s+([0-9A-Za-z_.]+)\s+)?import\s+(.*)$")
            .expect("python import statement")
    });
    if statement && let Some(imported) = import.captures(&line) {
        let names = imported.get(2).map_or("", |names| names.as_str());
        let from = imported.get(1).map(|from| from.as_str());
        // `from x import *` can bind any name.
        if from.is_some() && names.trim() == "*" {
            return vec![Binding::Other];
        }
        if !names.contains(name) {
            return out;
        }
        let part = PART.get_or_init(|| {
            Regex::new(r"^([0-9A-Za-z_.]+)(?:\s+as\s+([0-9A-Za-z_]+))?$").expect("import part")
        });
        let cleaned = names.replace(['(', ')', '\\'], " ");
        for piece in cleaned.split(',') {
            let Some(found) = part.captures(piece.trim()) else {
                continue;
            };
            let module = found.get(1).map_or("", |m| m.as_str());
            let alias = found.get(2).map(|alias| alias.as_str());
            let local = alias.unwrap_or_else(|| {
                if from.is_some() {
                    module
                } else {
                    module.split('.').next().unwrap_or(module)
                }
            });
            if local != name {
                continue;
            }
            out.push(Binding::Import(match from {
                Some(from) => format!("{from}:{module}"),
                None if alias.is_some() => format!("{module}:*"),
                None => format!("{local}:*"),
            }));
        }
        return out;
    }
    if !line.contains(name) || !has_word(&line, name) {
        return out;
    }
    let declared = DECLARED.get_or_init(|| {
        Regex::new(r"^\s*(global|nonlocal)\s+([0-9A-Za-z_\s,]+)$").expect("global declaration")
    });
    if let Some(found) = declared.captures(&line) {
        let names = found.get(2).map_or("", |names| names.as_str());
        if !names.split(',').any(|declared| declared.trim() == name) {
            return Vec::new();
        }
        return vec![if &found[1] == "global" {
            Binding::Global
        } else {
            Binding::Other
        }];
    }
    if statement {
        // A `case` pattern binds its capture names (`case [name]:`, `case
        // Cls(k=name):`, `case name:`).
        if CASE
            .get_or_init(|| Regex::new(r"^\s*case(?-u:\b)").expect("case"))
            .is_match(&line)
        {
            return vec![Binding::Other];
        }
        if let Some(assigned) = assignment(&line) {
            let target = if assigned.targets.len() == 1 && !assigned.augmented {
                assigned.targets[0].trim()
            } else {
                ""
            };
            let annotated = patterns.annotated_target(target);
            if target == name || annotated.is_some() {
                out.push(Binding::Assign {
                    line: index as i64 + 1,
                    annotation: annotated
                        .and_then(|found| found.get(1))
                        .map(|found| found.as_str().to_string()),
                    value: assigned.value.trim().to_string(),
                });
            } else if assigned.targets.iter().any(|target| has_word(target, name)) {
                out.push(Binding::Other);
            }
        } else if let Some(annotation) = patterns
            .annotated_line(&line)
            .and_then(|found| found.get(1))
        {
            out.push(Binding::Assign {
                line: index as i64 + 1,
                annotation: Some(annotation.as_str().to_string()),
                value: String::new(),
            });
        } else if DEL
            .get_or_init(|| Regex::new(r"^\s*del(?-u:\b)").expect("del"))
            .is_match(&line)
        {
            out.push(Binding::Other);
        }
    }
    if patterns.walrus_or_as(&line) {
        out.push(Binding::Other);
    }
    for pattern in [for_target(), lambda_parameters()] {
        for found in pattern.captures_iter(&line) {
            if has_word(&found[1], name) {
                out.push(Binding::Other);
            }
        }
    }
    out
}

/// A `for` loop's or comprehension's targets, between `for` and `in`.
fn for_target() -> &'static Regex {
    static LOOP: OnceLock<Regex> = OnceLock::new();
    LOOP.get_or_init(|| Regex::new(r"(?-u:\b)for\s+([^:]+?)\s+in(?-u:\b)").expect("for target"))
}

/// A lambda's parameters, between `lambda` and `:`.
fn lambda_parameters() -> &'static Regex {
    static LAMBDA: OnceLock<Regex> = OnceLock::new();
    LAMBDA.get_or_init(|| Regex::new(r"(?-u:\b)lambda(?-u:\b)([^:]*):").expect("lambda"))
}

/// Whether `text` assigns `name` by an assignment expression (`(svc :=
/// B())`): the name as a word, then `:=` after spaces or tabs.
fn assigns_by_expression(text: &str, name: &str) -> bool {
    let bytes = text.as_bytes();
    text.match_indices(name).any(|(at, _)| {
        let end = at + name.len();
        at.checked_sub(1)
            .is_none_or(|before| !is_word_byte(bytes[before]) && bytes[before] != b'.')
            && bytes.get(end).is_none_or(|&after| !is_word_byte(after))
            && text[end..]
                .trim_start_matches([' ', '\t'])
                .starts_with(":=")
    })
}

/// Whether the statement holding `reference`, outside every function (at
/// module level or in a class body), binds `name` itself as a loop's or
/// comprehension's target, a lambda's parameter or by an assignment
/// expression (`RESULTS = [svc.run() for svc in items]`, `handler = lambda
/// svc: svc.run()`, `[svc.run() for _ in xs if (svc := B())]`): the name read
/// there need not be the one the module binds above the statement, which
/// the scan for a receiver's declaration and a call through a module
/// instance ([`global_receiver_call`]) read. Upstream #693 walks such a
/// value under its variable. Read from the statement's own lines; a
/// reference in a function goes on as before.
pub(crate) fn module_statement_binds_its_own(
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    if !is_ascii_word(name) {
        return false;
    }
    let Some(facts) = context.source_facts(&reference.file_path) else {
        return false;
    };
    // A reference in a function (its from node, a node of its own file) is
    // answered before the file's text is read.
    if facts
        .python_call_globals(|| CallGlobals::build(&reference.file_path, &facts, context))
        .functions
        .contains(&reference.from_node_id)
    {
        return false;
    }
    let lines = Lines::of(&facts);
    let scan = file_scan(&facts);
    let Some(mut start) = usize::try_from(reference.line - 1)
        .ok()
        .filter(|&line| line < lines.len())
    else {
        return false;
    };
    while start > 0 && !scan.statements.get(start).copied().unwrap_or(true) {
        start -= 1;
    }
    let statement = statement_at(&lines, &scan, start);
    if !statement.contains("for") && !statement.contains("lambda") && !statement.contains(":=") {
        return false;
    }
    [for_target(), lambda_parameters()]
        .into_iter()
        .any(|pattern| {
            pattern
                .captures_iter(&statement)
                .any(|found| has_word(&found[1], name))
        })
        || assigns_by_expression(&statement, name)
}

/// Whether `name`, read at the reference, is bound by the calling function
/// or one around it (a parameter, an assignment, a loop, `as`, a lambda, an
/// import) rather than being the module global. With `imports_bind` false,
/// an import of the name is no shadow: it binds the module the file imports
/// (upstream `pythonBindsLocally`).
pub(crate) fn binds_locally(
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
    imports_bind: bool,
) -> bool {
    static DEF: OnceLock<Regex> = OnceLock::new();
    let Some(facts) = context.source_facts(&reference.file_path) else {
        return false;
    };
    let patterns = NamePatterns::new(name);
    let param = ParameterPattern::new(name);
    let def = DEF.get_or_init(|| Regex::new(r"^\s*(?:async\s+)?def(?-u:\b)").expect("def"));
    let lines = Lines::of(&facts);
    let scan = file_scan(&facts);
    let mut scopes: Vec<Arc<Node>> = context
        .get_nodes_in_file_shared(&reference.file_path)
        .into_iter()
        .filter(|node| {
            matches!(node.kind, NodeKind::Function | NodeKind::Method)
                && node.start_line <= reference.line
                && node.end_line >= reference.line
        })
        .collect();
    scopes.sort_by(|a, b| {
        b.start_line
            .cmp(&a.start_line)
            .then_with(|| a.id.cmp(&b.id))
    });
    for scope in scopes {
        let own = own_lines(
            Some(scope.as_ref()),
            &reference.file_path,
            lines.len(),
            context,
        );
        let bindings: Vec<Binding> = own
            .iter()
            .flat_map(|&index| line_bindings(&lines, &scan, index, &patterns))
            .collect();
        if bindings.contains(&Binding::Global) {
            return false;
        }
        let def_line = own
            .iter()
            .copied()
            .find(|&index| def.is_match(lines.get(index)));
        let mut header = scope.signature.clone().unwrap_or_default();
        if let Some(def_line) = def_line {
            let mut index = def_line;
            while index < lines.len()
                && (index == def_line || !scan.statements.get(index).copied().unwrap_or(true))
            {
                header.push_str(lines.get(index));
                index += 1;
            }
        }
        if param.matches(&header) {
            return true;
        }
        if bindings.iter().any(|binding| {
            !matches!(binding, Binding::Global)
                && (!matches!(binding, Binding::Import(_)) || imports_bind)
        }) {
            return true;
        }
    }
    false
}

/// The distinct sources `file` imports `name` from, at any scope (`from a
/// import x` is `a:x`).
fn import_keys(name: &str, file: &str, context: &dyn ResolutionContext) -> BTreeSet<String> {
    static IMPORT_WORD: OnceLock<Regex> = OnceLock::new();
    let Some(facts) = context.source_facts(file) else {
        return BTreeSet::new();
    };
    facts
        .python_name_scan(name)
        .import_keys
        .get_or_init(|| {
            let patterns = NamePatterns::new(name);
            let import_word = IMPORT_WORD
                .get_or_init(|| Regex::new(r"(?-u:\b)import(?-u:\b)").expect("import word"));
            let lines = Lines::of(&facts);
            let scan = file_scan(&facts);
            let mut keys = BTreeSet::new();
            for index in 0..lines.len() {
                if !scan.statements[index] || !import_word.is_match(lines.get(index)) {
                    continue;
                }
                for binding in line_bindings(&lines, &scan, index, &patterns) {
                    if let Binding::Import(key) = binding {
                        keys.insert(key);
                    }
                }
            }
            keys
        })
        .clone()
}

/// Every binding of module global `name` in `file`: at module scope, and in
/// each function that declares it `global`, outside a `__main__` block.
fn global_bindings(name: &str, file: &str, context: &dyn ResolutionContext) -> Vec<Binding> {
    static GLOBAL_LINE: OnceLock<Regex> = OnceLock::new();
    let Some(facts) = context.source_facts(file) else {
        return Vec::new();
    };
    facts
        .python_name_scan(name)
        .global_bindings
        .get_or_init(|| {
            let patterns = NamePatterns::new(name);
            let global_line =
                GLOBAL_LINE.get_or_init(|| Regex::new(r"^\s*global(?-u:\b)").expect("global line"));
            let lines = Lines::of(&facts);
            let scan = file_scan(&facts);
            let scopes: Vec<Arc<Node>> = context
                .get_nodes_in_file_shared(file)
                .into_iter()
                .filter(|node| {
                    matches!(
                        node.kind,
                        NodeKind::Class | NodeKind::Function | NodeKind::Method
                    )
                })
                .collect();
            let mut regions = vec![own_lines(None, file, lines.len(), context)];
            for index in 0..lines.len() {
                if !global_line.is_match(lines.get(index))
                    || line_bindings(&lines, &scan, index, &patterns).is_empty()
                {
                    continue;
                }
                let line = index as i64 + 1;
                let scope = scopes
                    .iter()
                    .filter(|scope| scope.start_line <= line && scope.end_line >= line)
                    .max_by(|a, b| {
                        a.start_line
                            .cmp(&b.start_line)
                            .then_with(|| b.id.cmp(&a.id))
                    });
                if let Some(scope) = scope
                    && scope.kind != NodeKind::Class
                {
                    regions.push(own_lines(Some(scope.as_ref()), file, lines.len(), context));
                }
            }
            regions
                .iter()
                .flatten()
                .filter(|&&index| !scan.script.get(index).copied().unwrap_or(false))
                .flat_map(|&index| line_bindings(&lines, &scan, index, &patterns))
                .filter(|binding| *binding != Binding::Global)
                .collect()
        })
        .clone()
}

/// A module-scope Python variable: not a class attribute or a function
/// local.
pub(crate) fn is_module_global(node: &Node, context: &dyn ResolutionContext) -> bool {
    node.language == Language::Python
        && matches!(node.kind, NodeKind::Variable | NodeKind::Constant)
        && !context
            .get_nodes_in_file_shared(&node.file_path)
            .iter()
            .any(|scope| {
                matches!(
                    scope.kind,
                    NodeKind::Class | NodeKind::Function | NodeKind::Method
                ) && scope.start_line <= node.start_line
                    && scope.end_line >= node.start_line
            })
}

/// `Cls(...)` / `pkg.mod.Cls(...)` as the WHOLE (possibly multi-line) value,
/// its callee; `None` for anything else (`Cls() if x else y`, `make()`).
fn constructor_call(text: &str) -> Option<String> {
    static CALLEE: OnceLock<Regex> = OnceLock::new();
    let mut text = text.trim();
    // `(Cls())` is the same value: peel parentheses that wrap the whole
    // expression.
    while text.starts_with('(') {
        let mut depth = 0i64;
        let mut close = None;
        for (at, c) in text.char_indices() {
            if c == '(' {
                depth += 1;
            } else if c == ')' {
                depth -= 1;
                if depth == 0 {
                    close = Some(at);
                    break;
                }
            }
        }
        if close != Some(text.len() - 1) {
            break;
        }
        text = text[1..text.len() - 1].trim();
    }
    let callee = CALLEE.get_or_init(|| {
        Regex::new(r"^((?:[A-Za-z_][0-9A-Za-z_]*\.)*[A-Z][0-9A-Za-z_]*)\s*\(").expect("callee")
    });
    let found = callee.captures(text)?;
    let open = found.get(0)?.end() - 1;
    let bytes = text.as_bytes();
    let mut depth = 0i64;
    let mut quote = 0u8;
    let mut at = open;
    while at < bytes.len() {
        let c = bytes[at];
        if quote != 0 {
            if c == b'\\' {
                at += 1;
            } else if c == quote {
                quote = 0;
            }
        } else if c == b'"' || c == b'\'' {
            quote = c;
        } else if matches!(c, b'(' | b'[' | b'{') {
            depth += 1;
        } else if matches!(c, b')' | b']' | b'}') {
            depth -= 1;
            if depth == 0 {
                let rest = &text[at + 1..];
                return rest
                    .chars()
                    .all(|c| c.is_whitespace() || c == '\\')
                    .then(|| found[1].to_string());
            }
        }
        at += 1;
    }
    None
}

/// Single-line string contents blanked (triple-quoted strings are blanked
/// by the comment stripper already).
fn blank_strings(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        if c == '"' || c == '\'' {
            let mut end = at + 1;
            let mut closed = None;
            while end < chars.len() && chars[end] != '\n' {
                if chars[end] == '\\' {
                    // `\.` takes any character but a newline.
                    if chars.get(end + 1).is_none_or(|&next| next == '\n') {
                        break;
                    }
                    end += 2;
                    continue;
                }
                if chars[end] == c {
                    closed = Some(end);
                    break;
                }
                end += 1;
            }
            if let Some(close) = closed {
                out.push(c);
                out.extend(std::iter::repeat_n(' ', close - at - 1));
                out.push(c);
                at = close + 1;
                continue;
            }
        }
        out.push(c);
        at += 1;
    }
    out
}

/// Test code installs doubles: a test suite's file, or pytest's
/// `conftest.py` wherever it sits.
fn is_test_file(file: &str) -> bool {
    codegraph_core::file_class::is_test_path(file)
        || file == "conftest.py"
        || file.ends_with("/conftest.py")
}

/// The project files a Python module path can name from `from_file`:
/// relative paths (`..settings`) exactly, absolute ones by path suffix, so a
/// source root still resolves, and two files sharing the tail
/// (`x/settings.py`, `y/settings.py`) both come back.
fn module_files(dotted: &str, from_file: &str, context: &dyn ResolutionContext) -> Vec<String> {
    let dots = dotted.bytes().take_while(|&b| b == b'.').count();
    let parts: Vec<&str> = dotted[dots..]
        .split('.')
        .filter(|part| !part.is_empty())
        .collect();
    let Some(last) = parts.last() else {
        return Vec::new();
    };
    let mut dir = String::new();
    if dots > 0 {
        let mut at = from_file.rsplit_once('/').map_or("", |(dir, _)| dir);
        for _ in 1..dots {
            at = at.rsplit_once('/').map_or("", |(dir, _)| dir);
        }
        dir = at.to_string();
    }
    let rel = std::iter::once(dir.as_str())
        .chain(parts.iter().copied())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("/");
    let wants = [
        format!("{rel}.py"),
        format!("{rel}.pyi"),
        format!("{rel}/__init__.py"),
    ];
    let matches = |file: &str| {
        wants.iter().any(|want| {
            if dots > 0 {
                file == want
            } else {
                file == want || file.ends_with(&format!("/{want}"))
            }
        })
    };
    let mut out = Vec::new();
    for basename in [
        format!("{last}.py"),
        format!("{last}.pyi"),
        "__init__.py".to_string(),
    ] {
        for node in context.get_nodes_by_name_shared(&basename) {
            if node.kind == NodeKind::File
                && matches(&node.file_path)
                && !out.contains(&node.file_path)
            {
                out.push(node.file_path.clone());
            }
        }
    }
    out
}

/// The project files an import of `file` can name.
fn imported_files(
    mapping: &ImportMapping,
    file: &str,
    context: &dyn ResolutionContext,
) -> Vec<String> {
    let dotted = if mapping.is_namespace {
        mapping.source.clone()
    } else if !mapping.source.is_empty() && mapping.source.bytes().all(|b| b == b'.') {
        format!("{}{}", mapping.source, mapping.exported_name)
    } else {
        format!("{}.{}", mapping.source, mapping.exported_name)
    };
    module_files(&dotted, file, context)
}

/// How `file` spells the module `module_file`: `aliases` import exactly that
/// file, `ambiguous` could also name another file sharing its dotted tail.
/// `import a.b` binds `a`, so that module is spelled `a.b`; `import a.b as
/// c` binds `c`. Read from the file's aliases for every module, once a pass
/// ([`file_module_aliases`]).
fn module_aliases(
    file: &str,
    module_file: &str,
    context: &dyn ResolutionContext,
) -> (Vec<String>, Vec<String>) {
    let read = || file_module_aliases(file, context);
    let aliases = match context.source_facts(file) {
        Some(facts) => facts.python_module_aliases(read),
        None => Arc::new(read()),
    };
    aliases.get(module_file).map_or_else(
        || (Vec::new(), Vec::new()),
        |(alone, among)| {
            (
                alone.iter().cloned().collect(),
                among.iter().cloned().collect(),
            )
        },
    )
}

/// Per project module file, the spellings a file's imports bind it to: those
/// of a mapping naming it alone, and those of one naming it among others.
pub(crate) type ModuleAliases = HashMap<String, (BTreeSet<String>, BTreeSet<String>)>;

/// For every project module `file`'s import mappings name, the spellings
/// they bind it to: a mapping naming one file binds it alone, one naming
/// several binds it among others. Each mapping is resolved once, so a
/// file's aliases for every module cost one pass over its imports.
fn file_module_aliases(file: &str, context: &dyn ResolutionContext) -> ModuleAliases {
    let mut out = ModuleAliases::new();
    let facts = context.source_facts(file);
    for mapping in context.get_import_mappings(file, Language::Python) {
        let files = imported_files(&mapping, file, context);
        if files.is_empty() {
            continue;
        }
        let spelling = if is_plain_dotted_import(&mapping, facts.as_deref()) {
            mapping.source.clone()
        } else {
            mapping.local_name.clone()
        };
        for found in &files {
            let entry = out.entry(found.clone()).or_default();
            if files.len() == 1 {
                entry.0.insert(spelling.clone());
            } else {
                entry.1.insert(spelling.clone());
            }
        }
    }
    out
}

/// Whether `mapping` is `import a.b` without `as`, which binds `a` (and
/// spells the module `a.b`). The mapping cannot tell it from `import a.b as
/// b`; the source lines of its file (`facts`) can, for exactly this module,
/// outside strings.
fn is_plain_dotted_import(mapping: &ImportMapping, facts: Option<&SourceFacts>) -> bool {
    mapping.is_namespace
        && mapping.source.contains('.')
        && mapping.source.rsplit('.').next() == Some(mapping.local_name.as_str())
        && !facts.is_some_and(|facts| {
            let lines = Lines::of(facts);
            (0..lines.len()).any(|index| {
                imports_explicitly_as(
                    &blank_strings(lines.get(index)),
                    &mapping.source,
                    &mapping.local_name,
                )
            })
        })
}

/// Whether `line` imports exactly `source` as `alias` (upstream
/// `\bimport\s[^\n]*(?<![\w.])source\s+as\s+alias\b`).
fn imports_explicitly_as(line: &str, source: &str, alias: &str) -> bool {
    static IMPORT: OnceLock<Regex> = OnceLock::new();
    let import = IMPORT.get_or_init(|| Regex::new(r"(?-u:\b)import\s").expect("import"));
    let Some(found) = import.find(line) else {
        return false;
    };
    let rest = &line[found.end()..];
    let bytes = rest.as_bytes();
    rest.match_indices(source).any(|(at, _)| {
        if at
            .checked_sub(1)
            .is_some_and(|before| is_word_byte(bytes[before]) || bytes[before] == b'.')
        {
            return false;
        }
        let after = &rest[at + source.len()..];
        let spaced = after.trim_start();
        if spaced.len() == after.len() {
            return false;
        }
        let Some(tail) = spaced.strip_prefix("as") else {
            return false;
        };
        let named = tail.trim_start();
        named.len() < tail.len()
            && named
                .strip_prefix(alias)
                .is_some_and(|end| !end.bytes().next().is_some_and(is_word_byte))
    })
}

/// The global's own module's bindings, or `None` when one leaves its type
/// unknown, whatever other modules write.
fn own_writes(global: &Node, context: &dyn ResolutionContext) -> Option<Vec<GlobalWrite>> {
    let facts = context.source_facts(&global.file_path)?;
    facts
        .python_global_memo(&global.id)
        .own_writes
        .get_or_init(|| {
            #[cfg(test)]
            tests::OWN_WRITE_READS.with(|reads| reads.set(reads.get() + 1));
            let file = &global.file_path;
            if dynamic_global_write(&global.name, file, context) {
                return None;
            }
            let mut writes = Vec::new();
            for binding in global_bindings(&global.name, file, context) {
                let Binding::Assign {
                    line,
                    annotation,
                    value,
                } = binding
                else {
                    return None;
                };
                let constructor = (!value.is_empty() && value != "None")
                    .then(|| constructor_call(&value))
                    .flatten();
                if let Some(annotation) = annotation {
                    // `conn: Base = make()` trusts the annotation; `conn: A
                    // = B()` contradicts it.
                    if constructor.as_ref().is_some_and(|constructor| {
                        constructor.rsplit('.').next() != annotation.rsplit('.').next()
                    }) {
                        return None;
                    }
                    writes.push(GlobalWrite {
                        line,
                        type_name: annotation,
                        file: file.clone(),
                    });
                    continue;
                }
                if value == "None" {
                    continue;
                }
                writes.push(GlobalWrite {
                    line,
                    type_name: constructor?,
                    file: file.clone(),
                });
            }
            Some(writes)
        })
        .clone()
}

/// Whether the global's own module can write it through its namespace dict:
/// `globals()` / `vars()` / `sys.modules[__name__]` used as anything but a
/// literal-key read or `.get`, or a literal-key write of this name.
fn dynamic_global_write(name: &str, file: &str, context: &dyn ResolutionContext) -> bool {
    let Some(facts) = context.source_facts(file) else {
        return false;
    };
    let writes = facts.python_namespace_writes(|| namespace_writes(file, &facts, context));
    writes.any || writes.keys.contains(name)
}

/// What `file`'s statements outside a `__main__` block write through its
/// module's namespace dict, read once per pass for every global of the
/// file ([`dynamic_global_write`]): `any`, a use other than a quoted key's
/// read or write (`globals().update(…)`, `vars()` at module scope,
/// `sys.modules[__name__]`); `keys`, the names a statement assigns as
/// `globals()['name'] = …`.
#[derive(Debug, Default)]
pub(crate) struct NamespaceWrites {
    any: bool,
    keys: HashSet<String>,
}

fn namespace_writes(
    file: &str,
    facts: &SourceFacts,
    context: &dyn ResolutionContext,
) -> NamespaceWrites {
    static MODULE_SCOPE: OnceLock<Regex> = OnceLock::new();
    static FUNCTION_SCOPE: OnceLock<Regex> = OnceLock::new();
    static SAFE: OnceLock<Regex> = OnceLock::new();
    let mut out = NamespaceWrites::default();
    let lines = Lines::of(facts);
    let scan = file_scan(facts);
    // `vars()` is the module dict only at module scope; inside a function it
    // is the locals.
    let module_lines: HashSet<usize> = own_lines(None, file, lines.len(), context)
        .into_iter()
        .collect();
    let module_scope = MODULE_SCOPE.get_or_init(|| {
        Regex::new(
            r"(?-u:\b)globals\(\s*\)|(?-u:\b)vars\(\s*\)|(?-u:\b)sys\.modules\s*\[\s*__name__\s*\]",
        )
        .expect("module namespace")
    });
    let function_scope = FUNCTION_SCOPE.get_or_init(|| {
        Regex::new(r"(?-u:\b)globals\(\s*\)|(?-u:\b)sys\.modules\s*\[\s*__name__\s*\]")
            .expect("function namespace")
    });
    let safe = SAFE.get_or_init(|| {
        Regex::new(
            r#"(?-u:\b)globals\(\s*\)\s*(?:\[\s*(?:'([0-9A-Za-z_]+)'|"([0-9A-Za-z_]+)")\s*\]|\.\s*get\s*\()"#,
        )
        .expect("namespace read")
    });
    for index in 0..lines.len() {
        if !scan.statements[index] || scan.script.get(index).copied().unwrap_or(false) {
            continue;
        }
        let statement = statement_at(&lines, &scan, index);
        // Each pattern below spells one of these, strings blanked or not.
        if !statement.contains("globals")
            && !statement.contains("vars")
            && !statement.contains("sys.modules")
        {
            continue;
        }
        let code = blank_strings(&statement);
        let namespace = if module_lines.contains(&index) {
            module_scope
        } else {
            function_scope
        };
        let uses = namespace.find_iter(&code).count();
        if uses == 0 {
            continue;
        }
        let targets = assignment(&statement)
            .map(|assigned| assigned.targets)
            .unwrap_or_default();
        let mut safe_uses = 0;
        for found in safe.captures_iter(&statement) {
            let whole = found.get(0).map_or("", |whole| whole.as_str());
            let key = found
                .get(1)
                .or_else(|| found.get(2))
                .map(|key| key.as_str());
            let written = key.is_some() && targets.iter().any(|target| target.contains(whole));
            if written && let Some(key) = key {
                out.keys.insert(key.to_string());
            }
            safe_uses += 1;
        }
        if uses > safe_uses {
            out.any = true;
            return out;
        }
    }
    out
}

/// Writes to module global `global` from OTHER files. A production write
/// `<module>.<name> = Cls(...)` adds a type; any other production write
/// (another value, a tuple target, `setattr`) makes the type unknown. Test
/// files install doubles that do not define the production type; they are
/// recorded as writers, and a reference inside one resolves nothing through
/// the global.
fn external_writes<'m>(
    global: &Node,
    memo: &'m GlobalMemo,
    context: &dyn ResolutionContext,
) -> &'m ExternalWrites {
    memo.external
        .get_or_init(|| scan_external_writes(global, true, context))
}

/// [`external_writes`] without the test files, which only install doubles
/// that bind a reference in themselves: what a call through the global in
/// its own module reads (upstream #2608), with no test file read.
fn production_writes<'m>(
    global: &Node,
    memo: &'m GlobalMemo,
    context: &dyn ResolutionContext,
) -> &'m ExternalWrites {
    memo.production
        .get_or_init(|| scan_external_writes(global, false, context))
}

/// The writes [`external_writes`] reads, from the test files too when
/// `tests`.
fn scan_external_writes(
    global: &Node,
    tests: bool,
    context: &dyn ResolutionContext,
) -> ExternalWrites {
    {
        let mut out = ExternalWrites::default();
        let name = &global.name;
        let n = regex::escape(name);
        let index = context.python_write_index();
        let candidates = if tests {
            index.candidates(name, context)
        } else {
            index.importer_candidates(name, &global.file_path, context)
        };
        for file in candidates {
            if file == global.file_path {
                continue;
            }
            let test = is_test_file(&file);
            if test && !tests {
                continue;
            }
            let (aliases, ambiguous) = module_aliases(&file, &global.file_path, context);
            if !test && aliases.is_empty() && ambiguous.is_empty() {
                continue;
            }
            let spell = |names: &[String]| {
                format!(
                    "(?:{})",
                    names
                        .iter()
                        .map(|name| regex::escape(name))
                        .collect::<Vec<_>>()
                        .join("|")
                )
            };
            // Test files: any receiver (the double may sit on any spelling
            // of the module).
            let receiver = if test {
                r"[0-9A-Za-z_.]+".to_string()
            } else {
                spell(&[aliases.as_slice(), ambiguous.as_slice()].concat())
            };
            let exact_receiver = if test {
                receiver.clone()
            } else if aliases.is_empty() {
                // Matches nothing: a write through an ambiguous spelling may
                // land on another module.
                "\\x00".to_string()
            } else {
                spell(&aliases)
            };
            let (Ok(target_pattern), Ok(exact), Ok(dynamic)) = (
                Regex::new(&format!(r"(?:^|[^0-9A-Za-z_.]){receiver}\.{n}(?-u:\b)")),
                Regex::new(&format!(r"^{exact_receiver}\.{n}(?:\s*:[^=]*)?$")),
                Regex::new(&format!(
                    r#"(?-u:\b)(?:setattr|patch\.object)\s*\(\s*{receiver}\s*,\s*['"]{n}['"]|(?:^|[^0-9A-Za-z_.]){receiver}\.__dict__\s*(?:\[|\.\s*update\s*\()"#
                )),
            ) else {
                out.unknown = true;
                return out;
            };
            let Some(facts) = context.source_facts(&file) else {
                continue;
            };
            let lines = Lines::of(&facts);
            let scan = file_scan(&facts);
            for line in 0..lines.len() {
                if !scan.statements[line] || scan.script.get(line).copied().unwrap_or(false) {
                    continue;
                }
                let statement = statement_at(&lines, &scan, line);
                if !statement.contains(name.as_str()) {
                    continue;
                }
                let assigned = assignment(&statement);
                let written = assigned.as_ref().is_some_and(|assigned| {
                    assigned
                        .targets
                        .iter()
                        .any(|target| writes_global(target.trim(), &target_pattern))
                });
                if !written && !dynamic.is_match(&statement) {
                    continue;
                }
                if test {
                    out.writers.insert(file.clone());
                    continue;
                }
                let single = assigned.as_ref().filter(|assigned| {
                    assigned.targets.len() == 1
                        && !assigned.augmented
                        && exact.is_match(assigned.targets[0].trim())
                });
                let value =
                    single.map_or(String::new(), |assigned| assigned.value.trim().to_string());
                if value == "None" {
                    continue;
                }
                let Some(constructor) = (!value.is_empty())
                    .then(|| constructor_call(&value))
                    .flatten()
                else {
                    out.unknown = true;
                    return out;
                };
                out.writes.push(GlobalWrite {
                    line: line as i64 + 1,
                    type_name: constructor,
                    file: file.clone(),
                });
            }
        }
        out
    }
}

/// Whether an assignment target writes the global: the pattern matches and
/// what follows the global's name is not `.`, `[` or `(` (a deeper chain, a
/// subscript, a call).
fn writes_global(text: &str, target: &Regex) -> bool {
    target.find_iter(text).any(|found| {
        !text[found.end()..]
            .trim_start()
            .starts_with(['.', '[', '('])
    })
}

/// The classes a module global can hold: what its module assigns and what
/// production writes from other modules join, each resolved in the file that
/// wrote it; `None` when any is unknown.
fn global_classes(
    global: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Vec<Arc<Node>>> {
    let facts = context.source_facts(&global.file_path)?;
    let memo = facts.python_global_memo(&global.id);
    memo.classes
        .get_or_init(|| {
            let own = own_writes(global, context)?;
            let external = external_writes(global, &memo, context);
            if external.unknown {
                return None;
            }
            let mut classes: Vec<Arc<Node>> = Vec::new();
            for write in external.writes.iter().chain(&own) {
                let mut at_writer = reference.clone();
                at_writer.file_path = write.file.clone();
                at_writer.line = write.line;
                at_writer.column = 0;
                let class = python_ref_class(&write.type_name, &at_writer, context)?;
                if !classes.iter().any(|seen| seen.id == class.id) {
                    classes.push(Arc::new(class));
                }
            }
            Some(classes)
        })
        .clone()
}

/// The method a module global's value can dispatch to for `member`: one
/// class's own method; for several, the nearest declaration they all
/// inherit, as a base-typed receiver does; otherwise every candidate, which
/// the caller declines as ambiguous.
pub(crate) fn global_members(
    global: &Node,
    member: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Vec<Arc<Node>> {
    // Unknown from its own module alone: no edge, and no other module to read.
    if own_writes(global, context).is_none() {
        return Vec::new();
    }
    let Some(facts) = context.source_facts(&global.file_path) else {
        return Vec::new();
    };
    let memo = facts.python_global_memo(&global.id);
    // A test that installs its own double sees the double, not the
    // production type.
    if external_writes(global, &memo, context)
        .writers
        .contains(&reference.file_path)
    {
        return Vec::new();
    }
    let Some(classes) = global_classes(global, reference, context) else {
        return Vec::new();
    };
    let mut targets: BTreeMap<String, Arc<Node>> = BTreeMap::new();
    for class in &classes {
        for node in python_members(class, member, reference, context, &mut HashSet::new()) {
            targets.entry(node.id.clone()).or_insert(node);
        }
    }
    let targets: Vec<Arc<Node>> = targets.into_values().collect();
    if targets.len() <= 1 {
        return targets;
    }
    // Several targets: the nearest declaration every candidate class
    // inherits, whether or not a candidate overrides it.
    let owner = |node: &Node| {
        context
            .get_nodes_in_file_shared(&node.file_path)
            .into_iter()
            .find(|class| {
                class.kind == NodeKind::Class
                    && node.qualified_name == format!("{}::{member}", class.qualified_name)
            })
    };
    let mut declarations: Vec<(Arc<Node>, Arc<Node>)> = Vec::new();
    let mut queue: std::collections::VecDeque<Arc<Node>> = targets.iter().cloned().collect();
    while let Some(declaration) = queue.pop_front() {
        if declarations.len() >= 32 {
            break;
        }
        let Some(class) = owner(&declaration) else {
            continue;
        };
        if declarations
            .iter()
            .any(|(seen, _)| seen.id == declaration.id)
        {
            continue;
        }
        declarations.push((Arc::clone(&declaration), Arc::clone(&class)));
        for base in python_bases(&class, reference, context) {
            queue.extend(python_members(
                &base,
                member,
                reference,
                context,
                &mut HashSet::new(),
            ));
        }
    }
    let inherits = |class: &Node, base: &Node| {
        class.id == base.id
            || python_derives_from(class, base, reference, context, &mut HashSet::new())
    };
    let shared: Vec<&(Arc<Node>, Arc<Node>)> = declarations
        .iter()
        .filter(|(_, owner)| classes.iter().all(|class| inherits(class, owner)))
        .collect();
    let nearest: Vec<&&(Arc<Node>, Arc<Node>)> = shared
        .iter()
        .filter(|(_, owner)| shared.iter().all(|(_, other)| inherits(owner, other)))
        .collect();
    match nearest.as_slice() {
        [(declaration, _)] => vec![Arc::clone(declaration)],
        _ => targets,
    }
}

/// The module global a member value's receiver names through an import:
/// `settings.conn` after `import settings`, `conn` after `from settings
/// import conn`, never a deeper chain. A local import of the root binds what
/// the file imports, unless the file imports it from two places or binds
/// the root otherwise.
pub(crate) fn imported_global(
    receiver: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Arc<Node>> {
    let segments: Vec<&str> = receiver.split('.').collect();
    if segments.len() > 2 {
        return None;
    }
    let mut lookup = reference.clone();
    lookup.reference_name = receiver.to_string();
    lookup.reference_kind = EdgeKind::References;
    let hit = resolve_via_import(&lookup, context)?;
    let global = context.get_node_by_id_shared(&hit.target_node_id)?;
    let root = segments[0];
    (Some(global.name.as_str()) == segments.last().copied()
        && is_module_global(&global, context)
        && import_keys(root, &reference.file_path, context).len() == 1
        && global_bindings(root, &reference.file_path, context)
            .iter()
            .all(|binding| matches!(binding, Binding::Import(_)))
        && !binds_locally(root, reference, context, false))
    .then_some(global)
}

/// The module global of the reference's own file that `receiver` names,
/// unless the calling function or one around it binds the name itself.
pub(crate) fn own_file_global(
    receiver: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Arc<Node>> {
    let mut globals: Vec<Arc<Node>> = context
        .get_nodes_in_file_shared(&reference.file_path)
        .into_iter()
        .filter(|node| node.name == receiver && is_module_global(node, context))
        .collect();
    globals.sort_by(|a, b| {
        (a.start_line, a.start_column, &a.id).cmp(&(b.start_line, b.start_column, &b.id))
    });
    let global = globals.into_iter().next()?;
    (!binds_locally(receiver, reference, context, true)).then_some(global)
}

// ----- calls through a module-level instance (upstream #2608) -------------

/// How many module-level variables of one file a call may be typed through:
/// past this many whose value starts with a constructor-like call, or whose
/// first binding sits in a `__main__` block (which [`may_be_constructed`]
/// lets through whatever its value), the file's calls are typed through none
/// of them (`CallGlobals::closed`). Each one is read across its whole module
/// once per pass (its bindings, its namespace dict, the scopes that rebind
/// it), so the bound keeps a file's reads proportional to its size.
const CALL_GLOBALS_PER_FILE: usize = 64;

/// What a call through a module-level instance of the reference's own file
/// reaches (upstream #2608, `pythonGlobalReceiverTarget` for a call):
/// `_svc.delete(obj)` in a function, after `_svc = SceneService()` at
/// module scope, is the method `SceneService` declares, else the one its
/// supertypes give, each supertype as the file of the class naming it binds
/// it ([`CallSupertypes`], which the class-head lane keeps current). A
/// recursive call through the global keeps its edge.
///
/// `None` leaves the call to the strategies after this one: the receiver is
/// no such global where the call is (the calling function or one around it
/// binds the name, or declares a function or class of it directly in its
/// body); a binding of the global is not a whole constructor call of a
/// project class (a factory, `None` rebound later, an annotation over
/// another value, a conditional, a tuple target) or the global's bindings
/// and the production writes into it construct more than one class; the
/// class or a supertype on the way sets the member as an attribute
/// (`handler = None`, `self.handler = h`) or makes it a property; neither
/// the class nor its supertypes declare it, or two supertypes declare
/// different ones; or a class's file cannot tell which of several
/// namesakes its head names. So does a file past [`CALL_GLOBALS_PER_FILE`]
/// constructed globals.
///
/// Reads, once per pass: each file's declarations, sorted; each global's
/// module (its bindings, its namespace dict, its scopes: every line once,
/// the lines spelling its name parsed); of the production files that spell
/// its name, a lookup in each one's imports (read once per file) and a scan
/// of those that import the module; its class's lines; each member's walk.
/// A call then costs a lookup, a search and a climb through the declarations
/// around its line.
pub(crate) fn global_receiver_call(
    receiver: &str,
    member: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Arc<Node>> {
    if reference.language != Language::Python || !is_ascii_word(receiver) || member.is_empty() {
        return None;
    }
    let facts = context.source_facts(&reference.file_path)?;
    let table =
        facts.python_call_globals(|| CallGlobals::build(&reference.file_path, &facts, context));
    if table.closed {
        return None;
    }
    let global = Arc::clone(table.globals.get(receiver)?);
    if !may_be_constructed(&global, &facts) {
        return None;
    }
    // A class body's statement that binds the name itself, as a
    // comprehension's target or a lambda's parameter (`R = [svc.run() for
    // svc in items]`), reads a name of its own: the scopes below see
    // functions only.
    if module_statement_binds_its_own(receiver, reference, context) {
        return None;
    }
    let memo = facts.python_global_memo(&global.id);
    let class = constructed_class(&global, &memo, reference, context)?;
    if memo
        .scopes
        .get_or_init(|| CallScopes::build(receiver, &table, &facts))
        .shadows(&table, reference.line)
    {
        return None;
    }
    let known = memo
        .calls
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(member)
        .cloned();
    if let Some(known) = known {
        return known;
    }
    let target = call_target(&class, member, &memo, reference, context);
    memo.calls
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .entry(member.to_string())
        .or_insert_with(|| target.clone());
    target
}

/// A class, function or method of a Python file, by its lines.
#[derive(Debug)]
struct Span {
    start: i64,
    end: i64,
    /// A function or method: a scope of its own for a name read in it.
    function: bool,
    /// The span around this one.
    parent: Option<usize>,
    /// The base walk can resolve a method without reading class writes.
    bases: OnceLock<Vec<Arc<Node>>>,
}

/// A Python file's declarations and the module globals a call can go
/// through, read once per pass ([`SourceFacts::python_call_globals`]).
#[derive(Debug, Default)]
pub(crate) struct CallGlobals {
    /// The file's classes, functions and methods by start line, an outer one
    /// before an inner one of the same start.
    spans: Vec<Span>,
    /// The nodes of `spans`, in their order.
    nodes: Vec<Arc<Node>>,
    /// Per name, the file's first module-level variable of it by position,
    /// as [`own_file_global`] takes it.
    globals: HashMap<String, Arc<Node>>,
    /// More than [`CALL_GLOBALS_PER_FILE`] module-level variables start
    /// their value with a constructor-like call or are, by another value,
    /// the first binding of a global in a `__main__` block: no call of the
    /// file is typed through one.
    closed: bool,
    /// The ids of the file's functions and methods.
    functions: HashSet<String>,
}

impl CallGlobals {
    fn build(file: &str, facts: &SourceFacts, context: &dyn ResolutionContext) -> Self {
        let all = context.get_nodes_in_file_shared(file);
        let mut table = Self::declarations(&all);
        let mut globals: Vec<&Arc<Node>> = all
            .iter()
            .filter(|node| {
                node.language == Language::Python
                    && matches!(node.kind, NodeKind::Variable | NodeKind::Constant)
                    && table.owner(node.start_line).is_none()
            })
            .collect();
        globals.sort_by(|a, b| {
            (a.start_line, a.start_column, &a.id).cmp(&(b.start_line, b.start_column, &b.id))
        });
        let constructor_like = |node: &Node| {
            node.signature
                .as_deref()
                .and_then(|signature| signature.strip_prefix("= "))
                .is_some_and(starts_constructor_like)
        };
        let constructed = globals.iter().filter(|node| constructor_like(node)).count();
        for node in globals {
            table
                .globals
                .entry(node.name.clone())
                .or_insert_with(|| Arc::clone(node));
        }
        // The globals [`may_be_constructed`] lets through for their first
        // binding's place, not its value: read from the file's text only
        // when they could reach the bound.
        let others: Vec<&Arc<Node>> = table
            .globals
            .values()
            .filter(|node| !constructor_like(node))
            .collect();
        table.closed = constructed + others.len() > CALL_GLOBALS_PER_FILE && {
            let script = &file_scan(facts).script;
            let in_main_block = others
                .iter()
                .filter(|node| {
                    usize::try_from(node.start_line - 1)
                        .ok()
                        .is_some_and(|line| script.get(line).copied().unwrap_or(false))
                })
                .count();
            constructed + in_main_block > CALL_GLOBALS_PER_FILE
        };
        table.functions = table
            .nodes
            .iter()
            .filter(|node| matches!(node.kind, NodeKind::Function | NodeKind::Method))
            .map(|node| node.id.clone())
            .collect();
        table
    }

    fn declarations(all: &[Arc<Node>]) -> Self {
        let mut nodes: Vec<Arc<Node>> = all
            .iter()
            .filter(|node| {
                matches!(
                    node.kind,
                    NodeKind::Class | NodeKind::Function | NodeKind::Method
                )
            })
            .cloned()
            .collect();
        nodes.sort_by(|a, b| {
            a.start_line
                .cmp(&b.start_line)
                .then_with(|| b.end_line.cmp(&a.end_line))
                .then_with(|| a.id.cmp(&b.id))
        });
        let mut table = Self::default();
        let mut open: Vec<usize> = Vec::new();
        for node in &nodes {
            while open
                .last()
                .is_some_and(|&top| table.spans[top].end < node.start_line)
            {
                open.pop();
            }
            table.spans.push(Span {
                start: node.start_line,
                end: node.end_line,
                function: matches!(node.kind, NodeKind::Function | NodeKind::Method),
                parent: open.last().copied(),
                bases: OnceLock::new(),
            });
            open.push(table.spans.len() - 1);
        }
        table.nodes = nodes;
        table
    }

    /// The innermost span holding 1-based `line`.
    fn owner(&self, line: i64) -> Option<usize> {
        let mut at = self
            .spans
            .partition_point(|span| span.start <= line)
            .checked_sub(1);
        while let Some(index) = at {
            if self.spans[index].end >= line {
                return Some(index);
            }
            at = self.spans[index].parent;
        }
        None
    }
}

/// Whether `global`'s own binding can be a whole constructor call, as its
/// stored value reads (`= SceneService(…)`): [`constructed_class`] reads
/// every binding of its module, its own among them unless a `__main__`
/// block holds it, and takes a class only when each one is. Read before
/// anything else of the global, so a factory's global (`handler = make()`)
/// costs no read of its module; the globals let through, a `__main__`
/// block's first bindings among them, are within [`CALL_GLOBALS_PER_FILE`]
/// of a file whose calls are typed at all ([`CallGlobals::build`]), so a
/// module's reads stay within that bound whatever its globals hold.
fn may_be_constructed(global: &Node, facts: &SourceFacts) -> bool {
    global
        .signature
        .as_deref()
        .and_then(|signature| signature.strip_prefix("= "))
        .is_some_and(starts_constructor_like)
        || usize::try_from(global.start_line - 1)
            .ok()
            .is_some_and(|line| file_scan(facts).script.get(line).copied().unwrap_or(false))
}

/// Whether a value starts with a call of a capitalized dotted name
/// (`SceneService(`, `models.Store (`), parentheses around it skipped: what
/// [`constructor_call`] can read as a constructor, and more.
fn starts_constructor_like(value: &str) -> bool {
    let value = value.trim_start_matches(|c: char| c == '(' || c.is_whitespace());
    let end = value
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.'))
        .unwrap_or(value.len());
    let (callee, rest) = value.split_at(end);
    rest.trim_start().starts_with('(')
        && callee
            .rsplit('.')
            .next()
            .is_some_and(|last| last.starts_with(|c: char| c.is_ascii_uppercase()))
}

/// The one project class every binding of `global` constructs: its module's
/// bindings are all whole constructor calls (`_svc = SceneService()`, `_svc:
/// SceneService = SceneService()`, in a function that declares it `global`
/// too) of one class of the project, its namespace dict is not written, and
/// no production module writes a value of unknown type or another class
/// into it (a test file's double binds only a reference in that file, and
/// the call is in the global's own module, so no test file is read). The
/// module's own classes are resolved before any other file is read, so a
/// global of a class from outside the project reads no other file.
fn constructed_class(
    global: &Node,
    memo: &GlobalMemo,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Arc<Node>> {
    memo.constructed
        .get_or_init(|| {
            own_writes(global, context)?;
            let bindings = global_bindings(&global.name, &global.file_path, context);
            let mut at_module = reference.clone();
            at_module.file_path = global.file_path.clone();
            let mut own: Option<Node> = None;
            for binding in &bindings {
                let Binding::Assign { line, value, .. } = binding else {
                    return None;
                };
                at_module.line = *line;
                at_module.column = 0;
                let class = python_ref_class(&constructor_call(value)?, &at_module, context)?;
                if own.as_ref().is_some_and(|own| own.id != class.id) {
                    return None;
                }
                own = Some(class);
            }
            let own = own?;
            let outside = production_writes(global, memo, context);
            if outside.unknown {
                return None;
            }
            for write in &outside.writes {
                let mut at_writer = reference.clone();
                at_writer.file_path = write.file.clone();
                at_writer.line = write.line;
                at_writer.column = 0;
                if python_ref_class(&write.type_name, &at_writer, context)?.id != own.id {
                    return None;
                }
            }
            Some(Arc::new(own))
        })
        .clone()
}

/// What a call `member` through an instance of `class` reaches: `class`'s
/// own method of the name, else the one its supertypes give
/// ([`CallSupertypes::member`]), unless `class` assigns the name as an
/// attribute, declares it more than once or as something other than a
/// method, or the method is a property.
fn call_target(
    class: &Arc<Node>,
    member: &str,
    memo: &GlobalMemo,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Arc<Node>> {
    if memo
        .attributes
        .get_or_init(|| class_attributes(class, context))
        .contains(member)
    {
        return None;
    }
    let target = match own_members(class, member, context).as_slice() {
        [] => memo
            .supertypes
            .get_or_init(|| CallSupertypes::build(class, reference, context))
            .as_ref()?
            .member(member, context)?,
        [own] => Arc::clone(own),
        _ => return None,
    };
    (matches!(target.kind, NodeKind::Method | NodeKind::Function)
        && !crate::member_value::is_python_property(&target, context))
    .then_some(target)
}

/// `class`'s own declarations of `member`, in its own file.
fn own_members(class: &Node, member: &str, context: &dyn ResolutionContext) -> Vec<Arc<Node>> {
    context
        .get_nodes_by_qualified_name_shared(&format!("{}::{member}", class.qualified_name))
        .into_iter()
        .filter(|node| node.file_path == class.file_path)
        .collect()
}

/// How many levels up a call through an instance reads its class's
/// supertypes, as upstream #2180's walk does.
const SUPERTYPE_LEVELS: usize = 5;

/// One supertype of a constructed class, reached from the class's head.
#[derive(Debug)]
struct CallSupertype {
    class: Arc<Node>,
    /// The names it assigns as attributes ([`class_attributes`]).
    attributes: BTreeSet<String>,
    /// The supertype whose head named it first, `None` for the class's own.
    parent: Option<usize>,
}

/// A constructed class's supertypes, level by level at most
/// [`SUPERTYPE_LEVELS`] up, each once, the nearest first: the classes each
/// one's head names (the class-head reading,
/// [`crate::class_heads::declared_supertypes`]) as its own file binds the
/// name ([`python_ref_class`]: an import of it, else the one class of it
/// the file declares), else the one project class of the name. A name an
/// import binds to nothing in the project (`from thirdparty import
/// Session`) or no project class bears is a supertype from outside, which
/// gives nothing. Read once per global, whatever the member.
#[derive(Debug)]
struct CallSupertypes {
    supertypes: Vec<CallSupertype>,
}

impl CallSupertypes {
    /// `None` when a file binds a name its head writes to no class while
    /// the project declares several of it: which one it means is not read.
    fn build(class: &Node, reference: &RefView, context: &dyn ResolutionContext) -> Option<Self> {
        let mut supertypes: Vec<CallSupertype> = Vec::new();
        let mut seen: HashSet<String> = HashSet::from([class.id.clone()]);
        let mut level: Vec<(Arc<Node>, Option<usize>)> = vec![(Arc::new(class.clone()), None)];
        for _ in 0..SUPERTYPE_LEVELS {
            let mut next = Vec::new();
            for (current, at) in &level {
                for base in scoped_supertypes(current, reference, context)? {
                    if !seen.insert(base.id.clone()) {
                        continue;
                    }
                    supertypes.push(CallSupertype {
                        attributes: class_attributes(&base, context),
                        class: Arc::clone(&base),
                        parent: *at,
                    });
                    next.push((base, Some(supertypes.len() - 1)));
                }
            }
            if next.is_empty() {
                break;
            }
            level = next;
        }
        Some(Self { supertypes })
    }

    /// The method `member` the supertypes give: each one's own declaration
    /// of the name, else what those above it give. `None` when none gives
    /// one; when two give different ones (which one Python's method order
    /// takes is not read); or when one on the way declares the name more
    /// than once or sets it as an attribute.
    fn member(&self, member: &str, context: &dyn ResolutionContext) -> Option<Arc<Node>> {
        let mut answered = vec![false; self.supertypes.len()];
        let mut found: Option<Arc<Node>> = None;
        for (at, supertype) in self.supertypes.iter().enumerate() {
            if supertype.parent.is_some_and(|parent| answered[parent]) {
                answered[at] = true;
                continue;
            }
            if supertype.attributes.contains(member) {
                return None;
            }
            match own_members(&supertype.class, member, context).as_slice() {
                [] => {}
                [own] => {
                    if found.as_ref().is_some_and(|found| found.id != own.id) {
                        return None;
                    }
                    found = Some(Arc::clone(own));
                    answered[at] = true;
                }
                _ => return None,
            }
        }
        found
    }
}

/// The classes `class`'s head names, as [`CallSupertypes`] reads them:
/// `None` when its file binds a name to no class while the project
/// declares several of it. A dotted name whose root an import of the file
/// binds (`models.Model` after `from django.db import models`, `base.Base`
/// after `import base`, `logging.Handler` after `import logging.handlers`,
/// which binds `logging`) is the class that import reaches, else a
/// supertype from outside: never a namesake found by its last name. An
/// import the stored mappings do not read binds the name all the same
/// ([`import_bindings`]: `import os, logging.handlers`, an import under
/// `try:`): which module it reaches is not read, so the name reaches
/// nothing, a dotted one whole or a plain one by the namesake reading.
fn scoped_supertypes(
    class: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Vec<Arc<Node>>> {
    let mut at_class = reference.clone();
    at_class.file_path = class.file_path.clone();
    at_class.line = class.start_line;
    at_class.column = class.start_column;
    let imports = context.get_import_mappings(&class.file_path, Language::Python);
    let facts = context.source_facts(&class.file_path);
    let any_import_binds = |name: &str| {
        facts
            .as_deref()
            .is_some_and(|facts| import_bindings(facts).contains(name))
    };
    let mut out = Vec::new();
    for written in crate::class_heads::python_written_supertypes(class, context) {
        let name = written.rsplit([':', '.', '\\']).next().unwrap_or(&written);
        if let Some((root, _)) = written.split_once('.')
            && (imports.iter().any(|import| {
                import.local_name == root
                    || (import.is_namespace
                        && written
                            .strip_prefix(import.source.as_str())
                            .is_some_and(|rest| rest.starts_with('.')))
                    || (import.source.split('.').next() == Some(root)
                        && is_plain_dotted_import(import, facts.as_deref()))
            }) || any_import_binds(root))
        {
            if let Some(base) = python_ref_class(&written, &at_class, context) {
                out.push(Arc::new(base));
            }
            continue;
        }
        if let Some(base) = python_ref_class(name, &at_class, context) {
            out.push(Arc::new(base));
            continue;
        }
        if imports.iter().any(|import| import.local_name == name) || any_import_binds(name) {
            continue;
        }
        let namesakes: Vec<Arc<Node>> = context
            .get_nodes_by_name_shared(name)
            .into_iter()
            .filter(|node| node.language == Language::Python && node.kind == NodeKind::Class)
            .collect();
        match namesakes.as_slice() {
            [] => {}
            [one] => out.push(Arc::clone(one)),
            _ => return None,
        }
    }
    Some(out)
}

/// The names the import statements of a Python file bind, however they are
/// written ([`read_import_bindings`]), read once per file.
fn import_bindings(facts: &SourceFacts) -> Arc<HashSet<String>> {
    facts.python_import_bindings(read_import_bindings)
}

/// The names `facts`' import statements bind: `import a.b` binds `a`,
/// `import a.b as c` and `from m import x as c` bind `c`, `from m import x`
/// binds `x`; at any indentation, in a function or not, each module of a
/// comma list, each statement of a line split by `;`, after a one-line
/// compound statement's colon (`try: import a`), across a backslash
/// continuation or a parenthesized list. Comments and strings bind nothing,
/// nor does `*`. One pass over the file's statements, parsing only those
/// that spell `import`; none at all when the file never does.
fn read_import_bindings(facts: &SourceFacts) -> HashSet<String> {
    let mut names = HashSet::new();
    let lines = Lines::of(facts);
    if !lines.code.contains("import") {
        return names;
    }
    let scan = file_scan(facts);
    let mut index = 0;
    while index < lines.len() {
        let mut next = index + 1;
        while next < lines.len() && !scan.statements.get(next).copied().unwrap_or(true) {
            next += 1;
        }
        if (index..next).any(|line| lines.get(line).contains("import")) {
            let text = (index..next)
                .map(|line| blank_strings(lines.get(line)))
                .collect::<Vec<_>>()
                .join("\n");
            for statement in text.split(';') {
                bind_import_statement(statement, &mut names);
            }
        }
        index = next;
    }
    names
}

/// Add the names one simple statement (`statement`, strings blanked) binds
/// if it is an import: each item after its `import` keyword binds its alias,
/// else its first segment (a from-import's names have one).
fn bind_import_statement(statement: &str, names: &mut HashSet<String>) {
    let statement = statement.replace('\\', " ");
    let bytes = statement.as_bytes();
    let Some(at) = statement
        .match_indices("import")
        .map(|(at, _)| at)
        .find(|&at| {
            at.checked_sub(1)
                .is_none_or(|before| !is_word_byte(bytes[before]))
                && bytes
                    .get(at + "import".len())
                    .is_none_or(|&after| !is_word_byte(after))
        })
    else {
        return;
    };
    let items = statement[at + "import".len()..].replace(['(', ')'], " ");
    for item in items.split(',') {
        let mut words = item.split_whitespace();
        let Some(written) = words.next() else {
            continue;
        };
        let bound = match (words.next(), words.next()) {
            (Some("as"), Some(alias)) => alias,
            _ => written.split('.').next().unwrap_or(written),
        };
        if !bound.is_empty() && bound.chars().all(|c| c.is_alphanumeric() || c == '_') {
            names.insert(bound.to_string());
        }
    }
}

/// The names `class`'s body assigns as attributes on a statement of their
/// own: `handler = None`, `handler: Callable`, `self.handler = h` in a
/// method (upstream `pythonMembers`' shadowing assignment, read on statement
/// lines only, so a keyword argument on a call's continuation line, `run=1,`,
/// is none). One pass over the class's lines.
fn class_attributes(class: &Node, context: &dyn ResolutionContext) -> BTreeSet<String> {
    static ASSIGNED: OnceLock<Regex> = OnceLock::new();
    let assigned = ASSIGNED.get_or_init(|| {
        Regex::new(r"^\s*(?:(?:self|cls)\.)?(\w+)\s*[=:]").expect("attribute assignment")
    });
    let mut out = BTreeSet::new();
    let Some(facts) = context.source_facts(&class.file_path) else {
        return out;
    };
    let lines = Lines::of(&facts);
    let scan = file_scan(&facts);
    let start = usize::try_from(class.start_line.saturating_sub(1)).unwrap_or(0);
    let end = usize::try_from(class.end_line)
        .unwrap_or(0)
        .min(lines.len());
    for index in start..end {
        if !scan.statements.get(index).copied().unwrap_or(false) {
            continue;
        }
        if let Some(name) = assigned
            .captures(lines.get(index))
            .and_then(|found| found.get(1))
        {
            out.insert(name.as_str().to_string());
        }
    }
    out
}

/// How a function or method of a global's file binds the global's name.
#[derive(Debug, Default, Clone, Copy)]
struct ScopeBinding {
    /// Its own lines declare the name `global`.
    global: bool,
    /// It binds the name itself: a parameter, an assignment, a loop, `as`,
    /// a lambda parameter, an import.
    local: bool,
    /// A function or class of the name is declared directly in it.
    defines: bool,
}

/// Where the functions and methods of a global's file bind the global's
/// name themselves, read once for the whole file: what [`binds_locally`]
/// answers for a reference (imports binding), with upstream #2608's check
/// for a `def` or `class` of the name written directly in a function around
/// the call, per span of the file's [`CallGlobals`]. Building it reads each
/// line once, parsing only the statements that spell the name (or import),
/// and each function's `def` line; a question is a search and a climb
/// through the spans around a line.
#[derive(Debug, Default)]
struct CallScopes {
    bindings: Vec<ScopeBinding>,
}

impl CallScopes {
    fn build(name: &str, table: &CallGlobals, facts: &SourceFacts) -> Self {
        static DEF: OnceLock<Regex> = OnceLock::new();
        let mut scopes = Self {
            bindings: vec![ScopeBinding::default(); table.spans.len()],
        };
        // A `def` or `class` of the name, in the span that starts before it
        // (upstream's `innermost`).
        for (at, node) in table.nodes.iter().enumerate() {
            if node.name != name || node.kind == NodeKind::Method {
                continue;
            }
            let mut around = table.spans[at].parent;
            while let Some(index) = around {
                if table.spans[index].start < node.start_line {
                    break;
                }
                around = table.spans[index].parent;
            }
            if let Some(index) = around
                && table.spans[index].function
            {
                scopes.bindings[index].defines = true;
            }
        }
        let patterns = NamePatterns::new(name);
        let lines = Lines::of(facts);
        let scan = file_scan(facts);
        // Each line a function owns, bound as `binds_locally` reads it: a
        // statement can bind the name only when one of its lines spells it,
        // or it imports (`from x import *`).
        let mut index = 0;
        while index < lines.len() {
            let statement = scan.statements.get(index).copied().unwrap_or(false);
            let mut next = index + 1;
            if statement {
                while next < lines.len() && !scan.statements.get(next).copied().unwrap_or(true) {
                    next += 1;
                }
            }
            let spells = (index..next).any(|line| lines.get(line).contains(name))
                || (statement && lines.get(index).contains("import"));
            if spells {
                for line in index..next {
                    if line > index && !lines.get(line).contains(name) {
                        continue;
                    }
                    let Some(owner) = table.owner(line as i64 + 1) else {
                        continue;
                    };
                    if !table.spans[owner].function {
                        continue;
                    }
                    for binding in line_bindings(&lines, &scan, line, &patterns) {
                        match binding {
                            Binding::Global => scopes.bindings[owner].global = true,
                            _ => scopes.bindings[owner].local = true,
                        }
                    }
                }
            }
            index = next;
        }
        // A parameter of the name, in the signature or the `def` line and
        // its continuation lines (`binds_locally`'s header).
        let param = ParameterPattern::new(name);
        let def = DEF.get_or_init(|| Regex::new(r"^\s*(?:async\s+)?def(?-u:\b)").expect("def"));
        for (at, node) in table.nodes.iter().enumerate() {
            if !table.spans[at].function {
                continue;
            }
            let mut header = node.signature.clone().unwrap_or_default();
            let from = usize::try_from(node.start_line.max(1) - 1).unwrap_or(0);
            let to = usize::try_from(node.end_line.max(0))
                .unwrap_or(0)
                .min(lines.len());
            let def_line = (from..to)
                .filter(|&line| table.owner(line as i64 + 1) == Some(at))
                .find(|&line| def.is_match(lines.get(line)));
            if let Some(def_line) = def_line {
                let mut line = def_line;
                while line < lines.len()
                    && (line == def_line || !scan.statements.get(line).copied().unwrap_or(true))
                {
                    header.push_str(lines.get(line));
                    line += 1;
                }
            }
            if param.matches(&header) {
                scopes.bindings[at].local = true;
            }
        }
        scopes
    }

    /// Whether a name read at 1-based `line` is not the module global: the
    /// nearest function around it that binds or declares the name binds it
    /// (a `global` declaration keeps the global), or a function around it
    /// declares a `def` or `class` of the name directly in its body.
    fn shadows(&self, table: &CallGlobals, line: i64) -> bool {
        let mut at = table.owner(line);
        let mut bound = None;
        let mut defines = false;
        while let Some(index) = at {
            if table.spans[index].function {
                let binding = self.bindings[index];
                if bound.is_none() {
                    if binding.global {
                        bound = Some(false);
                    } else if binding.local {
                        bound = Some(true);
                    }
                }
                defines |= binding.defines;
            }
            at = table.spans[index].parent;
        }
        bound.unwrap_or(false) || defines
    }
}

/// The names of the module globals of `file` that a member value can type:
/// those whose own module's bindings are all constructor calls, `None` or
/// annotations. Sync re-resolves the member values through them when a
/// module that can write them changes.
pub fn typable_module_globals(file: &str, context: &dyn ResolutionContext) -> BTreeSet<String> {
    context
        .get_nodes_in_file_shared(file)
        .into_iter()
        .filter(|node| is_module_global(node, context) && own_writes(node, context).is_some())
        .map(|node| node.name.clone())
        .collect()
}

/// The names of every module global of `file`.
pub fn module_globals(file: &str, context: &dyn ResolutionContext) -> BTreeSet<String> {
    context
        .get_nodes_in_file_shared(file)
        .into_iter()
        .filter(|node| is_module_global(node, context))
        .map(|node| node.name.clone())
        .collect()
}

/// The project files the Python import statements of `file` name, the
/// modules it can write a global of.
pub fn imported_module_files<'s>(
    file: &str,
    statements: impl IntoIterator<Item = &'s str>,
    context: &dyn ResolutionContext,
) -> BTreeSet<String> {
    statements
        .into_iter()
        .flat_map(|statement| {
            crate::import_resolver::extract_import_mappings(statement, Language::Python)
        })
        .flat_map(|mapping| imported_files(&mapping, file, context))
        .collect()
}

/// Whether a function-value reference's text before its member, `line[..
/// column]`, names one of `globals` as its receiver: `conn.` or
/// `settings.conn.`.
pub fn reads_through_global(before_member: &str, globals: &BTreeSet<String>) -> bool {
    let Some(chain) = before_member.strip_suffix('.') else {
        return false;
    };
    let start = chain
        .bytes()
        .rposition(|b| !(is_word_byte(b) || b == b'.'))
        .map_or(0, |at| at + 1);
    let segments: Vec<&str> = chain[start..].split('.').collect();
    segments.len() <= 2
        && segments.last().is_some_and(|last| globals.contains(*last))
        && segments.iter().all(|segment| is_ascii_word(segment))
}

/// Whether a function-value reference name reads through one of `globals`:
/// `conn.fetch` or `settings.conn.fetch`.
pub fn names_through_global(reference_name: &str, globals: &BTreeSet<String>) -> bool {
    let segments: Vec<&str> = reference_name.split('.').collect();
    matches!(segments.len(), 2 | 3)
        && globals.contains(segments[segments.len() - 2])
        && segments.iter().all(|segment| is_ascii_word(segment))
}

/// The module files a `conftest.py`'s text pulls pytest fixtures in from
/// (`from tests.fixtures.cli import *`, `pytest_plugins = [...]`).
pub fn conftest_plugged_modules(text: &str) -> Vec<String> {
    crate::python_values::plugged_modules_in(text)
}

/// The module files the quoted dotted names in `text` spell, as a
/// `pytest_plugins` value lists them.
pub fn quoted_module_files(text: &str) -> Vec<String> {
    crate::python_values::quoted_module_files(text)
}

/// The parameter names of a Python signature (`(self, request, *args,
/// user: User = None)`).
pub fn parameter_names(signature: &str) -> Vec<String> {
    let inner = signature
        .find('(')
        .map_or(signature, |open| &signature[open + 1..]);
    let mut names = Vec::new();
    let mut depth = 0i64;
    let mut part = String::new();
    let mut flush = |part: &mut String| {
        let name: String = part
            .trim()
            .trim_start_matches('*')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if !name.is_empty() {
            names.push(name);
        }
        part.clear();
    };
    for c in inner.chars() {
        match c {
            '(' | '[' | '{' => {
                depth += 1;
                part.push(c);
            }
            ')' | ']' | '}' if depth == 0 => break,
            ')' | ']' | '}' => {
                depth -= 1;
                part.push(c);
            }
            ',' if depth == 0 => flush(&mut part),
            _ => part.push(c),
        }
    }
    flush(&mut part);
    names
}

#[cfg(test)]
mod tests {
    use super::{
        assignment, blank_strings, constructor_call, has_word, imports_explicitly_as,
        parameter_names,
    };
    use codegraph_core::types::{FileRecord, Language};

    thread_local! {
        /// The globals whose own module [`super::own_writes`] has read
        /// across on this thread.
        pub(crate) static OWN_WRITE_READS: std::cell::Cell<usize> =
            const { std::cell::Cell::new(0) };
    }

    /// Index and resolve the Python `files` on one thread, and count the
    /// globals whose own module was read across.
    fn own_write_reads(label: &str, files: &[(&str, &str)]) -> usize {
        let root = std::env::temp_dir().join(format!(
            "codegraph-python-globals-{label}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create fixture root");
        let mut store = codegraph_store::Store::open(&root.join("graph.db")).expect("open store");
        for (file, source) in files {
            std::fs::write(root.join(file), source).expect("write fixture");
            let result = codegraph_extract::extract_file(&root, file).expect("extract fixture");
            store
                .upsert_file(&FileRecord {
                    path: (*file).to_string(),
                    content_hash: "fixture".to_string(),
                    language: Language::Python,
                    size: 0,
                    modified_at: 0,
                    indexed_at: 0,
                    node_count: result.nodes.len() as i64,
                    errors: Vec::new(),
                    generated: false,
                })
                .expect("upsert file");
            store.upsert_nodes(&result.nodes).expect("upsert nodes");
            store.insert_edges(&result.edges).expect("insert edges");
            store
                .insert_unresolved_refs(&result.unresolved_references)
                .expect("insert unresolved refs");
        }
        let root_text = root.to_string_lossy().to_string();
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .expect("a one-thread pool");
        let reads = pool.install(|| {
            OWN_WRITE_READS.with(|reads| reads.set(0));
            let mut resolver = crate::ReferenceResolver::new(root_text.clone());
            resolver.initialize(&crate::StoreResolutionContext::new(&store, &root_text));
            resolver
                .resolve_and_persist(&mut store)
                .expect("resolve fixture");
            OWN_WRITE_READS.with(std::cell::Cell::get)
        });
        drop(store);
        let _ = std::fs::remove_dir_all(&root);
        reads
    }

    /// A module of 200 globals a factory makes (`g0 = make()`), each called
    /// through from a function of its own: no call through one reads the
    /// module across for the global, which no constructor builds, so the
    /// reads stay within the bound on a module's constructed globals however
    /// many such globals there are. Each read went through the whole module,
    /// once per global.
    #[test]
    fn calls_through_factory_globals_read_their_module_a_bounded_number_of_times() {
        let mut module = String::from(
            "class A:\n    def run(self):\n        return 1\n\n\ndef make():\n    return A()\n\n\n",
        );
        for index in 0..200 {
            module.push_str(&format!("g{index} = make()\n"));
        }
        for index in 0..200 {
            module.push_str(&format!("\n\ndef h{index}():\n    g{index}.run()\n"));
        }
        let reads = own_write_reads(
            "factory",
            &[
                ("svc.py", module.as_str()),
                (
                    "other.py",
                    "class Z:\n    def run(self):\n        return 2\n",
                ),
            ],
        );
        assert!(
            reads <= super::CALL_GLOBALS_PER_FILE,
            "{reads} globals read across their module for 200 calls"
        );
    }

    /// The same 200 factory globals bound first in a `__main__` block, whose
    /// bindings a global's own value is read past: the reads stay within the
    /// bound on a module's globals all the same.
    #[test]
    fn calls_through_main_block_globals_read_their_module_a_bounded_number_of_times() {
        let mut module = String::from(
            "class A:\n    def run(self):\n        return 1\n\n\ndef make():\n    return A()\n",
        );
        for index in 0..200 {
            module.push_str(&format!("\n\ndef h{index}():\n    g{index}.run()\n"));
        }
        module.push_str("\n\nif __name__ == \"__main__\":\n");
        for index in 0..200 {
            module.push_str(&format!("    g{index} = make()\n"));
        }
        let reads = own_write_reads(
            "main-block",
            &[
                ("svc.py", module.as_str()),
                (
                    "other.py",
                    "class Z:\n    def run(self):\n        return 2\n",
                ),
            ],
        );
        assert!(
            reads <= super::CALL_GLOBALS_PER_FILE,
            "{reads} globals read across their module for 200 calls"
        );
    }

    #[test]
    fn parameter_names_read_a_signature() {
        assert_eq!(
            parameter_names("(self, request, *args, user: Dict[str, int] = None, **kwargs)"),
            ["self", "request", "args", "user", "kwargs"]
        );
        assert_eq!(parameter_names("(account)"), ["account"]);
        assert!(parameter_names("()").is_empty());
    }

    #[test]
    fn assignment_splits_targets_and_marks_augmented_operators() {
        let plain = assignment("a = b = Store()").expect("assigns");
        assert_eq!(plain.targets, ["a ", " b "]);
        assert_eq!(plain.value, " Store()");
        assert!(!plain.augmented);
        assert!(assignment("x += 1").expect("assigns").augmented);
        assert!(assignment("x //= 2").expect("assigns").augmented);
        assert!(assignment("x <<= 2").expect("assigns").augmented);
        for none in ["x == y", "x != y", "f(a=1)", "(n := 3)", "x <= y", "x >= y"] {
            assert!(assignment(none).is_none(), "{none}");
        }
        let annotated = assignment("conn: Store = Store()").expect("assigns");
        assert_eq!(annotated.targets, ["conn: Store "]);
    }

    #[test]
    fn has_word_reads_a_binding_target() {
        assert!(has_word("conn, _ = x", "conn"));
        assert!(has_word("(a,\n conn)", "conn"));
        assert!(!has_word("self.conn = x", "conn"));
        assert!(!has_word("conn.pool = x", "conn"));
        assert!(!has_word("conn[0] = x", "conn"));
        assert!(!has_word("connection = x", "conn"));
    }

    #[test]
    fn constructor_call_takes_the_whole_value_only() {
        assert_eq!(constructor_call("Store()").as_deref(), Some("Store"));
        assert_eq!(
            constructor_call("backends.es.ES(\n    x=1,\n)").as_deref(),
            Some("backends.es.ES")
        );
        assert_eq!(constructor_call("(Store())").as_deref(), Some("Store"));
        assert_eq!(constructor_call("Store() if flag else Decoy()"), None);
        assert_eq!(constructor_call("make_store()"), None);
        assert_eq!(constructor_call("Store().fetch"), None);
    }

    #[test]
    fn import_bindings_read_every_import_statement() {
        let facts = crate::source_facts::SourceFacts::new(std::sync::Arc::from(
            "import os, logging.handlers\nimport a.b as c; from m import x as y, z\ntry:\n    import t.u\nexcept ImportError: from . import v\nif True: import w\nfrom p import (\n    q,\n    r as s,  # import nothing\n)\nfrom k import l, \\\n    n\nfrom star import *\ndef f():\n    import inner\nX = 'import quoted, also'\n\"\"\"\nimport doc\n\"\"\"\n# import comment\nimportlib = __import__('e')\nfrom g import(h)\nfrom .import rel\n",
        ));
        let mut names: Vec<String> = super::read_import_bindings(&facts).into_iter().collect();
        names.sort();
        assert_eq!(
            names,
            [
                "c", "h", "inner", "l", "logging", "n", "os", "q", "rel", "s", "t", "v", "w", "y",
                "z"
            ]
        );
        let none = crate::source_facts::SourceFacts::new(std::sync::Arc::from(
            "X = 1\nclass A(logging.Handler):\n    pass\n",
        ));
        assert!(super::read_import_bindings(&none).is_empty());
    }

    #[test]
    fn strings_are_blanked_and_explicit_aliases_read_exactly() {
        assert_eq!(blank_strings(r#"x = "a\"b" + 'c'"#), r#"x = "    " + ' '"#);
        assert!(imports_explicitly_as(
            "import pkg.settings as settings",
            "pkg.settings",
            "settings"
        ));
        assert!(!imports_explicitly_as(
            "import other.pkg.settings as settings",
            "pkg.settings",
            "settings"
        ));
        assert!(!imports_explicitly_as(
            "import pkg.settings",
            "pkg.settings",
            "settings"
        ));
    }
}
