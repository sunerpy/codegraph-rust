//! Binding lookup for Python imports and bare calls. Class and function
//! intervals come from the same index as global receiver calls. A guard at
//! module scope (`try`, `if`) introduces no local scope.

pub(crate) mod attributes;

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::{Arc, OnceLock};

use codegraph_core::types::{EdgeKind, Language, NodeKind};
use regex::Regex;

use super::{CallGlobals, Lines, assignment, file_scan, parameter_names, statement_at};
use crate::import_resolver::extract_import_mappings;
use crate::source_facts::SourceFacts;
use crate::types::{ImportMapping, RefView, ResolutionContext};

#[derive(Default, Debug)]
struct Scope {
    imports: HashMap<String, Arc<Vec<ImportMapping>>>,
    globals: HashSet<String>,
    /// Class imports execute with the suite, so an earlier read must
    /// fall through to its enclosing scope.
    import_lines: HashMap<String, Vec<i64>>,
    /// First statement to assign each name. Python treats an assigned
    /// name as local throughout a function. A function passed as a value,
    /// though, can be the RHS of its own rebinding.
    assigned: HashMap<String, i64>,
    defined: HashMap<String, i64>,
    ordered: bool,
    attributes: attributes::Attributes,
}

impl Scope {
    fn add(&mut self, mapping: ImportMapping, line: i64) {
        if self.ordered {
            self.import_lines
                .entry(mapping.local_name.clone())
                .or_default()
                .push(line);
        }
        let bindings = self.imports.entry(mapping.local_name.clone()).or_default();
        Arc::make_mut(bindings).push(mapping);
    }

    fn imports_at(&self, name: &str, line: i64) -> Option<Arc<Vec<ImportMapping>>> {
        let all = self.imports.get(name)?;
        if let Some(positions) = self.import_lines.get(name) {
            let count = positions.partition_point(|&at| at < line);
            if count == 0 {
                return None;
            }
            if count < all.len() {
                return Some(Arc::new(all[..count].to_vec()));
            }
        }
        Some(Arc::clone(all))
    }

    fn wrote_before(&self, name: &str, line: i64) -> bool {
        self.assigned.get(name).is_some_and(|&at| at < line)
            || self.defined.get(name).is_some_and(|&at| at < line)
    }

    fn owns(&self, name: &str, line: i64) -> bool {
        // A class looks up a name in its own namespace only after the
        // statement creating that binding has finished executing.
        if self.ordered {
            self.wrote_before(name, line)
        } else {
            self.assigned.contains_key(name) || self.defined.contains_key(name)
        }
    }
}

/// A separate scope for each class or function and one for the module.
#[derive(Debug)]
pub(crate) struct Scopes {
    table: Arc<CallGlobals>,
    module: Scope,
    scopes: Vec<Scope>,
    /// A lambda parameter or comprehension target binds inside its own
    /// expression, not elsewhere in the statement. Ranges are source bytes.
    expressions: HashMap<String, Vec<Range<usize>>>,
}

impl CallGlobals {
    fn statement_owner(&self, first: &str, line: i64) -> Option<usize> {
        // An import beginning at column zero is a module statement,
        // even if an incomplete declaration range overlaps it. An
        // inline suite starts with def and still belongs to its def.

        if keyword(first, "from").is_some() || keyword(first, "import").is_some() {
            None
        } else {
            self.owner(line)
        }
    }
}

fn simple_statements(text: &str) -> impl Iterator<Item = &str> {
    text.split(';')
        .map(|statement| {
            let statement = statement.trim();
            // A simple suite can import on its def line. The last
            // colon after the parameters separates that import from
            // the header, even when a parameter has an annotation.
            if keyword(keyword(statement, "async").unwrap_or(statement), "def").is_some()
                && let Some((_, suite)) = statement.rsplit_once(':')
                && (keyword(suite.trim_start(), "from").is_some()
                    || keyword(suite.trim_start(), "import").is_some())
            {
                suite.trim_start()
            } else {
                statement
            }
        })
        .filter(|s| !s.is_empty())
}

impl Scopes {
    fn build(file: &str, facts: &SourceFacts, context: &dyn ResolutionContext) -> Self {
        let table = facts.python_call_globals(|| CallGlobals::build(file, facts, context));
        Self::for_table(table, facts)
    }

    fn for_table(table: Arc<CallGlobals>, facts: &SourceFacts) -> Self {
        let mut result = Self {
            scopes: (0..table.spans.len()).map(|_| Scope::default()).collect(),
            table: Arc::clone(&table),
            module: Scope::default(),
            expressions: HashMap::new(),
        };
        for (i, node) in table.nodes.iter().enumerate() {
            let parent = table.spans[i].parent;
            result
                .at(parent)
                .defined
                .entry(node.name.clone())
                .or_insert(node.end_line);
            result.scopes[i].ordered = node.kind == NodeKind::Class;
            if node.kind != NodeKind::Class {
                for param in parameter_names(node.signature.as_deref().unwrap_or_default()) {
                    result.scopes[i].assigned.insert(param, 0);
                }
            }
        }
        let lines = Lines::of(facts);
        let scan = file_scan(facts);
        let mut writes = Vec::new();
        for i in 0..lines.len() {
            if !scan.statements[i] {
                continue;
            }
            let line = i as i64 + 1;
            let owner = table.statement_owner(lines.get(i), line);
            let text = statement_at(&lines, &scan, i);
            let text = blank_literals(&text);
            if text.contains("lambda") || text.contains("for") {
                let start = lines.index.raw_line_start(i).unwrap_or_default();
                expression_bindings(&text, start, &mut result.expressions);
            }
            let end = line + text.matches('\n').count() as i64;
            for statement in simple_statements(&text) {
                result.read_statement(statement, owner, end);
                table.class_writes(statement, owner, line, &mut writes);
            }
        }
        result.finish_writes(writes);
        result
    }

    fn at(&mut self, owner: Option<usize>) -> &mut Scope {
        match owner {
            Some(id) => &mut self.scopes[id],
            None => &mut self.module,
        }
    }

    fn read_statement(&mut self, statement: &str, owner: Option<usize>, line: i64) {
        if let Some(names) = keyword(statement, "global")
            && let Some(id) = owner
        {
            self.scopes[id]
                .globals
                .extend(names.split(',').map(|n| n.trim().to_string()));
            return;
        }
        if keyword(statement, "import").is_some() || keyword(statement, "from").is_some() {
            for mapping in extract_import_mappings(statement, Language::Python) {
                let slot =
                    owner.filter(|&id| !self.scopes[id].globals.contains(&mapping.local_name));
                self.at(slot).add(mapping, line);
            }
            return;
        }
        statement_bindings(statement, |name| {
            let at = owner.filter(|&id| !self.scopes[id].globals.contains(name));
            self.at(at).assigned.entry(name.to_string()).or_insert(line);
        });
    }

    /// A module initializer is evaluated before its assignment. A
    /// function may run after any of the module's writes.
    fn module_rebound(&self, name: &str, line: i64) -> bool {
        let mut owner = self.table.owner(line);
        while let Some(id) = owner {
            if self.table.spans[id].function {
                return self.module.owns(name, line);
            }
            owner = self.table.spans[id].parent;
        }
        self.module.wrote_before(name, line)
    }

    fn local(&self, name: &str, line: i64) -> Option<&Scope> {
        let inner = self.table.owner(line);
        let mut scope = inner;
        while let Some(id) = scope {
            let here = &self.scopes[id];
            if here.globals.contains(name) {
                break;
            }
            // Methods close over functions, not the class dictionary.
            if (self.table.spans[id].function || inner == scope)
                && (here.owns(name, line) || here.imports_at(name, line).is_some())
            {
                return Some(here);
            }
            scope = self.table.spans[id].parent;
        }
        None
    }

    fn in_expression(&self, name: &str, r: &RefView, facts: &SourceFacts) -> bool {
        let Some(regions) = self.expressions.get(name) else {
            return false;
        };
        let Some(offset) = usize::try_from(r.line.saturating_sub(1))
            .ok()
            .and_then(|i| facts.lines().raw_line_start(i))
            .and_then(|start| start.checked_add(r.column.max(0) as usize))
        else {
            return false;
        };
        regions.iter().any(|range| range.contains(&offset))
    }
}

#[cfg(test)]
pub(crate) fn has_binding_table(facts: &SourceFacts) -> bool {
    file_scan(facts).scopes.get().is_some()
}

fn scopes(file: &str, facts: &SourceFacts, context: &dyn ResolutionContext) -> Arc<Scopes> {
    let scan = file_scan(facts);
    Arc::clone(
        scan.scopes
            .get_or_init(|| Arc::new(Scopes::build(file, facts, context))),
    )
}

/// Walk only physical lines that contain the whole identifier. With a
/// common suffix like TestCase, many class names have it as a substring.
fn mentions<'a>(mut text: &'a str, name: &'a str) -> impl Iterator<Item = &'a str> {
    std::iter::from_fn(move || {
        let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
        loop {
            let i = text.find(name)?;
            let start = text[..i].rfind('\n').map_or(0, |n| n + 1);
            let end = text[i..].find('\n').map_or(text.len(), |n| i + n);
            let line = &text[start..end];
            text = text.get(end + 1..).unwrap_or_default();
            if line.match_indices(name).any(|(at, _)| {
                !line[..at].ends_with(word) && !line[at + name.len()..].starts_with(word)
            }) {
                return Some(line);
            }
        }
    })
}

/// On a plain top-level class header a bare base is read in the module.
/// If the only other use of the identifier is one direct module import,
/// no other scope can compete. Leave complex headers and imports to the
/// full statement scanner.
fn simple_base(
    facts: &SourceFacts,
    reference: &RefView,
    imports: &[ImportMapping],
) -> Option<ImportMapping> {
    fn header(line: &str) -> bool {
        let Some((class, bases)) = line
            .trim_end()
            .strip_prefix("class ")
            .and_then(|l| l.strip_suffix("):"))
            .and_then(|l| l.split_once('('))
        else {
            return false;
        };
        simple_name(class.trim())
            && bases
                .split(',')
                .all(|base| base.trim().split('.').all(simple_name))
    }
    // Each distinct base name may require a pass over the source. Bound
    // these passes by a property of the file, independent of lookup order.
    // With more imports, share the complete binding table from the start.
    const MAX_BASE_IMPORTS: usize = 128;
    let name = &reference.reference_name;
    if reference.reference_kind != EdgeKind::Extends
        || imports.len() > MAX_BASE_IMPORTS
        || !simple_name(name)
        || !usize::try_from(reference.line)
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|i| facts.raw_line(i))
            .is_some_and(header)
    {
        return None;
    }
    let mut candidates = imports.iter().filter(|i| i.local_name == *name);
    let candidate = candidates.next()?;
    if candidates.next().is_some() {
        return None;
    }
    facts
        .node_decision("python_base_import", name, |facts| {
            let mut seen = false;
            for line in mentions(facts.python_comment_free().0, name) {
                if header(line) {
                    continue;
                }
                if seen
                    || !(line.starts_with("from ") || line.starts_with("import "))
                    || line.contains(['(', ')', ';', ':', '\\'])
                {
                    return false;
                }
                let local = extract_import_mappings(line, Language::Python);
                if !local.iter().any(|i| {
                    i.local_name == *name
                        && i.source == candidate.source
                        && i.exported_name == candidate.exported_name
                }) {
                    return false;
                }
                seen = true;
            }
            seen
        })
        .then(|| candidate.clone())
}

pub(crate) fn imports_for(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Arc<Vec<ImportMapping>> {
    let imports = context.get_import_mappings_shared(&reference.file_path, reference.language);
    if reference.language != Language::Python || reference.reference_kind == EdgeKind::Imports {
        return imports;
    }
    let head = reference
        .reference_name
        .split('.')
        .next()
        .unwrap_or_default();
    let Some(facts) = context.source_facts(&reference.file_path) else {
        return imports;
    };
    if !imports.iter().any(|imp| imp.local_name == head)
        && !facts.node_decision("python_inline_import", "", |facts| {
            facts.source().lines().any(|line| {
                line.contains("import")
                    && line.split([':', ';']).skip(1).any(|part| {
                        let part = part.trim_start();
                        part.starts_with("from") || part.starts_with("import")
                    })
            })
        })
    {
        return imports;
    }
    if let Some(base) = simple_base(&facts, reference, &imports) {
        return Arc::new(vec![base]);
    }
    let index = scopes(&reference.file_path, &facts, context);
    if index.in_expression(head, reference, &facts) {
        return Arc::default();
    }
    let here = match index.local(head, reference.line) {
        Some(local) if local.owns(head, reference.line) => return Arc::default(),
        Some(local) => local,
        // A module assignment, including one through a global declaration,
        // or its own class/def can replace a module receiver. A bare
        // from-import under a guard keeps its binding as before.
        None if reference.reference_name.contains('.')
            && index.module_rebound(head, reference.line) =>
        {
            return Arc::default();
        }
        None => &index.module,
    };
    here.imports_at(head, reference.line).unwrap_or_default()
}

/// A bare call cannot pick a module-level symbol if a nearer scope or
/// the surrounding expression owns that name. A nested def is a candidate
/// in its own right and is checked by the lexical reachability gate.
pub(crate) fn bound_around_call(
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    let Some(facts) = context.source_facts(&reference.file_path) else {
        return false;
    };
    let index = scopes(&reference.file_path, &facts, context);
    index.in_expression(name, reference, &facts)
        || index
            .local(name, reference.line)
            .is_some_and(|scope| scope.owns(name, reference.line))
}

/// The value read above or on the first binding statement can still be
/// the function itself (`view = wrap(view)`). Cache its binding line, not
/// the answer for whichever reference happened to ask first.
pub(crate) fn value_is_local(
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    let Some(facts) = context.source_facts(&reference.file_path) else {
        return false;
    };
    let index = scopes(&reference.file_path, &facts, context);
    if index.in_expression(name, reference, &facts) {
        return true;
    }
    if let Some(scope) = index.local(name, reference.line) {
        return scope
            .assigned
            .get(name)
            .is_some_and(|&at| at < reference.line);
    }
    index.module.assigned.contains_key(name) && !index.module.imports.contains_key(name)
}

/// A local import of an optional dependency cannot be proved by the stem
/// of a file in some unrelated package.
pub(crate) fn local_import(
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    context
        .source_facts(&reference.file_path)
        .is_some_and(|facts| {
            scopes(&reference.file_path, &facts, context)
                .local(name, reference.line)
                .is_some_and(|local| local.imports.contains_key(name))
        })
}

/// Re-export walks can see only bindings of the module itself.
pub(crate) fn module_imports(
    file: &str,
    name: &str,
    context: &dyn ResolutionContext,
) -> Arc<Vec<ImportMapping>> {
    if let Some(facts) = context.source_facts(file) {
        return scopes(file, &facts, context)
            .module
            .imports
            .get(name)
            .cloned()
            .unwrap_or_default();
    }
    context.get_import_mappings_shared(file, Language::Python)
}

fn keyword<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    text.strip_prefix(word)
        .filter(|rest| rest.starts_with(char::is_whitespace))
        .map(str::trim_start)
}

fn simple_name(text: &str) -> bool {
    text.as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Blank string contents without moving byte positions. Comments and
/// triple-quoted strings are already absent from the code view.
fn blank_literals(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains(['\'', '"']) {
        return text.into();
    }
    let mut bytes = text.as_bytes().to_vec();
    let mut quote = 0;
    let mut slash = false;
    for b in &mut bytes {
        if quote == 0 {
            if matches!(*b, b'\'' | b'"') {
                quote = *b;
            }
        } else if *b == quote && !slash {
            quote = 0;
        } else {
            slash = *b == b'\\' && !slash;
            if *b != b'\n' {
                *b = b' ';
            }
        }
    }
    String::from_utf8(bytes)
        .expect("only complete string characters were blanked")
        .into()
}

/// Assignment and loop targets, including starred and tuple targets.
/// An attribute or subscript store doesn't bind its receiver.
fn targets(text: &str, mut bind: impl FnMut(&str)) {
    for part in text.split(',') {
        let name = part
            .trim_matches(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']' | '*'));
        if simple_name(name) {
            bind(name);
        }
    }
}

fn statement_bindings(text: &str, mut bind: impl FnMut(&str)) {
    static ALIAS: OnceLock<Regex> = OnceLock::new();
    static WALRUS: OnceLock<Regex> = OnceLock::new();
    static LOOP: OnceLock<Regex> = OnceLock::new();
    static IDENT: OnceLock<Regex> = OnceLock::new();
    let text = keyword(text, "async").unwrap_or(text);
    if keyword(text, "def").is_some() || keyword(text, "class").is_some() {
        return;
    }
    if let Some(targets_text) = keyword(text, "del").or_else(|| keyword(text, "nonlocal")) {
        targets(targets_text, &mut bind);
    }
    if text.contains('=')
        && let Some(a) = assignment(text)
    {
        for target in a.targets {
            targets(target.split(':').next().unwrap_or_default(), &mut bind);
        }
    } else if let Some((head, _)) = text.split_once(':')
        && simple_name(head.trim())
    {
        bind(head.trim());
    }
    if text.starts_with("for")
        && let Some(captures) = LOOP
            .get_or_init(|| Regex::new(r"(?s)^for\s+(.+?)\s+in\b").expect("loop target"))
            .captures(text)
    {
        targets(&captures[1], &mut bind);
    }
    if text
        .match_indices("as")
        .any(|(i, _)| text[i + 2..].starts_with(char::is_whitespace))
    {
        for caps in ALIAS
            .get_or_init(|| Regex::new(r"\bas\s+(\([^)]*\)|[\w.]+)").expect("alias"))
            .captures_iter(text)
        {
            targets(&caps[1], &mut bind);
        }
    }
    if text.contains(":=") {
        for caps in WALRUS
            .get_or_init(|| Regex::new(r"(?:^|[^.\w])(\w+)\s*:=").expect("named expression"))
            .captures_iter(text)
        {
            bind(&caps[1]);
        }
    }
    if let Some(case) = keyword(text, "case")
        .and_then(|c| c.rsplit_once(':'))
        .map(|(p, _)| p)
    {
        let pattern = case.split(" if ").next().unwrap_or_default();
        for name in IDENT
            .get_or_init(|| Regex::new(r"\w+").expect("pattern name"))
            .find_iter(pattern)
        {
            if !pattern[..name.start()].trim_end().ends_with('.')
                && !pattern[name.end()..]
                    .trim_start()
                    .starts_with(['.', '(', '='])
            {
                bind(name.as_str());
            }
        }
    }
}

/// A comprehension variable is visible between its own enclosing brackets.
/// A lambda's body ends at the next comma or closing bracket at its depth.
fn expression_bindings(text: &str, start: usize, out: &mut HashMap<String, Vec<Range<usize>>>) {
    static WORD: OnceLock<Regex> = OnceLock::new();
    static FOR: OnceLock<Regex> = OnceLock::new();
    let mut frames = vec![Frame::default()];
    #[derive(Default)]
    struct Frame {
        begin: usize,
        targets: Vec<String>,
        params: Vec<usize>,
        bodies: Vec<(String, usize)>,
    }
    let mut close = |frame: &mut Frame, end: usize, finished: bool| {
        for (name, at) in frame.bodies.drain(..) {
            out.entry(name).or_default().push(start + at..start + end);
        }
        if finished {
            for name in frame.targets.drain(..) {
                out.entry(name)
                    .or_default()
                    .push(start + frame.begin..start + end);
            }
        }
    };
    let word = WORD.get_or_init(|| {
        Regex::new(r"\blambda\b|\bfor\b|[()\[\]{},:]").expect("expression boundaries")
    });
    let pattern =
        FOR.get_or_init(|| Regex::new(r"^\s+([\w\s,*()\[\]]+?)\s+in\b").expect("comprehension"));
    for part in word.find_iter(text) {
        let at = part.start();
        let in_brackets = frames.len() > 1;
        let frame = frames.last_mut().expect("the outer frame");
        match part.as_str() {
            "(" | "[" | "{" => frames.push(Frame {
                begin: at + 1,
                ..Frame::default()
            }),
            ")" | "]" | "}" if in_brackets => {
                close(frame, at, true);
                frames.pop();
            }
            "for" if in_brackets => {
                if let Some(caps) = pattern.captures(&text[part.end()..]) {
                    targets(&caps[1], |name| frame.targets.push(name.to_string()));
                }
            }
            "lambda" => frame.params.push(part.end()),
            ":" if !frame.params.is_empty() => {
                let from = frame.params.pop().expect("lambda parameters");
                for name in parameter_names(&format!("({})", &text[from..at])) {
                    frame.bodies.push((name, at + 1));
                }
            }
            "," if frame.params.is_empty() => close(frame, at, false),
            _ => {}
        }
    }
    for mut frame in frames {
        close(&mut frame, text.len(), true);
    }
}
