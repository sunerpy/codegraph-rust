//! A call that means a member of the class it is written in (upstream
//! `25776014`, `matchEnclosingScopeMember` and `callReceiverKind` at
//! `461a5d87`): a receiver-less `render()` in Java or Scala, or
//! `this.render()` / `self.render()` / `super.render()` in TypeScript,
//! JavaScript or Python, binds by the language's scoping, not by which
//! same-named method sits nearest. The extractor records all of these under
//! the bare name, so the receiver is read back from the call's line.
//!
//! The walk goes from the caller's qualified-name scopes innermost out: the
//! own class's member first, then what the class inherits through its
//! resolved `extends` and `implements` edges (breadth first, in the order
//! the clauses write them, a class further up before an interface that only
//! declares the member), then, for a bare call only, the classes it is
//! nested in. A `super.` call skips the own class. The member found is the
//! answer; when its class declares the name more than once, the ranking
//! picks among those overloads only, so a sibling class's namesake stays
//! out ([`crate::name_matcher::match_by_exact_name`]).
//!
//! KEEP-RUST: only resolved edges are climbed. Upstream falls back to a
//! walk by supertype name when the edges reach nothing; here the call is
//! left to the ranking then. A Python class's supertypes are walked in its
//! method resolution order (C3), as Python looks `self.m` up, where
//! upstream walks them breadth first, and five levels up where upstream
//! reads four, as a call through a class name reads them
//! ([`crate::python_globals`]); a class whose bases have no such order, or
//! whose supertypes reach past the levels the walk reads (the order of the
//! types it read may differ then), leaves the call to the ranking. C, C++
//! and Objective-C do not take part yet (the C++ implicit-`this` lookup
//! opens them).
//!
//! Work per call is bounded: the line is read within [`RECEIVER_WINDOW`]
//! bytes of the call's column; each type's supertypes, at most
//! [`WALK_BUDGET`] of them, and its head are read once a pass
//! ([`crate::name_matcher::NameMatcherTables`]), a Python class's order
//! formed within [`ORDER_BUDGET`] steps; and the candidates are read once
//! into chains by owner. Past any of these bounds the call keeps the
//! ranking's answer.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use codegraph_core::generated_header::is_js_whitespace;
use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};

use crate::name_matcher::{is_js_family, same_language_family};
use crate::types::{RefView, ResolutionContext};

/// How a call names its receiver, read back from its line
/// (`callReceiverKind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Receiver {
    /// `render()`: no receiver at all.
    Bare,
    /// `this.render()`, `this?.render()`, `self.render()`, Python's
    /// `cls.render()`.
    Own,
    /// `super.render()`, `super().render()`, `super<T>.render()`.
    Super,
}

/// Whether a language's receiver-less call inside a class body means a
/// member of the class (Java, Scala), or only `this.`/`self.`/`super.` does
/// (Python, TS, JS).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Implicit,
    Explicit,
}

/// The languages whose calls the walk reads ([`mode`]).
pub const WALK_LANGUAGES: [Language; 7] = [
    Language::Java,
    Language::Scala,
    Language::Python,
    Language::TypeScript,
    Language::Tsx,
    Language::JavaScript,
    Language::Jsx,
];

/// Whether the walk reads calls of `language`: a sync re-resolves them when
/// the supertype edges above their class move.
pub fn walks_language(language: Language) -> bool {
    mode(language).is_some()
}

/// Whether a receiver-less call of `language` inside a class body means a
/// member of the class, and goes on to the classes it is nested in (Java,
/// Scala).
pub fn walks_bare_calls(language: Language) -> bool {
    mode(language) == Some(Mode::Implicit)
}

/// The languages the walk reads calls of (upstream `IMPLICIT_THIS_LANGUAGES`
/// and `EXPLICIT_THIS_LANGUAGES`).
fn mode(language: Language) -> Option<Mode> {
    match language {
        Language::Java | Language::Scala => Some(Mode::Implicit),
        Language::Python
        | Language::TypeScript
        | Language::Tsx
        | Language::JavaScript
        | Language::Jsx => Some(Mode::Explicit),
        // C++ looks members up in its own implicit-`this` rule, which takes
        // over these three languages; until then they keep the ranking.
        Language::C | Language::Cpp | Language::ObjC => None,
        _ => None,
    }
}

/// How far from the call's column, either way, its name is looked for, and
/// how far back a run of white space or a `super(…)` argument list is read
/// (bytes). Past it the receiver is unknown.
pub(crate) const RECEIVER_WINDOW: usize = 4096;

/// The most supertypes one type's walk reads. Past it a call that found no
/// class's member among them keeps the ranking's answer.
pub(crate) const WALK_BUDGET: usize = 1024;

/// The most scopes, innermost first, one call's walk reads: a qualified name
/// can hold many more (a package written with hundreds of segments), and a
/// member the walk reaches is in a type around the call.
pub(crate) const SCOPE_BUDGET: usize = 64;

/// How many levels up the supertypes are climbed (upstream's `depth < 4`).
pub const SUPERTYPE_LEVELS: usize = 4;

/// How many levels up a Python class's supertypes are climbed: as many as a
/// call through a class name reads ([`crate::python_globals`]), so that the
/// method resolution order of a class five levels deep (netbox's test
/// classes) is formed whole.
pub const PYTHON_SUPERTYPE_LEVELS: usize = 5;

/// The most levels up a walk of any language climbs
/// ([`supertype_levels`]): a sync reads that many levels below a type whose
/// supertypes move.
pub const MOST_SUPERTYPE_LEVELS: usize = PYTHON_SUPERTYPE_LEVELS;

/// How many levels up the walk from a type of `language` climbs.
pub fn supertype_levels(language: Language) -> usize {
    if language == Language::Python {
        PYTHON_SUPERTYPE_LEVELS
    } else {
        SUPERTYPE_LEVELS
    }
}

/// The kinds of node that own members (upstream `MEMBER_OWNER_KINDS`).
fn owns_members(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Class
            | NodeKind::Struct
            | NodeKind::Interface
            | NodeKind::Trait
            | NodeKind::Protocol
            | NodeKind::Enum
            | NodeKind::Union
            | NodeKind::Module
    )
}

#[cfg(test)]
thread_local! {
    /// The steps the walk has taken on this thread ([`step!`]).
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts `$n` steps, in a test build only: each candidate read into the
/// map, each scope, each supertype visited and each byte of the line
/// looked at. The tests bound the steps by the input, so work that grows
/// faster than its input fails them however loaded the machine is.
macro_rules! step {
    ($n:expr) => {
        #[cfg(test)]
        STEPS.with(|steps| steps.set(steps.get().saturating_add($n)));
    };
}

/// An ASCII word character or `$` (JS `[\w$]`).
fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

/// A name the walk reads: plain ASCII word characters, as a call written
/// bare or after `this.` is recorded.
fn is_plain_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(is_word_byte)
}

/// The receiver of `reference`, a call recorded under its bare name, read
/// from its line ([`receiver_on_line`]).
pub(crate) fn call_receiver(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Receiver> {
    let index = usize::try_from(reference.line).ok()?.checked_sub(1)?;
    let facts = context.source_facts(&reference.file_path)?;
    let line = facts.raw_line(index)?;
    receiver_on_line(
        line,
        &reference.reference_name,
        reference.column,
        reference.language,
    )
}

/// How the call of `name` at `column` of `line` names its receiver
/// (upstream `callReceiverKind`): the name's first occurrence (no `[\w$]`
/// on either side) at or after the column, else its last one before it,
/// and what the text before that occurrence ends with. `None` when the
/// name is not on the line, the receiver is something else (`parent.`,
/// `a().`, `x->`, `A::`), or the line is too long around the column to
/// tell. A JS `self` is the browser's global unless the file binds it,
/// which is not read here, so it names no receiver either.
pub(crate) fn receiver_on_line(
    line: &str,
    name: &str,
    column: i64,
    language: Language,
) -> Option<Receiver> {
    if !is_plain_name(name) {
        return None;
    }
    let at = name_occurrence(line, name, column)?;
    classify(&line[..at], language)
}

/// The smallest char boundary of `text` at or after `at`.
fn ceil_boundary(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at += 1;
    }
    at
}

/// The largest char boundary of `text` at or before `at`.
fn floor_boundary(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Whether `name` occurs at `at` of `line` as a whole word.
fn is_whole_at(line: &str, name: &str, at: usize) -> bool {
    let bytes = line.as_bytes();
    let end = at + name.len();
    !(at > 0 && is_word_byte(bytes[at - 1])) && !bytes.get(end).copied().is_some_and(is_word_byte)
}

/// Where the call's name is on its line: the first whole occurrence at or
/// after `column`, else the last one before it. Each side is read within
/// [`RECEIVER_WINDOW`] bytes of the column; when an answer could lie past
/// that, `None`.
fn name_occurrence(line: &str, name: &str, column: i64) -> Option<usize> {
    let column = ceil_boundary(line, usize::try_from(column).unwrap_or(0));
    // The first whole occurrence starting at or after the column, within
    // the window.
    let end = ceil_boundary(line, column.saturating_add(RECEIVER_WINDOW + name.len()));
    let window = &line[column..end];
    step!(window.len());
    if let Some(at) = window
        .match_indices(name)
        .map(|(at, _)| column + at)
        .find(|&at| is_whole_at(line, name, at))
    {
        return Some(at);
    }
    if end < line.len() {
        return None;
    }
    // None after it on the whole line: the last one before it.
    let start = floor_boundary(line, column.saturating_sub(RECEIVER_WINDOW));
    let before = &line[start..ceil_boundary(line, column + name.len() - 1)];
    step!(before.len());
    let last = before
        .match_indices(name)
        .map(|(at, _)| start + at)
        .filter(|&at| at < column && is_whole_at(line, name, at))
        .last();
    if last.is_none() && start > 0 {
        return None;
    }
    last
}

/// `text` without the JS white space (`\s`) it ends with; `None` when that
/// run is longer than [`RECEIVER_WINDOW`] bytes.
fn trim_ws_end(text: &str) -> Option<&str> {
    let mut end = text.len();
    for (at, c) in text.char_indices().rev() {
        if !is_js_whitespace(c) {
            break;
        }
        step!(1);
        end = at;
        if text.len() - end > RECEIVER_WINDOW {
            return None;
        }
    }
    Some(&text[..end])
}

/// Whether `text` ends with the word `word`, no `[\w$.]` before it.
fn ends_with_word(text: &str, word: &str) -> bool {
    text.strip_suffix(word).is_some_and(|rest| {
        !rest
            .bytes()
            .next_back()
            .is_some_and(|byte| is_word_byte(byte) || byte == b'.')
    })
}

/// What the text `before` the call's name says of its receiver.
fn classify(before: &str, language: Language) -> Option<Receiver> {
    let text = trim_ws_end(before)?;
    if let Some(head) = text.strip_suffix('.') {
        // `super(…)`, `super<T>`, `super` before `\s*\.`.
        let spelled = trim_ws_end(head)?;
        if is_super_head(spelled)? {
            return Some(Receiver::Super);
        }
        // `this` / `self` before `\s*\??\.`.
        let own = trim_ws_end(head.strip_suffix('?').unwrap_or(head))?;
        if ends_with_word(own, "this") {
            return Some(Receiver::Own);
        }
        if ends_with_word(own, "self") {
            return (!is_js_family(language)).then_some(Receiver::Own);
        }
        if language == Language::Python && ends_with_word(spelled, "cls") {
            return Some(Receiver::Own);
        }
        return None;
    }
    if text.ends_with("->") || text.ends_with("::") {
        return None;
    }
    Some(Receiver::Bare)
}

/// Whether `head`, the text before a receiver's `.` (its white space
/// trimmed), is `super`, `super(…)` with no parentheses inside, or
/// `super<…>` with no angle brackets inside (upstream's
/// `super(?:\s*\([^()]*\)|<[^<>]*>)?`). `None` when the list is longer
/// than [`RECEIVER_WINDOW`] bytes.
fn is_super_head(head: &str) -> Option<bool> {
    let (open, close) = if head.ends_with(')') {
        ('(', ')')
    } else if head.ends_with('>') {
        ('<', '>')
    } else {
        return Some(ends_with_word(head, "super"));
    };
    let inner_end = head.len() - 1;
    let from = floor_boundary(head, inner_end.saturating_sub(RECEIVER_WINDOW));
    step!(inner_end - from);
    let Some(at) = head[from..inner_end].rfind(open).map(|at| from + at) else {
        return if from > 0 { None } else { Some(false) };
    };
    if head[at + 1..inner_end].contains(close) {
        return Some(false);
    }
    let keyword = if open == '(' {
        trim_ws_end(&head[..at])?
    } else {
        &head[..at]
    };
    Some(ends_with_word(keyword, "super"))
}

/// The member of the caller's own class, of what it inherits, or (for a
/// bare call) of a class it is nested in that `reference` names, among
/// `candidates` (see the module comment). `None` leaves the call to the
/// ranking.
pub(crate) fn match_enclosing_scope_member(
    reference: &RefView,
    candidates: &[Arc<Node>],
    context: &dyn ResolutionContext,
) -> Option<Arc<Node>> {
    let name = reference.reference_name.as_str();
    if reference.reference_kind != EdgeKind::Calls || !is_plain_name(name) {
        return None;
    }
    let mode = mode(reference.language)?;
    // A call written on `super` in a JS class expression's method is left
    // to js-super-calls: its `super` is that expression's parent (#2497).
    if crate::js_super_calls::is_js_super_call_site(reference, context) {
        return None;
    }
    let caller = context.get_node_by_id_shared(&reference.from_node_id)?;
    let qualified = caller.qualified_name.as_str();
    // A method's scopes start at its owner; a class caller (a field
    // initializer) is its own scope.
    let mut ends: Vec<usize> = qualified.match_indices("::").map(|(at, _)| at).collect();
    if owns_members(caller.kind) {
        ends.push(qualified.len());
    }
    if ends.is_empty() {
        return None;
    }
    let receiver = call_receiver(reference, context)?;
    if receiver == Receiver::Bare && mode != Mode::Implicit {
        return None;
    }
    let members = Members::of(name, candidates);
    if members.is_empty() {
        return None;
    }
    let walk = Walk {
        reference,
        name,
        receiver,
        members: &members,
        context,
    };
    walk.run(qualified, &ends)
}

/// The candidates declared directly in a type or scope, by the qualified
/// name of what declares them: a ubiquitous name brings hundreds, and the
/// walk asks about several scopes and supertypes. The first few questions
/// scan the candidates, comparing lengths before text, which costs little,
/// and most calls end at their own class; a walk that asks more reads them
/// once into one chain per owner, in the candidates' order, allocating
/// nothing per owner.
struct Members<'c> {
    name: &'c str,
    candidates: &'c [Arc<Node>],
    /// The questions asked before the chains are read.
    scans: std::cell::Cell<usize>,
    chains: std::cell::OnceCell<Chains<'c>>,
}

/// Each owner's first and last candidate, and the candidate after each in
/// its owner's chain (`u32::MAX` at the end).
struct Chains<'c> {
    ends: HashMap<&'c str, (u32, u32)>,
    next: Vec<u32>,
}

/// How many questions scan the candidates before they are read into chains.
const SCANS: usize = 4;

/// The owner of `candidate` when it is a member named `name`.
fn owner_of<'c>(candidate: &'c Node, name: &str) -> Option<&'c str> {
    let qualified = candidate.qualified_name.as_str();
    let cut = qualified.len().checked_sub(name.len() + 2)?;
    (cut > 0
        && qualified.is_char_boundary(cut)
        && qualified[cut..].strip_prefix("::") == Some(name))
    .then(|| &qualified[..cut])
}

impl<'c> Members<'c> {
    fn of(name: &'c str, candidates: &'c [Arc<Node>]) -> Self {
        Self {
            name,
            candidates,
            scans: std::cell::Cell::new(0),
            chains: std::cell::OnceCell::new(),
        }
    }

    /// Whether no candidate is a member of anything.
    fn is_empty(&self) -> bool {
        step!(self.candidates.len());
        !self
            .candidates
            .iter()
            .any(|candidate| owner_of(candidate, self.name).is_some())
    }

    fn chains(&self) -> &Chains<'c> {
        self.chains.get_or_init(|| {
            step!(self.candidates.len());
            let mut ends: HashMap<&'c str, (u32, u32)> =
                HashMap::with_capacity(self.candidates.len());
            let mut next = vec![u32::MAX; self.candidates.len()];
            for (at, candidate) in self.candidates.iter().enumerate() {
                let (Ok(at), Some(owner)) = (u32::try_from(at), owner_of(candidate, self.name))
                else {
                    continue;
                };
                ends.entry(owner)
                    .and_modify(|(_, last)| {
                        next[*last as usize] = at;
                        *last = at;
                    })
                    .or_insert((at, at));
            }
            Chains { ends, next }
        })
    }

    /// How many owners the candidates name.
    fn owners(&self) -> usize {
        self.chains().ends.len()
    }

    /// The owners the candidates name, in no order.
    fn owner_names(&self) -> impl Iterator<Item = &'c str> + '_ {
        self.chains().ends.keys().copied()
    }

    /// What `owner` declares under the name: its methods and functions
    /// first, as a method is the likelier target where a scope also
    /// declares a value of the name, each kind in the candidates' order.
    /// `Owner::Owner` is a constructor: a bare `Owner(…)` builds an instance,
    /// it calls no inherited or enclosing member.
    fn of_owner<'m>(&'m self, owner: &'m str) -> Owned<'m, 'c> {
        let constructor = owner == self.name
            || owner
                .strip_suffix(self.name)
                .is_some_and(|rest| rest.ends_with("::"));
        let cursor = if constructor {
            Cursor::Done
        } else if self.chains.get().is_none() && self.scans.get() < SCANS {
            self.scans.set(self.scans.get() + 1);
            step!(self.candidates.len());
            Cursor::Scan(0)
        } else {
            match self.chains().ends.get(owner) {
                Some(&(first, _)) => Cursor::Chain(first),
                None => Cursor::Done,
            }
        };
        Owned {
            members: self,
            owner,
            callables: true,
            start: cursor,
            cursor,
        }
    }
}

/// Where [`Owned`] reads next.
#[derive(Clone, Copy)]
enum Cursor {
    /// The candidates from this index, each tested against the owner.
    Scan(usize),
    /// An owner's chain at this candidate.
    Chain(u32),
    Done,
}

/// An owner's members ([`Members::of_owner`]): the callables, then the rest.
struct Owned<'m, 'c> {
    members: &'m Members<'c>,
    owner: &'m str,
    callables: bool,
    start: Cursor,
    cursor: Cursor,
}

impl<'c> Iterator for Owned<'_, 'c> {
    type Item = &'c Arc<Node>;

    fn next(&mut self) -> Option<Self::Item> {
        let members = self.members;
        loop {
            let found = match self.cursor {
                Cursor::Done => None,
                Cursor::Scan(at) => {
                    let found = members.candidates[at..].iter().position(|candidate| {
                        owner_of(candidate, members.name) == Some(self.owner)
                    });
                    match found {
                        Some(offset) => {
                            self.cursor = Cursor::Scan(at + offset + 1);
                            Some(at + offset)
                        }
                        None => {
                            self.cursor = Cursor::Done;
                            None
                        }
                    }
                }
                Cursor::Chain(at) => {
                    let next = members.chains().next[at as usize];
                    self.cursor = if next == u32::MAX {
                        Cursor::Done
                    } else {
                        Cursor::Chain(next)
                    };
                    Some(at as usize)
                }
            };
            match found {
                Some(at) => {
                    let candidate = &members.candidates[at];
                    let callable = matches!(candidate.kind, NodeKind::Method | NodeKind::Function);
                    if callable == self.callables {
                        return Some(candidate);
                    }
                }
                None if self.callables => {
                    self.callables = false;
                    self.cursor = self.start;
                }
                None => return None,
            }
        }
    }
}

/// One call's walk.
struct Walk<'w> {
    reference: &'w RefView,
    name: &'w str,
    receiver: Receiver,
    members: &'w Members<'w>,
    context: &'w dyn ResolutionContext,
}

impl Walk<'_> {
    /// The scopes ending at each of `ends` in `qualified`, innermost first.
    fn run(&self, qualified: &str, ends: &[usize]) -> Option<Arc<Node>> {
        for (index, &end) in ends.iter().enumerate().rev().take(SCOPE_BUDGET) {
            step!(1);
            let scope = &qualified[..end];
            let simple = match index.checked_sub(1) {
                Some(previous) => &scope[ends[previous] + 2..],
                None => scope,
            };
            let types = self.types_named(scope);
            if types.is_empty() {
                // `this.`/`super.` name a class member; only a bare call
                // sees a local function of an enclosing method.
                if self.receiver != Receiver::Bare {
                    continue;
                }
                if let Some(local) = self.members.of_owner(scope).find(|node| {
                    node.file_path == self.reference.file_path
                        && matches!(node.kind, NodeKind::Method | NodeKind::Function)
                }) {
                    return Some(Arc::clone(local));
                }
                continue;
            }
            if self.receiver != Receiver::Super
                && let Some(own) = self.pick(scope, &types)
            {
                return Some(own);
            }
            // The declaration of the scope the call sits in, else the only
            // one: a bare call past a type it cannot place stops.
            let decl = self.declaration_of(&types)?;
            let ancestry = ancestry_of(&decl, self.context);
            if let Some(inherited) = self.inherited(&ancestry)? {
                return Some(inherited);
            }
            // `this`/`self`/`super` is the innermost instance; outer classes
            // are reachable only by a bare call.
            if self.receiver != Receiver::Bare {
                return None;
            }
            // A supertype outside the index (an Android `View`, the listener
            // an anonymous class implements) may declare the name, and it
            // would win over the outer class: stop rather than guess past it.
            if ancestry.direct == 0 && declares_supertype(&decl, simple, self.context) {
                return None;
            }
        }
        None
    }

    /// The type declarations named `scope` in the reference's language
    /// family.
    fn types_named(&self, scope: &str) -> Vec<Arc<Node>> {
        self.context
            .get_nodes_by_qualified_name_shared(scope)
            .into_iter()
            .filter(|node| {
                owns_members(node.kind)
                    && same_language_family(node.language, self.reference.language)
            })
            .collect()
    }

    /// The scope's own member: the caller's file's first; another file's
    /// only when one type in the index carries the scope's name.
    fn pick(&self, scope: &str, types: &[Arc<Node>]) -> Option<Arc<Node>> {
        let mut first = None;
        for node in self.members.of_owner(scope) {
            if node.file_path == self.reference.file_path {
                return Some(Arc::clone(node));
            }
            first.get_or_insert(node);
        }
        first.filter(|_| types.len() == 1).map(Arc::clone)
    }

    /// The declaration among `types` the call sits in, else the only one.
    fn declaration_of(&self, types: &[Arc<Node>]) -> Option<Arc<Node>> {
        let reference = self.reference;
        types
            .iter()
            .rfind(|node| {
                node.file_path == reference.file_path
                    && node.start_line <= reference.line
                    && node.end_line >= reference.line
            })
            .or(match types {
                [only] => Some(only),
                _ => None,
            })
            .cloned()
    }

    /// The member a type inherits through its resolved `extends` and
    /// `implements` edges ([`Ancestry`]): the members of the very types it
    /// extends, never those of another type of the same name. A class's
    /// member wins over an interface's or an abstract declaration, which
    /// answers only when no class further up implements it; a `super.` call
    /// reaches neither. `Some(None)` when none has it, `None` when the walk
    /// was cut at its budget before a class's member was found or the
    /// supertypes have no order ([`Ancestry::stopped`]).
    fn inherited(&self, ancestry: &Ancestry) -> Option<Option<Arc<Node>>> {
        if ancestry.stopped {
            return None;
        }
        // The member each supertype that has one offers, by the supertype's
        // place in the walk: read from the supertypes' side, or, when the
        // candidates name fewer owners than there are supertypes, from the
        // candidates' side through the walk's index of places by name.
        let mut offered: Vec<(usize, &Arc<Node>)> = Vec::new();
        if member_side(self.members.owners(), ancestry.types.len()) {
            for owner in self.members.owner_names() {
                step!(1);
                for &at in ancestry.places.get(owner).map_or(&[][..], Vec::as_slice) {
                    step!(1);
                    if let Some(found) = self.offered_by(&ancestry.types[at]) {
                        offered.push((at, found));
                    }
                }
            }
            offered.sort_unstable_by_key(|&(at, _)| at);
        } else {
            for (at, supertype) in ancestry.types.iter().enumerate() {
                step!(1);
                if let Some(found) = self.offered_by(supertype) {
                    offered.push((at, found));
                }
            }
        }
        let mut declared: Option<Arc<Node>> = None;
        for (at, found) in offered {
            let supertype = &ancestry.types[at];
            let declares_only = matches!(supertype.kind, NodeKind::Interface | NodeKind::Protocol);
            if !declares_only && !found.is_abstract {
                return Some(Some(Arc::clone(found)));
            }
            if declared.is_none() {
                declared = Some(Arc::clone(found));
            }
        }
        if ancestry.cut {
            return None;
        }
        Some(declared)
    }

    /// The member `supertype` offers the call: the first the candidates
    /// hold under its qualified name in its own file, never an interface's
    /// or an abstract one for a `super.` call. A supertype named like the
    /// call is constructed by it, and offers nothing.
    fn offered_by(&self, supertype: &Node) -> Option<&Arc<Node>> {
        if supertype.name == self.name {
            return None;
        }
        let declares_only = matches!(supertype.kind, NodeKind::Interface | NodeKind::Protocol);
        self.members
            .of_owner(&supertype.qualified_name)
            .find(|node| {
                node.file_path == supertype.file_path
                    && !(self.receiver == Receiver::Super && (node.is_abstract || declares_only))
            })
    }
}

/// Whether a walk reads its supertypes' members from the candidates' side:
/// when they name fewer owners than the walk has supertypes.
fn member_side(owners: usize, supertypes: usize) -> bool {
    #[cfg(test)]
    if let Some(forced) = FORCE_MEMBER_SIDE.with(std::cell::Cell::get) {
        return forced;
    }
    owners < supertypes
}

#[cfg(test)]
thread_local! {
    /// A test's choice of [`member_side`], to compare the two readings.
    static FORCE_MEMBER_SIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// The supertypes a type's resolved `extends` and `implements` edges lead
/// to, at most [`supertype_levels`] levels up, each once, read once a pass:
/// a call walks them in this order. It is breadth first, in the order the
/// clauses write them; a Python class's is its method resolution order
/// ([`python_order`]).
#[derive(Debug, Default)]
pub(crate) struct Ancestry {
    /// The supertypes, at most [`WALK_BUDGET`] of them.
    types: Vec<Arc<Node>>,
    /// How many of them the type's own edges lead to.
    direct: usize,
    /// Whether the walk had more than [`WALK_BUDGET`].
    cut: bool,
    /// Whether no call is answered through them: a Python class whose
    /// order cannot be formed (its bases conflict, a cycle leads back, a
    /// type at the last level has bases of its own, or they are past a
    /// budget).
    stopped: bool,
    /// The places in `types` of each qualified name.
    places: HashMap<String, Vec<usize>>,
}

/// `type_decl`'s [`Ancestry`], read once a pass.
fn ancestry_of(type_decl: &Node, context: &dyn ResolutionContext) -> Arc<Ancestry> {
    if !context.reads_supertype_nodes() {
        return Arc::new(Ancestry::default());
    }
    context
        .name_matcher_tables()
        .ancestry(&type_decl.id, || climb(type_decl, context))
}

/// What a walk from a type reads of its supertypes, as a sync compares it
/// before and after a change ([`walk_order`]).
#[derive(Clone, Debug, Default)]
pub struct WalkOrder {
    /// The supertypes, in the order a call walks them.
    pub supertypes: Vec<Arc<Node>>,
    /// Whether the type has resolved supertypes of its own: a bare call
    /// goes on to the class it is nested in only past one that has.
    pub has_direct: bool,
    /// Whether the type has more than [`WALK_BUDGET`] supertypes.
    pub cut: bool,
    /// Whether no call is answered through the supertypes: a Python class
    /// whose order cannot be formed.
    pub stopped: bool,
}

/// The [`WalkOrder`] of `type_decl`, each type's resolved `extends` and
/// `implements` targets read through `supertypes_of`, in the order its
/// clauses write them, as a call's walk reads them over a context.
pub fn walk_order(type_decl: &Node, supertypes_of: &dyn Fn(&str) -> Vec<Arc<Node>>) -> WalkOrder {
    let ancestry = climb_by(type_decl, supertypes_of);
    WalkOrder {
        supertypes: ancestry.types,
        has_direct: ancestry.direct > 0,
        cut: ancestry.cut,
        stopped: ancestry.stopped,
    }
}

fn climb(type_decl: &Node, context: &dyn ResolutionContext) -> Ancestry {
    climb_by(type_decl, &|id| context.get_supertype_nodes(id))
}

/// The walk of [`Ancestry`]: breadth first, then, for a Python class, put
/// in its method resolution order when the walk read all of its
/// supertypes.
fn climb_by(type_decl: &Node, supertypes_of: &dyn Fn(&str) -> Vec<Arc<Node>>) -> Ancestry {
    let python = type_decl.language == Language::Python;
    let levels = supertype_levels(type_decl.language);
    let mut ancestry = Ancestry::default();
    let mut seen: HashSet<String> = HashSet::from([type_decl.id.clone()]);
    let mut frontier: Vec<Arc<Node>> = vec![Arc::new(type_decl.clone())];
    // Each type read, by id, with its bases' ids in its edges' order: the
    // types at the last level are not read, and have none.
    let mut bases: Vec<(String, Vec<String>)> = Vec::new();
    for level in 0..levels {
        let mut next = Vec::new();
        for from in &frontier {
            step!(1);
            let supertypes = supertypes_of(&from.id);
            if python {
                let mut once: HashSet<&str> = HashSet::with_capacity(supertypes.len());
                let listed: Vec<String> = supertypes
                    .iter()
                    .filter(|supertype| once.insert(supertype.id.as_str()))
                    .map(|supertype| supertype.id.clone())
                    .collect();
                step!(supertypes.len());
                bases.push((from.id.clone(), listed));
            }
            for supertype in supertypes {
                step!(1);
                if !seen.insert(supertype.id.clone()) {
                    continue;
                }
                if ancestry.types.len() == WALK_BUDGET {
                    ancestry.cut = true;
                    ancestry.stopped = python;
                    return ancestry;
                }
                ancestry
                    .places
                    .entry(supertype.qualified_name.clone())
                    .or_default()
                    .push(ancestry.types.len());
                ancestry.types.push(Arc::clone(&supertype));
                if level == 0 {
                    ancestry.direct += 1;
                }
                next.push(supertype);
            }
        }
        frontier = next;
        if frontier.is_empty() {
            break;
        }
    }
    if python {
        // The types first reached at the last level are read without their
        // bases. When one has any, Python's order may put the types read
        // otherwise (`S(A, B)`, `A(Y)`, … `D5(Y)` five levels up puts `Y`
        // after `D5`), so none is formed.
        if frontier.iter().any(|last| {
            step!(1);
            !supertypes_of(&last.id).is_empty()
        }) {
            ancestry.stopped = true;
            return ancestry;
        }
        python_order(&mut ancestry, &type_decl.id, &bases);
    }
    ancestry
}

/// The most steps forming one Python class's order may take: past it no
/// call is answered through its supertypes.
pub(crate) const ORDER_BUDGET: usize = 1 << 20;

/// Put `ancestry`, the supertypes of the class `start`, in Python's method
/// resolution order (C3) over the `bases` the walk read: a class first,
/// then the merge of its bases' orders and the list of its bases, each
/// next type the first head of those lists that is in no list's tail.
/// Python refuses a class whose bases admit no such order; the walk does
/// not guess one either: with no order, a cycle back to a type being
/// ordered, or past [`ORDER_BUDGET`], the supertypes answer nothing
/// ([`Ancestry::stopped`]).
fn python_order(ancestry: &mut Ancestry, start: &str, bases: &[(String, Vec<String>)]) {
    let mut index: HashMap<&str, usize> = HashMap::with_capacity(ancestry.types.len() + 1);
    index.insert(start, 0);
    for (at, supertype) in ancestry.types.iter().enumerate() {
        index.insert(supertype.id.as_str(), at + 1);
    }
    let count = ancestry.types.len() + 1;
    let mut listed: Vec<Vec<usize>> = vec![Vec::new(); count];
    for (id, of) in bases {
        let (Some(&at), Some(of)) = (
            index.get(id.as_str()),
            of.iter()
                .map(|base| index.get(base.as_str()).copied())
                .collect::<Option<Vec<usize>>>(),
        ) else {
            ancestry.stopped = true;
            return;
        };
        listed[at] = of;
    }
    match c3_order(&listed) {
        Some(order) if order.len() == count => {
            let types: Vec<Arc<Node>> = order[1..]
                .iter()
                .map(|&at| Arc::clone(&ancestry.types[at - 1]))
                .collect();
            ancestry.places.clear();
            for (at, supertype) in types.iter().enumerate() {
                ancestry
                    .places
                    .entry(supertype.qualified_name.clone())
                    .or_default()
                    .push(at);
            }
            ancestry.types = types;
        }
        _ => ancestry.stopped = true,
    }
}

/// The C3 order of type 0 over `bases` (each type's bases, by index, in
/// order), each type's order formed once, after its bases', without
/// recursion. `None` when a merge finds no head, a base leads back to a
/// type being ordered, or past [`ORDER_BUDGET`] steps.
fn c3_order(bases: &[Vec<usize>]) -> Option<Vec<usize>> {
    let mut work = 0usize;
    let mut orders: Vec<Option<Vec<usize>>> = vec![None; bases.len()];
    let mut active = vec![false; bases.len()];
    let mut stack: Vec<(usize, usize)> = vec![(0, 0)];
    active[0] = true;
    while let Some(&mut (at, ref mut next)) = stack.last_mut() {
        if let Some(&base) = bases[at].get(*next) {
            *next += 1;
            if active[base] {
                return None;
            }
            if orders[base].is_none() {
                active[base] = true;
                stack.push((base, 0));
            }
            continue;
        }
        stack.pop();
        active[at] = false;
        let lists: Vec<&[usize]> = bases[at]
            .iter()
            .map(|&base| orders[base].as_deref().unwrap_or_default())
            .chain(std::iter::once(bases[at].as_slice()))
            .collect();
        orders[at] = Some(c3_merge(at, &lists, &mut work)?);
    }
    orders[0].take()
}

/// `at` followed by the C3 merge of `lists`; `work` counts the steps taken
/// across one class's order, `None` past [`ORDER_BUDGET`] or with no head.
/// The lists not yet used up are read in order for the next head, and the
/// lists starting with it are found by their head, so a class with many
/// bases is merged in steps about as many as the types its lists hold.
fn c3_merge(at: usize, lists: &[&[usize]], work: &mut usize) -> Option<Vec<usize>> {
    // How many lists hold each type past their head, and the lists each
    // type heads.
    let mut tails: HashMap<usize, usize> = HashMap::new();
    let mut by_head: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut live: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
    for (index, list) in lists.iter().enumerate() {
        for &later in list.iter().skip(1) {
            *tails.entry(later).or_default() += 1;
        }
        if let Some(&head) = list.first() {
            by_head.entry(head).or_default().push(index);
            live.insert(index);
        }
        *work += list.len();
        step!(list.len());
    }
    let mut heads = vec![0usize; lists.len()];
    let mut order = vec![at];
    while !live.is_empty() {
        let mut found = None;
        for &index in &live {
            *work += 1;
            step!(1);
            let candidate = lists[index][heads[index]];
            if tails.get(&candidate).copied().unwrap_or(0) == 0 {
                found = Some(candidate);
                break;
            }
        }
        if *work > ORDER_BUDGET {
            return None;
        }
        let next = found?;
        order.push(next);
        for index in by_head.remove(&next).unwrap_or_default() {
            *work += 1;
            step!(1);
            heads[index] += 1;
            match lists[index].get(heads[index]) {
                Some(&later) => {
                    if let Some(count) = tails.get_mut(&later) {
                        *count -= 1;
                    }
                    by_head.entry(later).or_default().push(index);
                }
                None => {
                    live.remove(&index);
                }
            }
        }
    }
    Some(order)
}

/// Whether `decl`'s head names a supertype: an anonymous class always has
/// one; a Java or Scala head is read as the class-head walks read it
/// ([`crate::class_heads`]), once a pass.
fn declares_supertype(decl: &Node, simple: &str, context: &dyn ResolutionContext) -> bool {
    if simple.starts_with('<') {
        return true;
    }
    context
        .name_matcher_tables()
        .declares_supertype(&decl.id, || match decl.language {
            Language::Scala => context.source_facts(&decl.file_path).is_none_or(|facts| {
                !crate::class_heads::scala_declaration_supertypes(&facts, decl).is_empty()
            }),
            _ => !crate::class_heads::class_head_supertypes(decl, context).is_empty(),
        })
}

#[cfg(test)]
mod tests;
