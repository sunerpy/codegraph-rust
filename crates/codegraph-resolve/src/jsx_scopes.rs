//! Where a JSX tag's name is bound around the tag (B-RX2): the function, or
//! the file, whose local the tag renders.
//!
//! - [`binder`] answers for a tag: the parent (the node its reference comes
//!   from) when it binds the name itself, else the innermost function around
//!   it that does (upstream #2676 `scopeBinds`, `functionsAround`). A
//!   function binds a name by the tag's line with a `const` / `let` / `var`
//!   or in a parameter list (`jsCodeBindsName`, read as before), or by
//!   destructuring it (`destructures`). With none, a name the file
//!   destructures at its top (a `const` / `let` / `var` pattern outside
//!   every brace, in a file whose blocks are sound,
//!   [`JsScopeFile::blocks_are_sound`]; upstream #2677 `topLevelPatterns`)
//!   is the local of the outermost function around the parent, or of the
//!   parent.
//! - [`PatternIndex`] lists, once per file, every binding element of a
//!   destructuring pattern that names a capitalized identifier (a tag's name
//!   is one): an element of a declaration's pattern, unless the declaration
//!   is a `require(…)` or `import(…)`, or of a parameter's, through the
//!   patterns it nests in (upstream `bindingElementAt`, `bindsPattern`). A
//!   rename's key, a default value, a type literal and an object argument
//!   bind nothing. Its brackets are read once into [`Brackets`], so the
//!   file is read in time and memory linear in its length, and each
//!   candidate element finds the bracket around it and each pattern it
//!   nests in by halving, however deep a closed nest before it; reading
//!   back over the space and the word before a pattern's opener, and a
//!   parameter list's return type, is repeated for each element.
//!
//! - A tag outside every function, whose reference the file or a top-level
//!   value makes, is that owner's local when a binding of the name written
//!   before it holds at it below the file's top (a test callback's `const
//!   Card = vi.fn()`; upstream #2611 `ownLinesBind`), and renders only a
//!   stub the innermost such binding declares itself (a node starting in
//!   its declaration, its value included), else nothing; or it is the
//!   owner's local when the file destructures the name at its top. Never in a file whose blocks are not sound, which the readers
//!   misread.
//!
//! The readers read the referencing file's [`JsScopeFile`] (B-TS7's
//! blanked code: comments and literal contents are spaces) and its nodes
//! alone: an edit of the file re-extracts and re-resolves its references,
//! and the jsx-render pass redraws the renders from them.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use codegraph_core::types::{Node, NodeKind};

use crate::js_call_scope::{JsScopeFile, Site, is_js_word_byte, reference_offset, scope_file};
use crate::source_facts::SourceFacts;
use crate::types::{RefView, ResolutionContext};

#[cfg(test)]
thread_local! {
    /// The steps the readers have taken on this thread ([`step!`]).
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts `$n` steps, in a test build only.
macro_rules! step {
    ($n:expr) => {
        #[cfg(test)]
        STEPS.with(|steps| steps.set(steps.get().saturating_add($n)));
    };
}

/// How far a bracket walk reads (upstream `PATTERN_REACH`): no pattern or
/// parameter list runs longer.
const PATTERN_REACH: usize = 10_000;

/// How many patterns deep [`Brackets`]' readers follow a nested pattern
/// (upstream's `depth > 8`).
const MAX_PATTERN_DEPTH: usize = 8;

/// The kinds a JSX parent and the functions around it are (upstream
/// `PARENT_KINDS`).
fn is_function_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Function | NodeKind::Method | NodeKind::Component
    )
}

/// What [`binder`] reads of one file, kept for the resolution run.
#[derive(Debug, Default)]
pub(crate) struct TagScopes {
    patterns: OnceLock<PatternIndex>,
    functions: OnceLock<FunctionNesting>,
    /// Each binding in force's [`JsScopeFile::declaration_span`], by the
    /// offset its site is written at, read once.
    spans: Mutex<HashMap<usize, (usize, usize)>>,
}

impl TagScopes {
    fn patterns(&self, file: &JsScopeFile) -> &PatternIndex {
        self.patterns.get_or_init(|| PatternIndex::read(file))
    }

    fn functions(&self, file_path: &str, context: &dyn ResolutionContext) -> &FunctionNesting {
        self.functions
            .get_or_init(|| FunctionNesting::read(&context.get_nodes_in_file_shared(file_path)))
    }

    fn span(&self, file: &JsScopeFile, site: &Site, name: &str) -> (usize, usize) {
        *self
            .spans
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(site.at)
            .or_insert_with(|| file.declaration_span(site, name))
    }
}

/// Where a JSX tag's name is bound ([`binder`]): the node whose local it
/// is, and for a tag the file or a top-level value owns through a block's
/// binding, the bytes that binding's declaration spans, where the stub it
/// renders starts (`None`: anywhere in the node's own lines).
#[derive(Debug, Clone)]
pub(crate) struct Binder {
    pub(crate) node: Arc<Node>,
    pub(crate) declares_at: Option<(usize, usize)>,
}

/// Where a JSX tag's name is bound, or `None` when no binding around the
/// tag holds the name (then the tag links by its name as before). See the
/// module documentation.
pub(crate) fn binder(
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Binder> {
    if !crate::name_matcher::is_simple_js_identifier(name) {
        return None;
    }
    let parent = context.get_node_by_id_shared(&reference.from_node_id)?;
    let facts = context.source_facts(&reference.file_path)?;
    if matches!(
        parent.kind,
        NodeKind::File | NodeKind::Constant | NodeKind::Variable
    ) {
        return owner_binder(name, reference, parent, context, &facts);
    }
    function_binder(name, reference, parent, context, &facts).map(|node| Binder {
        node,
        declares_at: None,
    })
}

/// [`binder`] for a tag a function, method or component's reference makes.
fn function_binder(
    name: &str,
    reference: &RefView,
    parent: Arc<Node>,
    context: &dyn ResolutionContext,
    facts: &SourceFacts,
) -> Option<Arc<Node>> {
    if !is_function_kind(parent.kind)
        || parent.file_path != reference.file_path
        || parent.start_line > reference.line
        || parent.end_line < reference.line
    {
        return None;
    }
    // The parent's own `const` / parameter (upstream #2442), read as before.
    if code_binds(name, &parent, reference.line, facts) {
        return Some(parent);
    }
    // A file the scope readers do not read (too large, minified) has no
    // destructuring read here; its plain bindings are.
    let file = scope_file(&reference.file_path, context);
    let scopes = facts.jsx_tag_scopes();
    let elements: &[usize] = file
        .as_deref()
        .map_or(&[], |file| scopes.patterns(file).elements(name));
    let line_end = line_end(reference.line, facts)?;
    let destructures = |function: &Node| {
        !elements.is_empty()
            && node_line_start(function, facts)
                .is_some_and(|start| any_in(elements, start, line_end))
    };
    if destructures(&parent) {
        return Some(parent);
    }
    let around = scopes
        .functions(&reference.file_path, context)
        .around(&parent);
    if let Some(binder) = around.iter().find(|function| {
        code_binds(name, function, reference.line, facts) || destructures(function)
    }) {
        return Some(Arc::clone(binder));
    }
    // A name the file destructures at its top is every function's local
    // (upstream #2677): refine's `const { Title, Text } = Typography`. A
    // function that declares it inside itself renders its own: the
    // outermost one around the parent decides.
    if file
        .as_deref()
        .is_some_and(|file| scopes.patterns(file).destructures_at_top(name))
    {
        return Some(around.last().cloned().unwrap_or(parent));
    }
    None
}

/// [`binder`] for a tag outside every function, whose reference the file or
/// a top-level value makes (upstream #2611): `owner` when a binding of the
/// name that shadows ([`crate::js_call_scope::Site::shadows`]) is written
/// before the tag and holds at it, in a block below the file's top (a test
/// callback's `const Card = vi.fn()`, a callback's parameter), or when the
/// file destructures the name at its top. A binding at the file's top is
/// the file's own value, which the tag's resolution already reads. In a
/// file whose blocks are not sound ([`JsScopeFile::blocks_are_sound`]: a
/// brace hidden where JSX text reads as a literal, as in `{on &&
/// <b>x</b>}</div>`, whose closing tag's `/` reads as a regular
/// expression's start, or braces that do not balance) the blocks are
/// misread from there on, and no site is trusted: the tag keeps what it
/// resolves to. KEEP-RUST: colby reads every line the owner owns for a
/// `const`, `let` or `var` of the name, wherever it holds.
fn owner_binder(
    name: &str,
    reference: &RefView,
    owner: Arc<Node>,
    context: &dyn ResolutionContext,
    facts: &SourceFacts,
) -> Option<Binder> {
    if owner.file_path != reference.file_path {
        return None;
    }
    let file = scope_file(&reference.file_path, context)?;
    if !file.blocks_are_sound() {
        return None;
    }
    let at = reference_offset(reference, facts)?;
    let whole = file.code().len();
    // The binding in force: the innermost of those holding at the tag. A
    // stub of the name is a node it declares itself, not another test's, a
    // nested function's or an object's property in the block it holds
    // through.
    let site = file
        .sites(name)
        .iter()
        .filter(|site| {
            site.shadows()
                && site.at < at
                && site.holds(at)
                && !(site.from == 0 && site.to == whole)
        })
        .max_by_key(|site| (site.from, site.at))
        .copied();
    if let Some(site) = site {
        return Some(Binder {
            node: owner,
            declares_at: Some(facts.jsx_tag_scopes().span(&file, &site, name)),
        });
    }
    facts
        .jsx_tag_scopes()
        .patterns(&file)
        .destructures_at_top(name)
        .then_some(Binder {
            node: owner,
            declares_at: None,
        })
}

/// Whether `function`'s code from its first line through `line` declares
/// `name` with a `const` / `let` / `var` or names it in a parameter list
/// (upstream `jsCodeBindsName`), once per function start, line and name,
/// the memo [`crate::name_matcher::js_function_local_scope`] keeps.
fn code_binds(name: &str, function: &Node, line: i64, facts: &SourceFacts) -> bool {
    let key = format!("{}\0{line}\0{name}", function.start_line);
    facts.node_decision("js_code_binds", &key, |facts| {
        crate::name_matcher::js_code_binds_name(name, function, line, facts)
    })
}

/// The byte offset of the end of 1-based `line` (its `\n`, or the file's
/// end).
fn line_end(line: i64, facts: &SourceFacts) -> Option<usize> {
    let index = usize::try_from(line).ok()?;
    Some(
        facts
            .lines()
            .raw_line_start(index)
            .map_or(facts.source().len(), |next| next.saturating_sub(1)),
    )
}

/// The byte offset where `node`'s first line starts.
fn node_line_start(node: &Node, facts: &SourceFacts) -> Option<usize> {
    let index = usize::try_from(node.start_line).ok()?.checked_sub(1)?;
    facts.lines().raw_line_start(index)
}

/// The byte offset where `node` starts (its column is in bytes).
pub(crate) fn node_offset(node: &Node, facts: &SourceFacts) -> Option<usize> {
    Some(node_line_start(node, facts)? + usize::try_from(node.start_column).ok()?)
}

/// Whether one of the sorted `offsets` lies in `from..to`, found by
/// halving.
fn any_in(offsets: &[usize], from: usize, to: usize) -> bool {
    let first = offsets.partition_point(|&at| {
        step!(1);
        at < from
    });
    offsets.get(first).is_some_and(|&at| at < to)
}

// ----- the functions of a file and the ones around each ---------------------

/// The functions, methods and components of a file, each with the nearest
/// one whose span holds it (by line and column): read once per file, in
/// time `O(n log n)` for its `n` functions.
#[derive(Debug, Default)]
struct FunctionNesting {
    functions: Vec<Arc<Node>>,
    parent: Vec<Option<usize>>,
    by_id: HashMap<String, usize>,
}

impl FunctionNesting {
    fn read(nodes: &[Arc<Node>]) -> Self {
        let mut functions: Vec<Arc<Node>> = nodes
            .iter()
            .filter(|node| is_function_kind(node.kind))
            .cloned()
            .collect();
        let start = |node: &Node| (node.start_line, node.start_column);
        let end = |node: &Node| (node.end_line, node.end_column);
        functions.sort_by(|a, b| {
            start(a)
                .cmp(&start(b))
                .then(end(b).cmp(&end(a)))
                .then_with(|| a.id.cmp(&b.id))
        });
        let mut parent = Vec::with_capacity(functions.len());
        let mut open: Vec<usize> = Vec::new();
        for (index, node) in functions.iter().enumerate() {
            while open
                .last()
                .is_some_and(|&last| end(&functions[last]) < end(node))
            {
                step!(1);
                open.pop();
            }
            parent.push(open.last().copied());
            open.push(index);
        }
        let by_id = functions
            .iter()
            .enumerate()
            .map(|(index, node)| (node.id.clone(), index))
            .collect();
        Self {
            functions,
            parent,
            by_id,
        }
    }

    /// The functions whose span holds `node`'s, innermost first, none of
    /// them spanning exactly what `node` spans (upstream `functionsAround`).
    fn around(&self, node: &Node) -> Vec<Arc<Node>> {
        let Some(&index) = self.by_id.get(&node.id) else {
            return Vec::new();
        };
        let span = |node: &Node| {
            (
                node.start_line,
                node.start_column,
                node.end_line,
                node.end_column,
            )
        };
        let mut around = Vec::new();
        let mut at = self.parent[index];
        while let Some(index) = at {
            step!(1);
            let function = &self.functions[index];
            if span(function) != span(node) {
                around.push(Arc::clone(function));
            }
            at = self.parent[index];
        }
        around
    }
}

// ----- destructuring patterns -------------------------------------------

/// Every `(…)`, `[…]` and `{…}` of a file's code, in the order they open:
/// a closing bracket of any kind closes the last one still open (upstream's
/// walks count them the same way), and one with none open closes nothing.
/// The stack of open brackets the read keeps is recorded at every closing
/// bracket, so the bracket open at an offset is found by halving, however
/// deep a closed nest before it.
#[derive(Debug, Default)]
struct Brackets {
    open: Vec<usize>,
    /// Where each closes; `usize::MAX` for one that never does.
    close: Vec<usize>,
    /// Each closing bracket's offset, in order, with the bracket still open
    /// right after it (the stack's top once it closed), `usize::MAX` for
    /// none.
    closers: Vec<(usize, usize)>,
}

const NONE: usize = usize::MAX;

impl Brackets {
    fn read(code: &[u8]) -> Self {
        let mut brackets = Self::default();
        let mut stack: Vec<usize> = Vec::new();
        for (at, &byte) in code.iter().enumerate() {
            step!(1);
            match byte {
                b'(' | b'[' | b'{' => {
                    brackets.open.push(at);
                    brackets.close.push(NONE);
                    stack.push(brackets.open.len() - 1);
                }
                b')' | b']' | b'}' => {
                    if let Some(index) = stack.pop() {
                        brackets.close[index] = at;
                    }
                    let left = stack.last().copied().unwrap_or(NONE);
                    brackets.closers.push((at, left));
                }
                _ => {}
            }
        }
        brackets
    }

    /// The bracket around `from` that is still open there, `from` itself
    /// included, when it opens within [`PATTERN_REACH`] bytes of `from`
    /// (upstream `enclosingOpener`): the last bracket at or before `from`
    /// when it opens, else the one its closing leaves open.
    fn enclosing(&self, from: usize) -> Option<usize> {
        let opened = self.open.partition_point(|&at| {
            step!(1);
            at <= from
        });
        let closed = self.closers.partition_point(|&(at, _)| {
            step!(1);
            at <= from
        });
        let last_open = opened.checked_sub(1);
        let index = match closed.checked_sub(1).map(|index| self.closers[index]) {
            Some((at, left)) if last_open.is_none_or(|open| self.open[open] < at) => left,
            _ => last_open?,
        };
        let at = *self.open.get(index)?;
        (from - at <= PATTERN_REACH).then_some(at)
    }

    /// Where the bracket opened at `open` closes, within [`PATTERN_REACH`]
    /// bytes of it (upstream `matchingCloser`).
    fn closer(&self, open: usize) -> Option<usize> {
        let index = self.open.binary_search(&open).ok()?;
        let close = self.close[index];
        (close != NONE && close - open <= PATTERN_REACH).then_some(close)
    }
}

/// One file's destructuring binding elements, by name (module docs).
#[derive(Debug, Default)]
pub(crate) struct PatternIndex {
    elements: HashMap<String, Vec<usize>>,
    /// The names an element of a pattern the file declares at its top
    /// binds: a `const`, `let` or `var` outside every brace, in a file
    /// whose blocks are sound (upstream `topLevelPatterns`).
    top: HashSet<String>,
}

impl PatternIndex {
    fn read(file: &JsScopeFile) -> Self {
        let code = file.code();
        let reader = PatternReader {
            code: code.as_bytes(),
            brackets: Brackets::read(code.as_bytes()),
            imports: HashMap::new().into(),
        };
        let bytes = code.as_bytes();
        let mut elements: HashMap<String, Vec<usize>> = HashMap::new();
        let mut top = HashSet::new();
        // The top-level declarations' patterns read so far, in order: they
        // never nest, since a declaration inside one is inside a brace.
        let mut top_patterns: Vec<(usize, usize)> = Vec::new();
        let balanced = file.blocks_are_sound();
        let mut at = 0;
        while at < bytes.len() {
            step!(1);
            let byte = bytes[at];
            if !is_identifier_byte(byte) {
                at += 1;
                continue;
            }
            let start = at;
            while at < bytes.len() && is_identifier_byte(bytes[at]) {
                step!(1);
                at += 1;
            }
            let word = &bytes[start..at];
            if balanced
                && matches!(word, b"const" | b"let" | b"var")
                && file.is_outside_every_block(start)
            {
                let open = reader.skip_space_forward(at);
                if matches!(reader.byte(open), Some(b'{' | b'['))
                    && let Some(close) = reader.brackets.closer(open)
                {
                    top_patterns.push((open, close));
                }
                continue;
            }
            if word[0].is_ascii_uppercase() && reader.binds_element(start, word.len()) {
                let name = &code[start..at];
                if top_patterns
                    .last()
                    .is_some_and(|&(open, close)| open < start && start < close)
                {
                    top.insert(name.to_string());
                }
                elements.entry(name.to_string()).or_default().push(start);
            }
        }
        Self { elements, top }
    }

    /// Whether the file destructures `name` at its top.
    fn destructures_at_top(&self, name: &str) -> bool {
        self.top.contains(name)
    }

    /// The offsets of `name`'s binding elements, in order.
    fn elements(&self, name: &str) -> &[usize] {
        self.elements.get(name).map_or(&[], Vec::as_slice)
    }
}

/// A byte of an identifier as the readers take it: an ASCII word
/// character, `$`, or a byte of a non-ASCII character.
fn is_identifier_byte(byte: u8) -> bool {
    is_js_word_byte(byte) || byte >= 0x80
}

/// The readers over one file's code and brackets.
struct PatternReader<'c> {
    code: &'c [u8],
    brackets: Brackets,
    /// Whether the declaration pattern closed at an offset is of a
    /// `require(…)` or `import(…)`, read once per pattern.
    imports: std::cell::RefCell<HashMap<usize, bool>>,
}

impl PatternReader<'_> {
    fn byte(&self, at: usize) -> Option<u8> {
        self.code.get(at).copied()
    }

    /// The first offset at or after `at` that is no whitespace.
    fn skip_space_forward(&self, mut at: usize) -> usize {
        while self.byte(at).is_some_and(|byte| byte.is_ascii_whitespace()) {
            step!(1);
            at += 1;
        }
        at
    }

    /// The last offset at or before `at` that is no whitespace.
    fn skip_space_back(&self, at: usize) -> Option<usize> {
        let mut at = at;
        loop {
            step!(1);
            if !self.byte(at)?.is_ascii_whitespace() {
                return Some(at);
            }
            at = at.checked_sub(1)?;
        }
    }

    /// Whether the identifier at `at`, `length` bytes long, is an element
    /// of a pattern that binds it (`{ Name }`, `{ ...Name }`, `{ key: Name
    /// }`, `[Name]`) followed by the next element, the pattern's end or a
    /// default (upstream `bindingElementAt`).
    fn binds_element(&self, at: usize, length: usize) -> bool {
        let next = self.skip_space_forward(at + length);
        match self.byte(next) {
            Some(b',' | b'}' | b']') => {}
            Some(b'=') if !matches!(self.byte(next + 1), Some(b'=' | b'>')) => {}
            _ => return false,
        }
        let Some(mut prev) = at.checked_sub(1).and_then(|at| self.skip_space_back(at)) else {
            return false;
        };
        // A rest element; any other `.` reads a member.
        if self.byte(prev) == Some(b'.') {
            if prev < 2 || self.code[prev - 2..prev] != *b".." {
                return false;
            }
            let Some(before) = prev.checked_sub(3).and_then(|at| self.skip_space_back(at)) else {
                return false;
            };
            prev = before;
        }
        let opener = match self.byte(prev) {
            Some(b',') => match prev
                .checked_sub(1)
                .and_then(|at| self.brackets.enclosing(at))
            {
                Some(opener) => opener,
                None => return false,
            },
            Some(b':') => {
                // A rename's target: its key opens an element of an object
                // pattern.
                if !self.key_opens_element(prev) {
                    return false;
                }
                match prev
                    .checked_sub(1)
                    .and_then(|at| self.brackets.enclosing(at))
                {
                    Some(opener) if self.byte(opener) == Some(b'{') => opener,
                    _ => return false,
                }
            }
            _ => prev,
        };
        matches!(self.byte(opener), Some(b'{' | b'[')) && self.binds_pattern(opener, 0)
    }

    /// Whether the `{` or `[` at `opener` opens a pattern that binds its
    /// names: a declaration's, unless it declares an import, or a
    /// parameter's, itself or through the patterns it nests in (upstream
    /// `bindsPattern`).
    fn binds_pattern(&self, opener: usize, depth: usize) -> bool {
        if depth > MAX_PATTERN_DEPTH {
            return false;
        }
        let Some(p) = opener
            .checked_sub(1)
            .and_then(|at| self.skip_space_back(at))
        else {
            return false;
        };
        match self.byte(p) {
            Some(b'(') => self.opens_parameters(p),
            Some(b'[') => self.binds_pattern(p, depth + 1),
            Some(b',') => match p.checked_sub(1).and_then(|at| self.brackets.enclosing(at)) {
                Some(q) if self.byte(q) == Some(b'(') => self.opens_parameters(q),
                Some(q) => self.byte(q) == Some(b'[') && self.binds_pattern(q, depth + 1),
                None => false,
            },
            Some(b':') => {
                // `{ key: { … } }` nests a pattern; `props: {` and `}: {`
                // annotate a type.
                self.key_opens_element(p)
                    && p.checked_sub(1)
                        .and_then(|at| self.brackets.enclosing(at))
                        .is_some_and(|q| {
                            self.byte(q) == Some(b'{') && self.binds_pattern(q, depth + 1)
                        })
            }
            Some(byte) if is_js_word_byte(byte) => {
                matches!(self.word_ending_at(p), b"const" | b"let" | b"var")
                    && self
                        .brackets
                        .closer(opener)
                        .is_some_and(|close| !self.declares_import(close))
            }
            _ => false,
        }
    }

    /// Whether the `(` at `paren` opens a parameter list: an arrow or a
    /// body follows it, after a return type on its line, and no
    /// control-flow keyword precedes it (upstream `opensParameters`).
    fn opens_parameters(&self, paren: usize) -> bool {
        if let Some(p) = paren.checked_sub(1).and_then(|at| self.skip_space_back(at))
            && self.byte(p).is_some_and(is_js_word_byte)
            && matches!(
                self.word_ending_at(p),
                b"if" | b"while" | b"for" | b"switch" | b"with"
            )
        {
            return false;
        }
        let Some(close) = self.brackets.closer(paren) else {
            return false;
        };
        // `\s*(?::[^=;{}()\n]*)?(?:=>|\{)`
        let mut at = self.skip_space_forward(close + 1);
        if self.byte(at) == Some(b':') {
            at += 1;
            while self
                .byte(at)
                .is_some_and(|byte| !b"=;{}()\n".contains(&byte))
            {
                step!(1);
                at += 1;
            }
        }
        self.code.get(at..at + 2) == Some(b"=>") || self.byte(at) == Some(b'{')
    }

    /// Whether a property key ends at the `:` at `colon` and opens its
    /// element: `{ key:`, `, 'key':`, `, [key]:` (upstream
    /// `keyOpensElement`).
    fn key_opens_element(&self, colon: usize) -> bool {
        let Some(k) = colon.checked_sub(1).and_then(|at| self.skip_space_back(at)) else {
            return false;
        };
        let before_key = match self.byte(k) {
            Some(b']') => k
                .checked_sub(1)
                .and_then(|at| self.brackets.enclosing(at))
                .and_then(|open| open.checked_sub(1)),
            Some(quote @ (b'"' | b'\'')) => {
                let floor = k.saturating_sub(PATTERN_REACH);
                (floor..k)
                    .rev()
                    .find(|&at| self.code[at] == quote)
                    .and_then(|open| open.checked_sub(1))
            }
            Some(byte) if is_js_word_byte(byte) => {
                let mut at = k;
                while at > 0 && is_js_word_byte(self.code[at - 1]) {
                    step!(1);
                    at -= 1;
                }
                at.checked_sub(1)
            }
            _ => return false,
        };
        before_key
            .and_then(|at| self.skip_space_back(at))
            .is_some_and(|at| matches!(self.byte(at), Some(b'{' | b',')))
    }

    /// Whether the declaration's pattern that closes at `close` is followed
    /// by its type and a `require(…)` or `import(…)` value (upstream
    /// `IMPORTED_VALUE`, `\s*(?::[^=;]*)?=\s*(?:await\s+)?(?:require|import)\s*\(`),
    /// once per pattern.
    fn declares_import(&self, close: usize) -> bool {
        if let Some(&known) = self.imports.borrow().get(&close) {
            return known;
        }
        let declares = self.reads_import_value(close + 1);
        self.imports.borrow_mut().insert(close, declares);
        declares
    }

    fn reads_import_value(&self, from: usize) -> bool {
        let mut at = self.skip_space_forward(from);
        if self.byte(at) == Some(b':') {
            let stop = (at + PATTERN_REACH).min(self.code.len());
            at += 1;
            while at < stop && !matches!(self.code[at], b'=' | b';') {
                step!(1);
                at += 1;
            }
        }
        if self.byte(at) != Some(b'=') {
            return false;
        }
        at = self.skip_space_forward(at + 1);
        if self.code.get(at..at + 5) == Some(b"await")
            && self
                .byte(at + 5)
                .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            at = self.skip_space_forward(at + 5);
        }
        [b"require".as_slice(), b"import".as_slice()]
            .into_iter()
            .any(|callee| {
                self.code.get(at..at + callee.len()) == Some(callee)
                    && self.byte(self.skip_space_forward(at + callee.len())) == Some(b'(')
            })
    }

    /// The identifier that ends at `end` (inclusive).
    fn word_ending_at(&self, end: usize) -> &[u8] {
        let mut start = end;
        while start > 0 && is_js_word_byte(self.code[start - 1]) {
            step!(1);
            start -= 1;
        }
        &self.code[start..=end]
    }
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

    /// The names `source` binds by destructuring, each with how often.
    fn bound(source: &str) -> Vec<(String, usize)> {
        let file = JsScopeFile::read("src/a.tsx", source).expect("a scope file");
        let index = PatternIndex::read(&file);
        let mut out: Vec<(String, usize)> = index
            .elements
            .iter()
            .map(|(name, at)| (name.clone(), at.len()))
            .collect();
        out.sort();
        out
    }

    fn names(source: &str) -> Vec<String> {
        bound(source).into_iter().map(|(name, _)| name).collect()
    }

    /// Upstream `destructures`: a declaration's or a parameter's pattern
    /// binds its elements, nested ones, a rename's target, a rest element
    /// and an array pattern's.
    #[test]
    fn a_pattern_binds_its_elements() {
        for (source, want) in [
            ("const { A, B } = lib;", vec!["A", "B"]),
            ("let { a: A } = lib;", vec!["A"]),
            ("var { A = Fallback } = lib;", vec!["A"]),
            ("const [A, , B] = useState();", vec!["A", "B"]),
            ("const { ...Rest } = lib;", vec!["Rest"]),
            ("const { a: { B }, c: [C] } = lib;", vec!["B", "C"]),
            ("function f({ A, b }) { return 1; }", vec!["A"]),
            ("const f = ({ A }) => A;", vec!["A"]),
            ("const f = ({ A }: Props): JSX.Element => A;", vec!["A"]),
            ("function f(x, { slots: { Panel } }) {}", vec!["Panel"]),
            (
                "items.map(({ icon: Glyph, label }) => Glyph);",
                vec!["Glyph"],
            ),
            (
                "class K { render({ Header }) { return 1; } }",
                vec!["Header"],
            ),
            ("const { 'a-b': A, [key]: B } = lib;", vec!["A", "B"]),
        ] {
            assert_eq!(names(source), want, "{source}");
        }
    }

    /// Upstream's exclusions: a rename's key, a default value, a type
    /// literal, an object or array argument, an object literal, a control
    /// head, a `require()` or `import()` declaration bind nothing.
    #[test]
    fn a_key_a_default_a_type_an_argument_or_an_import_binds_nothing() {
        for source in [
            "const { A: b } = lib;",
            "const { a = Fallback } = lib;",
            "function f(props: { badge: Badge }) {}",
            "function f({ label }: { label: string, badge: Badge }) {}",
            "render({ Footer }) ?? x;",
            "use([A, B]);",
            "const x = { A, B };",
            "return { A, B };",
            "if ([a, B].includes(x)) { y(); }",
            "const { Legacy } = require('./legacy');",
            "const { Chart } = await import('./chart');",
            "const { Chart }: Mod = await import('./chart');",
            // A member is no element, wherever a pattern's bracket sits.
            "const [ab.Item] = x;",
        ] {
            assert_eq!(names(source), Vec::<String>::new(), "{source}");
        }
        // A comment or a string is no code.
        assert_eq!(
            names("// const { A } = lib;\nconst s = '{ B }';"),
            Vec::<String>::new()
        );
    }

    fn top(source: &str) -> Vec<String> {
        let file = JsScopeFile::read("src/a.tsx", source).expect("a scope file");
        let mut out: Vec<String> = PatternIndex::read(&file).top.into_iter().collect();
        out.sort();
        out
    }

    /// Upstream `topLevelPatterns`: a declaration's pattern outside every
    /// brace binds for the file; one in a function, a top-level callback's
    /// parameter and a `require()` do not, nor does anything in a file
    /// whose braces do not balance.
    #[test]
    fn a_pattern_outside_every_brace_binds_at_the_top() {
        assert_eq!(
            top(
                "import { Typography } from 'antd';\nconst { Title, Text } = Typography;\nlet [Head] = parts;\nfunction f() {\n  const { Inner } = x;\n}\n[1].forEach(({ Badge }) => Badge);\nconst { Legacy } = require('./legacy');\n"
            ),
            ["Head", "Text", "Title"]
        );
        assert_eq!(top("const { A } = x;\n}\n"), Vec::<String>::new());
        assert_eq!(top("const{A}=x;"), ["A"]);
    }

    /// The readers take steps linear in the file: every byte once for the
    /// brackets and the names, and a candidate element in steps logarithmic
    /// in the brackets, however long the list it sits in (a long object of
    /// capitalized values, a long pattern, many patterns) and however deep
    /// a closed nest before it.
    #[test]
    fn the_pattern_reader_is_linear_in_the_file() {
        const N: usize = 5_000;
        let mut object = String::from("const table = {");
        let mut pattern = String::from("const {");
        let mut many = String::new();
        // A deep nest of brackets, closed, then many elements in the list
        // around it: each element's opener is found past the closed nest.
        let mut nested = format!("use([{}{}", "[".repeat(N), "]".repeat(N));
        // A pattern is read within [`PATTERN_REACH`] bytes of its opener.
        const IN_REACH: usize = 1_000;
        for i in 0..N {
            object.push_str(&format!(" k{i}: V{i},"));
            if i < IN_REACH {
                pattern.push_str(&format!(" P{i},"));
            }
            many.push_str(&format!(
                "function f{i}({{ A{i}, b }}) {{ return [A{i}, B{i}]; }}\n"
            ));
            nested.push_str(&format!(", A{i}"));
        }
        object.push_str(" };\n");
        pattern.push_str(" } = lib;\n");
        nested.push_str("]);\n");
        for (label, source) in [
            ("object", object),
            ("pattern", pattern),
            ("many", many),
            ("nested", nested),
        ] {
            reset();
            let file = JsScopeFile::read("src/a.tsx", &source).expect("a scope file");
            reset();
            let index = PatternIndex::read(&file);
            let taken = steps();
            assert!(
                taken <= 40 * source.len(),
                "{label}: {taken} steps for {} bytes",
                source.len()
            );
            let bound: usize = index.elements.values().map(Vec::len).sum();
            let want = match label {
                "object" | "nested" => 0,
                "pattern" => IN_REACH,
                _ => N,
            };
            assert_eq!(bound, want, "{label}");
        }
    }

    fn function(name: &str, lines: (i64, i64), columns: (i64, i64)) -> Arc<Node> {
        Arc::new(Node {
            id: format!("function:{name}"),
            kind: NodeKind::Function,
            name: name.to_string(),
            qualified_name: name.to_string(),
            file_path: "src/a.tsx".to_string(),
            language: codegraph_core::types::Language::Tsx,
            start_line: lines.0,
            end_line: lines.1,
            start_column: columns.0,
            end_column: columns.1,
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
        })
    }

    /// The functions around one are found by span, innermost first,
    /// whatever order the file's nodes come in; a sibling sharing a line
    /// holds nothing, and neither does a node of the same span.
    #[test]
    fn the_functions_around_are_read_by_span_in_any_node_order() {
        let outer = function("Outer", (1, 20), (0, 1));
        let middle = function("Middle", (2, 10), (2, 3));
        let inner = function("Inner", (3, 5), (4, 5));
        let twin = function("Twin", (3, 5), (4, 5));
        let sibling = function("Sibling", (10, 12), (5, 3));
        let nodes = vec![
            Arc::clone(&outer),
            Arc::clone(&middle),
            Arc::clone(&inner),
            Arc::clone(&twin),
            Arc::clone(&sibling),
        ];
        let mut reversed = nodes.clone();
        reversed.reverse();
        for order in [nodes, reversed] {
            let nesting = FunctionNesting::read(&order);
            let names = |node: &Node| -> Vec<String> {
                nesting
                    .around(node)
                    .iter()
                    .map(|n| n.name.clone())
                    .collect()
            };
            assert_eq!(names(&inner), ["Middle", "Outer"]);
            assert_eq!(names(&twin), ["Middle", "Outer"]);
            assert_eq!(names(&sibling), ["Outer"]);
            assert_eq!(names(&outer), Vec::<String>::new());
        }
    }

    /// Building the nesting and walking it are linear in the functions.
    #[test]
    fn the_nesting_is_read_in_steps_linear_in_the_functions() {
        const N: i64 = 10_000;
        let nodes: Vec<Arc<Node>> = (0..N)
            .map(|i| function(&format!("f{i}"), (i + 1, i + 1), (0, 10)))
            .collect();
        reset();
        let nesting = FunctionNesting::read(&nodes);
        for node in &nodes {
            assert!(nesting.around(node).is_empty());
        }
        let taken = steps();
        assert!(taken <= 3 * N as usize, "{taken}");
    }
}
