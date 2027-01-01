//! C and C++ references whose resolution reads another file's text
//! (W4-CPP-04, upstream #2399), so that a sync re-resolves them as a fresh
//! index would.
//!
//! Receiver inference reads a receiver's declaration in the calling file or in
//! its same-stem header (`x.cc` reads `x.h`, `x.hpp`, `x.hxx`), and an alias
//! lookup finds aliases by name in every C/C++ file, reads their declarations
//! and walks class heads for bases. None of that text is a node, so a changed
//! header leaves an unchanged caller's edge where the old text put it. Two
//! lanes send such callers down the sync's whole-file lane:
//!
//! - **Same stem:** a changed header's same-stem sources.
//! - **Names:** what an alias lookup reads of a changed C/C++ file, its *type
//!   surface* (aliases with their declarations, class-like and enum nodes,
//!   each class's bases), before and after the change. An alias that changed,
//!   a type added or removed under an alias's name, and a class whose bases
//!   changed (with every class deriving from it, whose out-of-line methods
//!   name only their own class) seed a set of names, closed over the aliases
//!   whose declarations mention them. Every unchanged C/C++ file whose text
//!   mentions one of them is re-resolved whole, with a header's same-stem
//!   sources.
//! - **Declared types:** a class-like type or enum added or removed under
//!   any name changes the class a receiver's declared or held type names
//!   when C++ name lookup reads it (upstream #2493, #2440), and, as a base,
//!   whether every base of a class deriving from it is known (#2530). The
//!   types that came or went seed a second set ([`Seeds`]), closed over the
//!   classes deriving from them and the aliases whose declarations may name
//!   them. In each unchanged C/C++ file whose text mentions one, or whose
//!   same-stem header does, only the references whose lookup may come out
//!   otherwise are re-resolved, at their sites ([`CppDependents::reads`],
//!   [`site_may_change`]): a base, a construction or a qualified reference
//!   naming one, and a call through a receiver a declaration line of it
//!   types ([`receivers_reading`]) where receiver inference may read that
//!   line for the call ([`may_read`]: the calling function's own lines, a
//!   class body of its class, a line in no function, a function's own
//!   name), each when the resolver's own lookup from
//!   where it is written may reach the type ([`Lookups::may_find`],
//!   [`Lookups::may_construct`]): a class in a namespace no code around the
//!   call is in, and no using of the file names, changes no site the
//!   namespace's own class of that name answers. An `auto` range-`for`
//!   over a name has the element its declaration writes, looked up where
//!   that declaration is ([`element_may_change`]). A file is first told as a
//!   whole, from its text and the store's nodes of all the files at once
//!   ([`Seeds::file_test`]): one with no node in the type's namespace, no
//!   path through it, no qualified writing the lookup reads past it, and no
//!   function, class or alias the only-namesake fallback may run from
//!   writing the name is not read at all, nor are its references; the
//!   references naming the type through a member access or as a qualifier
//!   are read from the store first ([`Seeds::refs_may_change`]). The work
//!   goes with the sites and files so found, not with the files mentioning
//!   the name, of which a common class name has many.
//! - **Gained methods:** a typed call on a class that surely lacks the
//!   method waits unresolved (#2530), and the sync's retry by a name's tail
//!   takes at most a ceiling of such calls. A method a class (or a base of
//!   it) gains re-resolves every parked C/C++ call of its name whose
//!   receiver the same reading may type with the class, or whose name is
//!   qualified past the class, at its site ([`gained_method_sites`]).
//!
//! - **Budget:** the lanes' work is limited by what they read
//!   ([`budget`]): each unit of it a loop's item, a text's byte read or
//!   copied, or a byte a closure, a reading or a kept answer holds, at most
//!   [`budget::WORK_PER_INPUT`] of them for each byte, node or reference the
//!   lanes have read, and [`budget::WORK_FLOOR`] besides. Past that the sync
//!   stops telling the references apart and re-resolves whole every file
//!   the change may reach ([`CppChanges::reached_files`]): the names lane's
//!   files, every file whose text writes a name the declared-type or the
//!   gained-method lane may follow, closed with nothing told apart, with a
//!   header's same-stem sources; past it while the sync tells the sites of
//!   the declared-type lane's files, each of those files whole. The lanes
//!   send sites and files of those only, so the sync re-resolves what they
//!   would and more, and a fresh index's answers come out. Besides, whatever
//!   the lanes count, the process's own memory is read while a lane runs,
//!   and past a watermark in proportion to what the lanes read the sync goes
//!   the same way ([`budget::MEMORY_PER_INPUT`], [`budget::MEMORY_FLOOR`]).
//!
//! The surfaces before the change come from one snapshot of the store taken
//! before the sync first changes a C/C++ file, so a file changed earlier in
//! the batch, whose nodes took other files' `extends` edges with them, cannot
//! hide what a later file held. The names the namespace rows seed
//! ([`crate::cpp_namespace_rows`], W4-CPP-07) join the name lane. A sync
//! withdraws [`VERSION_KEY`] before its first change and writes it back once
//! everything resolved; an index without it, or with an older version,
//! re-resolves every C/C++ file once and rebuilds the namespace rows.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use codegraph_core::source_file::{SourceText, read_stored_source};
use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};
use codegraph_resolve::cpp_type_aliases::{
    aliased_type_in, cpp_type_segments, parent_scope, scopes_within, strip_template_arguments,
};
use codegraph_resolve::{
    CppUsing, UsingKind, cpp_usings_of_source, is_cpp_source_file as is_source_file,
};
use codegraph_store::Store;
use codegraph_store::queries::ReferenceSite;
use rayon::prelude::*;

/// Metadata key present when no sync left a C/C++ dependent unrefreshed.
pub const VERSION_KEY: &str = "cpp_type_surface_version";
/// Value of [`VERSION_KEY`]. 2: the namespace rows exist (W4-CPP-07). 3: a
/// type that came or went re-resolves the references that may read it as a
/// declared type or a base. 4: the member rows exist
/// ([`crate::cpp_member_rows`]): the return types functions are declared
/// with. 5: the member rows hold each class's data member declarations. 6:
/// an `auto` local's initializer is read as a declaration's type, from the
/// local's line. 7: the member rows hold the methods each class declares.
pub const VERSION: &str = "7";

#[cfg(test)]
thread_local! {
    /// The steps the file-level test has taken on this thread ([`step!`]).
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts `$n` steps of the file-level test ([`Seeds::file_test`]), of
/// [`receivers_reading`] and of the site tests' telling and lookups of its
/// readings ([`site_may_change`], [`element_may_change`]: each name's
/// declarations told apart once, [`NameIndex`], and each declaration told
/// for a calling node, [`NameReads`]), in a test build only; other builds
/// compile nothing. A loop over a file's nodes, offsets,
/// texts, lines, names or readings counts each item, one over a node's
/// scopes each scope, one over the targets or namesakes of a name each of
/// them, and a text read or copied counts its bytes (a writing's paths: the
/// bytes read back past its qualifiers and those copied). The reading's
/// tests add the steps the resolver counts in its `test-hooks` build
/// (`codegraph_resolve::name_matcher::take_steps`: the bytes its word scans
/// read, as `CppDeclarationsBegunAbove::first_line` scans a line for a name
/// that is no run of word characters). The tests bound the steps by the
/// files and namesakes, and a line's reading by its text, so a test whose
/// counted steps grow faster fails however loaded the machine is. In every
/// build the steps are the work the lanes' budget limits ([`budget`]).
macro_rules! step {
    ($n:expr) => {{
        let steps: usize = $n;
        #[cfg(test)]
        STEPS.with(|counted| counted.set(counted.get().saturating_add(steps)));
        budget::charge(steps);
    }};
}

pub(crate) mod budget;

#[cfg(test)]
thread_local! {
    /// The bytes the lanes' closures, readings and kept answers hold on this
    /// thread, counted as they grow ([`count_kept`]).
    static KEPT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The bytes the gained-method lane's seeds hold of their classes' files
    /// (each list once however many targets share it, a path's bytes and an
    /// [`ENTRY`]) and of the keys it reads a file by, measured from what it
    /// built, on this thread.
    static GAINED_HELD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The bytes the declared-type lane's file-level test holds, for the
    /// texts it reads, of where each writes the tested names (a text's and
    /// its codes'), measured from what it built, on this thread.
    static DECLARED_HELD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts `bytes` a closure, a reading or a kept answer of the lanes holds,
/// as it grows: a name's bytes and an [`ENTRY`] for each name a closure
/// opens, a given, a written path or a kept answer. In every build the bytes
/// are work the lanes' budget limits ([`budget`]), which so limits what the
/// lanes keep as it limits what they do.
fn count_kept(bytes: usize) {
    #[cfg(test)]
    KEPT.with(|kept| kept.set(kept.get().saturating_add(bytes)));
    budget::charge(bytes);
}

/// The bytes [`count_kept`] counts for an entry of a set, a map or a list besides
/// the bytes of its name: a `String`'s header and a slot's hash and pointer.
const ENTRY: usize = 48;

#[cfg(test)]
thread_local! {
    /// The readings [`receivers_reading`]'s givens hold on this thread
    /// ([`held!`]): how many, and their entries.
    static HELD: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

/// Counts a reading the givens of [`receivers_reading`] hold, once however
/// many names share it, with its entries (written paths and elements), in a
/// test build only; other builds compile nothing.
macro_rules! held {
    ($readings:expr) => {
        #[cfg(test)]
        HELD.with(|held| {
            let (copies, entries) = held.get();
            held.set((
                copies + 1,
                entries + $readings.written.len() + $readings.elements.len(),
            ));
        });
    };
}

/// The bytes a line's writings of a seed may read back and copy into their
/// written paths for each byte of the line ([`seeds_written`],
/// [`written_path`]), and those a run of lines that hand a type on may copy
/// into its lines' readings for each byte of the run
/// ([`receivers_reading`]): past them the rest is read as any. A line's
/// writings read back and copy their own qualifiers, a few times the line
/// at most, unless seeds qualify seeds over and over
/// (`Iterator::Iterator:: … ::Iterator`, every prefix a path, each writing
/// reading the chain and the white space before it again) or many
/// qualifiers are parted from their `::`s by white space
/// (`a ::b ::c ::Slice`, a path for each); a run copies what its lines above
/// wrote into each line, which outgrows its bytes only when many of its
/// lines write paths no line above wrote.
const COPY_BUDGET: usize = 16;

/// The lines a declaration whose type a line opens may run on to, past that
/// line: a declaration begun above is read over six lines at most
/// (`cpp_receivers::cpp_declaration_begun_above`).
const DECLARATION_LINES: usize = 6;

/// The lines a range-`for`'s range is read over (`cpp_range_expression`).
const RANGE_LINES: usize = 4;

/// Words that name no variable a type is read for, nor hand one on.
const NOT_RECEIVERS: &[&str] = &[
    "auto",
    "bool",
    "char",
    "class",
    "const",
    "constexpr",
    "decltype",
    "delete",
    "do",
    "double",
    "else",
    "false",
    "float",
    "for",
    "if",
    "inline",
    "int",
    "long",
    "new",
    "nullptr",
    "return",
    "short",
    "signed",
    "sizeof",
    "static",
    "std",
    "struct",
    "template",
    "this",
    "true",
    "typename",
    "unsigned",
    "void",
    "volatile",
    "while",
];

/// The texts the lanes' pass over every C/C++ file reads on the thread pool
/// at once, before telling them in order ([`CppChanges::dependent_files`]).
const TEXTS_READ_AT_ONCE: usize = 64;

/// Kinds of the nodes a type surface reads.
const SURFACE_KINDS: [NodeKind; 5] = [
    NodeKind::TypeAlias,
    NodeKind::Class,
    NodeKind::Struct,
    NodeKind::Union,
    NodeKind::Enum,
];

/// Extensions of the sources whose receiver inference reads a same-stem
/// header (`infer_cpp_receiver_type`, case-insensitive).
const SOURCE_EXTENSIONS: [&str; 4] = ["c", "cc", "cpp", "cxx"];

pub(crate) fn is_c_family(language: Language) -> bool {
    matches!(language, Language::C | Language::Cpp)
}

/// A path receiver inference reads as a source's header: `.h`, `.hpp` or
/// `.hxx`, the spellings it substitutes.
pub(crate) fn is_header_path(path: &str) -> bool {
    path.ends_with(".h") || path.ends_with(".hpp") || path.ends_with(".hxx")
}

/// A written base reduced to the name an alias lookup reads: template
/// arguments dropped, the last `::` segment (`ns::Base<T>` → `Base`).
fn base_name(written: &str) -> String {
    let mut bare = String::with_capacity(written.len());
    let mut depth = 0usize;
    for c in written.chars() {
        match c {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ if depth == 0 => bare.push(c),
            _ => {}
        }
    }
    bare.rsplit("::")
        .find(|segment| !segment.trim().is_empty())
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// Whether `byte` is one of an ASCII name's (`[A-Za-z0-9_]`).
fn is_ascii_name(byte: u8) -> bool {
    byte == b'_' || byte.is_ascii_alphanumeric()
}

/// The length of the word character starting at byte `at` of `text`, when
/// one does: a word character as the resolver's `\w` reads one
/// ([`codegraph_resolve::name_matcher::is_regex_word_char`]). An ASCII byte
/// is read as such; a character outside ASCII is decoded only there, and a
/// byte inside one starts none.
fn word_char_at(text: &str, at: usize) -> Option<usize> {
    let byte = *text.as_bytes().get(at)?;
    if byte.is_ascii() {
        return is_ascii_name(byte).then_some(1);
    }
    let c = text.get(at..)?.chars().next()?;
    codegraph_resolve::name_matcher::is_regex_word_char(c).then(|| c.len_utf8())
}

/// [`word_char_at`] of the character ending at byte `end` of `text`.
fn word_char_before(text: &str, end: usize) -> Option<usize> {
    let byte = *text.as_bytes().get(end.checked_sub(1)?)?;
    if byte.is_ascii() {
        return is_ascii_name(byte).then_some(1);
    }
    let c = text.get(..end)?.chars().next_back()?;
    codegraph_resolve::name_matcher::is_regex_word_char(c).then(|| c.len_utf8())
}

/// How a scan reads the names a text writes: as the resolver's Unicode
/// `\w` does ([`word_char_at`]), or by ASCII bytes (`[A-Za-z0-9_]`), as its
/// ASCII readers do (the range-`for` type's `[A-Za-z_][0-9A-Za-z_:]*`, a
/// using-directive's plain names). The two read an ASCII text alike.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reading {
    Words,
    Ascii,
}

/// Where the name that ends at byte `end` of `text` starts, as `reading`
/// reads it, when one does: a run of word characters, or a run of ASCII
/// name bytes past the digits it starts with right after a character
/// outside ASCII, where the range-`for` type's `[A-Za-z_][0-9A-Za-z_:]*`,
/// with no left boundary, starts it (`ab` of `xé1ab`, none of `xé12`).
fn name_before(text: &str, end: usize, reading: Reading) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut start = end;
    match reading {
        Reading::Words => {
            while let Some(len) = word_char_before(text, start) {
                start -= len;
            }
        }
        Reading::Ascii => {
            while start > 0 && is_ascii_name(bytes[start - 1]) {
                start -= 1;
            }
            if start > 0 && !bytes[start - 1].is_ascii() {
                while start < end && bytes[start].is_ascii_digit() {
                    start += 1;
                }
            }
        }
    }
    (start < end).then_some(start)
}

/// Each run of word characters of `text` ([`word_char_at`]), as `(start,
/// end, whether it is all ASCII)`.
fn word_runs(text: &str) -> impl Iterator<Item = (usize, usize, bool)> + '_ {
    let mut at = 0usize;
    std::iter::from_fn(move || {
        while at < text.len() {
            let Some(len) = word_char_at(text, at) else {
                at += 1;
                continue;
            };
            let start = at;
            let mut ascii = len == 1;
            at += len;
            while let Some(len) = word_char_at(text, at) {
                ascii &= len == 1;
                at += len;
            }
            return Some((start, at, ascii));
        }
        None
    })
}

/// Each word of `text` as the resolver's `\w` reads one: a run of word
/// characters ([`word_char_at`]), any character outside it parting two
/// (`·`, a no-break space), but one starting with an ASCII digit (`0x1F`),
/// which no name is. A reference name's segments are these.
pub(crate) fn words(text: &str) -> impl Iterator<Item = &str> {
    word_runs(text)
        .filter(|&(start, _, _)| !text.as_bytes()[start].is_ascii_digit())
        .map(|(start, end, _)| &text[start..end])
}

/// Every name the resolver may read in `text`: each of its words
/// ([`words`]); in a word holding a character outside ASCII, each run of
/// ASCII name bytes (`Gr` and `e` of `Größe`), as a reading by ASCII bytes
/// takes a name (`[A-Za-z_][A-Za-z0-9_]*`), past the digits a run starts
/// with right after a character outside ASCII (`b` of `éaé1b`); and a word
/// that starts outside ASCII, or with a digit right after a character
/// outside ASCII, from its first ASCII letter or `_` on (`Größe` of
/// `ÖGröße`, `cd` of `x·1cd`), as receiver inference's declarator pattern
/// reads a type (`[A-Za-z_][\w:]*`, with no left boundary). In order of
/// where they start, a longer before a shorter. A word starting with a
/// digit at the text's start or after ASCII (a number, `0x1F`) is no name,
/// nor is a run it starts with; on an ASCII text the names are its words.
pub(crate) fn identifiers(text: &str) -> impl Iterator<Item = &str> {
    let bytes = text.as_bytes();
    // Whether the byte right before `at` is one outside ASCII.
    let after_outside = move |at: usize| at > 0 && !bytes[at - 1].is_ascii();
    let mut runs = word_runs(text);
    // A word read from its first ASCII letter or `_`: `(start, end)`.
    let mut suffix: Option<(usize, usize)> = None;
    // The ASCII runs left to read in a word outside ASCII: `(at, end)`.
    let mut inner: Option<(usize, usize)> = None;
    std::iter::from_fn(move || {
        loop {
            if let Some((start, end)) = suffix.take() {
                return Some(&text[start..end]);
            }
            if let Some((at, end)) = &mut inner {
                while *at < *end {
                    if !is_ascii_name(bytes[*at]) {
                        *at += 1;
                        continue;
                    }
                    let mut start = *at;
                    while *at < *end && is_ascii_name(bytes[*at]) {
                        *at += 1;
                    }
                    if bytes[start].is_ascii_digit() {
                        if !after_outside(start) {
                            continue;
                        }
                        while start < *at && bytes[start].is_ascii_digit() {
                            start += 1;
                        }
                    }
                    if start < *at {
                        return Some(&text[start..*at]);
                    }
                }
                inner = None;
            }
            let (start, end, ascii) = runs.next()?;
            let first = bytes[start];
            if !first.is_ascii() || (first.is_ascii_digit() && after_outside(start)) {
                // An ASCII part of a word outside ASCII is one of its runs.
                suffix = (start..end)
                    .find(|&at| bytes[at] == b'_' || bytes[at].is_ascii_alphabetic())
                    .filter(|&from| ascii || !text[from..end].is_ascii())
                    .map(|from| (from, end));
            }
            if !ascii {
                inner = Some((start, end));
            }
            if !first.is_ascii_digit() {
                return Some(&text[start..end]);
            }
        }
    })
}

/// Whether a name read at byte `at` of `bytes` may start there as the
/// resolver reads one: no ASCII name byte right before it, or, for a name
/// starting with an ASCII letter or `_`, digits back to a character outside
/// ASCII, past which receiver inference's declarator pattern
/// (`[A-Za-z_][\w:]*`) and the range-`for` type's ASCII one start a name
/// with no left boundary (`Größe` of `é1Größe`, `cd` of `x·1cd`, as
/// [`identifiers`] reads them).
fn name_starts_at(bytes: &[u8], at: usize) -> bool {
    let Some(before) = at.checked_sub(1) else {
        return true;
    };
    if !is_ascii_name(bytes[before]) {
        return true;
    }
    if !bytes
        .get(at)
        .is_some_and(|&byte| byte == b'_' || byte.is_ascii_alphabetic())
    {
        return false;
    }
    let digits = bytes[..at]
        .iter()
        .rev()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    digits > 0 && digits < at && !bytes[at - digits - 1].is_ascii()
}

fn mentions(text: &str, names: &HashSet<String>) -> bool {
    identifiers(text).any(|word| names.contains(word))
}

/// [`mentions`], a text holding none of a few names as bytes told at once:
/// a name the resolver reads is a run of the text's bytes, so a text writes
/// it only where it holds them.
fn may_mention(text: &str, names: &HashSet<String>) -> bool {
    !names.is_empty()
        && (names.len() > SCOPES_COMPARED || names.iter().any(|name| text.contains(name.as_str())))
        && mentions(text, names)
}

/// What an alias lookup reads of one file's declarations. Each list is a
/// sorted multiset.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct TypeSurface {
    /// `(qualified name, name, declaration)` of each alias.
    aliases: Vec<(String, String, String)>,
    /// `(kind, qualified name, name)` of each class, struct, union and enum.
    types: Vec<(&'static str, String, String)>,
    /// `(class qualified name, class name, base name)` of each base.
    bases: Vec<(String, String, String)>,
}

impl TypeSurface {
    fn note_node(&mut self, node: &Node) {
        if node.kind == NodeKind::TypeAlias {
            self.aliases.push((
                node.qualified_name.clone(),
                node.name.clone(),
                node.signature.clone().unwrap_or_default(),
            ));
        } else {
            self.types.push((
                node.kind.as_str(),
                node.qualified_name.clone(),
                node.name.clone(),
            ));
        }
    }

    fn note_base(&mut self, class: &Node, base: String) {
        self.bases
            .push((class.qualified_name.clone(), class.name.clone(), base));
    }

    fn sort(&mut self) {
        self.aliases.sort();
        self.types.sort();
        self.bases.sort();
    }

    /// `path`'s surface as the store holds it right after the file was
    /// re-extracted: its bases are all still unresolved references.
    fn of_file(store: &Store, path: &str) -> Result<Self> {
        let mut surface = Self::default();
        let mut classes = HashMap::new();
        for node in store.nodes_by_file_path(path)? {
            if is_c_family(node.language) && SURFACE_KINDS.contains(&node.kind) {
                surface.note_node(&node);
                classes.insert(node.id.clone(), node);
            }
        }
        for reference in store.unresolved_refs_by_file_path(path)? {
            if reference.reference_kind == EdgeKind::Extends
                && let Some(class) = classes.get(&reference.from_node_id)
            {
                surface.note_base(class, base_name(&reference.reference_name));
            }
        }
        surface.sort();
        Ok(surface)
    }
}

/// Every C/C++ file's type surface, read in one pass.
#[derive(Debug, Default)]
struct Snapshot {
    files: BTreeMap<String, TypeSurface>,
    /// Each class, struct, union and enum declaration by its qualified
    /// name.
    declarations: HashMap<String, Vec<Declaration>>,
    /// Each base a C/C++ class writes.
    derivations: Vec<Derivation>,
    /// The C/C++ type nodes and bases read ([`budget::read`]).
    rows: usize,
}

/// A base a C/C++ class writes, as the store holds it.
#[derive(Debug, Clone)]
struct Derivation {
    /// The deriving class's qualified name, name and file.
    class: String,
    class_name: String,
    file: String,
    /// The base's name.
    base_name: String,
    /// The class the base's edge reaches; `None` while it is unresolved.
    target: Option<String>,
    line: i64,
    col: i64,
}

/// A C/C++ class, struct, union or enum declaration.
#[derive(Debug, Clone)]
struct Declaration {
    file: String,
    /// Of C++ rather than C.
    cpp: bool,
    /// A class, struct or union.
    class_like: bool,
}

impl Snapshot {
    fn read(store: &Store) -> Result<Self> {
        let mut files: BTreeMap<String, TypeSurface> = BTreeMap::new();
        let mut nodes: HashMap<String, Node> = HashMap::new();
        let mut declarations: HashMap<String, Vec<Declaration>> = HashMap::new();
        for kind in SURFACE_KINDS {
            for node in store.nodes_by_kind(kind)? {
                if is_c_family(node.language) {
                    files
                        .entry(node.file_path.clone())
                        .or_default()
                        .note_node(&node);
                    if kind != NodeKind::TypeAlias {
                        declarations
                            .entry(node.qualified_name.clone())
                            .or_default()
                            .push(Declaration {
                                file: node.file_path.clone(),
                                cpp: node.language == Language::Cpp,
                                class_like: kind != NodeKind::Enum,
                            });
                    }
                    nodes.insert(node.id.clone(), node);
                }
            }
        }
        let mut derivations = Vec::new();
        for edge in store.edges_by_kind(EdgeKind::Extends)? {
            let Some(class) = nodes.get(&edge.source) else {
                continue;
            };
            let (base, target) = match nodes.get(&edge.target) {
                Some(target) => (target.name.clone(), target.qualified_name.clone()),
                None => match store.node_by_id(&edge.target)? {
                    Some(target) => (target.name, target.qualified_name),
                    None => continue,
                },
            };
            derivations.push(Derivation {
                class: class.qualified_name.clone(),
                class_name: class.name.clone(),
                file: class.file_path.clone(),
                base_name: base.clone(),
                target: Some(target),
                line: edge.line.unwrap_or(0),
                col: edge.col.unwrap_or(0),
            });
            files
                .entry(class.file_path.clone())
                .or_default()
                .note_base(class, base);
        }
        for reference in store.unresolved_refs_of_kind(EdgeKind::Extends)? {
            if let Some(class) = nodes.get(&reference.from_node_id) {
                derivations.push(derivation_of_ref(class, &reference));
                files
                    .entry(class.file_path.clone())
                    .or_default()
                    .note_base(class, base_name(&reference.reference_name));
            }
        }
        for surface in files.values_mut() {
            surface.sort();
        }
        let rows = nodes.len() + derivations.len();
        Ok(Self {
            files,
            declarations,
            derivations,
            rows,
        })
    }
}

/// An unresolved base `reference` of `class`.
fn derivation_of_ref(class: &Node, reference: &codegraph_core::types::UnresolvedRef) -> Derivation {
    Derivation {
        class: class.qualified_name.clone(),
        class_name: class.name.clone(),
        file: class.file_path.clone(),
        base_name: base_name(&reference.reference_name),
        target: None,
        line: reference.line,
        col: reference.col,
    }
}

/// The bases the classes of changed `path` write, right after it was
/// re-extracted: all still unresolved.
fn derivations_of_file(store: &Store, path: &str) -> Result<Vec<Derivation>> {
    let classes: HashMap<String, Node> = store
        .nodes_by_file_path(path)?
        .into_iter()
        .filter(|node| is_c_family(node.language) && SURFACE_KINDS.contains(&node.kind))
        .map(|node| (node.id.clone(), node))
        .collect();
    Ok(store
        .unresolved_refs_by_file_path(path)?
        .iter()
        .filter(|reference| reference.reference_kind == EdgeKind::Extends)
        .filter_map(|reference| {
            classes
                .get(&reference.from_node_id)
                .map(|class| derivation_of_ref(class, reference))
        })
        .collect())
}

/// The base written at `line` (1-based) and byte column `col` of `text`
/// (`ns::Base` of `public ns::Base<T>`), its template arguments left out.
#[cfg(test)]
fn base_written_at(text: &str, line: i64, col: i64) -> Option<String> {
    base_written_in(
        text.split('\n')
            .nth(usize::try_from(line).ok()?.checked_sub(1)?)?,
        col,
    )
}

/// [`base_written_at`] of the base at byte column `col` of the line `line`.
fn base_written_in(line: &str, col: i64) -> Option<String> {
    let rest = line.get(usize::try_from(col).ok()?..)?;
    let bytes = rest.as_bytes();
    let is_name = |byte: u8| byte == b'_' || byte.is_ascii_alphanumeric();
    let mut at = 0usize;
    let mut path = String::new();
    loop {
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        if rest[at..].starts_with("::") {
            path.push_str("::");
            at += 2;
            continue;
        }
        let start = at;
        while at < bytes.len() && is_name(bytes[at]) {
            at += 1;
        }
        if start == at {
            break;
        }
        path.push_str(&rest[start..at]);
        let mut next = at;
        while next < bytes.len() && bytes[next].is_ascii_whitespace() {
            next += 1;
        }
        // A template's member (`Base<T>::Inner`): none told here.
        if rest[next..].starts_with('<') {
            let mut depth = 0usize;
            for (offset, byte) in rest[next..].bytes().enumerate() {
                match byte {
                    b'<' => depth += 1,
                    b'>' => {
                        depth -= 1;
                        if depth == 0 {
                            let past = rest[next + offset + 1..].trim_start();
                            if past.starts_with("::") {
                                return None;
                            }
                            break;
                        }
                    }
                    _ => {}
                }
            }
            break;
        }
        if !rest[next..].starts_with("::") {
            break;
        }
        at = next;
    }
    let last = path.rsplit("::").next().unwrap_or_default();
    (!last.is_empty()).then_some(path)
}

/// A base's file as the declared-type lane reads it for its bases: its
/// text, where each of its lines starts, and its usings, read once for all
/// of them.
struct BaseText {
    text: String,
    starts: Vec<usize>,
    usings: std::cell::OnceCell<Usings>,
}

impl BaseText {
    fn of(text: String) -> Self {
        step!(text.len());
        let starts = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(at, _)| at + 1))
            .collect();
        Self {
            text,
            starts,
            usings: std::cell::OnceCell::new(),
        }
    }

    /// Line `line` (1-based), as `split('\n')` parts the text.
    fn line(&self, line: i64) -> Option<&str> {
        let index = usize::try_from(line).ok()?.checked_sub(1)?;
        let start = *self.starts.get(index)?;
        let end = self
            .starts
            .get(index + 1)
            .map_or(self.text.len(), |next| next - 1);
        Some(&self.text[start..end])
    }
}

/// What one sync changed that C/C++ resolution in other files reads.
#[derive(Debug, Default)]
pub(crate) struct CppChanges {
    /// Every C/C++ file's surface before the sync first changed a C/C++
    /// file.
    snapshot: Option<Snapshot>,
    /// Each changed file that is, or was, C or C++, with its surface after
    /// the change (empty once removed or no longer C/C++).
    after: BTreeMap<String, TypeSurface>,
    /// Every changed path a source's receiver inference may read as its
    /// header.
    headers: BTreeSet<String>,
    /// Each changed C/C++ file's methods before its first change and after
    /// its last, as `(owner's qualified name, method name)`.
    methods_before: BTreeMap<String, BTreeSet<(String, String)>>,
    methods_after: BTreeMap<String, BTreeSet<(String, String)>>,
    /// Each changed C/C++ file's `(owner's qualified name, name)` of every
    /// node inside another, before its first change and after its last.
    members_before: BTreeMap<String, Vec<(String, String)>>,
    members_after: BTreeMap<String, Vec<(String, String)>>,
    /// The bases each changed C/C++ file's classes write after its change.
    derivations_after: BTreeMap<String, Vec<Derivation>>,
    /// What the changed files held for their namespace rows (W4-CPP-07).
    pub(crate) namespaces: crate::cpp_namespace_rows::NamespaceChanges,
    /// The nodes and bases read for all of that, which the lanes' budget
    /// counts as read ([`budget::read`]).
    rows: usize,
}

impl CppChanges {
    /// The budget of the sync's lanes ([`budget`]), opened before the first
    /// of them runs, with what the changes read counted as read.
    pub(crate) fn budget(&self) -> budget::Scope {
        budget::Scope::begin(self.rows)
    }

    /// Before `path` changes: take the snapshot on the batch's first C/C++
    /// change. `c_family` is whether the file is C or C++ before or after it.
    pub(crate) fn before_change(
        &mut self,
        store: &Store,
        path: &str,
        c_family: bool,
    ) -> Result<()> {
        if is_header_path(path) {
            self.headers.insert(path.to_string());
        }
        if c_family && self.snapshot.is_none() {
            let snapshot = Snapshot::read(store)?;
            self.rows += snapshot.rows;
            self.snapshot = Some(snapshot);
        }
        if c_family && !self.methods_before.contains_key(path) {
            let (methods, members) = members_of_file(store, path)?;
            self.rows += members.len();
            self.methods_before.insert(path.to_string(), methods);
            self.members_before.insert(path.to_string(), members);
        }
        Ok(())
    }

    /// After `path` changed (or left the index): record its surface.
    /// `c_family` is as in [`Self::before_change`]; `present` is whether the
    /// file is still indexed as C or C++.
    pub(crate) fn after_change(
        &mut self,
        store: &Store,
        path: &str,
        c_family: bool,
        present: bool,
    ) -> Result<()> {
        if c_family {
            let surface = if present {
                TypeSurface::of_file(store, path)?
            } else {
                TypeSurface::default()
            };
            self.rows += surface.aliases.len() + surface.types.len() + surface.bases.len();
            self.after.insert(path.to_string(), surface);
            let (methods, members) = if present {
                members_of_file(store, path)?
            } else {
                (BTreeSet::new(), Vec::new())
            };
            self.rows += members.len();
            self.methods_after.insert(path.to_string(), methods);
            self.members_after.insert(path.to_string(), members);
            let derivations = if present {
                derivations_of_file(store, path)?
            } else {
                Vec::new()
            };
            self.rows += derivations.len();
            self.derivations_after.insert(path.to_string(), derivations);
        }
        Ok(())
    }

    /// The methods the changed files gained, by name, each with the
    /// qualified names of the classes that gained it.
    fn gained_methods(&self) -> BTreeMap<String, BTreeSet<String>> {
        let before: BTreeSet<&(String, String)> = self.methods_before.values().flatten().collect();
        let mut gained: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (owner, method) in self.methods_after.values().flatten() {
            if !before.contains(&(owner.clone(), method.clone())) {
                gained
                    .entry(method.clone())
                    .or_default()
                    .insert(owner.clone());
            }
        }
        gained
    }

    /// Whether `path` may use a namespace opener or closer, before or after
    /// the sync's change to it.
    fn may_use_namespace_macros(&self, store: &Store, path: &str) -> Result<bool> {
        match self.namespaces.may_use_macros(path) {
            Some(uses) => Ok(uses),
            None => crate::cpp_namespace_rows::row_uses_macros(store, path),
        }
    }

    /// What the names lane reads of the changed surfaces: the names whose
    /// mentions it re-resolves whole (see the module documentation), every
    /// alias the lookup may see, before the change and now, as `(qualified
    /// name, name, declaration)`, and `(qualified name, name, file, came)` of
    /// each type that came or went.
    fn name_lane(&self, snapshot: &Snapshot, store: &Store) -> Result<NameLane> {
        let empty = TypeSurface::default();
        let mut aliases_changed = HashSet::new();
        let mut types_changed = HashSet::new();
        // `(qualified name, name, file, came)` of each type that came or went.
        let mut changed_types: BTreeSet<(String, String, String, bool)> = BTreeSet::new();
        let mut classes_changed = HashSet::new();
        for (path, after) in &self.after {
            let before = snapshot.files.get(path).unwrap_or(&empty);
            for (_, name, _) in symmetric_difference(&before.aliases, &after.aliases) {
                aliases_changed.insert(name.clone());
            }
            for item in symmetric_difference(&before.types, &after.types) {
                let (_, qualified, name) = item;
                types_changed.insert(name.clone());
                // A surface's types are sorted ([`TypeSurface::sort`]).
                step!(1);
                let came = after.types.binary_search(item).is_ok();
                changed_types.insert((qualified.clone(), name.clone(), path.clone(), came));
            }
            let bases = |surface: &TypeSurface| {
                let mut by_class: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
                for (qualified, name, base) in &surface.bases {
                    by_class
                        .entry((qualified.clone(), name.clone()))
                        .or_default()
                        .push(base.clone());
                }
                by_class
            };
            let (old, new) = (bases(before), bases(after));
            for (class, old_bases) in &old {
                if new.get(class) != Some(old_bases) {
                    classes_changed.insert(class.1.clone());
                }
            }
            for (class, new_bases) in &new {
                if old.get(class) != Some(new_bases) {
                    classes_changed.insert(class.1.clone());
                }
            }
        }
        // Every alias the lookup may see, before the change and now, as
        // `(qualified name, name, declaration)`.
        let mut aliases: Vec<(String, String, String)> = snapshot
            .files
            .values()
            .flat_map(|surface| surface.aliases.iter())
            .cloned()
            .collect();
        let alias_nodes = store.nodes_by_kind(NodeKind::TypeAlias)?;
        budget::read(alias_nodes.len());
        for node in alias_nodes {
            if is_c_family(node.language) {
                aliases.push((
                    node.qualified_name,
                    node.name,
                    node.signature.unwrap_or_default(),
                ));
            }
        }
        aliases.sort();
        aliases.dedup();
        let alias_names: HashSet<&str> = aliases.iter().map(|(_, name, _)| name.as_str()).collect();
        let mut names: HashSet<String> = aliases_changed;
        names.extend(
            types_changed
                .iter()
                .filter(|name| alias_names.contains(name.as_str()))
                .cloned(),
        );
        // A class whose bases changed, and every class deriving from it.
        let mut derivations: Vec<(String, String)> = snapshot
            .files
            .values()
            .chain(self.after.values())
            .flat_map(|surface| surface.bases.iter())
            .map(|(_, class, base)| (class.clone(), base.clone()))
            .collect();
        derivations.sort();
        derivations.dedup();
        // Each class deriving from one, found by its base's name, once.
        let mut by_base: HashMap<&str, Vec<&str>> = HashMap::new();
        for (class, base) in &derivations {
            step!(1);
            by_base
                .entry(base.as_str())
                .or_default()
                .push(class.as_str());
        }
        let mut classes = classes_changed;
        let mut deriving: Vec<String> = classes.iter().cloned().collect();
        while let Some(base) = deriving.pop() {
            for &class in by_base.get(base.as_str()).into_iter().flatten() {
                step!(1);
                if classes.insert(class.to_string()) {
                    deriving.push(class.to_string());
                }
            }
        }
        names.extend(classes);
        // Close over the aliases whose declarations mention a touched name.
        close_over_aliases(&mut names, &aliases);
        Ok(NameLane {
            names,
            aliases,
            changed_types,
        })
    }

    /// The names that became, or stopped being, a segment of some C/C++
    /// type's qualified name (`absl` once `absl::Cord` comes, the project's
    /// only type under it): a type written under a namespace the project
    /// declares no type in is from outside it, and a call on one reaches no
    /// project method (`cpp_project_scope_names`, upstream #2532
    /// `isCppOutsideQualifiedType`), so every reading that writes such a name
    /// may now come out otherwise. Read from the snapshot's surfaces and the
    /// changed files' new ones: each name of the changed files' types and
    /// aliases before or after, not in both, that no unchanged file's type or
    /// alias has. The unchanged files are read only when the changed files'
    /// names differ.
    pub(crate) fn flipped_scope_names(&self) -> HashSet<String> {
        let Some(snapshot) = &self.snapshot else {
            return HashSet::new();
        };
        let segments = |surface: &TypeSurface, out: &mut HashSet<String>| {
            for qualified in surface
                .aliases
                .iter()
                .map(|(qualified, _, _)| qualified)
                .chain(surface.types.iter().map(|(_, qualified, _)| qualified))
            {
                for segment in qualified.split("::") {
                    if !segment.is_empty() && !out.contains(segment) {
                        out.insert(segment.to_string());
                    }
                }
            }
        };
        let (mut before, mut after) = (HashSet::new(), HashSet::new());
        for (path, surface) in &self.after {
            if let Some(old) = snapshot.files.get(path) {
                segments(old, &mut before);
            }
            segments(surface, &mut after);
        }
        if before == after {
            return HashSet::new();
        }
        let mut unchanged = HashSet::new();
        for (path, surface) in &snapshot.files {
            if !self.after.contains_key(path) {
                segments(surface, &mut unchanged);
            }
        }
        before
            .symmetric_difference(&after)
            .filter(|name| !unchanged.contains(*name))
            .cloned()
            .collect()
    }

    /// The names of the classes that gained a method a waiting C/C++ call
    /// names, closed over every class deriving from one by its base's name
    /// and every alias whose declaration writes one, as
    /// [`Self::reached_files`] closes them ([`close_over_joins`]): a call on
    /// a data member, a member chain or a return type of such a class, or of
    /// a class inheriting the method, waits unresolved while the class
    /// surely lacks the method (upstream #2530), and the sync's retry by a
    /// name's tail takes at most a ceiling of such calls, so the readings
    /// writing the class are followed instead ([`crate::cpp_member_rows`]).
    /// Empty when no class gained a method, or none is waited on.
    pub(crate) fn gained_classes_waited_on(&self, store: &Store) -> Result<HashSet<String>> {
        let mut names = HashSet::new();
        let Some(snapshot) = &self.snapshot else {
            return Ok(names);
        };
        let gained = self.gained_methods();
        if gained.is_empty() {
            return Ok(names);
        }
        let methods: Vec<String> = gained.keys().cloned().collect();
        let waiting = store.unresolved_refs_by_name_tails(&methods, usize::MAX)?;
        budget::read(waiting.len());
        for reference in waiting {
            if !is_c_family(reference.language) || reference.reference_kind != EdgeKind::Calls {
                continue;
            }
            let tail = codegraph_store::reference_name_tail(
                &reference.reference_name,
                reference.reference_kind,
            );
            for owner in gained.get(&tail).into_iter().flatten() {
                let name = owner.rsplit("::").next().unwrap_or(owner);
                if !names.contains(name) {
                    names.insert(name.to_string());
                }
            }
        }
        if !names.is_empty() {
            let mut aliases: Vec<(String, String, String)> = snapshot
                .files
                .values()
                .chain(self.after.values())
                .flat_map(|surface| surface.aliases.iter())
                .cloned()
                .collect();
            aliases.sort();
            aliases.dedup();
            let bases: Vec<&Derivation> = snapshot
                .derivations
                .iter()
                .chain(self.derivations_after.values().flatten())
                .collect();
            let joins = Joins::of(&bases, &aliases);
            let mut reached: HashSet<&str> = names.iter().map(String::as_str).collect();
            close_over_joins(&mut reached, &joins);
            names = reached.into_iter().map(str::to_string).collect();
        }
        Ok(names)
    }

    /// Each C/C++ class, struct or union qualified name declared in two
    /// files or more, before the change or after it, with those files.
    pub(crate) fn namesake_classes(&self) -> BTreeMap<String, BTreeSet<String>> {
        let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let Some(snapshot) = &self.snapshot else {
            return out;
        };
        for (qualified, declarations) in &snapshot.declarations {
            let files: BTreeSet<String> = declarations
                .iter()
                .filter(|declaration| declaration.class_like)
                .map(|declaration| declaration.file.clone())
                .collect();
            if !files.is_empty() {
                out.insert(qualified.clone(), files);
            }
        }
        for (path, surface) in &self.after {
            for (kind, qualified, _) in &surface.types {
                if *kind != NodeKind::Enum.as_str() {
                    out.entry(qualified.clone())
                        .or_default()
                        .insert(path.clone());
                }
            }
        }
        out.retain(|_, files| files.len() >= 2);
        out
    }

    /// `names` with the names of the bases the classes of those names derive
    /// from, by the bases' names, before the change and after it, four bases
    /// deep: a member lookup walks that far.
    pub(crate) fn with_bases(&self, names: &HashSet<String>) -> HashSet<String> {
        let mut out = names.clone();
        let Some(snapshot) = &self.snapshot else {
            return out;
        };
        if names.is_empty() {
            return out;
        }
        let mut bases_of: HashMap<&str, Vec<&str>> = HashMap::new();
        for derivation in snapshot
            .derivations
            .iter()
            .chain(self.derivations_after.values().flatten())
        {
            bases_of
                .entry(derivation.class_name.as_str())
                .or_default()
                .push(derivation.base_name.as_str());
        }
        let mut frontier: Vec<String> = names.iter().cloned().collect();
        for _ in 0..4 {
            let mut next = Vec::new();
            for name in &frontier {
                for &base in bases_of.get(name.as_str()).into_iter().flatten() {
                    if out.insert(base.to_string()) {
                        next.push(base.to_string());
                    }
                }
            }
            frontier = next;
        }
        out
    }

    /// The names the name lane seeds from the changed surfaces (an alias
    /// that changed, a class whose bases changed and every class deriving
    /// from it), with every type that came or went, by its name: what a
    /// reading that writes one of them, or a member of a class of one, may now
    /// look up otherwise ([`crate::cpp_member_rows`]). A class's inherited
    /// member is read through a type that some text writes, a declaration, a
    /// return type, a member's or an alias's, so a base's name adds nothing.
    pub(crate) fn changed_names(&self, store: &Store) -> Result<HashSet<String>> {
        let Some(snapshot) = &self.snapshot else {
            return Ok(HashSet::new());
        };
        let NameLane {
            mut names,
            changed_types,
            ..
        } = self.name_lane(snapshot, store)?;
        names.extend(changed_types.into_iter().map(|(_, name, _, _)| name));
        Ok(names)
    }

    /// The names a changed surface touches: see the module documentation.
    fn touched_names(
        &self,
        store: &Store,
        read: impl Fn(&str) -> Option<String>,
    ) -> Result<Touched> {
        let Some(snapshot) = &self.snapshot else {
            return Ok(Touched::default());
        };
        let NameLane {
            names,
            aliases,
            changed_types,
        } = self.name_lane(snapshot, store)?;
        let alias_names: HashSet<&str> = aliases.iter().map(|(_, name, _)| name.as_str()).collect();
        // What the class lookups read besides: every class, struct, union
        // and enum declaration of the files the sync left alone, every
        // qualified name a type has (a type nested in one is not narrowed),
        // every alias name, and the namespace aliases.
        let unchanged: HashMap<String, Vec<Declaration>> = snapshot
            .declarations
            .iter()
            .filter_map(|(qualified, declarations)| {
                let kept: Vec<Declaration> = declarations
                    .iter()
                    .filter(|declaration| !self.after.contains_key(&declaration.file))
                    .cloned()
                    .collect();
                (!kept.is_empty()).then(|| (qualified.clone(), kept))
            })
            .collect();
        let type_names: HashSet<&str> = snapshot
            .files
            .values()
            .chain(self.after.values())
            .flat_map(|surface| surface.types.iter())
            .map(|(_, qualified, _)| qualified.as_str())
            .collect();
        let unchanged_names: HashSet<String> = unchanged.keys().cloned().collect();
        // Whether a target is narrowable, and whether its file may put a
        // namespace macro's prefix in front of its qualified name, which a
        // qualified name's lookup reads (`fmt::detail::buffer`).
        let is_narrowable =
            |qualified: &str, files: &[&str], duplicates: bool| -> Result<(bool, bool)> {
                let mut macro_prefixed = false;
                for file in files {
                    macro_prefixed |= self.may_use_namespace_macros(store, file)?;
                }
                let narrowable = !(qualified.is_empty()
                    || qualified.bytes().any(|byte| {
                        !(byte == b'_' || byte == b':' || byte.is_ascii_alphanumeric())
                    })
                    || qualified.contains("anonymous")
                    || type_names.contains(parent_scope(qualified))
                    || (duplicates && unchanged_names.contains(qualified)));
                Ok((narrowable, macro_prefixed))
            };
        let gained_methods = self.gained_methods();
        let mut namespace_aliases = HashSet::new();
        if !changed_types.is_empty() || !gained_methods.is_empty() {
            namespace_aliases = crate::cpp_namespace_rows::row_alias_names(store)?;
            budget::read(namespace_aliases.len());
            namespace_aliases.extend(self.namespaces.new_alias_names().map(str::to_string));
        }
        let lookups = Lookups {
            unchanged,
            alias_names: alias_names.iter().map(|name| (*name).to_string()).collect(),
            namespace_aliases,
            ..Lookups::default()
        };
        // Every base the classes write, before the change and after it.
        let bases: Vec<&Derivation> = snapshot
            .derivations
            .iter()
            .chain(self.derivations_after.values().flatten())
            .collect();
        // What the closures join through, built once for all of them.
        let joins = Joins::of(&bases, &aliases);
        // A type that came or went under any name, with the classes deriving
        // from it (whose base's lookup may find it, or no longer) and the
        // aliases naming it.
        let mut declared = Seeds::default();
        // Each file's members by owner, before the change and after it, read
        // once for all the types the file declares.
        let mut owners: HashMap<(bool, &str), BTreeMap<&str, Vec<&str>>> = HashMap::new();
        for (qualified, name, file, came) in &changed_types {
            let (narrowable, macro_prefixed) = is_narrowable(qualified, &[file.as_str()], true)?;
            let held = if *came {
                &self.members_after
            } else {
                &self.members_before
            };
            let by_owner = owners
                .entry((*came, file.as_str()))
                .or_insert_with(|| members_by_owner(held.get(file).map_or(&[][..], Vec::as_slice)));
            let members = members_of_type(by_owner, qualified);
            declared
                .targets
                .entry(name.clone())
                .or_default()
                .push(Target {
                    qualified: qualified.clone(),
                    files: DeclaringFiles::of(vec![file.clone()]),
                    narrowable,
                    macro_prefixed,
                    came: *came,
                    members,
                });
        }
        // Each base's file read once for all its bases ([`BaseText`]).
        let mut base_texts: HashMap<String, Option<BaseText>> = HashMap::new();
        declared.close_with(&joins, Some(&lookups), &mut |targets, base| {
            step!(1);
            if targets.targets.is_empty() {
                return false;
            }
            // A base whose edge reaches a type of its name, or reaches
            // nothing; once a type comes, one that may find it instead.
            if targets.wide
                || base
                    .target
                    .as_deref()
                    .is_none_or(|reached| targets.qualified.contains(reached))
            {
                return true;
            }
            let came = targets.came();
            if came.all.is_empty() {
                return false;
            }
            if !base_texts.contains_key(&base.file) {
                let text = read(&base.file).map(BaseText::of);
                base_texts.insert(base.file.clone(), text);
            }
            let Some(text) = &base_texts[&base.file] else {
                return true;
            };
            // What the text writes at the base's column, when it names the
            // base the store holds (a parser's recovery may name another).
            let Some(written) = text
                .line(base.line)
                .and_then(|line| {
                    budget::charge(line.len());
                    base_written_in(line, base.col)
                })
                .filter(|written| base_name(written) == base.base_name)
            else {
                return true;
            };
            lookups.may_find_any(
                came,
                &written,
                parent_scope(&base.class),
                &base.file,
                base.line,
                text.usings.get_or_init(|| usings_of(&text.text)),
                Some(base.class.as_str()),
            )
        });
        // A class that gained a method, with the classes deriving from it
        // (whose base edges reach it: a base the index doesn't link is one
        // no method walk follows) and the aliases naming them.
        // Each class read once for every method it gained: the files
        // declaring it (the changed files' by their types, indexed once) and
        // its lookup flags.
        let mut after_types: HashMap<&str, Vec<&str>> = HashMap::new();
        for (path, surface) in &self.after {
            for (_, qualified, _) in &surface.types {
                step!(1);
                after_types
                    .entry(qualified.as_str())
                    .or_default()
                    .push(path.as_str());
            }
        }
        let mut owner_targets: HashMap<String, (String, Target)> = HashMap::new();
        // The methods one set of classes gained share one closure of their
        // seeds, and its open names.
        let mut by_owners: BTreeMap<BTreeSet<String>, Vec<String>> = BTreeMap::new();
        for (method, owners) in gained_methods {
            step!(1);
            by_owners.entry(owners).or_default().push(method);
        }
        let mut gained: BTreeMap<String, Seeds> = BTreeMap::new();
        // A base joins a gained class's seeds when its edge reaches the
        // class (a base the index doesn't link is one no method walk
        // follows), or a target of its name is no narrowable one.
        let mut gained_joins = |targets: &NameTargets<'_>, base: &Derivation| {
            step!(1);
            targets.wide
                || base
                    .target
                    .as_deref()
                    .is_some_and(|reached| targets.qualified.contains(reached))
        };
        // Each class's closure, read once for every set of classes it is
        // in ([`ClassClosure`]).
        let mut closures = GainedClosures::new(&joins);
        for (owners, methods) in by_owners {
            let mut seeds = Seeds::default();
            for owner in &owners {
                step!(1);
                if !owner_targets.contains_key(owner) {
                    let mut files: Vec<String> = snapshot
                        .declarations
                        .get(owner)
                        .into_iter()
                        .flatten()
                        .map(|declaration| declaration.file.clone())
                        .collect();
                    files.extend(
                        after_types
                            .get(owner.as_str())
                            .into_iter()
                            .flatten()
                            .map(|path| (*path).to_string()),
                    );
                    let files = DeclaringFiles::of(files);
                    let file_names: Vec<&str> = files.iter().map(String::as_str).collect();
                    let (narrowable, macro_prefixed) = is_narrowable(owner, &file_names, false)?;
                    let name = owner.rsplit("::").next().unwrap_or(owner).to_string();
                    // The class's files, kept once for every set of classes
                    // and every method it is in. Its own target holds what
                    // its node's row holds, as the rows read hold it.
                    count_kept(files.kept_bytes());
                    let target = Target {
                        qualified: owner.clone(),
                        files,
                        narrowable,
                        macro_prefixed,
                        came: true,
                        members: BTreeSet::new(),
                    };
                    owner_targets.insert(owner.clone(), (name, target));
                }
                let (name, target) = &owner_targets[owner];
                // A copy for the set, the files shared: no more than its
                // methods' copies below, each set gaining one at least.
                seeds
                    .targets
                    .entry(name.clone())
                    .or_default()
                    .push(target.clone());
            }
            let classes: Vec<(&str, &Target)> = owners
                .iter()
                .map(|owner| {
                    let (name, target) = &owner_targets[owner];
                    (name.as_str(), target)
                })
                .collect();
            match closures.open_of(&classes, &mut gained_joins) {
                Some(open) => seeds.open = open,
                None => {
                    seeds.close_with(&joins, None, &mut gained_joins);
                }
            }
            for method in methods {
                // A name past an owner reaches a member of its last name only
                // (`Foo::Make`): the method it gained. The method's seeds
                // share the set's open names (a few closures).
                count_kept(ENTRY * seeds.open.parts.len());
                let members: BTreeSet<String> = [method.clone()].into();
                let targets = seeds
                    .targets
                    .iter()
                    .map(|(name, targets)| {
                        let targets = targets
                            .iter()
                            .map(|target| {
                                step!(1);
                                // Its name and its member; the files shared.
                                count_kept(target.qualified.len() + method.len() + ENTRY);
                                Target {
                                    members: members.clone(),
                                    ..target.clone()
                                }
                            })
                            .collect();
                        (name.clone(), targets)
                    })
                    .collect();
                gained.insert(
                    method,
                    Seeds {
                        targets,
                        open: seeds.open.clone(),
                        qualified: std::sync::OnceLock::new(),
                    },
                );
            }
        }
        #[cfg(test)]
        {
            let mut lists = HashSet::new();
            let held: usize = gained
                .values()
                .flat_map(|seeds| seeds.targets.values().flatten())
                .filter(|target| lists.insert(target.files.identity()))
                .map(|target| target.files.kept_bytes())
                .sum();
            GAINED_HELD.with(|counted| counted.set(counted.get().saturating_add(held)));
        }
        Ok(Touched {
            names,
            declared,
            gained,
            lookups,
        })
    }

    /// The unchanged files this sync must re-resolve: every indexed C/C++
    /// file whole on `bootstrap`, otherwise the lanes of the module
    /// documentation, the name lane also taking the namespace rows'
    /// `namespace_names`. `reindexed` files resolve anyway and are left out.
    ///
    /// `stored_refs` says whether the declared-type lane's sites of a file
    /// come from its stored references (`cpp_declared_type_sites`), which
    /// the lane's file-level test then reads ([`Seeds::refs_may_change`]).
    /// `data_only`: the member-row seeds only a data member's entries gave
    /// ([`crate::cpp_member_rows::SeedReadings`]).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn dependent_files(
        &self,
        store: &Store,
        project_root: &Path,
        max_file_size: u64,
        reindexed: &HashSet<String>,
        bootstrap: bool,
        namespace_names: &HashSet<String>,
        member_names: &HashSet<String>,
        data_only: &HashSet<String>,
        stored_refs: &dyn Fn(&str) -> bool,
    ) -> Result<CppDependents> {
        if !bootstrap
            && self.headers.is_empty()
            && self.snapshot.is_none()
            && namespace_names.is_empty()
            && member_names.is_empty()
        {
            return Ok(CppDependents::default());
        }
        let files = store.all_files()?;
        let mut out = BTreeSet::new();
        let mut declared = Seeds::default();
        let mut lookups = Lookups::default();
        let mut reads = BTreeMap::new();
        let mut gained_sites = BTreeMap::new();
        let mut member_sites = BTreeMap::new();
        let mut member_read = (0, 0);
        if bootstrap {
            out.extend(
                files
                    .iter()
                    .filter(|file| is_c_family(file.language))
                    .map(|file| file.path.clone()),
            );
        } else {
            let sources = same_stem_sources(files.iter().map(|file| file.path.as_str()));
            for header in &self.headers {
                out.extend(
                    sources
                        .get(header_stem(header))
                        .into_iter()
                        .flatten()
                        .cloned(),
                );
            }
            // A file's text, and the same with its bytes counted once as read.
            let read_text = |path: &str| match read_stored_source(project_root, path, max_file_size)
            {
                Ok((_, SourceText::Text(text))) => Some(text),
                _ => None,
            };
            let read = |path: &str| {
                let text = read_text(path)?;
                budget::read_file(path, text.len());
                Some(text)
            };
            let lanes = budget::within(|| -> Result<Lanes> {
                let touched = self.touched_names(store, read)?;
                let mut names = touched.names;
                names.extend(namespace_names.iter().cloned());
                let mut declared = touched.declared;
                // A name that became, or stopped being, one of the project's
                // scopes: every mention counts, a receiver whose declaration
                // writes it re-resolves at its sites.
                let scopes = self.flipped_scope_names();
                if !scopes.is_empty() {
                    step!(scopes.len());
                    count_kept(scopes.iter().map(|name| name.len() + ENTRY).sum::<usize>());
                    declared.open.parts.push(Arc::new(scopes));
                }
                let lookups = touched.lookups;
                let declared_names = declared.names();
                #[cfg(test)]
                tests::LAST_NAMES.with(|last| {
                    let mut sorted: Vec<String> = names.iter().cloned().collect();
                    sorted.sort();
                    *last.borrow_mut() = Some(sorted);
                });
                let mut whole = BTreeSet::new();
                // The texts of the files mentioning a declared type's name, for
                // the declared-type lane.
                let mut mentioning: BTreeMap<String, String> = BTreeMap::new();
                // The texts of the files writing a member-row seed, for the
                // member-site lane.
                let mut member_texts: BTreeMap<String, String> = BTreeMap::new();
                // Many names are read in one pass over a text's names.
                let writes_declared = |text: &str| {
                    if declared_names.len() <= SCOPES_COMPARED {
                        declared_names.iter().any(|name| writes_name(text, name))
                    } else {
                        mentions(text, &declared_names)
                    }
                };
                if !names.is_empty() || !declared_names.is_empty() || !member_names.is_empty() {
                    let candidates: Vec<&str> = files
                        .iter()
                        .filter(|file| {
                            (is_c_family(file.language) || is_header_path(&file.path))
                                && !reindexed.contains(&file.path)
                        })
                        .map(|file| file.path.as_str())
                        .collect();
                    // Read a batch at a time on the pool, with whether each
                    // text writes a member-row seed, then told in order here,
                    // each counted as read as it is told.
                    let batches = candidates.chunks(TEXTS_READ_AT_ONCE).flat_map(|batch| {
                        let texts: Vec<Option<(String, bool)>> = batch
                            .par_iter()
                            .map(|path| {
                                read_text(path).map(|text| {
                                    let writes = may_mention(&text, member_names);
                                    (text, writes)
                                })
                            })
                            .collect();
                        batch.iter().copied().zip(texts)
                    });
                    for (path, text) in batches {
                        let Some((text, writes_member)) = text else {
                            continue;
                        };
                        budget::read_file(path, text.len());
                        budget::charge(text.len());
                        if writes_member {
                            count_kept(text.len());
                            member_texts.insert(path.to_string(), text.clone());
                        }
                        if !names.is_empty() && mentions(&text, &names) {
                            whole.insert(path.to_string());
                            if is_header_path(path) {
                                whole.extend(
                                    sources
                                        .get(header_stem(path))
                                        .into_iter()
                                        .flatten()
                                        .cloned(),
                                );
                            }
                        } else if writes_declared(&text) {
                            count_kept(text.len());
                            mentioning.insert(path.to_string(), text);
                        }
                    }
                }
                whole.extend(out.iter().cloned());
                let reads = declared_type_reads(
                    store,
                    &mentioning,
                    &sources,
                    &whole,
                    &declared,
                    &lookups,
                    stored_refs,
                    read,
                )?;
                let gained_sites = gained_method_sites(store, &touched.gained, &lookups, read)?;
                let mut member_read = (0, 0);
                let member_sites = member_row_sites(
                    store,
                    &member_texts,
                    member_names,
                    data_only,
                    stored_refs,
                    &mut whole,
                    &mut member_read,
                )?;
                Ok(Lanes {
                    whole,
                    reads,
                    declared,
                    lookups,
                    gained_sites,
                    member_sites,
                    member_read,
                })
            });
            match lanes {
                Ok(lanes) => {
                    let lanes = lanes?;
                    // Every file the lanes send, by its sites or whole, is
                    // one the budget's fallback sends whole.
                    #[cfg(test)]
                    {
                        let counted = (tests::take_steps(), tests::take_kept());
                        let reached = budget::aside(|| {
                            self.reached_files(
                                store,
                                &files,
                                &sources,
                                namespace_names,
                                member_names,
                                reindexed,
                                read,
                            )
                        })?;
                        STEPS.with(|steps| steps.set(counted.0));
                        KEPT.with(|kept| kept.set(counted.1));
                        for file in lanes
                            .whole
                            .iter()
                            .chain(lanes.reads.keys())
                            .chain(lanes.gained_sites.keys())
                            .chain(lanes.member_sites.keys())
                        {
                            assert!(
                                reindexed.contains(file)
                                    || out.contains(file)
                                    || reached.contains(file),
                                "the lanes send {file}, which the fallback leaves alone"
                            );
                        }
                    }
                    out = lanes.whole;
                    reads = lanes.reads;
                    declared = lanes.declared;
                    lookups = lanes.lookups;
                    gained_sites = lanes.gained_sites;
                    member_sites = lanes.member_sites;
                    member_read = lanes.member_read;
                }
                // Past the budget: every file the change may reach, whole.
                Err(budget::Spent) => out.extend(self.reached_files(
                    store,
                    &files,
                    &sources,
                    namespace_names,
                    member_names,
                    reindexed,
                    read,
                )?),
            }
        }
        out.retain(|file| !reindexed.contains(file));
        reads.retain(|file, _| !reindexed.contains(file) && !out.contains(file));
        gained_sites.retain(|file, _| !reindexed.contains(file) && !out.contains(file));
        member_sites.retain(|file, _| !reindexed.contains(file) && !out.contains(file));
        Ok(CppDependents {
            files: out,
            reads,
            declared,
            lookups,
            gained_sites,
            member_sites,
            member_read,
        })
    }

    /// Every unchanged file the changes may reach a reference of, for the
    /// sync to re-resolve whole once the lanes' work passed their budget
    /// ([`budget`]): the names lane's files, as [`Self::dependent_files`]
    /// finds them; every file whose text writes a name the declared-type or
    /// the gained-method lane may follow, each type that came or went and
    /// each class that gained a method closed over every class deriving
    /// from one by its base's name and every alias whose declaration writes
    /// one, as their closures join with nothing told apart
    /// ([`Seeds::close_with`]), with a header's same-stem sources; and every
    /// file holding a waiting C/C++ call of a method a class gained. A lane
    /// sends sites of those files only, and files only of those, so these
    /// are every file it would send, and more. Linear in what it reads.
    #[allow(clippy::too_many_arguments)]
    fn reached_files(
        &self,
        store: &Store,
        files: &[codegraph_core::types::FileRecord],
        sources: &HashMap<&str, Vec<String>>,
        namespace_names: &HashSet<String>,
        member_names: &HashSet<String>,
        reindexed: &HashSet<String>,
        read: impl Fn(&str) -> Option<String>,
    ) -> Result<BTreeSet<String>> {
        let mut out = BTreeSet::new();
        let mut names = HashSet::new();
        let (aliases, changed_types) = match &self.snapshot {
            Some(snapshot) => {
                let lane = self.name_lane(snapshot, store)?;
                names = lane.names;
                (lane.aliases, lane.changed_types)
            }
            None => (Vec::new(), BTreeSet::new()),
        };
        names.extend(namespace_names.iter().cloned());
        // (The member-site lane's files are those writing its seeds.)
        names.extend(member_names.iter().cloned());
        #[cfg(test)]
        tests::LAST_NAMES.with(|last| {
            let mut sorted: Vec<String> = names.iter().cloned().collect();
            sorted.sort();
            *last.borrow_mut() = Some(sorted);
        });
        let gained = self.gained_methods();
        let scopes = self.flipped_scope_names();
        // The names the closures start from, and every name joining them.
        let mut reached: HashSet<&str> = changed_types
            .iter()
            .map(|(_, name, _, _)| name.as_str())
            .chain(scopes.iter().map(String::as_str))
            .chain(
                gained
                    .values()
                    .flatten()
                    .map(|owner| owner.rsplit("::").next().unwrap_or(owner)),
            )
            .collect();
        let bases: Vec<&Derivation> = self
            .snapshot
            .iter()
            .flat_map(|snapshot| snapshot.derivations.iter())
            .chain(self.derivations_after.values().flatten())
            .collect();
        let joins = Joins::of(&bases, &aliases);
        close_over_joins(&mut reached, &joins);
        // A name is written where one of the text's words is it
        // ([`writes_name`]); one that is no identifier where each name run
        // it starts with a letter or `_` is one, so its first such run is
        // looked for, and a name with none is taken as written anywhere.
        let mut words: HashSet<&str> = HashSet::new();
        let mut anywhere = false;
        for name in &reached {
            if is_identifier(name) {
                words.insert(name);
            } else {
                match identifiers(name).next() {
                    Some(run) => {
                        words.insert(run);
                    }
                    None => anywhere = true,
                }
            }
        }
        if !names.is_empty() || !words.is_empty() || anywhere {
            for file in files {
                if !(is_c_family(file.language) || is_header_path(&file.path))
                    || reindexed.contains(&file.path)
                {
                    continue;
                }
                let Some(text) = read(&file.path) else {
                    continue;
                };
                if (!names.is_empty() && mentions(&text, &names))
                    || anywhere
                    || identifiers(&text).any(|word| words.contains(word))
                {
                    out.insert(file.path.clone());
                    if is_header_path(&file.path) {
                        out.extend(
                            sources
                                .get(header_stem(&file.path))
                                .into_iter()
                                .flatten()
                                .cloned(),
                        );
                    }
                }
            }
        }
        // The files of the waiting calls of a method a class gained.
        if !gained.is_empty() {
            let methods: Vec<String> = gained.keys().cloned().collect();
            let waiting = store.unresolved_refs_by_name_tails(&methods, usize::MAX)?;
            budget::read(waiting.len());
            for reference in waiting {
                if is_c_family(reference.language)
                    && reference.reference_kind == EdgeKind::Calls
                    && gained.contains_key(&codegraph_store::reference_name_tail(
                        &reference.reference_name,
                        reference.reference_kind,
                    ))
                {
                    out.insert(reference.file_path);
                }
            }
        }
        Ok(out)
    }
}

/// What the C/C++ lanes send a sync's resolution: the files it
/// re-resolves whole, and for the declared-type lane the names each other
/// file's references may read a touched type through.
#[derive(Debug, Default)]
pub(crate) struct CppDependents {
    /// The unchanged files re-resolved whole.
    pub(crate) files: BTreeSet<String>,
    /// What the declared-type lane reads of each unchanged file whose
    /// references may read a type that came or went.
    pub(crate) reads: BTreeMap<String, FileReads>,
    /// The declared-type lane's seeds.
    declared: Seeds,
    /// What the class lookups read besides.
    lookups: Lookups,
    /// The parked calls of a method a class gained whose receivers may be
    /// typed with it, at their sites ([`gained_method_sites`]).
    pub(crate) gained_sites: BTreeMap<String, BTreeSet<ReferenceSite>>,
    /// The references whose chain or local reads a member-row seed, at
    /// their sites ([`member_row_sites`]).
    pub(crate) member_sites: BTreeMap<String, BTreeSet<ReferenceSite>>,
    /// The files the member-site lane read and the references it read of
    /// them, for the lanes' debug line.
    pub(crate) member_read: (usize, usize),
}

impl CppDependents {
    /// The nodes of `file`'s texts, its own (`own`) then its headers'
    /// ([`FileReads::headers`]).
    pub(crate) fn text_nodes(
        &self,
        store: &Store,
        file: &str,
        own: FileNodes,
    ) -> Result<Vec<FileNodes>> {
        let mut nodes = vec![own];
        for header in self
            .reads
            .get(file)
            .into_iter()
            .flat_map(|reads| &reads.headers)
        {
            nodes.push(file_nodes(store, header, false)?);
        }
        Ok(nodes)
    }

    /// Whether `reference_name` (of `kind`) in `file`, made from `from`,
    /// may resolve otherwise now that the declared-type lane's types came
    /// or went ([`site_may_change`]).
    pub(crate) fn may_change(
        &self,
        file: &str,
        nodes: &[FileNodes],
        reference_name: &str,
        kind: EdgeKind,
        from: Option<&FromNode>,
        line: i64,
    ) -> bool {
        self.reads.get(file).is_some_and(|reads| {
            site_may_change(
                &self.declared,
                &self.lookups,
                reads,
                nodes,
                file,
                reference_name,
                kind,
                from,
                line,
            )
        })
    }
}

/// The nodes of `file` a site lane reads a reference's calling node from.
pub(crate) fn from_nodes(store: &Store, file: &str) -> Result<FileNodes> {
    file_nodes(store, file, true)
}

/// [`from_nodes`], with the nodes by id only when `by_id` (a header's text
/// is read for its lines alone).
fn file_nodes(store: &Store, file: &str, by_id: bool) -> Result<FileNodes> {
    let mut nodes = FileNodes::default();
    let read = store.node_names_and_spans_in_file(file)?;
    budget::read(read.len());
    for node in read {
        let end = if node.end_line != 0 {
            node.end_line
        } else {
            node.start_line
        };
        let function = matches!(node.kind, NodeKind::Method | NodeKind::Function);
        if function {
            nodes
                .functions
                .push((node.start_line, end, node.name.clone()));
        }
        if matches!(
            node.kind,
            NodeKind::Class | NodeKind::Struct | NodeKind::Union
        ) {
            nodes
                .classes
                .push((node.start_line, end, node.qualified_name.clone()));
        }
        if !by_id {
            continue;
        }
        nodes.by_id.insert(
            node.id,
            FromNode {
                is_file: node.kind == NodeKind::File,
                qualified: node.qualified_name,
                function_start: function.then_some(node.start_line),
            },
        );
    }
    Ok(nodes)
}

/// What [`CppChanges::name_lane`] reads.
struct NameLane {
    names: HashSet<String>,
    aliases: Vec<(String, String, String)>,
    changed_types: BTreeSet<(String, String, String, bool)>,
}

/// What the lanes of [`CppChanges::dependent_files`] send within their
/// budget.
struct Lanes {
    whole: BTreeSet<String>,
    reads: BTreeMap<String, FileReads>,
    declared: Seeds,
    lookups: Lookups,
    gained_sites: BTreeMap<String, BTreeSet<ReferenceSite>>,
    member_sites: BTreeMap<String, BTreeSet<ReferenceSite>>,
    member_read: (usize, usize),
}

/// The names of [`CppChanges::touched_names`].
#[derive(Debug, Default)]
struct Touched {
    /// Their files are re-resolved whole.
    names: HashSet<String>,
    /// The declared-type lane's.
    declared: Seeds,
    /// For each method name a class gained, the classes whose receivers may
    /// now reach it (the class, the classes deriving from it, the aliases
    /// naming them).
    gained: BTreeMap<String, Seeds>,
    /// What the class lookups read besides.
    lookups: Lookups,
}

/// A class a site lane follows: one that came or went, or that gained a
/// method.
#[derive(Debug, Clone)]
struct Target {
    qualified: String,
    /// The files declaring it, one list for the class shared by every copy
    /// of its target ([`DeclaringFiles`]).
    files: DeclaringFiles,
    /// Whether the sites the lookup may find it from can be told apart
    /// ([`Lookups::may_find`]); not for a type nested in another (a scope's
    /// bases are looked in), one with an odd name, one another file also
    /// declares under its qualified name (when it came or went), or one in
    /// a file that may use a namespace macro.
    narrowable: bool,
    /// Its file may put a namespace macro's prefix in front of it, which the
    /// lookup of a qualified name reads.
    macro_prefixed: bool,
    /// It came, rather than went.
    came: bool,
    /// The names of the nodes inside it (at any depth) in the file it came
    /// to or went from: a qualified name past it reaches one of them only.
    members: BTreeSet<String>,
}

/// The files declaring a class ([`Target::files`]): sorted, each once, and
/// shared by every copy of its target, so a class's seeds hold them once
/// however many methods it gained, and a lookup tells whether a file sees
/// one of them without reading the list.
#[derive(Debug, Clone)]
struct DeclaringFiles {
    paths: Arc<[String]>,
    /// Whether one of them is a header, which every file sees.
    header: bool,
}

impl DeclaringFiles {
    fn of(mut paths: Vec<String>) -> Self {
        paths.sort_unstable();
        paths.dedup();
        let header = paths.iter().any(|path| !is_source_file(path));
        Self {
            paths: paths.into(),
            header,
        }
    }

    /// Whether `file` sees the class: a header declares it, or `file` does
    /// (a class in another translation unit is none the file sees).
    fn seen_from(&self, file: &str) -> bool {
        self.header
            || self
                .paths
                .binary_search_by(|path| path.as_str().cmp(file))
                .is_ok()
    }

    /// The list's identity: one class's, whatever copy of its target holds
    /// it ([`FileLists`]).
    fn identity(&self) -> usize {
        Arc::as_ptr(&self.paths).cast::<String>().addr()
    }

    fn iter(&self) -> std::slice::Iter<'_, String> {
        self.paths.iter()
    }

    /// The bytes [`count_kept`] counts for the list: each path's and an
    /// [`ENTRY`].
    fn kept_bytes(&self) -> usize {
        self.paths.iter().map(|path| path.len() + ENTRY).sum()
    }
}

/// Each distinct list of files declaring a class, numbered once for
/// [`Seeds::targets_key`]: a list is told by its identity first, so a
/// class's list is read once however many copies of its target hold it, and
/// by its paths when first met, so lists alike are numbered alike.
#[derive(Debug, Default)]
struct FileLists<'s> {
    by_identity: HashMap<usize, usize>,
    by_paths: HashMap<&'s [String], usize>,
}

impl<'s> FileLists<'s> {
    fn number(&mut self, files: &'s DeclaringFiles) -> usize {
        budget::charge(1);
        if let Some(&known) = self.by_identity.get(&files.identity()) {
            return known;
        }
        budget::charge(files.kept_bytes());
        let next = self.by_paths.len();
        let number = *self.by_paths.entry(&files.paths[..]).or_insert(next);
        count_kept(2 * ENTRY);
        self.by_identity.insert(files.identity(), number);
        number
    }
}

/// The names a site lane follows.
#[derive(Debug, Default)]
pub(crate) struct Seeds {
    /// The classes by their names.
    targets: HashMap<String, Vec<Target>>,
    /// The names whose every mention counts: a class deriving from a target,
    /// an alias whose declaration may name one. Shared by the seeds of the
    /// methods one set of classes gained, and made of the closures of its
    /// classes ([`CppChanges::touched_names`]).
    open: OpenNames,
    /// Each name's targets as a lookup of a qualified name tells them
    /// ([`QualifiedTargets`]), built on first use.
    qualified: std::sync::OnceLock<HashMap<String, QualifiedTargets>>,
}

/// The names a seed set opens ([`Seeds::open`]): those of `parts` (each
/// shared: a class's closure, or the set's own) but `removed` (the names of
/// the set's own classes a part holds). A few parts at most, each told for
/// a name.
#[derive(Debug, Default, Clone)]
pub(crate) struct OpenNames {
    parts: Vec<Arc<HashSet<String>>>,
    removed: Arc<HashSet<String>>,
    /// Those that are no identifier, and those that are when there are few,
    /// found on first use ([`Self::written_in`]).
    odd: std::sync::OnceLock<OpenWords>,
}

/// How [`OpenNames::written_in`] finds the names in a text: those that are
/// no identifier (`[A-Za-z_][A-Za-z0-9_]*`), which a text's words never
/// are, one by one; the identifiers, when no more than [`SCOPES_COMPARED`],
/// each searched for whole ([`name_offsets`]), else (`None`) by each of the
/// text's words.
#[derive(Debug, Default, Clone)]
struct OpenWords {
    odd: Vec<String>,
    few: Option<Vec<String>>,
}

impl From<HashSet<String>> for OpenNames {
    fn from(names: HashSet<String>) -> Self {
        Self {
            parts: if names.is_empty() {
                Vec::new()
            } else {
                vec![Arc::new(names)]
            },
            removed: Arc::default(),
            odd: std::sync::OnceLock::new(),
        }
    }
}

impl OpenNames {
    /// Whether `text` writes one of the names ([`writes_name`]): an
    /// identifier is written where it is one of the text's words
    /// ([`identifiers`], which `writes_name` finds whole), so the text is
    /// read once for all of them, or, when they are few, where a search for
    /// it finds it whole ([`name_offsets`]: a whole-word occurrence of an
    /// identifier is one of the words), and those that are none one by one.
    fn written_in(&self, text: &str) -> bool {
        if self.parts.is_empty() {
            return false;
        }
        step!(text.len());
        let words = self.odd.get_or_init(|| {
            let mut words = OpenWords {
                odd: Vec::new(),
                few: Some(Vec::new()),
            };
            for name in self.iter() {
                step!(1);
                if !is_identifier(name) {
                    words.odd.push(name.clone());
                } else if let Some(few) = &mut words.few {
                    if few.len() < SCOPES_COMPARED {
                        few.push(name.clone());
                    } else {
                        words.few = None;
                    }
                }
            }
            words
        });
        let written = match &words.few {
            Some(few) => few.iter().any(|name| {
                budget::charge(text.len());
                name_offsets(text, name).next().is_some()
            }),
            None => identifiers(text).any(|word| self.contains(word)),
        };
        written
            || words.odd.iter().any(|name| {
                step!(text.len());
                writes_name(text, name)
            })
    }

    fn contains(&self, name: &str) -> bool {
        !self.removed.contains(name) && self.parts.iter().any(|part| part.contains(name))
    }

    /// Each name once.
    fn iter(&self) -> impl Iterator<Item = &String> {
        self.parts.iter().enumerate().flat_map(move |(at, part)| {
            part.iter().filter(move |name| {
                !self.removed.contains(*name)
                    && !self.parts[..at]
                        .iter()
                        .any(|earlier| earlier.contains(*name))
            })
        })
    }

    fn is_empty(&self) -> bool {
        self.iter().next().is_none()
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.iter().count()
    }

    /// The names its parts and `removed` keep, a part `seen` holds (by its
    /// address) not again: what the seeds sharing them keep.
    #[cfg(test)]
    fn held(&self, seen: &mut HashSet<usize>) -> usize {
        let mut held = 0;
        for part in &self.parts {
            if seen.insert(Arc::as_ptr(part).addr()) {
                held += part.len();
            }
        }
        if seen.insert(Arc::as_ptr(&self.removed).addr()) {
            held += self.removed.len();
        }
        held
    }

    #[cfg(test)]
    fn insert(&mut self, name: String) {
        if !self.contains(&name) {
            let mut names: HashSet<String> = self.iter().cloned().collect();
            names.insert(name);
            *self = Self::from(names);
        }
    }
}

impl PartialEq for OpenNames {
    fn eq(&self, other: &Self) -> bool {
        self.iter().count() == other.iter().count() && self.iter().all(|name| other.contains(name))
    }
}

impl Seeds {
    /// The targets of `name` as a lookup of a qualified name tells them.
    fn qualified_targets(&self, name: &str) -> Option<&QualifiedTargets> {
        self.qualified
            .get_or_init(|| {
                self.targets
                    .iter()
                    .map(|(name, targets)| (name.clone(), QualifiedTargets::of(targets)))
                    .collect()
            })
            .get(name)
    }

    fn is_empty(&self) -> bool {
        self.targets.is_empty() && self.open.is_empty()
    }

    fn contains(&self, name: &str) -> bool {
        self.targets.contains_key(name) || self.open.contains(name)
    }

    fn names(&self) -> HashSet<String> {
        self.targets
            .keys()
            .chain(self.open.iter())
            .cloned()
            .collect()
    }

    /// What [`receivers_reading`] reads of the seeds (their names) and what
    /// the lookups of its readings read of them ([`FileReads::paths_until`]:
    /// the names whose every mention counts, and each target's name,
    /// qualified name, files and lookup flags, not the members past it),
    /// in two parts, the targets' here and the open names' (by the parts
    /// they are made of, [`gained_method_sites`]): seeds alike in both read
    /// a file alike. A target's files are told by their list's number
    /// ([`FileLists`]), so the key holds no path, and a class's list, one
    /// for every copy of its target, is read once for all of them.
    fn targets_key<'s>(&'s self, lists: &mut FileLists<'s>) -> String {
        let mut targets: Vec<(&str, &str, usize, bool, bool)> = Vec::new();
        for (name, of_name) in &self.targets {
            for target in of_name {
                budget::charge(1);
                targets.push((
                    name.as_str(),
                    target.qualified.as_str(),
                    lists.number(&target.files),
                    target.narrowable,
                    target.macro_prefixed,
                ));
            }
        }
        targets.sort_unstable();
        let key = format!("{targets:?}");
        budget::charge(key.len());
        key
    }

    /// [`Self::close_with`] through the joins of `bases` and `aliases`.
    #[cfg(test)]
    fn close(
        &mut self,
        bases: &[&Derivation],
        aliases: &[(String, String, String)],
        owners: Option<&Lookups>,
        base_joins: &mut dyn FnMut(&NameTargets<'_>, &Derivation) -> bool,
    ) {
        self.close_with(&Joins::of(bases, aliases), owners, base_joins);
    }

    /// Add the classes deriving from a seed and the aliases whose
    /// declarations may name one, until none is added. A class deriving
    /// from an open seed joins; one deriving from a target when `base_joins`
    /// says, of the targets of its base's name ([`NameTargets`]), its base
    /// clause's answer may move with one. An alias's type is
    /// the class C++ lookup finds from the alias's own scope (`class_named`,
    /// no file's `using` read, no namesake taken), so an alias names a
    /// narrowable target only when its declaration writes the target's
    /// qualified name past one of the scopes around the alias; with
    /// `owners`, the lookups a construction's owner choice reads, also when
    /// a construction through it may pick the target or stop picking it
    /// ([`alias_may_own`]). `joins` are built once for every closure of a
    /// sync. Only a base of a target's name and an alias writing one may
    /// join by the targets, so only those are told by them, each once; what
    /// joins through a name that opens joins as the name opens. Gives the
    /// names the targets join directly (before what joins through those).
    fn close_with(
        &mut self,
        joins: &Joins<'_>,
        owners: Option<&Lookups>,
        base_joins: &mut dyn FnMut(&NameTargets<'_>, &Derivation) -> bool,
    ) -> Vec<String> {
        let targets = &self.targets;
        let mut names_open: HashSet<String> = self.open.iter().cloned().collect();
        let open = &mut names_open;
        let contains =
            |open: &HashSet<String>, name: &str| targets.contains_key(name) || open.contains(name);
        // The targets of the names the bases and aliases write, indexed once
        // for all of them ([`AliasTargets`]).
        let mut told = AliasTargets::new(targets);
        let mut opened: Vec<String> = open.iter().cloned().collect();
        let mut names: Vec<&str> = targets.keys().map(String::as_str).collect();
        names.sort_unstable();
        for &name in &names {
            for base in joins.bases_of.get(name).into_iter().flatten() {
                step!(1);
                if contains(open, &base.class_name) {
                    continue;
                }
                if open.contains(&base.base_name) || base_joins(told.name(name), base) {
                    count_kept(2 * (base.class_name.len() + ENTRY));
                    open.insert(base.class_name.clone());
                    opened.push(base.class_name.clone());
                }
            }
        }
        let mut writing: Vec<usize> = names
            .iter()
            .flat_map(|name| joins.aliases_of.get(name).into_iter().flatten().copied())
            .collect();
        writing.sort_unstable();
        writing.dedup();
        for at in writing {
            step!(1);
            let (qualified, name, declaration) = &joins.aliases[at];
            if contains(open, name) {
                continue;
            }
            if identifiers(declaration).any(|word| open.contains(word))
                || told.may_reach(qualified, name, declaration, owners)
            {
                count_kept(2 * (name.len() + ENTRY));
                open.insert(name.clone());
                opened.push(name.clone());
            }
        }
        count_kept(opened.iter().map(|name| name.len() + ENTRY).sum::<usize>());
        let direct = opened.clone();
        while let Some(name) = opened.pop() {
            for base in joins.bases_of.get(name.as_str()).into_iter().flatten() {
                step!(1);
                if !contains(open, &base.class_name) {
                    count_kept(2 * (base.class_name.len() + ENTRY));
                    open.insert(base.class_name.clone());
                    opened.push(base.class_name.clone());
                }
            }
            for &at in joins.aliases_of.get(name.as_str()).into_iter().flatten() {
                step!(1);
                let alias = &joins.aliases[at].1;
                if !contains(open, alias) {
                    count_kept(2 * (alias.len() + ENTRY));
                    open.insert(alias.clone());
                    opened.push(alias.clone());
                }
            }
        }
        self.open = OpenNames::from(names_open);
        direct
    }
}

/// The bases and aliases [`Seeds::close`] joins through, with what may join
/// once a name opens: the bases of that name, and the aliases whose
/// declarations write it. Built once for every closure of a sync.
struct Joins<'a> {
    aliases: &'a [(String, String, String)],
    bases_of: HashMap<&'a str, Vec<&'a Derivation>>,
    aliases_of: HashMap<&'a str, Vec<usize>>,
}

impl<'a> Joins<'a> {
    fn of(bases: &[&'a Derivation], aliases: &'a [(String, String, String)]) -> Self {
        let mut bases_of: HashMap<&str, Vec<&Derivation>> = HashMap::new();
        for &base in bases {
            step!(1);
            bases_of
                .entry(base.base_name.as_str())
                .or_default()
                .push(base);
        }
        let mut aliases_of: HashMap<&str, Vec<usize>> = HashMap::new();
        for (at, (_, _, declaration)) in aliases.iter().enumerate() {
            let mut words: Vec<&str> = identifiers(declaration).collect();
            words.sort_unstable();
            words.dedup();
            for word in words {
                step!(1);
                aliases_of.entry(word).or_default().push(at);
            }
        }
        Self {
            aliases,
            bases_of,
            aliases_of,
        }
    }
}

/// A class's closure as the seeds of a method it gained alone close
/// ([`Seeds::close_with`]): the names it opens, shared by the seeds of every
/// set of classes it is in, and whether every name that joins through its
/// own name once that is open joins it directly (`direct_only`: the bases
/// of its name and the aliases writing it that its seeds join by the class
/// itself are all there are).
///
/// The seeds of a set of classes open what their closures do, but the
/// set's own names, and but what joins only through one of those as an
/// open name (a set's class is a target, no open name): so the set's open
/// names are its classes' closures less their own names when each of those
/// a closure holds is one whose class (of that name, in the set) joins
/// everything through it directly; what joins through it joins the set
/// directly, by that class ([`Self::compose`]).
#[derive(Debug)]
struct ClassClosure {
    open: Option<Arc<HashSet<String>>>,
    direct_only: bool,
}

/// The most closures a set's open names are told from one by one
/// ([`ClassClosure::compose`]), and the most classes a set's are made of
/// ([`GainedClosures::open_of`]); a set of more closes on its own.
const CLOSURES_COMPOSED: usize = 4;

/// The closures of the classes that gained methods, each read once for
/// every set of classes it is in, through `joins` ([`ClassClosure`]).
struct GainedClosures<'j, 'a> {
    joins: &'j Joins<'a>,
    closures: HashMap<String, ClassClosure>,
}

impl<'j, 'a> GainedClosures<'j, 'a> {
    fn new(joins: &'j Joins<'a>) -> Self {
        Self {
            joins,
            closures: HashMap::new(),
        }
    }

    /// The open names of the seeds of a set of `classes` (`(name, target)`
    /// of each, a base joining a target when `base_joins` says) from their
    /// closures, each closed alone on first use ([`ClassClosure::compose`]);
    /// `None` when the set closes on its own. A set of more classes than
    /// [`CLOSURES_COMPOSED`] closes on its own before any of its classes is
    /// closed alone: a class's closure tells every base and alias of its
    /// name, which the set's own closure tells once for all its classes of
    /// that name.
    fn open_of(
        &mut self,
        classes: &[(&str, &Target)],
        base_joins: &mut dyn FnMut(&NameTargets<'_>, &Derivation) -> bool,
    ) -> Option<OpenNames> {
        if classes.len() > CLOSURES_COMPOSED {
            return None;
        }
        let mut parts: Vec<Arc<HashSet<String>>> = Vec::new();
        let mut names: BTreeMap<String, bool> = BTreeMap::new();
        for (name, target) in classes {
            let joins = self.joins;
            let closure = self
                .closures
                .entry(target.qualified.clone())
                .or_insert_with(|| {
                    let mut alone = Seeds::default();
                    alone
                        .targets
                        .insert((*name).to_string(), vec![(*target).clone()]);
                    let direct = alone.close_with(joins, None, base_joins);
                    ClassClosure::of(name, alone.open, &direct, joins)
                });
            if let Some(open) = &closure.open
                && parts.len() <= CLOSURES_COMPOSED
                && !parts.iter().any(|part| Arc::ptr_eq(part, open))
            {
                parts.push(Arc::clone(open));
            }
            *names.entry((*name).to_string()).or_default() |= closure.direct_only;
        }
        ClassClosure::compose(parts, &names)
    }
}

impl ClassClosure {
    fn of(name: &str, open: OpenNames, direct: &[String], joins: &Joins<'_>) -> Self {
        let direct: HashSet<&str> = direct.iter().map(String::as_str).collect();
        let direct_only = joins
            .bases_of
            .get(name)
            .into_iter()
            .flatten()
            .map(|base| base.class_name.as_str())
            .chain(
                joins
                    .aliases_of
                    .get(name)
                    .into_iter()
                    .flatten()
                    .map(|&at| joins.aliases[at].1.as_str()),
            )
            .all(|joined| {
                step!(1);
                joined == name || direct.contains(joined)
            });
        Self {
            open: open.parts.into_iter().next(),
            direct_only,
        }
    }

    /// The open names of the seeds of a set of classes, from their
    /// closures `parts` (each once) and their names `names` (each with
    /// whether a class of it in the set joins everything through it
    /// directly, [`Self`]), when they can be: `None` when more than
    /// [`CLOSURES_COMPOSED`] closures open a name, or one holds a name of
    /// the set no class of which does.
    fn compose(
        parts: Vec<Arc<HashSet<String>>>,
        names: &BTreeMap<String, bool>,
    ) -> Option<OpenNames> {
        if parts.len() > CLOSURES_COMPOSED {
            return None;
        }
        let mut removed: HashSet<String> = HashSet::new();
        if !parts.is_empty() {
            for (name, direct_only) in names {
                step!(parts.len());
                if !parts.iter().any(|part| part.contains(name)) {
                    continue;
                }
                if !direct_only {
                    return None;
                }
                removed.insert(name.clone());
            }
        }
        Some(OpenNames {
            parts,
            removed: Arc::new(removed),
            odd: std::sync::OnceLock::new(),
        })
    }
}

/// The kinds of the nodes whose lines a class lookup is made from, or whose
/// scope one is made from: a calling function's (its own declarations, a
/// range's element, a construction's owner), a class's (its base clause, a
/// data member its methods or an `auto` loop read), a function's (the return
/// type an `auto` loop's range reads) and an alias's (the type it names).
const SCOPE_KINDS: [NodeKind; 6] = [
    NodeKind::Function,
    NodeKind::Method,
    NodeKind::Class,
    NodeKind::Struct,
    NodeKind::Union,
    NodeKind::TypeAlias,
];

/// [`SCOPE_KINDS`] and the kinds a C/C++ reference is made from besides,
/// for the file-level test's nodes.
const SCOPE_AND_CALLER_KINDS: [NodeKind; 7] = [
    NodeKind::Function,
    NodeKind::Method,
    NodeKind::Class,
    NodeKind::Struct,
    NodeKind::Union,
    NodeKind::TypeAlias,
    NodeKind::File,
];

impl Seeds {
    /// Whether a target may be narrowed file by file
    /// ([`Self::file_test`]): one whose sites can be told apart, not
    /// put behind a namespace macro's prefix, and in a namespace.
    fn file_test_applies(&self) -> bool {
        self.targets.values().flatten().any(file_narrowable)
    }

    /// What the file-level test reads of each target name, once for every
    /// file ([`NameTest`]): whether a target of it is narrowed at all, the
    /// namespaces of those that are, with their last segments, and the
    /// scopes of the unchanged C++ classes of the name a lookup sees from
    /// any file (one a header declares). A class lookup from inside one of
    /// those scopes finds that class before the only-namesake fallback, and
    /// a construction's owner choice takes it over any other namesake
    /// ([`Lookups::may_construct`]); a target's own namespace holds none for
    /// it, the target being no unchanged class. Linear in the targets and
    /// the unchanged classes.
    fn name_tests<'s>(&'s self, lookups: &'s Lookups) -> HashMap<&'s str, NameTest<'s>> {
        let mut out: HashMap<&str, NameTest<'_>> = HashMap::new();
        for (name, targets) in &self.targets {
            let test = out.entry(name.as_str()).or_default();
            for target in targets {
                step!(1);
                test.members.extend(target.members.iter().cloned());
                if file_narrowable(target) {
                    let enclosing = parent_scope(&target.qualified);
                    test.enclosings.insert(enclosing);
                    test.lasts
                        .insert(enclosing.rsplit("::").next().unwrap_or(enclosing));
                } else {
                    test.wide = true;
                }
            }
        }
        for (qualified, declarations) in &lookups.unchanged {
            step!(1);
            let name = qualified.rsplit("::").next().unwrap_or(qualified);
            if let Some(test) = out.get_mut(name)
                && declarations
                    .iter()
                    .any(|d| d.cpp && d.class_like && !is_source_file(&d.file))
            {
                test.held.insert(parent_scope(qualified));
            }
        }
        out
    }

    /// Whether a reference of `file` may resolve otherwise now that the
    /// seeds came or went, told for the file as a whole before its texts are
    /// read for receivers: `texts` are its own and its headers' (`paths`),
    /// and `nodes` hold each text's nodes ([`FileTest`]).
    ///
    /// An open seed counts wherever it is written. For a target the lookup
    /// can be told apart for ([`file_narrowable`]), a class lookup of its
    /// name (`cpp_class_written`, for a receiver's declared or held type, an
    /// `auto` loop's element, a base or a construction's owner choice) may
    /// move from a text only where [`name_may_change_file`] says. A
    /// reference naming a seed through a member access or as a qualifier is
    /// one the site test reads by its name ([`site_may_change`]): the own
    /// text writing a seed so ([`writes_seed_through`]) sends the file to
    /// its stored references ([`Self::refs_may_change`]). What the texts'
    /// usings bring in is read once, from the texts as the resolver reads
    /// them ([`UsingReading`]).
    #[cfg(test)]
    fn file_test(
        &self,
        lookups: &Lookups,
        tests: &HashMap<&str, NameTest<'_>>,
        paths: &[&str],
        texts: &[&str],
        nodes: &HashMap<String, Vec<codegraph_store::queries::NodeNamesSpan>>,
    ) -> FileTest {
        let names: Vec<&str> = tests.keys().copied().collect();
        let texts: Vec<TestText<'_>> = texts
            .iter()
            .map(|text| self.test_text(text, &names))
            .collect();
        let texts: Vec<&TestText<'_>> = texts.iter().collect();
        self.file_test_texts(lookups, tests, &names, paths, &texts, nodes)
    }

    /// What the file-level test reads of `text` for the tests' `names`, in
    /// their order ([`TestText`]).
    #[cfg(test)]
    fn test_text<'t>(&self, text: &'t str, names: &[&str]) -> TestText<'t> {
        self.test_text_of(text, &TestNames::of(names))
    }

    /// [`Self::test_text`] with the tests' names in a table made once for
    /// every text read ([`TestNames`]).
    fn test_text_of<'t>(&self, text: &'t str, names: &TestNames<'_>) -> TestText<'t> {
        let (offsets, open) = names_in(text, names, &self.open);
        TestText {
            text,
            offsets,
            open,
            code: std::cell::OnceCell::new(),
            resolver_code: std::cell::OnceCell::new(),
            usings: std::cell::OnceCell::new(),
            balanced: std::cell::OnceCell::new(),
        }
    }

    /// [`Self::file_test`] over texts read once for every file whose test
    /// reads them, `names` the tests' in [`Self::test_text`]'s order.
    fn file_test_texts(
        &self,
        lookups: &Lookups,
        tests: &HashMap<&str, NameTest<'_>>,
        names: &[&str],
        paths: &[&str],
        texts: &[&TestText<'_>],
        nodes: &HashMap<String, Vec<codegraph_store::queries::NodeNamesSpan>>,
    ) -> FileTest {
        // Told again from the texts' code: a name or a mark a comment holds
        // is none the resolver reads, and the code reads at most what the
        // text does, so only a file the text may change is read for it. Two
        // codes: the texts' as a C++ lexer reads them ([`code_text`], what
        // the extracted references come from), and as receiver inference
        // reads each line ([`View::ResolverCode`]); the file may change by
        // either. The usings are the texts' either way: the code blanks a
        // literal's `;`, which the resolver's usings read.
        match self.file_test_of(lookups, tests, names, paths, texts, nodes, View::Text) {
            FileTest::Unchanged => FileTest::Unchanged,
            FileTest::MayChange => {
                match self.file_test_of(lookups, tests, names, paths, texts, nodes, View::Code) {
                    FileTest::MayChange => FileTest::MayChange,
                    lexed => match self.file_test_of(
                        lookups,
                        tests,
                        names,
                        paths,
                        texts,
                        nodes,
                        View::ResolverCode,
                    ) {
                        FileTest::Unchanged => lexed,
                        read => read,
                    },
                }
            }
            // No reference of the file's may change by the text, so none by
            // its code: only whether its own code writes a seed through
            // another name is told again.
            FileTest::ReadRefs => {
                let Some(own) = texts.first() else {
                    return FileTest::Unchanged;
                };
                let code = own.code(names, &self.open);
                let balanced = own.balanced();
                // A name the code does not write is written through none.
                let through = code.offsets.iter().any(|(index, offsets)| {
                    step!(1);
                    let name = names[index];
                    tests.get(name).is_some_and(|test| {
                        writes_seed_through(&code.text, name, &test.members, offsets)
                            || (!balanced && !offsets.is_empty())
                    })
                });
                if through {
                    FileTest::ReadRefs
                } else {
                    FileTest::Unchanged
                }
            }
        }
    }

    /// [`Self::file_test`] over the texts as they are, or over a code of
    /// theirs ([`View`]).
    #[allow(clippy::too_many_arguments)]
    fn file_test_of(
        &self,
        lookups: &Lookups,
        tests: &HashMap<&str, NameTest<'_>>,
        names: &[&str],
        paths: &[&str],
        texts: &[&TestText<'_>],
        nodes: &HashMap<String, Vec<codegraph_store::queries::NodeNamesSpan>>,
        view: View,
    ) -> FileTest {
        let code = view != View::Text;
        let codes: Vec<&CodeText> = match view {
            View::Text => Vec::new(),
            View::Code => texts
                .iter()
                .map(|text| text.code(names, &self.open))
                .collect(),
            View::ResolverCode => texts
                .iter()
                .map(|text| text.resolver_code(names, &self.open))
                .collect(),
        };
        let open = if code {
            codes.iter().any(|code| code.open)
        } else {
            texts.iter().any(|text| text.open)
        };
        if open {
            return FileTest::MayChange;
        }
        let views: Vec<&str> = if code {
            codes.iter().map(|code| code.text.as_str()).collect()
        } else {
            texts.iter().map(|text| text.text).collect()
        };
        // Whether each view is ASCII, where every reading of a name is one.
        let ascii: Vec<bool> = views.iter().map(|view| view.is_ascii()).collect();
        let text_nodes: Vec<&[codegraph_store::queries::NodeNamesSpan]> = paths
            .iter()
            .map(|path| nodes.get(*path).map_or(&[][..], Vec::as_slice))
            .collect();
        let usings = |text: usize| texts[text].usings();
        let raws: Vec<&str> = texts.iter().map(|text| text.text).collect();
        let written: Vec<&WrittenNames> = if code {
            codes.iter().map(|code| &code.offsets).collect()
        } else {
            texts.iter().map(|text| &text.offsets).collect()
        };
        // The names some text writes, in their order: one no text writes
        // can't change the file by it.
        let mut indexes: Vec<usize> = written
            .iter()
            .flat_map(|written| written.indexes())
            .collect();
        step!(indexes.len());
        indexes.sort_unstable();
        indexes.dedup();
        let mut through = false;
        for index in indexes {
            let name = &names[index];
            let Some(test) = tests.get(name) else {
                continue;
            };
            let offsets: Vec<&[usize]> = written.iter().map(|written| written.of(index)).collect();
            step!(offsets.len());
            if name_may_change_file(
                test,
                name,
                lookups,
                &views,
                &ascii,
                &offsets,
                &text_nodes,
                &usings,
                &raws,
            ) {
                return FileTest::MayChange;
            }
            // A parser's recovery from an unclosed bracket may join a seed to
            // a member access the text writes apart: then a reference the
            // own text makes through it may be any, and its stored
            // references tell.
            through |= views.first().is_some_and(|own| {
                writes_seed_through(own, name, &test.members, offsets[0])
                    || (!offsets[0].is_empty() && !texts[0].balanced())
            });
        }
        if through {
            FileTest::ReadRefs
        } else {
            FileTest::Unchanged
        }
    }

    /// Whether one of `refs`, the stored references of `file` that name a
    /// seed through a member access or a qualifier, may resolve otherwise,
    /// by its own site test ([`site_may_change`], made from a node of
    /// `nodes`, the file's own), the file's texts (`texts`, as the file-level
    /// test read them) read for the names a using-declaration or a namespace
    /// alias brings in. A name no
    /// reference to a member or a qualified name writes (a lambda's text, a
    /// temporary's arguments: `(`, `[`, `{`, `;`, quotes or a line break
    /// in it, an `operator` aside) is none receiver inference or a qualified
    /// match reads: `parse_method_call` takes `[\w.]+` before a method's
    /// name, a qualified name is names and `::`.
    fn refs_may_change(
        &self,
        lookups: &Lookups,
        file: &str,
        texts: &[&TestText<'_>],
        nodes: &[codegraph_store::queries::NodeNamesSpan],
        refs: &[codegraph_store::queries::StoredRefName],
    ) -> bool {
        let refs: Vec<&codegraph_store::queries::StoredRefName> = refs
            .iter()
            .filter(|reference| {
                reference.reference_name.contains("operator")
                    || !reference
                        .reference_name
                        .contains(['(', ')', '[', ']', '{', '}', ';', '"', '\'', '\n'])
            })
            .collect();
        if refs.is_empty() {
            return false;
        }
        let from: HashMap<&str, FromNode> = nodes
            .iter()
            .map(|node| (node.id.as_str(), from_node_of(node)))
            .collect();
        let firsts: BTreeSet<&str> = refs
            .iter()
            .filter_map(|reference| identifiers(&reference.reference_name).next())
            .collect();
        let brought = |pick: fn(&UsingReading) -> &HashSet<String>| -> HashSet<String> {
            firsts
                .iter()
                .filter(|first| {
                    texts
                        .iter()
                        .any(|text| pick(text.usings()).contains(**first))
                })
                .map(|first| (*first).to_string())
                .collect()
        };
        let reads = FileReads {
            usings: Arc::new(Usings {
                names: brought(|usings| &usings.brought),
                aliases: brought(|usings| &usings.aliased),
                ..Usings::default()
            }),
            ..FileReads::default()
        };
        refs.iter().any(|reference| {
            site_may_change(
                self,
                lookups,
                &reads,
                &[],
                file,
                &reference.reference_name,
                reference.reference_kind,
                from.get(reference.site.from_node_id.as_str()),
                reference.site.line,
            )
        })
    }
}

/// What the file-level test reads a file's texts as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    /// As they are.
    Text,
    /// Their code as a C++ lexer reads it ([`code_text`]).
    Code,
    /// Their code as receiver inference reads each line
    /// ([`resolver_code_lines`]), each line's bytes kept in place.
    ResolverCode,
}

/// What the file-level test makes of a file ([`Seeds::file_test`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileTest {
    /// A reference may resolve otherwise: the file is read for receivers.
    MayChange,
    /// None may.
    Unchanged,
    /// Only one its stored references hold may.
    ReadRefs,
}

/// Whether `text` writes the seed `name` (at each of `offsets`) as a
/// reference reads it through another name: next to a member access (`.`,
/// `->`), as a qualifier (`name::`, `name<T>::`) of a name one of the
/// targets' `members` has (one past them can't reach a target,
/// [`site_may_change`]; a name it can't read, as `~` or `operator`, counts),
/// or in a qualifier's template arguments (`Box<name>::`), past white space;
/// a block comment next to it counts.
fn writes_seed_through(
    text: &str,
    name: &str,
    members: &BTreeSet<String>,
    offsets: &[usize],
) -> bool {
    let bytes = text.as_bytes();
    let skip = |at: usize| skip_space(text, at);
    let back = |mut at: usize| {
        // Past line breaks too: a member access may span lines.
        loop {
            let past = back_space(text, at);
            if past > 0 && bytes[past - 1] == b'\n' {
                at = past - 1;
            } else {
                return past;
            }
        }
    };
    // The name past a `::` at `at`, when it is none of the members: the
    // word there, outside ASCII too.
    let past_no_member = |at: usize| {
        let start = skip(at + 2);
        let mut end = start;
        while let Some(len) = word_char_at(text, end) {
            end += len;
        }
        let past = &text[start..end];
        !past.is_empty()
            && past != "operator"
            && !past.as_bytes()[0].is_ascii_digit()
            && !members.contains(past)
    };
    offsets.iter().any(|&at| {
        let before = back(at);
        if (before > 0 && bytes[before - 1] == b'.')
            || (before >= 2 && matches!(&bytes[before - 2..before], b"->" | b"*/"))
        {
            return true;
        }
        let mut after = skip(at + name.len());
        let rest = &bytes[after..];
        if rest.starts_with(b"::") {
            return !past_no_member(after);
        }
        if rest.starts_with(b".") || rest.starts_with(b"->") || rest.starts_with(b"/*") {
            return true;
        }
        let limit = (after + 512).min(bytes.len());
        if rest.starts_with(b"<") {
            // Its own template arguments (`Box<T>::Make`): past them.
            let mut depth = 0usize;
            while after < limit {
                match bytes[after] {
                    b'<' => depth += 1,
                    b'>' => {
                        depth -= 1;
                        if depth == 0 {
                            let next = skip(after + 1);
                            return (bytes[next..].starts_with(b"::") && !past_no_member(next))
                                || bytes[next..].starts_with(b"/*");
                        }
                    }
                    b';' | b'{' | b'}' => return false,
                    _ => {}
                }
                after += 1;
            }
            return false;
        }
        if !(rest.starts_with(b">") || rest.starts_with(b",")) {
            return false;
        }
        // A template argument: on to where the lists around it close.
        let mut depth = 0usize;
        while after < limit {
            match bytes[after] {
                b'<' => depth += 1,
                b'>' if depth > 0 => depth -= 1,
                b'>' => {
                    let next = skip(after + 1);
                    let rest = &bytes[next..];
                    if rest.starts_with(b"::") || rest.starts_with(b"/*") {
                        return true;
                    }
                    if !(rest.starts_with(b">") || rest.starts_with(b",")) {
                        return false;
                    }
                    after = next;
                    continue;
                }
                b';' | b'{' | b'}' => return false,
                _ => {}
            }
            after += 1;
        }
        false
    })
}

/// Whether every `(`, `[` and `{` of `code` (a text's code, [`code_text`])
/// closes in order: none the extractor's parser recovers from. Linear in
/// the text.
#[cfg(test)]
fn brackets_balance(code: &str) -> bool {
    let mut open: Vec<u8> = Vec::new();
    for byte in code.bytes() {
        match byte {
            b'(' | b'[' | b'{' => open.push(byte),
            b')' | b']' | b'}' => {
                let want = match byte {
                    b')' => b'(',
                    b']' => b'[',
                    _ => b'{',
                };
                if open.pop() != Some(want) {
                    return false;
                }
            }
            _ => {}
        }
    }
    open.is_empty()
}

/// The bytes [`code_brackets_balance`] does anything at: past any other it
/// goes on to the next of these at once.
const BRACKET_READING: [bool; 256] = {
    let mut acts = [false; 256];
    let bytes = *b"/\"'()[]{}";
    let mut at = 0;
    while at < bytes.len() {
        acts[bytes[at] as usize] = true;
        at += 1;
    }
    acts
};

/// [`brackets_balance`] of [`code_text`] of `text`, read in one pass
/// without spelling the code: a comment's brackets are none, a literal's
/// `(`, `)`, `[` and `]` count, its `{` and `}` don't (the code blanks a
/// literal's structural bytes only). Linear in the text.
fn code_brackets_balance(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut open: Vec<u8> = Vec::new();
    let close = |open: &mut Vec<u8>, byte: u8| {
        let want = match byte {
            b')' => b'(',
            b']' => b'[',
            _ => b'{',
        };
        open.pop() == Some(want)
    };
    // Past a literal opened by `quote` at `at`, as [`literal_end`] reads
    // it, counting its round and square brackets.
    let literal = |open: &mut Vec<u8>, at: usize, quote: u8| -> Option<usize> {
        let mut at = at + 1;
        while at < bytes.len() && bytes[at] != quote && bytes[at] != b'\n' {
            if bytes[at] == b'\\' && bytes.get(at + 1) == Some(&b'\n') {
                at += 2;
                continue;
            }
            let byte = if bytes[at] == b'\\' && at + 1 < bytes.len() && bytes[at + 1] != b'\n' {
                at += 1;
                bytes[at]
            } else {
                bytes[at]
            };
            match byte {
                b'(' | b'[' => open.push(byte),
                b')' | b']' => {
                    let want = if byte == b')' { b'(' } else { b'[' };
                    if open.pop() != Some(want) {
                        return None;
                    }
                }
                _ => {}
            }
            at += 1;
        }
        Some(if at < bytes.len() && bytes[at] == quote {
            at + 1
        } else {
            at
        })
    };
    let mut at = 0usize;
    while at < bytes.len() {
        match bytes[at] {
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                at = bytes[at..]
                    .iter()
                    .position(|&byte| byte == b'\n')
                    .map_or(bytes.len(), |offset| at + offset);
            }
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                match bytes[at + 2..].windows(2).position(|pair| pair == b"*/") {
                    Some(offset) => at += 2 + offset + 2,
                    None => {
                        budget::charge(bytes.len() - at);
                        at += 2;
                    }
                }
            }
            b'"' => {
                if at > 0
                    && bytes[at - 1] == b'R'
                    && let Some(raw_close) = raw_string_close(bytes, at)
                {
                    let contents_end = bytes[at + 1..]
                        .windows(raw_close.len())
                        .position(|window| window == raw_close.as_slice())
                        .map_or(bytes.len(), |offset| at + 1 + offset);
                    // Its contents lose their `{` and `}`; its closing
                    // sequence is code as written.
                    let end = (contents_end + raw_close.len()).min(bytes.len());
                    for (offset, &byte) in bytes[at + 1..end].iter().enumerate() {
                        let in_contents = at + 1 + offset < contents_end;
                        let closes = matches!(byte, b')' | b']' | b'}');
                        match byte {
                            b'{' | b'}' if in_contents => {}
                            b'(' | b'[' | b'{' => open.push(byte),
                            _ if closes && !close(&mut open, byte) => return false,
                            _ => {}
                        }
                    }
                    at = end;
                    continue;
                }
                match literal(&mut open, at, b'"') {
                    Some(end) => at = end,
                    None => return false,
                }
            }
            b'\'' => {
                let mut start = at;
                while start > 0
                    && (bytes[start - 1] == b'_' || bytes[start - 1].is_ascii_alphanumeric())
                {
                    start -= 1;
                }
                if start == at || matches!(&bytes[start..at], b"u8" | b"u" | b"U" | b"L") {
                    match literal(&mut open, at, b'\'') {
                        Some(end) => at = end,
                        None => return false,
                    }
                } else {
                    at += 1;
                }
            }
            byte @ (b'(' | b'[' | b'{') => {
                open.push(byte);
                at += 1;
            }
            byte @ (b')' | b']' | b'}') => {
                if !close(&mut open, byte) {
                    return false;
                }
                at += 1;
            }
            _ => {
                at += 1;
                at += bytes[at..]
                    .iter()
                    .position(|&byte| BRACKET_READING[usize::from(byte)])
                    .unwrap_or(bytes.len() - at);
            }
        }
    }
    open.is_empty()
}

/// What the usings of a C/C++ text bring in for a class lookup, and the
/// names their paths end in: the resolver's own reading of the text's
/// usings ([`codegraph_resolve::cpp_usings_of_source`], which
/// `cpp_supertypes::usings_in` reads a file's usings by), so a using is read
/// here exactly where the resolver reads one, whatever comments, literals
/// and white space it is written with.
#[derive(Debug, Default)]
struct UsingReading {
    /// The names a using-declaration (its last) or a namespace alias (its
    /// own) brings in.
    brought: HashSet<String>,
    /// The names of its namespace aliases, which a lookup reads for a name
    /// written with a leading `::` too.
    aliased: HashSet<String>,
    /// The last names of the usings' paths, sorted: a using-directive's, a
    /// using-declaration's or a namespace alias's.
    ends: Vec<String>,
}

impl UsingReading {
    /// The reading of `usings`, a text's.
    fn of(usings: &[CppUsing]) -> Self {
        let mut out = Self::default();
        for using in usings {
            if matches!(using.kind, UsingKind::Declaration | UsingKind::Alias) {
                out.brought.insert(using.name.clone());
            }
            if using.kind == UsingKind::Alias {
                out.aliased.insert(using.name.clone());
            }
            let end = using.path.rsplit("::").next().unwrap_or(&using.path);
            out.ends.push(end.to_string());
        }
        out.ends.sort_unstable();
        out.ends.dedup();
        out
    }

    fn path_ends(&self, name: &str) -> bool {
        self.ends
            .binary_search_by(|end| end.as_str().cmp(name))
            .is_ok()
    }
}

/// [`UsingReading`] of `text`. Linear in the text.
fn using_reading(text: &str) -> UsingReading {
    step!(text.len());
    UsingReading::of(&cpp_usings_of_source(text))
}

/// What the file-level test reads of one text ([`Seeds::test_text`]),
/// once for every file whose test reads it: where it writes each name, and
/// whether an open seed; its code ([`CodeText`]) and its usings
/// ([`UsingReading`]) when first asked for.
struct TestText<'t> {
    text: &'t str,
    offsets: WrittenNames,
    open: bool,
    code: std::cell::OnceCell<CodeText>,
    resolver_code: std::cell::OnceCell<CodeText>,
    usings: std::cell::OnceCell<UsingReading>,
    balanced: std::cell::OnceCell<bool>,
}

/// A text's code ([`code_text`]), with where it writes each name (where
/// the text does and the code keeps the name: blanking makes no name
/// character, so the code writes no name the text does not) and whether
/// an open seed.
struct CodeText {
    text: String,
    offsets: WrittenNames,
    open: bool,
}

/// Where a text writes each tested name it writes ([`name_offsets`]), by
/// the name's place in the tests' names, in that order: a name the text
/// does not write has no entry, so a text holds what it writes however many
/// names are tested.
#[derive(Debug, Default, PartialEq, Eq)]
struct WrittenNames(Vec<(usize, Vec<usize>)>);

impl WrittenNames {
    /// Where the text writes the name at `index`.
    fn of(&self, index: usize) -> &[usize] {
        self.0
            .binary_search_by_key(&index, |(at, _)| *at)
            .map_or(&[][..], |found| self.0[found].1.as_slice())
    }

    /// The places of the names the text writes, in order.
    fn indexes(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().map(|(index, _)| *index)
    }

    fn iter(&self) -> impl Iterator<Item = (usize, &[usize])> + '_ {
        self.0
            .iter()
            .map(|(index, offsets)| (*index, offsets.as_slice()))
    }

    /// The bytes [`count_kept`] counts of it: an [`ENTRY`] and the offsets
    /// of each name written.
    fn kept_bytes(&self) -> usize {
        self.0
            .iter()
            .map(|(_, offsets)| ENTRY + offsets.len() * std::mem::size_of::<usize>())
            .sum()
    }

    /// Every name's offsets, written or not, as `names` many lists.
    #[cfg(test)]
    fn dense(&self, names: usize) -> Vec<Vec<usize>> {
        (0..names).map(|index| self.of(index).to_vec()).collect()
    }
}

/// The file-level test's names in their order, with a table of their
/// places by name when they are more than a few ([`SCOPES_COMPARED`]): made
/// once for every text the test reads, and counted as kept.
struct TestNames<'n> {
    names: &'n [&'n str],
    by_name: Option<HashMap<&'n str, usize>>,
}

impl<'n> TestNames<'n> {
    fn of(names: &'n [&'n str]) -> Self {
        let by_name = (names.len() > SCOPES_COMPARED).then(|| {
            step!(names.len());
            count_kept(names.len() * ENTRY);
            names
                .iter()
                .enumerate()
                .map(|(index, name)| (*name, index))
                .collect()
        });
        Self { names, by_name }
    }
}

impl<'t> TestText<'t> {
    fn code(&self, names: &[&str], open: &OpenNames) -> &CodeText {
        self.code
            .get_or_init(|| self.code_of(code_text(self.text), names, open))
    }

    fn resolver_code(&self, names: &[&str], open: &OpenNames) -> &CodeText {
        self.resolver_code.get_or_init(|| {
            let lines = resolver_code_lines(self.text);
            let mut text = String::with_capacity(self.text.len());
            for (index, (line, raw)) in lines.iter().zip(self.text.split('\n')).enumerate() {
                if index > 0 {
                    text.push('\n');
                }
                text.push_str(line);
                // Each line keeps its bytes' places: a line the resolver
                // cut short (at a comment, a `\r`) is padded.
                text.extend(std::iter::repeat_n(
                    ' ',
                    raw.len().saturating_sub(line.len()),
                ));
            }
            self.code_of(text, names, open)
        })
    }

    /// [`CodeText`] of `text`, a code of this text that keeps its bytes'
    /// places.
    fn code_of(&self, text: String, names: &[&str], open: &OpenNames) -> CodeText {
        step!(text.len());
        let bytes = text.as_bytes();
        let mut offsets = Vec::new();
        for (index, written) in self.offsets.iter() {
            step!(written.len());
            let name = names[index].as_bytes();
            let kept: Vec<usize> = written
                .iter()
                .copied()
                .filter(|&at| bytes.get(at..).is_some_and(|rest| rest.starts_with(name)))
                .collect();
            if !kept.is_empty() {
                offsets.push((index, kept.into_boxed_slice().into_vec()));
            }
        }
        offsets.shrink_to_fit();
        let offsets = WrittenNames(offsets);
        // What the code keeps: its text and where it writes the names.
        count_kept(ENTRY + text.len() + offsets.kept_bytes());
        let open = self.open && open.written_in(&text);
        CodeText {
            text,
            offsets,
            open,
        }
    }

    /// Whether its code's brackets balance ([`code_brackets_balance`]): told
    /// from the text's counts of each when they agree, which a comment's or
    /// a literal's brackets seldom make up for.
    fn balanced(&self) -> bool {
        *self.balanced.get_or_init(|| {
            step!(self.text.len());
            // Each opening bracket counts one up, its closing one down,
            // counted a run of bytes at a time into counts a run cannot
            // overflow.
            let mut depths = [0i64; 3];
            for run in self.text.as_bytes().chunks(usize::from(u8::MAX)) {
                let mut counts = [0u8; 6];
                for &byte in run {
                    counts[0] += u8::from(byte == b'(');
                    counts[1] += u8::from(byte == b')');
                    counts[2] += u8::from(byte == b'[');
                    counts[3] += u8::from(byte == b']');
                    counts[4] += u8::from(byte == b'{');
                    counts[5] += u8::from(byte == b'}');
                }
                for (depth, pair) in depths.iter_mut().zip(counts.chunks(2)) {
                    *depth += i64::from(pair[0]) - i64::from(pair[1]);
                }
            }
            depths == [0; 3] || code_brackets_balance(self.text)
        })
    }

    fn usings(&self) -> &UsingReading {
        self.usings.get_or_init(|| using_reading(self.text))
    }

    /// The bytes this text holds of where it and its codes write the tested
    /// names ([`DECLARED_HELD`]).
    #[cfg(test)]
    fn held_bytes(&self) -> usize {
        let of = |offsets: &WrittenNames| {
            offsets.0.capacity() * std::mem::size_of::<(usize, Vec<usize>)>()
                + offsets
                    .0
                    .iter()
                    .map(|(_, offsets)| offsets.capacity() * std::mem::size_of::<usize>())
                    .sum::<usize>()
        };
        of(&self.offsets)
            + [&self.code, &self.resolver_code]
                .into_iter()
                .filter_map(std::cell::OnceCell::get)
                .map(|code| of(&code.offsets))
                .sum::<usize>()
    }
}

/// Whether the file-level test narrows `target`: one whose sites can be
/// told apart ([`Target::narrowable`]), not put behind a namespace macro's
/// prefix, and declared in a namespace (a global class is found from
/// anywhere no nearer one is).
fn file_narrowable(target: &Target) -> bool {
    target.narrowable && !target.macro_prefixed && !parent_scope(&target.qualified).is_empty()
}

/// The most scopes of a set [`holders`] compares a scope with one by one,
/// rather than looking each scope around it up.
const SCOPES_COMPARED: usize = 8;

/// How many of `set`'s scopes `scope` is inside of (itself among them, the
/// global scope around every one), with one of them: a few compared one by
/// one, more looked up for each scope around it (O(its depth)).
fn holders<'s>(scope: &str, set: &HashSet<&'s str>) -> (usize, Option<&'s str>) {
    let mut count = 0usize;
    let mut found = None;
    if set.len() <= SCOPES_COMPARED {
        for &outer in set {
            step!(1);
            if outer.is_empty()
                || scope == outer
                || scope
                    .strip_prefix(outer)
                    .is_some_and(|rest| rest.starts_with("::"))
            {
                count += 1;
                found = Some(outer);
            }
        }
    } else {
        for around in scopes_around(scope) {
            step!(1);
            if let Some(&outer) = set.get(around) {
                count += 1;
                found = Some(outer);
            }
        }
    }
    (count, found)
}

/// What the file-level test reads of the targets of one name
/// ([`Seeds::name_tests`]).
#[derive(Debug, Default)]
struct NameTest<'s> {
    /// A target of the name the test can't narrow ([`file_narrowable`]):
    /// every file writing the name may change.
    wide: bool,
    /// The namespaces of the narrowed targets.
    enclosings: HashSet<&'s str>,
    /// Their last segments.
    lasts: BTreeSet<&'s str>,
    /// The scopes of the unchanged C++ classes of the name a header
    /// declares.
    held: HashSet<&'s str>,
    /// The names inside the targets ([`Target::members`]).
    members: BTreeSet<String>,
}

/// Each scope `scope` is inside of, at a `::` boundary: itself, then every
/// prefix before a `::`, then the global scope (`a::b`: `a::b`, `a`, ``).
fn scopes_around(scope: &str) -> impl Iterator<Item = &str> {
    let bytes = scope.as_bytes();
    // Where `split("::")` cuts (`scopes_within`): every `::` unless three
    // colons run together, when only those it finds from the left.
    let left: Vec<usize> = if scope.contains(":::") {
        scope.match_indices("::").map(|(at, _)| at).collect()
    } else {
        Vec::new()
    };
    let every = left.is_empty();
    let cuts = (0..bytes.len().saturating_sub(1))
        .rev()
        .filter(move |&at| every && bytes[at] == b':' && bytes[at + 1] == b':')
        .chain(left.into_iter().rev());
    std::iter::once(scope)
        .chain(cuts.map(move |at| &scope[..at]))
        .chain((!scope.is_empty()).then_some(""))
}

/// Whether a class lookup of `name` the `texts` write (with `nodes`, each
/// text's) may find one of the targets `test` reads, or find it no more,
/// as `cpp_class_written` looks a name up from where a receiver's declared
/// or held type, an `auto` loop's element, a base or a construction is
/// written: inside a target's namespace (a node of a text in it), through
/// what a text writes of the namespace (a qualified name through it,
/// [`writes_namespace_path`], or a using-directive, a using-declaration or
/// a namespace alias whose path ends in it, [`UsingReading::ends`]), by
/// `::name` (the global scope's, or by its tail), as a template's member,
/// through a first segment an alias or a using names
/// ([`qualified_writing`], [`UsingReading::brought`]; `usings` gives those
/// of `raws`, the texts as the resolver reads them, which `texts` are or
/// are the code of), or by the only-namesake fallback
/// from a scope
/// no unchanged class of the name a header declares is around
/// ([`NameTest::held`], the target's own namespace aside), from the lines
/// of a function, class or alias there that write the name alone. Linear
/// in the texts and their nodes (with their scopes' depths), not in the
/// targets or in the qualifiers a text writes: each node's scopes are
/// looked up in the sets once, each text's usings read once.
#[allow(clippy::too_many_arguments)]
fn name_may_change_file<'u>(
    test: &NameTest<'_>,
    name: &str,
    lookups: &Lookups,
    texts: &[&str],
    ascii: &[bool],
    offsets: &[&[usize]],
    nodes: &[&[codegraph_store::queries::NodeNamesSpan]],
    usings: &dyn Fn(usize) -> &'u UsingReading,
    raws: &[&str],
) -> bool {
    if test.wide {
        return true;
    }
    if test.enclosings.is_empty() {
        return false;
    }
    for node in nodes.iter().flat_map(|nodes| nodes.iter()) {
        step!(1);
        if node.kind != NodeKind::File && holders(&node.qualified_name, &test.enclosings).0 > 0 {
            return true;
        }
    }
    // Through a namespace a text writes: a path through it, or a using whose
    // path the resolver reads ends in it. Only a text writing the
    // namespace's name with a `;` after it may hold such a using; a text's
    // code may blank one the resolver reads (a literal's `;`, the rest of a
    // line past `'"'`), so that is told from the text.
    let through = |text: usize, last: &str| {
        budget::charge(texts[text].len() + raws[text].len());
        let written = writes_namespace_path(texts[text], last, name);
        let may_end = if std::ptr::eq(texts[text], raws[text]) {
            written.may_end
        } else {
            writes_namespace_path(raws[text], last, name).may_end
        };
        written.path || (may_end && usings(text).path_ends(last))
    };
    // A few namespaces are searched for one by one, more in one pass over
    // each text's names.
    if test.lasts.len() <= 4 {
        for last in &test.lasts {
            step!(texts.len());
            if (0..texts.len()).any(|text| through(text, last)) {
                return true;
            }
        }
    } else {
        for (index, text) in texts.iter().enumerate() {
            let lasts: Vec<&str> = identifiers(text)
                .filter(|word| {
                    step!(1);
                    test.lasts.contains(word)
                })
                .collect::<BTreeSet<&str>>()
                .into_iter()
                .collect();
            if lasts.iter().any(|last| through(index, last))
                || (!std::ptr::eq(*text, raws[index])
                    && usings(index)
                        .ends
                        .iter()
                        .any(|end| test.lasts.contains(end.as_str())))
            {
                return true;
            }
        }
    }
    let mut firsts: BTreeSet<&str> = BTreeSet::new();
    for ((text, offsets), &ascii) in texts.iter().zip(offsets).zip(ascii) {
        step!(offsets.len());
        match qualified_firsts(text, offsets, ascii) {
            Some(written) => firsts.extend(written),
            None => return true,
        }
    }
    if firsts.into_iter().any(|first| {
        step!(1);
        lookups.namespace_aliases.contains(first)
            || lookups.alias_names.contains(first)
            || (0..texts.len()).any(|text| usings(text).brought.contains(first))
    }) {
        return true;
    }
    // The fallback reads a name written alone (a qualified one is looked up
    // by the rules above): where no `::` comes right before it. A node in
    // no scope the unchanged classes hold, or one of the name, may reach
    // every target; one in a single such scope only a target there, which
    // that class holds for every other.
    for ((text, offsets), nodes) in texts.iter().zip(offsets).zip(nodes) {
        let bytes = text.as_bytes();
        let alone: Vec<usize> = offsets
            .iter()
            .copied()
            .filter(|&at| written_alone(bytes, at))
            .collect();
        let mut lines: Option<Vec<i64>> = None;
        for node in nodes.iter().filter(|node| SCOPE_KINDS.contains(&node.kind)) {
            step!(1);
            // A class's base clause never finds the class itself.
            let reaches = if node.name == name {
                None
            } else {
                match holders(parent_scope(&node.qualified_name), &test.held) {
                    (0, _) => None,
                    (1, scope) => scope,
                    _ => continue,
                }
            };
            if reaches.is_some_and(|scope| !test.enclosings.contains(scope)) {
                continue;
            }
            let lines = lines.get_or_insert_with(|| name_lines(text, &alone));
            let end = if node.end_line != 0 {
                node.end_line
            } else {
                node.start_line
            };
            // A declaration begun above a line is read over six lines.
            let start = node
                .start_line
                .saturating_sub(i64::try_from(DECLARATION_LINES).unwrap_or(i64::MAX));
            // The first line from the node's start on (the lines ascend).
            step!(1);
            let first = lines.partition_point(|&line| line < start);
            if lines.get(first).is_some_and(|&line| line <= end) {
                return true;
            }
        }
    }
    false
}

/// Whether the name at `bytes[at..]` may be read alone: no name and `::`
/// right before it. Receiver inference's declarator pattern reads a type's
/// qualifiers only written with no white space around their `::`s, and no
/// leading `::` (`[A-Za-z_][\w:]*`), so `a :: Name` and `::Name` are `Name`
/// alone to it.
fn written_alone(bytes: &[u8], at: usize) -> bool {
    let is_name = |byte: u8| byte == b'_' || byte.is_ascii_alphanumeric();
    !(at >= 3 && &bytes[at - 2..at] == b"::" && is_name(bytes[at - 3]))
}

/// [`FromNode`] of a node as the store holds it.
fn from_node_of(node: &codegraph_store::queries::NodeNamesSpan) -> FromNode {
    FromNode {
        is_file: node.kind == NodeKind::File,
        qualified: node.qualified_name.clone(),
        function_start: matches!(node.kind, NodeKind::Method | NodeKind::Function)
            .then_some(node.start_line),
    }
}

/// Whether `text` writes the name `name` as a whole word.
fn writes_name(text: &str, name: &str) -> bool {
    !name.is_empty() && text.contains(name) && writes_path(text, name)
}

/// [`name_offsets`] of each of `names` in `text`, and whether it writes
/// one of `others` ([`writes_name`], [`OpenNames::written_in`]).
fn names_in(text: &str, names: &TestNames<'_>, others: &OpenNames) -> (WrittenNames, bool) {
    (offsets_of_names(text, names), others.written_in(text))
}

/// Whether `name` is an identifier, `[A-Za-z_][A-Za-z0-9_]*`.
fn is_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte == b'_' || byte.is_ascii_alphabetic())
        && bytes.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
}

/// [`name_offsets`] of each of `names` that `text` writes: a few searched
/// for one by one, more found in one pass over the text's names. What it
/// keeps, an entry for each name written and its offsets, is counted as
/// kept.
fn offsets_of_names(text: &str, names: &TestNames<'_>) -> WrittenNames {
    let mut out = Vec::new();
    match &names.by_name {
        None => {
            for (index, name) in names.names.iter().enumerate() {
                step!(1);
                let offsets: Vec<usize> = name_offsets(text, name).collect();
                step!(offsets.len());
                if !offsets.is_empty() {
                    out.push((index, offsets.into_boxed_slice().into_vec()));
                }
            }
        }
        Some(by_name) => {
            // Each name written and where, in the text's order, then by name.
            let mut found: Vec<(usize, usize)> = Vec::new();
            for word in identifiers(text) {
                step!(1);
                if let Some(&index) = by_name.get(word) {
                    found.push((index, word.as_ptr() as usize - text.as_ptr() as usize));
                }
            }
            step!(found.len());
            found.sort_by_key(|(index, _)| *index);
            for run in found.chunk_by(|a, b| a.0 == b.0) {
                out.push((run[0].0, run.iter().map(|(_, at)| *at).collect()));
            }
        }
    }
    out.shrink_to_fit();
    let out = WrittenNames(out);
    count_kept(ENTRY + out.kept_bytes());
    out
}

/// The bytes of a text [`matches_of`] searches at a time.
const SEARCH_WINDOW: usize = 4096;

/// Where `needle` is in `text`, as `text.match_indices(needle)` finds it:
/// from the left, each match after the one before it. The text is searched
/// a window at a time ([`SEARCH_WINDOW`], with the bytes a match begun in
/// it may run on to): a window holding no match is told so by
/// `str::contains`, which reads many bytes at once, and one that holds one
/// is searched from where the last match ended.
fn matches_of<'t>(text: &'t str, needle: &'t str) -> impl Iterator<Item = usize> + 't {
    matches_in(text, needle, SEARCH_WINDOW)
}

/// [`matches_of`] with windows of `window` bytes (at least one).
fn matches_in<'t>(
    text: &'t str,
    needle: &'t str,
    window: usize,
) -> impl Iterator<Item = usize> + 't {
    // An empty needle matches at every character boundary.
    let empty = needle
        .is_empty()
        .then(|| text.match_indices(needle).map(|(at, _)| at))
        .into_iter()
        .flatten();
    let char_end = |mut at: usize| {
        while !text.is_char_boundary(at) {
            at += 1;
        }
        at
    };
    let mut at = if needle.is_empty() { text.len() } else { 0 };
    let windowed = std::iter::from_fn(move || {
        while at < text.len() {
            let core = char_end(at.saturating_add(window.max(1)).min(text.len()));
            let area = char_end(core.saturating_add(needle.len() - 1).min(text.len()));
            let searched = &text[at..area];
            if searched.contains(needle)
                && let Some(found) = searched.find(needle).map(|found| at + found)
                && found < core
            {
                at = found + needle.len();
                return Some(found);
            }
            at = core;
        }
        None
    });
    empty.chain(windowed)
}

/// Each whole-word occurrence of `name` in `text`, with its byte offset:
/// no ASCII name byte right after it, and none before it but where the
/// resolver starts a name past digits ([`name_starts_at`]).
fn name_offsets<'t>(text: &'t str, name: &'t str) -> impl Iterator<Item = usize> + 't {
    let bytes = text.as_bytes();
    let is_name = |byte: u8| byte == b'_' || byte.is_ascii_alphanumeric();
    let found = !name.is_empty() && text.contains(name);
    found
        .then(|| matches_of(text, name))
        .into_iter()
        .flatten()
        .filter(move |&at| {
            name_starts_at(bytes, at)
                && bytes
                    .get(at + name.len())
                    .is_none_or(|&byte| !is_name(byte))
        })
}

/// The lines (1-based) of `text` the byte `offsets` (ascending) are on.
fn name_lines(text: &str, offsets: &[usize]) -> Vec<i64> {
    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let (mut line, mut counted) = (1i64, 0usize);
    for &at in offsets {
        line +=
            i64::try_from(bytes[counted..at].iter().filter(|&&b| b == b'\n').count()).unwrap_or(0);
        counted = at;
        lines.push(line);
    }
    lines
}

/// What a text writes of a namespace's last segment ([`writes_namespace_path`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct NamespaceWriting {
    /// A path through it to the class.
    path: bool,
    /// A `;` after it, where a using's path may end in it.
    may_end: bool,
}

/// Whether `text` writes a path through the namespace whose last segment is
/// `last` to the class `name` (`blob_db::Slice`, the segment after a
/// namespace's last being the class's own name in any path to it), and
/// whether a `;` follows `last`, where a using's path may end in it
/// ([`UsingReading::ends`] tells): past white space as `\s` reads it and
/// comments, which the resolver blanks ([`skip_using_space`]).
fn writes_namespace_path(text: &str, last: &str, name: &str) -> NamespaceWriting {
    let bytes = text.as_bytes();
    let is_name = |byte: u8| byte == b'_' || byte.is_ascii_alphanumeric();
    let mut out = NamespaceWriting::default();
    let ends = CommentEnds::of(bytes);
    for at in name_offsets(text, last) {
        let after = skip_using_space(text, &ends, at + last.len());
        if !bytes[after..].starts_with(b"::") {
            out.may_end |= bytes[after..].starts_with(b";");
            continue;
        }
        let rest = &bytes[skip_using_space(text, &ends, after + 2)..];
        out.path |= rest.starts_with(name.as_bytes())
            && rest.get(name.len()).is_none_or(|&byte| !is_name(byte));
    }
    out
}

/// [`skip_code_space`] past white space as the resolver's `\s` reads it
/// besides: a vertical tab, and a character outside ASCII that is.
fn skip_using_space(text: &str, ends: &CommentEnds<'_>, mut at: usize) -> usize {
    let bytes = text.as_bytes();
    loop {
        at = skip_code_space(bytes, ends, at);
        match bytes.get(at) {
            Some(0x0b) => at += 1,
            Some(byte) if !byte.is_ascii() => match text[at..].chars().next() {
                Some(c) if c.is_whitespace() => at += c.len_utf8(),
                _ => return at,
            },
            _ => return at,
        }
    }
}

/// Back from `at` in `text` past white space as the resolver's `\s` reads
/// it (Unicode `White_Space`), short of a line break.
fn back_space(text: &str, mut at: usize) -> usize {
    while let Some(c) = text[..at].chars().next_back() {
        if c == '\n' || !c.is_whitespace() {
            break;
        }
        at -= c.len_utf8();
    }
    at
}

/// Past white space from `at` in `text` as the resolver's `\s` reads it
/// (Unicode `White_Space`), line breaks included.
fn skip_space(text: &str, mut at: usize) -> usize {
    while let Some(c) = text[at..].chars().next() {
        if !c.is_whitespace() {
            break;
        }
        at += c.len_utf8();
    }
    at
}

/// Where a text's comments end, found once for all the skips past them a
/// reading of the text makes ([`skip_code_space`]): the bytes a `*/`
/// starts at, and the line breaks, in order.
struct CommentEnds<'t> {
    bytes: &'t [u8],
    closes: std::cell::OnceCell<Vec<usize>>,
    breaks: std::cell::OnceCell<Vec<usize>>,
}

impl<'t> CommentEnds<'t> {
    fn of(bytes: &'t [u8]) -> Self {
        Self {
            bytes,
            closes: std::cell::OnceCell::new(),
            breaks: std::cell::OnceCell::new(),
        }
    }

    /// The first `*/` that starts at `from` or after it.
    fn close(&self, from: usize) -> Option<usize> {
        let closes = self.closes.get_or_init(|| {
            step!(self.bytes.len());
            (0..self.bytes.len().saturating_sub(1))
                .filter(|&at| &self.bytes[at..at + 2] == b"*/")
                .collect()
        });
        step!(1);
        closes.get(closes.partition_point(|&at| at < from)).copied()
    }

    /// The first line break at `from` or after it.
    fn line_break(&self, from: usize) -> Option<usize> {
        let breaks = self.breaks.get_or_init(|| {
            step!(self.bytes.len());
            (0..self.bytes.len())
                .filter(|&at| self.bytes[at] == b'\n')
                .collect()
        });
        step!(1);
        breaks.get(breaks.partition_point(|&at| at < from)).copied()
    }
}

/// Past white space and comments from `at` on: a line comment to its
/// line's end, a block comment past its close (or to the end), none of
/// which a qualified name the resolver reads holds. Where each comment ends
/// is looked up in `ends` (`bytes`'), so the skips of one reading read each
/// comment once however many start in it.
fn skip_code_space(bytes: &[u8], ends: &CommentEnds<'_>, mut at: usize) -> usize {
    loop {
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        let rest = bytes.get(at..).unwrap_or_default();
        if rest.starts_with(b"//") {
            at = ends.line_break(at).unwrap_or(bytes.len());
        } else if rest.starts_with(b"/*") {
            at = ends.close(at + 2).map_or(bytes.len(), |close| close + 2);
        } else {
            return at;
        }
    }
}

/// How `text` writes a name at each of `offsets` qualified, in a way a
/// class lookup reads without the target's namespace written before `::`
/// ([`written_path`] on its line): `None` when one reaches by its own
/// writing, `::name` (by its tail, any namesake), a template's member
/// (`Box<T>::name`, which the declared-type lane reads as any) or past a
/// comment; otherwise the first segments of its qualified writings, of
/// which one reaches when a namespace alias names it (the file's or the
/// project's, which `cpp_class_written` reads for `::a::name` too), a type
/// alias does (a construction spelled through an alias is the alias's,
/// `resolve_cpp_constructor`) or a using of the texts may bring it in.
/// A writing whose reading back reaches an earlier one's name (a seed
/// qualifying the seed, `Iterator::Iterator`) reads on from there as that
/// one did, whose first segments are in already: it takes that one's
/// reading, so writings that qualify each other are read back once.
fn qualified_writing<'t>(text: &'t str, offsets: &[usize]) -> Option<BTreeSet<&'t str>> {
    qualified_writing_by(text, offsets, Reading::Words)
}

/// [`qualified_writing`] with each segment's name read as `reading` reads
/// it.
fn qualified_writing_by<'t>(
    text: &'t str,
    offsets: &[usize],
    reading: Reading,
) -> Option<BTreeSet<&'t str>> {
    let bytes = text.as_bytes();
    let back = |at: usize| back_space(text, at);
    let mut firsts = BTreeSet::new();
    // A block comment ending right before may hide a `::`.
    let comment_ends = |at: usize| at >= 2 && &bytes[at - 2..at] == b"*/";
    // The writings read back so far, each with whether a reading that
    // reaches it from a later writing, with its name as that reading's first
    // segment, adds the name there: from there on it reads as this one did.
    let mut reached: HashMap<usize, bool> = HashMap::new();
    'offsets: for &at in offsets {
        let mut cursor = back(at);
        step!(at - cursor);
        let mut first: Option<&str> = None;
        // Whether a reading reaching `at` adds the name there: unless its
        // next `::` follows a name with no white space around, as here.
        let mut adds: Option<bool> = None;
        // A reading may begin at any `::` white space parts from the name
        // before it: receiver inference's declarator pattern reads
        // qualifiers written with no white space around their `::`s
        // (`[A-Za-z_][\w:]*`, so `b` begins `a :: b::name`), and a name
        // white space parts from a `::` may be a keyword before a global
        // one (`struct ::name`). Each such reading's first segment counts.
        // Where the segment right of the next `::` begins.
        let mut right = at;
        loop {
            if comment_ends(cursor) {
                return None;
            }
            if cursor < 2 || &bytes[cursor - 2..cursor] != b"::" {
                break;
            }
            let before = back(cursor - 2);
            step!(cursor - before);
            if comment_ends(before) || (before > 0 && bytes[before - 1] == b'>') {
                return None;
            }
            let name = name_before(text, before, reading);
            let named = name.is_some();
            let spaced_left = before != cursor - 2;
            let stops = !named || spaced_left || cursor != right;
            adds.get_or_insert(stops);
            if stops {
                match first {
                    Some(first) => {
                        firsts.insert(first);
                    }
                    // `::name` reads by its tail; `name` past `:: ` alone.
                    None if !named || spaced_left => return None,
                    None => {}
                }
                if !named {
                    break;
                }
            }
            let start = name.unwrap_or(before);
            first = Some(&text[start..before]);
            if let Some(&adds_there) = reached.get(&start) {
                step!(before - start);
                if adds_there {
                    firsts.insert(&text[start..before]);
                }
                reached.insert(at, adds.unwrap_or(true));
                continue 'offsets;
            }
            right = start;
            cursor = back(start);
            step!(before - cursor);
        }
        firsts.extend(first);
        reached.insert(at, adds.unwrap_or(true));
    }
    Some(firsts)
}

/// The first segments of `text`'s qualified writings at `offsets` for
/// every way the resolver reads a qualifier ([`qualified_writing`]): its
/// words, and on a text holding a byte outside ASCII (`ascii` false) its
/// ASCII runs too ([`Reading::Ascii`], `e` of `Größe::Slice`); `None` (any)
/// where one reads by its own writing, or a first segment starts outside
/// ASCII, which the declarator pattern's `[A-Za-z_][\w:]*` reads from its
/// first ASCII name character on, or not at all.
fn qualified_firsts<'t>(
    text: &'t str,
    offsets: &[usize],
    ascii: bool,
) -> Option<BTreeSet<&'t str>> {
    let mut firsts = qualified_writing(text, offsets)?;
    if firsts.iter().any(|first| !first.as_bytes()[0].is_ascii()) {
        return None;
    }
    if !ascii {
        firsts.extend(qualified_writing_by(text, offsets, Reading::Ascii)?);
    }
    Some(firsts)
}

/// Whether `text` writes `name` qualified so that a class lookup may reach
/// a target through it ([`qualified_writing`]), the first segments
/// `named` says reach.
#[cfg(test)]
fn qualified_writing_may_reach(text: &str, name: &str, named: &dyn Fn(&str) -> bool) -> bool {
    let offsets: Vec<usize> = name_offsets(text, name).collect();
    qualified_writing(text, &offsets).is_none_or(|firsts| firsts.into_iter().any(named))
}

/// Whether an alias `alias` (qualified) declared as `declaration` may name
/// the class `target` (qualified): for a scope around the alias, the
/// declaration writes the target's name past it (`Slice` in
/// `ns::blob_db` for `ns::blob_db::Slice`, `blob_db::Slice` in `ns`).
#[cfg(test)]
fn alias_may_name(target: &str, alias: &str, declaration: &str) -> bool {
    alias_writes(
        &squashed(declaration),
        &scopes_within(parent_scope(alias)),
        target,
    )
}

/// A declaration with the white space around its `::`s dropped, as
/// [`alias_may_name`] reads it.
fn squashed(declaration: &str) -> String {
    declaration
        .split("::")
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("::")
}

/// Whether `squashed` (a declaration, [`squashed`]) writes `target` past
/// one of `scopes` (those around the alias, [`scopes_within`]).
fn alias_writes(squashed: &str, scopes: &[String], target: &str) -> bool {
    scopes.iter().any(|scope| {
        let rest = if scope.is_empty() {
            Some(target)
        } else {
            target
                .strip_prefix(scope.as_str())
                .and_then(|rest| rest.strip_prefix("::"))
        };
        rest.is_some_and(|rest| writes_path(squashed, rest))
    })
}

/// Whether `qualified` is names (`[A-Za-z0-9_]+`) parted by single `::`s:
/// then a `::` in it parts two of its names, and a text writes it as a
/// whole ([`writes_path`]) exactly where a run of names parted by `::`s
/// spells it.
fn is_plain_path(qualified: &str) -> bool {
    !qualified.is_empty()
        && qualified.split("::").all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
        })
}

/// Narrowable targets a class lookup may find, as
/// [`Lookups::may_find_any`] reads them: all of them, and when there are
/// more than a few, the plain ones ([`is_plain_path`]) indexed by what
/// a lookup compares (those a header declares, and those only sources
/// declare, by source), the odd ones aside. Built once for many lookups,
/// in proportion to the targets and their names.
#[derive(Debug, Default)]
struct FindTargets<'s> {
    all: Vec<&'s Target>,
    header: FindIndex<'s>,
    sources: HashMap<&'s str, FindIndex<'s>>,
    odd: Vec<&'s Target>,
}

/// [`FindTargets`]' plain targets that one file sees.
#[derive(Debug, Default)]
struct FindIndex<'s> {
    any: bool,
    macro_prefixed: bool,
    /// Each one's qualified name, with whether it is a global class.
    qualified: HashMap<&'s str, bool>,
    /// The tails at a `::` of their qualified names (each name one).
    tails: HashSet<&'s str>,
    /// The longest qualified name.
    longest: usize,
    /// The namespaces or classes they are in (none global), and the tails
    /// of those.
    enclosings: HashSet<&'s str>,
    enclosing_tails: HashSet<&'s str>,
    /// A global one, and one in a namespace or class.
    global: bool,
    nested: bool,
}

impl<'s> FindIndex<'s> {
    fn add(&mut self, target: &'s Target) {
        step!(1);
        let qualified = target.qualified.as_str();
        let enclosing = parent_scope(qualified);
        self.any = true;
        self.macro_prefixed |= target.macro_prefixed;
        self.qualified.insert(qualified, enclosing.is_empty());
        self.longest = self.longest.max(qualified.len());
        let tails = |set: &mut HashSet<&'s str>, path: &'s str| {
            set.insert(path);
            for (at, _) in path.match_indices("::") {
                step!(1);
                set.insert(&path[at + 2..]);
            }
        };
        tails(&mut self.tails, qualified);
        if enclosing.is_empty() {
            self.global = true;
        } else {
            self.nested = true;
            self.enclosings.insert(enclosing);
            tails(&mut self.enclosing_tails, enclosing);
        }
    }
}

impl<'s> FindTargets<'s> {
    fn of(targets: impl Iterator<Item = &'s Target>) -> Self {
        let mut out = Self {
            all: targets.collect(),
            ..Self::default()
        };
        if out.all.len() <= SCOPES_COMPARED {
            return out;
        }
        for &target in &out.all {
            if !is_plain_path(&target.qualified) {
                out.odd.push(target);
            } else if target.files.header {
                out.header.add(target);
            } else {
                // Sorted, each once ([`DeclaringFiles`]).
                for file in target.files.iter() {
                    out.sources.entry(file).or_default().add(target);
                }
            }
        }
        out
    }
}

/// What [`Seeds::close`] tells an alias by of one name's targets, built
/// once for every alias writing the name.
#[derive(Debug, Default)]
struct NameTargets<'s> {
    /// A target that is not narrowable: every alias writing the name may
    /// name it.
    wide: bool,
    /// A narrowable one.
    narrow: bool,
    /// The narrowable ones' qualified names.
    qualified: HashSet<&'s str>,
    /// The narrowable ones that are no plain path, told one by one (the
    /// plain ones by [`TargetPaths`]).
    odd: Vec<&'s str>,
    /// All of them, and the narrowable ones that came, indexed for a class
    /// lookup on first use ([`Self::came`]).
    targets: &'s [Target],
    came: std::cell::OnceCell<FindTargets<'s>>,
}

impl<'s> NameTargets<'s> {
    fn of(targets: &'s [Target]) -> Self {
        let mut out = Self {
            targets,
            ..Self::default()
        };
        for target in targets {
            step!(1);
            if !target.narrowable {
                out.wide = true;
                continue;
            }
            out.narrow = true;
            let qualified = target.qualified.as_str();
            out.qualified.insert(qualified);
            if !is_plain_path(qualified) {
                out.odd.push(qualified);
            }
        }
        out
    }

    /// The narrowable targets that came, for [`Lookups::may_find_any`].
    fn came(&self) -> &FindTargets<'s> {
        self.came.get_or_init(|| {
            FindTargets::of(
                self.targets
                    .iter()
                    .filter(|target| target.narrowable && target.came),
            )
        })
    }
}

/// How a construction through an alias may pick its owner, read once for
/// the alias ([`alias_may_own`]): never, whatever the class, or a class
/// of the spelling the alias's type has when no unchanged class around
/// the alias but it has that spelling (`blockers`, those that do).
#[derive(Debug)]
enum AliasOwner {
    Never,
    Any,
    Spelled {
        spelled: String,
        blockers: Vec<String>,
    },
}

impl AliasOwner {
    fn of(lookups: &Lookups, alias: &str, name: &str, declaration: &str) -> Self {
        // The resolver's reading of the declaration (a pattern built from
        // the alias's name): once for the alias.
        step!(declaration.len());
        // The type the alias declares, as the resolver reads it
        // (`aliased_type_in`): none for a typedef whose first declarator is
        // no name ending in the alias's (`typedef R (*F)(…)`, an array's,
        // `typedef T* P, A;` for `A`), which no construction follows.
        let Some(written) = aliased_type_in(declaration, name) else {
            return Self::Never;
        };
        // The class the type names, as `cpp_type_name` reads it (past its
        // template arguments, cv-qualifiers, `typename`, an elaborated
        // keyword, pointers and references); one that is no plain path may.
        let Some(segments) = cpp_type_segments(&written) else {
            return Self::Any;
        };
        let spelled = segments.join("::");
        let last = spelled.rsplit("::").next().unwrap_or(&spelled);
        let blockers = scopes_within(parent_scope(alias))
            .iter()
            .filter_map(|scope| {
                step!(1);
                let candidate = if scope.is_empty() {
                    last.to_string()
                } else {
                    format!("{scope}::{last}")
                };
                (spelling_matches(&spelled, &candidate)
                    && lookups
                        .unchanged
                        .get(&candidate)
                        .is_some_and(|declarations| {
                            declarations
                                .iter()
                                .any(|declaration| declaration.cpp && declaration.class_like)
                        }))
                .then_some(candidate)
            })
            .collect();
        Self::Spelled { spelled, blockers }
    }

    /// [`alias_may_own`] of the class `target` (qualified).
    fn may_own(&self, target: &str) -> bool {
        match self {
            Self::Never => false,
            Self::Any => true,
            Self::Spelled { spelled, blockers } => {
                spelling_matches(spelled, target) && blockers.iter().all(|other| other == target)
            }
        }
    }

    /// Whether it may own a narrowable target of `targets` that is a plain
    /// path (the odd ones are told one by one): the only blocker, or, with
    /// none, one the spelling ends in (`ends_in_one`, told of the spelling).
    fn may_own_one(
        &self,
        targets: &NameTargets<'_>,
        ends_in_one: impl FnOnce(&str) -> bool,
    ) -> bool {
        match self {
            Self::Never => false,
            Self::Any => targets.narrow,
            Self::Spelled { spelled, blockers } => match blockers.as_slice() {
                [] => ends_in_one(spelled),
                [only] => targets.qualified.contains(only.as_str()),
                _ => false,
            },
        }
    }
}

/// Whether qualified name `qualified` has the type spelling `spelled` of
/// [`alias_may_own`]: ends in it, or, spelled with no `::`, has it as its
/// last name.
fn spelling_matches(spelled: &str, qualified: &str) -> bool {
    if spelled.contains("::") {
        ends_in(qualified, spelled)
    } else {
        qualified.rsplit("::").next() == Some(spelled)
    }
}

/// The targets [`Seeds::close`] tells the aliases by: each name's
/// ([`NameTargets`]) and the plain narrowable ones by their segments
/// ([`TargetPaths`]), each built on first use. An alias is told by them in
/// proportion to its declaration and its scope, not to its names' targets.
struct AliasTargets<'s> {
    targets: &'s HashMap<String, Vec<Target>>,
    names: HashMap<&'s str, NameTargets<'s>>,
    paths: Option<TargetPaths<'s>>,
}

/// The plain narrowable targets of [`AliasTargets`] by their segments
/// ([`PathTrie`]), with the names each is a target of.
struct TargetPaths<'s> {
    trie: PathTrie<'s>,
    names: Vec<Vec<&'s str>>,
}

/// Plain paths ([`is_plain_path`]) indexed segment by segment both ways:
/// each prefix before a `::` of one (a node of `prefixes`, the empty prefix
/// the root, 0) and each tail after one or the whole (a node of `tails`,
/// read from the last segment back; the root, 0, no tail), with, for each
/// tail, the paths it ends and the prefix before it (`ends`), and the path
/// a prefix and a tail join to (`joined`). Each path's segments are read
/// once, so it is built in proportion to the paths' bytes; a path written
/// as a run of names parted by `::`s is read back one name at a time
/// ([`Self::tail`]), so telling whether a prefix of a scope joined to it is
/// a path costs the run's names and the smaller of the paths it ends and
/// the scope's prefixes, never a spelled-out candidate.
#[derive(Debug, Default)]
struct PathTrie<'p> {
    segments: HashMap<&'p str, u32>,
    prefixes: HashMap<(u32, u32), u32>,
    tails: HashMap<(u32, u32), u32>,
    ends: Vec<Vec<(u32, u32)>>,
    joined: HashMap<(u32, u32), u32>,
}

impl<'p> PathTrie<'p> {
    /// The trie of `paths`, each plain and given once: a path is told by
    /// its place among them.
    fn of(paths: impl Iterator<Item = &'p str>) -> Self {
        let mut out = Self {
            ends: vec![Vec::new()],
            ..Self::default()
        };
        let mut prefix_nodes = 1u32;
        for (at, path) in paths.enumerate() {
            let at = u32::try_from(at).unwrap_or(u32::MAX);
            let mut ids: Vec<u32> = Vec::new();
            for segment in path.split("::") {
                step!(1);
                let next = u32::try_from(out.segments.len()).unwrap_or(u32::MAX);
                ids.push(*out.segments.entry(segment).or_insert(next));
            }
            // The prefixes before each `::`: of one to all but one segment.
            let mut prefixes = vec![0u32];
            for &id in &ids[..ids.len() - 1] {
                step!(1);
                let parent = *prefixes.last().unwrap_or(&0);
                let node = *out.prefixes.entry((parent, id)).or_insert_with(|| {
                    prefix_nodes += 1;
                    prefix_nodes - 1
                });
                prefixes.push(node);
            }
            // The tails, the last segment first: of one to all segments.
            let mut tail = 0u32;
            for (length, &id) in ids.iter().rev().enumerate() {
                step!(1);
                let next = u32::try_from(out.ends.len()).unwrap_or(u32::MAX);
                tail = *out.tails.entry((tail, id)).or_insert(next);
                if tail == next {
                    out.ends.push(Vec::new());
                }
                // The tail of `length + 1` segments follows the prefix of
                // the others.
                let prefix = prefixes[ids.len() - 1 - length];
                out.ends[tail as usize].push((prefix, at));
                out.joined.insert((prefix, tail), at);
            }
        }
        out
    }

    /// The nodes of the prefixes of `scope` (split at its `::`s) that are
    /// prefixes of a path, the empty one first: those of a path's prefix
    /// before `::` are a run from the root.
    fn prefixes_of(&self, scope: &str) -> Vec<u32> {
        let mut out = vec![0u32];
        if scope.is_empty() {
            return out;
        }
        for segment in scope.split("::") {
            step!(1);
            let parent = *out.last().unwrap_or(&0);
            let Some(node) = self
                .segments
                .get(segment)
                .and_then(|id| self.prefixes.get(&(parent, *id)))
            else {
                break;
            };
            out.push(*node);
        }
        out
    }

    /// The tail `segment` written before `tail` (the root for none) is,
    /// when it is one.
    fn tail(&self, tail: u32, segment: &str) -> Option<u32> {
        step!(1);
        self.segments
            .get(segment)
            .and_then(|id| self.tails.get(&(tail, *id)))
            .copied()
    }

    /// Whether a path `keep` keeps is one of `prefixes` (a scope's,
    /// [`Self::prefixes_of`], their set `marked`) joined to `tail`: the
    /// paths the tail ends told one by one, or the prefixes, whichever are
    /// fewer.
    fn joins(
        &self,
        tail: u32,
        prefixes: &[u32],
        marked: &HashSet<u32>,
        keep: &mut dyn FnMut(u32) -> bool,
    ) -> bool {
        let ends = &self.ends[tail as usize];
        if ends.len() <= prefixes.len() {
            ends.iter().any(|(prefix, path)| {
                step!(1);
                marked.contains(prefix) && keep(*path)
            })
        } else {
            prefixes.iter().any(|prefix| {
                step!(1);
                self.joined
                    .get(&(*prefix, tail))
                    .is_some_and(|path| keep(*path))
            })
        }
    }
}

impl<'s> AliasTargets<'s> {
    fn new(targets: &'s HashMap<String, Vec<Target>>) -> Self {
        Self {
            targets,
            names: HashMap::new(),
            paths: None,
        }
    }

    fn name(&mut self, name: &'s str) -> &NameTargets<'s> {
        let targets = self.targets;
        self.names
            .entry(name)
            .or_insert_with(|| NameTargets::of(targets.get(name).map_or(&[][..], Vec::as_slice)))
    }

    /// Whether the alias `alias` (qualified, named `name`) declared as
    /// `declaration` may name a target of a name it writes, or, with
    /// `owners`, own one: `!narrowable`, [`alias_may_name`] or
    /// [`alias_may_own`] for one of them, as [`Seeds::close`] told each.
    fn may_reach(
        &mut self,
        alias: &str,
        name: &str,
        declaration: &'s str,
        owners: Option<&Lookups>,
    ) -> bool {
        let targets = self.targets;
        let mut written: Vec<&'s str> = identifiers(declaration)
            .filter(|word| {
                step!(1);
                targets.contains_key(*word)
            })
            .collect();
        written.sort_unstable();
        written.dedup();
        if written.is_empty() {
            return false;
        }
        let mut narrow = false;
        for word in &written {
            let targets = self.name(word);
            if targets.wide {
                return true;
            }
            narrow |= targets.narrow;
        }
        if !narrow {
            return false;
        }
        step!(declaration.len());
        let squashed = squashed(declaration);
        let owner = owners.map(|lookups| AliasOwner::of(lookups, alias, name, declaration));
        // The odd targets one by one, past each scope around the alias.
        let mut scopes: Option<Vec<String>> = None;
        for word in &written {
            for &odd in &self.name(word).odd {
                step!(1);
                let scopes = scopes.get_or_insert_with(|| scopes_within(parent_scope(alias)));
                if alias_writes(&squashed, scopes, odd)
                    || owner.as_ref().is_some_and(|owner| owner.may_own(odd))
                {
                    return true;
                }
            }
        }
        if let Some(owner) = &owner {
            self.paths();
            if let Some(paths) = &self.paths
                && written.iter().any(|word| {
                    owner.may_own_one(&self.names[word], |spelled| paths.ends(spelled, word))
                })
            {
                return true;
            }
        }
        self.writes_a_path(&squashed, parent_scope(alias), &written)
    }

    /// The plain narrowable targets by their segments, built on first use.
    fn paths(&mut self) -> &TargetPaths<'s> {
        let targets = self.targets;
        self.paths.get_or_insert_with(|| {
            let mut names: HashMap<&str, Vec<&str>> = HashMap::new();
            let mut order: Vec<&str> = Vec::new();
            for (name, targets) in targets {
                for target in targets {
                    step!(1);
                    if target.narrowable && is_plain_path(&target.qualified) {
                        let qualified = target.qualified.as_str();
                        let of = names.entry(qualified).or_insert_with(|| {
                            order.push(qualified);
                            Vec::new()
                        });
                        of.push(name.as_str());
                    }
                }
            }
            TargetPaths {
                trie: PathTrie::of(order.iter().copied()),
                names: order
                    .iter()
                    .map(|qualified| names.remove(qualified).unwrap_or_default())
                    .collect(),
            }
        })
    }

    /// Whether `squashed` writes a plain narrowable target of one of the
    /// names `written` (sorted) past a scope around `scope` (the alias's, or
    /// the global one): the target is a prefix of the scope (at a `::`)
    /// joined to a run of names parted by `::`s the declaration writes (each
    /// such run spells a path written as a whole, [`writes_path`]). Each run
    /// is read back from its last name while its names are a tail of a
    /// target ([`PathTrie::tail`]), and each tail it reads told once by the
    /// prefixes of the scope that are a target's ([`PathTrie::joins`]).
    fn writes_a_path(&mut self, squashed: &str, scope: &str, written: &[&str]) -> bool {
        let paths = self.paths();
        let prefixes = paths.trie.prefixes_of(scope);
        let marked: HashSet<u32> = prefixes.iter().copied().collect();
        let bytes = squashed.as_bytes();
        let is_name = |byte: u8| byte == b'_' || byte.is_ascii_alphanumeric();
        // The runs of name bytes, each with where it starts and ends.
        let mut runs: Vec<(usize, usize)> = Vec::new();
        let mut at = 0usize;
        while at < bytes.len() {
            if is_name(bytes[at]) {
                let start = at;
                while at < bytes.len() && is_name(bytes[at]) {
                    at += 1;
                }
                runs.push((start, at));
            } else {
                at += 1;
            }
        }
        let mut keep = |path: u32| {
            paths.names[path as usize]
                .iter()
                .any(|name| written.binary_search(name).is_ok())
        };
        let mut told: HashSet<u32> = HashSet::new();
        for end in 0..runs.len() {
            let mut start = end;
            let mut tail = 0u32;
            while let Some(next) = paths
                .trie
                .tail(tail, &squashed[runs[start].0..runs[start].1])
            {
                tail = next;
                if told.insert(tail) && paths.trie.joins(tail, &prefixes, &marked, &mut keep) {
                    return true;
                }
                if start == 0 || &squashed[runs[start - 1].1..runs[start].0] != "::" {
                    break;
                }
                start -= 1;
            }
        }
        false
    }
}

impl TargetPaths<'_> {
    /// Whether `spelled` (a plain path) is a tail at a `::`, or the whole,
    /// of a target of `name`.
    fn ends(&self, spelled: &str, name: &str) -> bool {
        let mut tail = 0u32;
        for segment in spelled.rsplit("::") {
            let Some(next) = self.trie.tail(tail, segment) else {
                return false;
            };
            tail = next;
        }
        tail != 0
            && self.trie.ends[tail as usize].iter().any(|(_, path)| {
                step!(1);
                self.names[*path as usize].contains(&name)
            })
    }
}

/// Whether a construction through the alias `alias` (qualified, named
/// `name`) declared as `declaration` may pick the class `target` as its
/// owner, or pick it no more, as `resolve_cpp_constructor` follows an alias
/// to the type it writes and `unique_cpp_type_owner` picks from the alias's
/// scope: the only class of that spelling, else the deepest of those around
/// the alias. The target matters when it has the spelling and no scope
/// around the alias holds an unchanged C++ class of it, which the choice
/// takes whether the target is there or not. The alias's type is read by
/// the resolver's own reading (`aliased_type_in`, `cpp_type_segments`): a
/// declaration whose type is no plain path may; one the resolver reads no
/// type of for the alias (a typedef whose first declarator is no name ending
/// in the alias's) can't.
#[cfg(test)]
fn alias_may_own(
    lookups: &Lookups,
    target: &str,
    alias: &str,
    name: &str,
    declaration: &str,
) -> bool {
    // The type the alias declares, as the resolver reads it
    // (`aliased_type_in`): none for a typedef whose first declarator is no
    // name ending in the alias's (`typedef R (*F)(…)`, an array's, `typedef
    // T* P, A;` for `A`), which no construction follows.
    let Some(written) = aliased_type_in(declaration, name) else {
        return false;
    };
    // The class the type names, as `cpp_type_name` reads it (past its
    // template arguments, cv-qualifiers, `typename`, an elaborated keyword,
    // pointers and references); one that is no plain path may.
    let Some(segments) = cpp_type_segments(&written) else {
        return true;
    };
    let spelled = segments.join("::");
    let last = spelled.rsplit("::").next().unwrap_or(&spelled);
    let matches = |qualified: &str| {
        if spelled.contains("::") {
            ends_in(qualified, &spelled)
        } else {
            qualified.rsplit("::").next() == Some(spelled.as_str())
        }
    };
    if !matches(target) {
        return false;
    }
    !scopes_within(parent_scope(alias)).iter().any(|scope| {
        let candidate = if scope.is_empty() {
            last.to_string()
        } else {
            format!("{scope}::{last}")
        };
        candidate != target
            && matches(&candidate)
            && lookups
                .unchanged
                .get(&candidate)
                .is_some_and(|declarations| {
                    declarations
                        .iter()
                        .any(|declaration| declaration.cpp && declaration.class_like)
                })
    })
}

/// Whether `text` writes `path` (`a::b`) with no name character on either
/// side, but digits the resolver starts a name past ([`name_starts_at`]).
fn writes_path(text: &str, path: &str) -> bool {
    let bytes = text.as_bytes();
    let is_name = |byte: u8| byte == b'_' || byte.is_ascii_alphanumeric();
    matches_of(text, path).any(|at| {
        name_starts_at(bytes, at)
            && bytes
                .get(at + path.len())
                .is_none_or(|&byte| !is_name(byte))
    })
}

/// [`members_of_file`]: a file's methods, then the members of its nodes.
type FileMembers = (BTreeSet<(String, String)>, Vec<(String, String)>);

/// A file's members (`(owner's qualified name, name)`, [`members_of_file`])
/// by owner, for the lookups of all the types the file declares
/// ([`members_of_type`]).
fn members_by_owner(members: &[(String, String)]) -> BTreeMap<&str, Vec<&str>> {
    let mut by_owner: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (owner, member) in members {
        step!(1);
        by_owner
            .entry(owner.as_str())
            .or_default()
            .push(member.as_str());
    }
    by_owner
}

/// The members of the type `qualified` among a file's
/// ([`members_by_owner`]): its own and those of the scopes inside it, whose
/// owners sort right after `qualified::`.
fn members_of_type(by_owner: &BTreeMap<&str, Vec<&str>>, qualified: &str) -> BTreeSet<String> {
    let inside = format!("{qualified}::");
    by_owner
        .get(qualified)
        .into_iter()
        .chain(
            by_owner
                .range::<&str, _>(inside.as_str()..)
                .take_while(|(owner, _)| owner.starts_with(&inside))
                .map(|(_, members)| members),
        )
        .flatten()
        .map(|member| {
            step!(1);
            (*member).to_string()
        })
        .collect()
}

/// What a changed C/C++ file holds for the site lanes, as the store holds
/// it: `(owner's qualified name, method name)` of each method it declares
/// or defines, and `(owner's qualified name, name)` of each node inside
/// another, the members a qualified name past a class may reach.
fn members_of_file(store: &Store, path: &str) -> Result<FileMembers> {
    let mut methods = BTreeSet::new();
    let mut members = Vec::new();
    for node in store.nodes_by_file_path(path)? {
        if !is_c_family(node.language) || node.kind == NodeKind::File {
            continue;
        }
        let Some((owner, _)) = node.qualified_name.rsplit_once("::") else {
            continue;
        };
        if node.kind == NodeKind::Method {
            methods.insert((owner.to_string(), node.name.clone()));
        }
        members.push((owner.to_string(), node.name));
    }
    Ok((methods, members))
}

/// What a site's class lookup reads besides the targets.
#[derive(Debug, Default)]
pub(crate) struct Lookups {
    /// The class, struct, union and enum declarations of the files the sync
    /// left alone, by qualified name.
    unchanged: HashMap<String, Vec<Declaration>>,
    /// Every C/C++ type alias's name, before the change and now.
    alias_names: HashSet<String>,
    /// Every namespace alias's name the project's rows and the changed
    /// files record.
    namespace_aliases: HashSet<String>,
    /// The unchanged classes by their last segment, built on first use.
    by_last: std::sync::OnceLock<HashMap<String, Vec<String>>>,
    /// Each name's unchanged classes by the tails a using spells them with
    /// ([`NameTails`]), built on first use.
    name_tails: std::sync::Mutex<HashMap<String, Arc<NameTails>>>,
}

/// The unchanged classes of one name (those of [`Lookups::unchanged`]
/// whose last segment it is, every class a sure using may spell for a
/// lookup of the name, [`Lookups::may_find_until`]) by the tails a using
/// spells: each tail of a class past a `::`, and the whole, read from the
/// last segment back (`tails`, the root 0 no tail), with the classes it ends
/// and the scope before its `::` as a node of the scopes' prefixes
/// (`prefixes`, split at `::`s as a site's scopes are, `scopes_within`; the
/// root 0 for the whole class, spelled past no scope). A segment with a `:`
/// in it is none a using spells, so a tail stops before one. Built once a
/// sync for each name, in proportion to its classes' bytes (a class with
/// `:::` in it, whose cuts from the right are not those from the left, reads
/// each scope before a tail again).
#[derive(Debug, Default)]
struct NameTails {
    classes: Vec<String>,
    segments: HashMap<String, u32>,
    tails: HashMap<(u32, u32), u32>,
    ends: Vec<Vec<(u32, u32)>>,
    prefixes: HashMap<(u32, u32), u32>,
    prefix_nodes: u32,
}

impl NameTails {
    fn of(classes: Vec<String>) -> Self {
        let mut out = Self {
            ends: vec![Vec::new()],
            prefix_nodes: 1,
            ..Self::default()
        };
        for (at, class) in classes.iter().enumerate() {
            let at = u32::try_from(at).unwrap_or(u32::MAX);
            // The scope node before each cut, the cuts from the right.
            let cuts: Vec<usize> = class.rmatch_indices("::").map(|(cut, _)| cut).collect();
            let scopes: Vec<u32> = if class.contains(":::") {
                cuts.iter()
                    .map(|&cut| out.scope_node(&class[..cut]))
                    .collect()
            } else {
                // The cuts from the left are the same: the scopes are a
                // run of nodes from the root, read once.
                let mut node = 0u32;
                let mut nodes = Vec::with_capacity(cuts.len());
                let mut from = 0usize;
                for &cut in cuts.iter().rev() {
                    node = out.prefix(node, &class[from..cut]);
                    nodes.push(node);
                    from = cut + 2;
                }
                nodes.reverse();
                nodes
            };
            let mut tail = 0u32;
            let mut end = class.len();
            let mut whole = true;
            for (&cut, &scope) in cuts.iter().zip(&scopes) {
                let segment = &class[cut + 2..end];
                if segment.is_empty() || segment.contains(':') {
                    whole = false;
                    break;
                }
                tail = out.tail_node(tail, segment);
                out.ends[tail as usize].push((scope, at));
                end = cut;
            }
            let segment = &class[..end];
            if whole && !segment.is_empty() && !segment.contains(':') {
                tail = out.tail_node(tail, segment);
                out.ends[tail as usize].push((0, at));
            }
        }
        out.classes = classes;
        out
    }

    fn segment(&mut self, segment: &str) -> u32 {
        step!(1);
        let next = u32::try_from(self.segments.len()).unwrap_or(u32::MAX);
        *self.segments.entry(segment.to_string()).or_insert(next)
    }

    fn prefix(&mut self, node: u32, segment: &str) -> u32 {
        let id = self.segment(segment);
        let next = self.prefix_nodes;
        let child = *self.prefixes.entry((node, id)).or_insert(next);
        if child == next {
            self.prefix_nodes += 1;
        }
        child
    }

    fn scope_node(&mut self, scope: &str) -> u32 {
        scope
            .split("::")
            .fold(0u32, |node, segment| self.prefix(node, segment))
    }

    fn tail_node(&mut self, tail: u32, segment: &str) -> u32 {
        let id = self.segment(segment);
        let next = u32::try_from(self.ends.len()).unwrap_or(u32::MAX);
        let child = *self.tails.entry((tail, id)).or_insert(next);
        if child == next {
            self.ends.push(Vec::new());
        }
        child
    }

    /// The tail `segment` written before `tail` (the root for none) is.
    fn tail(&self, tail: u32, segment: &str) -> Option<u32> {
        step!(1);
        self.segments
            .get(segment)
            .and_then(|id| self.tails.get(&(tail, *id)))
            .copied()
    }

    /// The nodes of the scopes a candidate is spelled past from a site in
    /// `scope`: none (the root) and each of `scope`'s prefixes at a `::`
    /// and the whole that is a scope before a class's tail, but an empty
    /// one (`scopes_within`, its empty scopes but the first skipped).
    fn scopes_of(&self, scope: &str) -> Vec<u32> {
        let mut out = vec![0u32];
        if scope.is_empty() {
            return out;
        }
        let mut node = 0u32;
        for (at, segment) in scope.split("::").enumerate() {
            step!(1);
            let Some(next) = self
                .segments
                .get(segment)
                .and_then(|id| self.prefixes.get(&(node, *id)))
            else {
                break;
            };
            node = *next;
            if !(at == 0 && segment.is_empty()) {
                out.push(node);
            }
        }
        out
    }
}

/// What a file's sure usings spell of one name's classes ([`NameTails`])
/// for its lookups past a class they can't find: by the node of the scope
/// a class is spelled past, the first two classes a using spells there, by
/// line, the second another class. Told once for every scope the name is
/// looked up from ([`Lookups::may_find_until`]).
#[derive(Debug, Default)]
struct Spelled {
    by_scope: HashMap<u32, [Option<(i64, u32)>; 2]>,
}

/// A lookup [`UsingsIndex::spelled`] keeps what the usings spell by: the
/// name, the class it can't find and the file.
type SpelledKey = (String, Option<String>, String);

/// Whether qualified name `long` is `short` or ends in `::short`.
fn ends_in(long: &str, short: &str) -> bool {
    long == short
        || long
            .strip_suffix(short)
            .is_some_and(|prefix| prefix.ends_with("::"))
}

/// What a file writes that a class lookup at a site in it reads besides
/// the scopes (`cpp_supertypes::usings_in`): its using-directives, the
/// paths of its using-declarations, and the names those and its namespace
/// aliases bring in. Read by the resolver's own reading
/// ([`codegraph_resolve::cpp_usings_of_source`]).
#[derive(Debug, Default, Clone)]
pub(crate) struct Usings {
    directives: Vec<String>,
    declarations: Vec<String>,
    names: HashSet<String>,
    /// The names of its namespace aliases (also in `names`), which a lookup
    /// reads for a name written with a leading `::` too.
    aliases: HashSet<String>,
    /// The using-directives (`true`) and using-declarations the resolver
    /// reads, with the line each starts on (1-based): the resolver reads one
    /// for a site on a later line, for telling that its lookup finds another
    /// class first.
    sure: Vec<(i64, bool, String)>,
    /// What a lookup compares of them, indexed on first use
    /// ([`Lookups::may_find_until`]).
    index: IndexOnce,
}

/// [`UsingsIndex`] built on first use; a copy of the usings builds its own.
#[derive(Debug, Default)]
struct IndexOnce(std::sync::OnceLock<UsingsIndex>);

impl Clone for IndexOnce {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// A lookup [`UsingsIndex::firsts`] keeps its first using by: the name, the
/// scope, the class it can't find and the file.
type FirstsKey = (String, String, Option<String>, String);

/// [`Usings`] as [`Lookups::may_find_until`] reads them: the paths of the
/// directives and of the declarations (by their last names) past a leading
/// `::`, and for each lookup (a name from a scope in a file, past a class it
/// can't find) the first sure using that spells a class it finds first,
/// told once ([`FirstUsing`]).
#[derive(Debug, Default)]
struct UsingsIndex {
    directives: HashSet<String>,
    declarations: HashMap<String, HashSet<String>>,
    firsts: std::sync::Mutex<HashMap<FirstsKey, FirstUsing>>,
    spelled: std::sync::Mutex<HashMap<SpelledKey, Arc<Spelled>>>,
}

/// The first sure using that spells a class a lookup finds first: its line,
/// with the class when it spells that one only, and then the first that
/// spells another ([`UsingsIndex::firsts`]). A lookup of that class itself
/// reads past the first.
#[derive(Debug, Default, Clone)]
struct FirstUsing {
    first: Option<(i64, Option<String>)>,
    other: Option<i64>,
}

impl FirstUsing {
    /// The line of the first using that spells a class other than `target`.
    fn until(&self, target: &str) -> i64 {
        match &self.first {
            None => i64::MAX,
            Some((line, None)) => *line,
            Some((line, Some(only))) if only != target => *line,
            Some(_) => self.other.unwrap_or(i64::MAX),
        }
    }
}

impl Usings {
    fn index(&self) -> &UsingsIndex {
        self.index.0.get_or_init(|| {
            let mut index = UsingsIndex::default();
            for directive in &self.directives {
                step!(1);
                index
                    .directives
                    .insert(directive.trim_start_matches("::").to_string());
            }
            for declaration in &self.declarations {
                step!(1);
                let last = declaration.rsplit("::").next().unwrap_or_default();
                index
                    .declarations
                    .entry(last.to_string())
                    .or_default()
                    .insert(declaration.trim_start_matches("::").to_string());
            }
            index
        })
    }
}

/// Whether `path` or a tail of it at a `::` is in `set`; `path` a plain
/// path ([`is_plain_path`]), as `ends_in(path, other)` reads it for each
/// `other` of the set.
fn a_tail_in(path: &str, set: &HashSet<String>) -> bool {
    step!(1);
    set.contains(path)
        || path.match_indices("::").any(|(at, _)| {
            step!(1);
            set.contains(&path[at + 2..])
        })
}

/// [`Usings`] of a C/C++ text: `using namespace a::b;`, `using a::B;`,
/// `namespace c = a::b;`, as the resolver reads them. Linear in the text.
fn usings_of(text: &str) -> Usings {
    usings_from(&cpp_usings_of_source(text), true)
}

/// [`Usings`] of a text's `usings` ([`cpp_usings_of_source`], in line
/// order), with the sure ones when `sure`, in line order too.
fn usings_from(usings: &[CppUsing], sure: bool) -> Usings {
    let mut out = Usings::default();
    for using in usings {
        match using.kind {
            UsingKind::Directive => {
                out.directives.push(using.path.clone());
                if sure {
                    out.sure.push((using.line, true, using.path.clone()));
                }
            }
            UsingKind::Declaration => {
                out.names.insert(using.name.clone());
                out.declarations.push(using.path.clone());
                if sure {
                    out.sure.push((using.line, false, using.path.clone()));
                }
            }
            UsingKind::Alias => {
                out.names.insert(using.name.clone());
                out.aliases.insert(using.name.clone());
            }
        }
    }
    debug_assert!(out.sure.is_sorted_by_key(|(line, _, _)| *line));
    out
}

impl Lookups {
    /// Whether C++ name lookup of `written` (template arguments dropped,
    /// its last name `target`'s) from `scope` in `file` may find `target`,
    /// or find it no more, as `cpp_class_written` looks a name up (see the
    /// impl notes of the module documentation): `exclude` is the class a
    /// base clause's lookup cannot find.
    #[allow(clippy::too_many_arguments)]
    fn may_find(
        &self,
        target: &Target,
        written: &str,
        scope: &str,
        file: &str,
        line: i64,
        usings: &Usings,
        exclude: Option<&str>,
    ) -> bool {
        if !target.narrowable {
            return true;
        }
        let visible = |path: &str| path == file || !is_source_file(path);
        // A class in another translation unit is none the file sees.
        if !target.files.seen_from(file) {
            return false;
        }
        let global = written.trim_start().starts_with("::");
        let segments: Vec<&str> = written
            .split("::")
            .map(str::trim)
            .filter(|segment| !segment.is_empty())
            .collect();
        let Some(&name) = segments.last() else {
            return true;
        };
        let qualified = target.qualified.as_str();
        let enclosing = parent_scope(qualified);
        if segments.len() > 1 || global {
            // From a scope around the site, globally, by a namesake's
            // qualified tail, or past a macro's prefix; through a namespace
            // alias of its first segment (the file's or the project's, which
            // `cpp_class_written` reads for `::a::name` too) or, written
            // with no leading `::`, a using of it, anything.
            let path = segments.join("::");
            return target.macro_prefixed
                || ends_in(qualified, &path)
                || ends_in(&path, qualified)
                || self.namespace_aliases.contains(segments[0])
                || usings.aliases.contains(segments[0])
                || (!global && usings.names.contains(segments[0]));
        }
        // In a scope around the site.
        if !enclosing.is_empty()
            && (scope == enclosing
                || scope
                    .strip_prefix(enclosing)
                    .is_some_and(|rest| rest.starts_with("::")))
        {
            return true;
        }
        // Through what the file writes.
        budget::charge(usings.directives.len() + usings.declarations.len());
        if usings.directives.iter().any(|directive| {
            !enclosing.is_empty() && ends_in(enclosing, directive.trim_start_matches("::"))
        }) || usings.declarations.iter().any(|declaration| {
            declaration.rsplit("::").next() == Some(name)
                && ends_in(qualified, declaration.trim_start_matches("::"))
        }) {
            return true;
        }
        // Another declaration of the name a scope around the site holds (or
        // of `spelled` there), which the lookup finds first. The candidate's
        // name is spelled into one buffer for every lookup.
        let candidate = std::cell::RefCell::new(String::new());
        let held_spelled = |at: &str, spelled: &[&str]| {
            budget::charge(1 + at.len() + spelled.iter().map(|part| part.len()).sum::<usize>());
            let mut candidate = candidate.borrow_mut();
            candidate.clear();
            for part in std::iter::once(at).chain(spelled.iter().copied()) {
                if part.is_empty() {
                    continue;
                }
                if !candidate.is_empty() {
                    candidate.push_str("::");
                }
                candidate.push_str(part);
            }
            candidate.as_str() != qualified
                && exclude != Some(candidate.as_str())
                && self
                    .unchanged
                    .get(candidate.as_str())
                    .is_some_and(|declarations| declarations.iter().any(|d| visible(&d.file)))
        };
        let held_at = |at: &str| held_spelled(at, &[name]);
        // Innermost first, the global scope last (`scopes_within`).
        let scopes: Vec<&str> = scopes_around(scope).collect();
        budget::charge(scope.len() + scopes.len());
        // Or one a using the file surely writes before the site spells.
        let held_through_usings = || {
            usings
                .sure
                .iter()
                .filter(|(at_line, _, _)| *at_line < line)
                .any(|(_, directive, path)| {
                    let global = path.starts_with("::");
                    let path = path.trim_start_matches("::");
                    let spelled: &[&str] = if *directive {
                        &[path, name]
                    } else if path.rsplit("::").next() == Some(name) {
                        &[path]
                    } else {
                        return false;
                    };
                    let from: &[&str] = if global { &[] } else { &scopes };
                    held_spelled("", spelled)
                        || from
                            .iter()
                            .any(|at| !at.is_empty() && held_spelled(at, spelled))
                })
        };
        if enclosing.is_empty() {
            // A global class: unless one short of the global scope, or one
            // a using spells, comes first.
            return !(scopes.iter().any(|at| !at.is_empty() && held_at(at))
                || held_through_usings());
        }
        // Otherwise only the only-namesake fallback may: when no scope
        // around the site holds one, nor a using spells one.
        !(scopes.iter().any(|at| held_at(at)) || held_through_usings())
    }

    /// The unchanged classes of `name` by their tails ([`NameTails`]),
    /// built once for each name.
    fn name_tails(&self, name: &str) -> Arc<NameTails> {
        let mut tails = self
            .name_tails
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(known) = tails.get(name) {
            return Arc::clone(known);
        }
        let by_last = self.by_last.get_or_init(|| {
            let mut by_last: HashMap<String, Vec<String>> = HashMap::new();
            for qualified in self.unchanged.keys() {
                step!(1);
                let last = qualified.rsplit("::").next().unwrap_or_default();
                by_last
                    .entry(last.to_string())
                    .or_default()
                    .push(qualified.clone());
            }
            for classes in by_last.values_mut() {
                classes.sort_unstable();
            }
            by_last
        });
        let known = Arc::new(NameTails::of(
            by_last.get(name).cloned().unwrap_or_default(),
        ));
        tails.insert(name.to_string(), Arc::clone(&known));
        known
    }

    /// What `usings` (a file's, sure ones in line order) spell of `name`'s
    /// classes `tails` that a lookup from `file` past `exclude` finds
    /// ([`Spelled`]), told once for every scope: each using read back from
    /// its last segment while it is a class's tail, and the classes that
    /// tail ends, each once for the tail (a later using of it spells them
    /// later), past the scopes before them (a using written with a leading
    /// `::` past none).
    fn spelled(
        &self,
        usings: &Usings,
        tails: &NameTails,
        name: &str,
        exclude: Option<&str>,
        file: &str,
    ) -> Arc<Spelled> {
        let index = usings.index();
        let key = (
            name.to_string(),
            exclude.map(str::to_string),
            file.to_string(),
        );
        let mut known = index
            .spelled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(spelled) = known.get(&key) {
            return Arc::clone(spelled);
        }
        let visible = |path: &str| path == file || !is_source_file(path);
        let mut found: HashMap<u32, bool> = HashMap::new();
        let mut told: HashSet<(u32, bool)> = HashSet::new();
        let mut spelled = Spelled::default();
        for (line, directive, path) in &usings.sure {
            step!(1);
            let global = path.starts_with("::");
            let path = path.trim_start_matches("::");
            let mut tail = 0u32;
            if *directive {
                let Some(next) = tails.tail(0, name) else {
                    continue;
                };
                tail = next;
            } else if path.rsplit("::").next() != Some(name) {
                continue;
            }
            let Some(tail) = path
                .rsplit("::")
                .try_fold(tail, |tail, segment| tails.tail(tail, segment))
            else {
                continue;
            };
            if !told.insert((tail, global)) {
                continue;
            }
            for &(scope, class) in &tails.ends[tail as usize] {
                step!(1);
                if global && scope != 0 {
                    continue;
                }
                let found = *found.entry(class).or_insert_with(|| {
                    let qualified = tails.classes[class as usize].as_str();
                    exclude != Some(qualified)
                        && self.unchanged.get(qualified).is_some_and(|declarations| {
                            declarations.iter().any(|d| visible(&d.file))
                        })
                });
                if !found {
                    continue;
                }
                let firsts = spelled.by_scope.entry(scope).or_default();
                match firsts {
                    [None, _] => firsts[0] = Some((*line, class)),
                    [Some((_, first)), None] if *first != class => {
                        firsts[1] = Some((*line, class));
                    }
                    _ => {}
                }
            }
        }
        let spelled = Arc::new(spelled);
        known.insert(key, Arc::clone(&spelled));
        spelled
    }

    /// The last line a site the lookup of [`Self::may_find`] is made from
    /// may be on for it to find `target` or find it no more, `None` when it
    /// can't from any line: the lookup reads its site's line only for the
    /// usings the file surely writes before it, so it may from every line up
    /// to the first of a using that spells a class it finds first, and from
    /// every line when none does (`i64::MAX`). `may_find(…, line)` is
    /// `may_find_until(…)` at least `line`.
    fn may_find_until(
        &self,
        target: &Target,
        written: &str,
        scope: &str,
        file: &str,
        usings: &Usings,
        exclude: Option<&str>,
    ) -> Option<i64> {
        let every = |may: bool| may.then_some(i64::MAX);
        if !target.narrowable {
            return every(true);
        }
        let visible = |path: &str| path == file || !is_source_file(path);
        // A class in another translation unit is none the file sees.
        if !target.files.seen_from(file) {
            return None;
        }
        let global = written.trim_start().starts_with("::");
        let segments: Vec<&str> = written
            .split("::")
            .map(str::trim)
            .filter(|segment| !segment.is_empty())
            .collect();
        let Some(&name) = segments.last() else {
            return every(true);
        };
        let qualified = target.qualified.as_str();
        let enclosing = parent_scope(qualified);
        if segments.len() > 1 || global {
            // From a scope around the site, globally, by a namesake's
            // qualified tail, or past a macro's prefix; through a namespace
            // alias of its first segment (the file's or the project's, which
            // `cpp_class_written` reads for `::a::name` too) or, written
            // with no leading `::`, a using of it, anything.
            let path = segments.join("::");
            return every(
                target.macro_prefixed
                    || ends_in(qualified, &path)
                    || ends_in(&path, qualified)
                    || self.namespace_aliases.contains(segments[0])
                    || usings.aliases.contains(segments[0])
                    || (!global && usings.names.contains(segments[0])),
            );
        }
        // In a scope around the site.
        if !enclosing.is_empty()
            && (scope == enclosing
                || scope
                    .strip_prefix(enclosing)
                    .is_some_and(|rest| rest.starts_with("::")))
        {
            return every(true);
        }
        // Through what the file writes: a directive's or a declaration's
        // path a tail of the class's (one that is no plain path told by each
        // using).
        let index = usings.index();
        let declared = index.declarations.get(name);
        let through = if is_plain_path(qualified) {
            (!enclosing.is_empty() && a_tail_in(enclosing, &index.directives))
                || declared.is_some_and(|paths| a_tail_in(qualified, paths))
        } else {
            usings.directives.iter().any(|directive| {
                step!(1);
                !enclosing.is_empty() && ends_in(enclosing, directive.trim_start_matches("::"))
            }) || usings.declarations.iter().any(|declaration| {
                step!(1);
                declaration.rsplit("::").next() == Some(name)
                    && ends_in(qualified, declaration.trim_start_matches("::"))
            })
        };
        if through {
            return every(true);
        }
        // Another declaration of the name a scope around the site holds (or
        // of `spelled` there), which the lookup finds first. The candidate's
        // name is spelled into one buffer for every lookup.
        let candidate = std::cell::RefCell::new(String::new());
        let held_spelled = |at: &str, spelled: &[&str]| {
            budget::charge(1 + at.len() + spelled.iter().map(|part| part.len()).sum::<usize>());
            let mut candidate = candidate.borrow_mut();
            candidate.clear();
            for part in std::iter::once(at).chain(spelled.iter().copied()) {
                if part.is_empty() {
                    continue;
                }
                if !candidate.is_empty() {
                    candidate.push_str("::");
                }
                candidate.push_str(part);
            }
            candidate.as_str() != qualified
                && exclude != Some(candidate.as_str())
                && self
                    .unchanged
                    .get(candidate.as_str())
                    .is_some_and(|declarations| declarations.iter().any(|d| visible(&d.file)))
        };
        let held_at = |at: &str| held_spelled(at, &[name]);
        // Innermost first, the global scope last (`scopes_within`).
        let scopes: Vec<&str> = scopes_around(scope).collect();
        budget::charge(scope.len() + scopes.len());
        // Or one a using the file surely writes before the site spells: the
        // site may be on its line at the latest. The usings are in line
        // order ([`usings_from`]), so the first that spells one is on it;
        // what each spells is told once for the lookup ([`FirstUsing`]),
        // whatever class it is told for.
        let first_using = || {
            let key = (
                name.to_string(),
                scope.to_string(),
                exclude.map(str::to_string),
                file.to_string(),
            );
            if let Some(known) = index
                .firsts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&key)
            {
                return known.until(qualified);
            }
            let tails = self.name_tails(name);
            let spelled = self.spelled(usings, &tails, name, exclude, file);
            // The classes spelled past the scopes around the site.
            let mut spells: Vec<(i64, u32)> = tails
                .scopes_of(scope)
                .iter()
                .filter_map(|node| spelled.by_scope.get(node))
                .flatten()
                .flatten()
                .copied()
                .collect();
            spells.sort_unstable();
            let mut known = FirstUsing::default();
            if let Some(&(first, class)) = spells.first() {
                let only = spells
                    .iter()
                    .take_while(|(line, _)| *line == first)
                    .all(|(_, other)| *other == class);
                if only {
                    known.first = Some((first, Some(tails.classes[class as usize].clone())));
                    known.other = spells
                        .iter()
                        .find(|(_, other)| *other != class)
                        .map(|(line, _)| *line);
                } else {
                    known.first = Some((first, None));
                }
            }
            let until = known.until(qualified);
            // Kept for the lookup, with the class's name it copies.
            count_kept(
                key.0.len()
                    + key.1.len()
                    + key.2.as_ref().map_or(0, String::len)
                    + key.3.len()
                    + known
                        .first
                        .as_ref()
                        .and_then(|(_, class)| class.as_ref())
                        .map_or(0, String::len)
                    + ENTRY,
            );
            index
                .firsts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(key, known);
            until
        };
        if enclosing.is_empty() {
            // A global class: unless one short of the global scope, or one
            // a using spells, comes first.
            if scopes.iter().any(|at| !at.is_empty() && held_at(at)) {
                return None;
            }
            return Some(first_using());
        }
        // Otherwise only the only-namesake fallback may: when no scope
        // around the site holds one, nor a using spells one.
        if scopes.iter().any(|at| held_at(at)) {
            return None;
        }
        Some(first_using())
    }

    /// Whether the lookup of [`Self::may_find`] may find one of `targets`
    /// (each narrowable), or find it no more: a few told one by one, more
    /// by what the lookup reads, looked up in their index ([`FindIndex`]):
    /// those a header declares, which every file sees, and those only the
    /// lookup's file declares. In proportion to what the lookup reads (the
    /// written path, the scopes around the site, the file's usings), not
    /// to the targets.
    #[allow(clippy::too_many_arguments)]
    fn may_find_any(
        &self,
        targets: &FindTargets<'_>,
        written: &str,
        scope: &str,
        file: &str,
        line: i64,
        usings: &Usings,
        exclude: Option<&str>,
    ) -> bool {
        let one_by_one = |targets: &[&Target]| {
            targets.iter().any(|target| {
                step!(1);
                self.may_find(target, written, scope, file, line, usings, exclude)
            })
        };
        if targets.all.len() <= SCOPES_COMPARED {
            return one_by_one(&targets.all);
        }
        if one_by_one(&targets.odd) {
            return true;
        }
        let indexes: Vec<&FindIndex<'_>> = std::iter::once(&targets.header)
            .chain(targets.sources.get(file))
            .filter(|index| index.any)
            .collect();
        if indexes.is_empty() {
            return false;
        }
        step!(written.len() + scope.len());
        let global = written.trim_start().starts_with("::");
        let segments: Vec<&str> = written
            .split("::")
            .map(str::trim)
            .filter(|segment| !segment.is_empty())
            .collect();
        let Some(&name) = segments.last() else {
            return true;
        };
        // Where a `::` ends in `text`, with its start (0) first.
        fn tails(text: &str) -> impl Iterator<Item = usize> + '_ {
            let bytes = text.as_bytes();
            (0..=bytes.len()).filter(move |&at| at == 0 || (at >= 2 && &bytes[at - 2..at] == b"::"))
        }
        if segments.len() > 1 || global {
            let path = segments.join("::");
            if self.namespace_aliases.contains(segments[0])
                || usings.aliases.contains(segments[0])
                || (!global && usings.names.contains(segments[0]))
            {
                return true;
            }
            // `ends_in(qualified, path)`, `ends_in(path, qualified)`.
            return indexes.iter().any(|index| {
                index.macro_prefixed
                    || index.tails.contains(path.as_str())
                    || tails(&path)
                        .filter(|&at| path.len() - at <= index.longest)
                        .any(|at| {
                            step!(1);
                            index.qualified.contains_key(&path[at..])
                        })
            });
        }
        // In a scope around the site: the scope or one before a `::` of it.
        let bytes = scope.as_bytes();
        let mut around = std::iter::once(scope).chain(
            (0..bytes.len().saturating_sub(1))
                .filter(|&at| &bytes[at..at + 2] == b"::")
                .map(|at| &scope[..at]),
        );
        if around.any(|outer| indexes.iter().any(|index| index.enclosings.contains(outer))) {
            return true;
        }
        // Through what the file writes.
        budget::charge(usings.directives.len() + usings.declarations.len());
        if usings.directives.iter().any(|directive| {
            step!(1);
            let directive = directive.trim_start_matches("::");
            indexes
                .iter()
                .any(|index| index.enclosing_tails.contains(directive))
        }) || usings.declarations.iter().any(|declaration| {
            step!(1);
            declaration.rsplit("::").next() == Some(name)
                && indexes
                    .iter()
                    .any(|index| index.tails.contains(declaration.trim_start_matches("::")))
        }) {
            return true;
        }
        // The classes the lookup finds first, for a target in a namespace
        // (`nested`) and for a global one (`global`): a scope around the
        // site's (the global scope's for a nested target only) or one a
        // using the file surely writes before the site spells. A target is
        // found when none is, or only itself; two are enough to tell.
        let visible = |path: &str| path == file || !is_source_file(path);
        let held = |candidate: &str| {
            exclude != Some(candidate)
                && self
                    .unchanged
                    .get(candidate)
                    .is_some_and(|declarations| declarations.iter().any(|d| visible(&d.file)))
        };
        let spell = |at: &str, spelled: &[&str]| {
            let mut candidate = String::new();
            for part in std::iter::once(at).chain(spelled.iter().copied()) {
                if part.is_empty() {
                    continue;
                }
                if !candidate.is_empty() {
                    candidate.push_str("::");
                }
                candidate.push_str(part);
            }
            candidate
        };
        let note = |found: &mut Vec<String>, candidate: &str| {
            if found.len() < 2 && !found.iter().any(|other| other == candidate) {
                found.push(candidate.to_string());
            }
        };
        let (mut nested, mut global_found): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
        let scopes: Vec<&str> = scopes_around(scope).collect();
        budget::charge(scope.len() + scopes.len());
        for at in &scopes {
            step!(1);
            let candidate = spell(at, &[name]);
            if held(&candidate) {
                note(&mut nested, &candidate);
                if !at.is_empty() {
                    note(&mut global_found, &candidate);
                }
            }
        }
        for (_, directive, path) in usings.sure.iter().filter(|(at_line, _, _)| *at_line < line) {
            if nested.len() == 2 && global_found.len() == 2 {
                break;
            }
            step!(1);
            let global = path.starts_with("::");
            let path = path.trim_start_matches("::");
            let spelled: &[&str] = if *directive {
                &[path, name]
            } else if path.rsplit("::").next() == Some(name) {
                &[path]
            } else {
                continue;
            };
            let from: &[&str] = if global { &[] } else { &scopes };
            for at in std::iter::once(&"").chain(from.iter().filter(|at| !at.is_empty())) {
                step!(1);
                let candidate = spell(at, spelled);
                if held(&candidate) {
                    note(&mut nested, &candidate);
                    note(&mut global_found, &candidate);
                }
            }
        }
        indexes.iter().any(|index| {
            let found = |found: &[String], global: bool| match found {
                [] => true,
                [only] => index.qualified.get(only.as_str()) == Some(&global),
                _ => false,
            };
            (index.global && found(&global_found, true)) || (index.nested && found(&nested, false))
        })
    }

    /// Whether a construction spelled `spelled` from `caller` (the scope of
    /// the calling node's parent) may pick `target` or stop picking it, as
    /// `resolve_cpp_constructor` picks the owner (`unique_cpp_type_owner`):
    /// the only C++ class of a matching spelling, else the deepest of those
    /// whose scope is around the caller.
    fn may_construct(&self, target: &Target, spelled: &str, caller: &str) -> bool {
        if !target.narrowable {
            return true;
        }
        let spelled = spelled.trim_start_matches("::");
        let matches = |qualified: &str| {
            if spelled.contains("::") {
                ends_in(qualified, spelled)
            } else {
                qualified.rsplit("::").next() == Some(spelled)
            }
        };
        if !matches(&target.qualified) {
            return false;
        }
        let in_scope = |qualified: &str| {
            let owner = parent_scope(qualified);
            owner.is_empty() || caller == owner || caller.starts_with(&format!("{owner}::"))
        };
        if in_scope(&target.qualified) {
            return true;
        }
        let name = spelled.rsplit("::").next().unwrap_or(spelled);
        // Unless an unchanged one around the caller is picked either way.
        !scopes_within(caller).iter().any(|at| {
            budget::charge(1 + at.len() + name.len());
            let candidate = if at.is_empty() {
                name.to_string()
            } else {
                format!("{at}::{name}")
            };
            candidate != target.qualified
                && matches(&candidate)
                && in_scope(&candidate)
                && self.unchanged.get(&candidate).is_some_and(|declarations| {
                    declarations
                        .iter()
                        .any(|declaration| declaration.cpp && declaration.class_like)
                })
        })
    }
}

/// What a site lane reads of one file: the names its references may read
/// a seed through, each with how its declarations write the seed, and what
/// the file writes for a class lookup besides its scopes.
#[derive(Debug, Default)]
pub(crate) struct FileReads {
    receivers: HashMap<String, Vec<Given>>,
    /// What the file writes for a class lookup, shared by the file's
    /// readings for many seeds ([`gained_method_sites`]).
    usings: Arc<Usings>,
    /// The headers whose texts follow the file's own, in order.
    headers: Vec<String>,
    /// What the texts write for a class lookup, the file's and its headers'
    /// together, none of it taken as surely read ([`Usings::sure`] empty):
    /// for an `auto` loop's element, which is looked up where its range is
    /// declared, in the file or in a header ([`element_may_change`]).
    loose: Arc<Usings>,
    /// The last line a site may be on for some path a shared reading writes
    /// to be found otherwise, by the reading (its address), the calling
    /// scope when the reading's lookups read it ([`FileReads::reads_site`])
    /// and the lookup ([`FileReads::paths_until`]).
    paths: std::cell::RefCell<HashMap<PathsKey, Option<i64>>>,
    /// Whether a shared reading's lookups read where they are looked from,
    /// by its address ([`FileReads::reads_site`]).
    sited: std::cell::RefCell<HashMap<usize, bool>>,
    /// What the declarations of an `auto` loop's range give a call
    /// ([`element_may_change`]).
    ranges: std::cell::RefCell<HashMap<RangeKey, NameReads>>,
    /// What the declarations of a receiver give a call ([`site_may_change`]).
    sites: std::cell::RefCell<HashMap<SiteKey, NameReads>>,
    /// What a name's declarations read alike from every calling node give
    /// the calls of one lane (a range's, `true`, or a receiver's), told once
    /// for all the nodes ([`SharedReads`]).
    shared: std::cell::RefCell<HashMap<(bool, String), SharedReads>>,
    /// Each name's declarations as [`may_read`] tells them apart, built on
    /// first use ([`FileReads::name_index`]).
    names: std::cell::RefCell<HashMap<String, std::rc::Rc<NameIndex>>>,
}

/// A reading (its address), the calling scope when its lookups read it, and
/// whether it is looked up for a loop's element, which
/// [`FileReads::paths_until`] keeps its answer by.
type PathsKey = (usize, Option<String>, bool);

/// The range, the calling node (its name and first line) and the depth the
/// range is read at, which a range's [`NameReads`] are kept by.
type RangeKey = (String, String, Option<i64>, u32);

/// The receiver and the calling node (its name, first line and whether it
/// is a file), which a receiver's [`NameReads`] are kept by: the line a site
/// is on is told from what they keep ([`Lookups::may_find_until`]).
type SiteKey = (String, String, Option<i64>, bool);

impl FileReads {
    /// The [`NameIndex`] of `word`'s declarations, with `nodes` the texts'
    /// (the same for every call on one `FileReads`).
    fn name_index(&self, nodes: &[FileNodes], word: &str) -> std::rc::Rc<NameIndex> {
        if let Some(index) = self.names.borrow().get(word) {
            return std::rc::Rc::clone(index);
        }
        let givens = self.receivers.get(word).map_or(&[][..], Vec::as_slice);
        let index = std::rc::Rc::new(NameIndex::of(nodes, word, givens));
        count_kept(word.len() + ENTRY * (1 + givens.len()));
        self.names
            .borrow_mut()
            .insert(word.to_string(), std::rc::Rc::clone(&index));
        index
    }

    /// Whether the lookups of the paths `reading` writes for `seeds` read
    /// where they are looked from, the scope or the line: a path written
    /// alone (no `::` in it or before it) whose name is a target's and not
    /// open. The lookup of a qualified one reads neither
    /// ([`Lookups::may_find`]), nor does an open name's, nor a name no
    /// target has. Told once for each reading.
    fn reads_site(&self, seeds: &Seeds, reading: &Readings) -> bool {
        let address = std::ptr::from_ref(reading).addr();
        if let Some(&known) = self.sited.borrow().get(&address) {
            return known;
        }
        let known = reading.written.iter().any(|written| {
            step!(1);
            let mut segments = written
                .split("::")
                .map(str::trim)
                .filter(|segment| !segment.is_empty());
            let Some(name) = segments.next() else {
                return false;
            };
            segments.next().is_none()
                && !written.trim_start().starts_with("::")
                && !seeds.open.contains(name)
                && seeds.targets.contains_key(name)
        });
        count_kept(ENTRY);
        self.sited.borrow_mut().insert(address, known);
        known
    }

    /// The last line a site may be on for some path `reading` writes to be
    /// found otherwise from `scope` (the calling node's; with the scope
    /// around it, through [`FileReads::loose`], for an `auto` loop's element
    /// when `loose`), `None` when from none: `read` tells it, once for each
    /// reading, and for each scope only when the reading's lookups read it
    /// ([`FileReads::reads_site`]); the answer is kept, so the sites that
    /// read one line's reading look its paths up once together, from every
    /// line.
    fn paths_until(
        &self,
        seeds: &Seeds,
        reading: &Readings,
        scope: &str,
        loose: bool,
        read: impl FnOnce() -> Option<i64>,
    ) -> Option<i64> {
        let key = (
            std::ptr::from_ref(reading).addr(),
            self.reads_site(seeds, reading).then(|| scope.to_string()),
            loose,
        );
        if let Some(&known) = self.paths.borrow().get(&key) {
            return known;
        }
        let known = read();
        count_kept(key.1.as_ref().map_or(0, String::len) + ENTRY);
        self.paths.borrow_mut().insert(key, known);
        known
    }

    /// How many answers the lanes keep for this file: the paths told, the
    /// readings told whether they read the site, and the declarations each
    /// node's and each name's reads keep.
    #[cfg(test)]
    fn kept(&self) -> usize {
        fn reads<K>(reads: &HashMap<K, NameReads>) -> usize {
            reads.values().map(|read| 1 + read.told.len()).sum()
        }
        self.paths.borrow().len()
            + self.sited.borrow().len()
            + reads(&self.ranges.borrow())
            + reads(&self.sites.borrow())
            + self
                .shared
                .borrow()
                .values()
                .map(SharedReads::kept)
                .sum::<usize>()
    }
}

/// How a receiver's declarations write a seed: each written path ending in
/// one (`leveldb::Slice`, `Iterator`), or in a way no lookup is read for
/// (`any`: an `auto` line, a range-`for` or `auto` flow, an alias the text
/// declares, a seed whose every mention counts).
#[derive(Debug, Default, Clone)]
struct Readings {
    any: bool,
    written: BTreeSet<String>,
    /// A written path that is no container's element: one not in the first
    /// template argument of a sequence ([`in_sequence_argument`]).
    non_element: bool,
    /// The ranges whose element type this is: `(range, text, line)`, an
    /// `auto` range-`for` on line `line` (1-based) of text `text` over the
    /// name `range` ([`element_may_change`]).
    elements: Vec<(String, usize, i64)>,
    /// The 1-based line its paths are looked up from, when that is not the
    /// site's: an `auto` local's initializer, which receiver inference reads
    /// where the local is declared (`cpp_auto_local_type`), so the sure
    /// usings it reads are those before that line ([`site_may_change`]).
    declared_at: Option<i64>,
}

impl Readings {
    fn add(&mut self, other: &Readings) {
        self.any |= other.any;
        self.non_element |= other.non_element;
        // The earlier line reads the fewer usings.
        self.declared_at = match (self.declared_at, other.declared_at) {
            (Some(own), Some(other)) => Some(own.min(other)),
            (own, other) => own.or(other),
        };
        self.written.extend(other.written.iter().cloned());
        for element in &other.elements {
            if !self.elements.contains(element) {
                self.elements.push(element.clone());
            }
        }
    }
}

/// The standard library's, abseil's and the widely used project containers
/// whose element is their first template argument
/// (`cpp_receivers::CPP_LIBRARY_SEQUENCES`, `CPP_PROJECT_SEQUENCES`).
const SEQUENCES: &[&str] = &[
    "vector",
    "list",
    "forward_list",
    "deque",
    "set",
    "multiset",
    "unordered_set",
    "unordered_multiset",
    "array",
    "span",
    "initializer_list",
    "Span",
    "InlinedVector",
    "FixedArray",
    "flat_hash_set",
    "node_hash_set",
    "btree_set",
    "btree_multiset",
    "RepeatedField",
    "RepeatedPtrField",
    "autovector",
];

/// Whether the type written at byte `start` of `line` (code) is in the
/// first template argument of a sequence ([`SEQUENCES`]), through any
/// templates around it (`std::vector<Slice*>`,
/// `autovector<std::unique_ptr<Slice>>`): what an `auto` loop over a range
/// of such a type has as its element, as `cpp_range_element_of` reads it,
/// written where the range's type is. The list must open on the line. Read
/// back from `start`, the tests' account of what [`SequenceArguments`]
/// reads for all of a line's writings at once.
#[cfg(test)]
fn in_sequence_argument(line: &str, start: usize) -> bool {
    let bytes = line.as_bytes();
    let is_name = |byte: u8| byte == b'_' || byte.is_ascii_alphanumeric();
    let mut depth = 0usize;
    let mut first = true;
    let mut at = start.min(bytes.len());
    while at > 0 {
        at -= 1;
        match bytes[at] {
            b'>' => depth += 1,
            b'<' if depth > 0 => depth -= 1,
            b'<' => {
                let mut end = at;
                while end > 0 && bytes[end - 1].is_ascii_whitespace() {
                    end -= 1;
                }
                let mut begin = end;
                while begin > 0 && is_name(bytes[begin - 1]) {
                    begin -= 1;
                }
                if first && SEQUENCES.contains(&&line[begin..end]) {
                    return true;
                }
                // The template is one argument of the list around it.
                first = true;
                at = begin;
            }
            b',' if depth == 0 => first = false,
            b';' | b'{' | b'}' | b'(' | b')' | b'=' if depth == 0 => return false,
            _ => {}
        }
    }
    false
}

/// [`in_sequence_argument`] for each writing of one line, the line read once
/// from its start however many writings ask: for the template argument
/// lists open where it has read to, innermost last, what the reading back
/// from a writing there finds of each (a `<` that a later `>` closes, read
/// back, is matched by it; the first left unmatched opens the list around
/// the writing).
struct SequenceArguments<'l> {
    line: &'l str,
    /// The bytes read.
    at: usize,
    open: Vec<OpenList>,
}

/// A template argument list [`SequenceArguments`] has open.
#[derive(Debug, Clone, Copy)]
struct OpenList {
    /// The template is a sequence ([`SEQUENCES`]).
    sequence: bool,
    /// A `,` the list holds itself (in no list it holds) came: what comes
    /// after it is no first argument.
    past_first: bool,
    /// A `;`, `{`, `}`, `(`, `)` or `=` the list holds itself came, which
    /// the reading back stops at.
    stopped: bool,
    /// The reading of a writing in the list around this one, where this one
    /// opens: what the reading back finds past its template's name.
    around: bool,
}

impl<'l> SequenceArguments<'l> {
    fn new(line: &'l str) -> Self {
        Self {
            line,
            at: 0,
            open: Vec::new(),
        }
    }

    /// [`in_sequence_argument`] of `line` at `start`. The line is read on to
    /// `start`, so writings asked in order read it once; one before what is
    /// read reads it again from its start.
    fn holds(&mut self, start: usize) -> bool {
        let bytes = self.line.as_bytes();
        let start = start.min(bytes.len());
        if start < self.at {
            *self = Self::new(self.line);
        }
        let is_name = |byte: u8| byte == b'_' || byte.is_ascii_alphanumeric();
        step!(start - self.at);
        while self.at < start {
            match bytes[self.at] {
                b'<' => {
                    // The template's name, past white space.
                    let mut end = self.at;
                    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
                        end -= 1;
                    }
                    let mut begin = end;
                    while begin > 0 && is_name(bytes[begin - 1]) {
                        begin -= 1;
                    }
                    step!(self.at - begin);
                    let around = self.reading();
                    self.open.push(OpenList {
                        sequence: SEQUENCES.contains(&&self.line[begin..end]),
                        past_first: false,
                        stopped: false,
                        around,
                    });
                }
                b'>' => {
                    self.open.pop();
                }
                b',' => {
                    if let Some(list) = self.open.last_mut() {
                        list.past_first = true;
                    }
                }
                b';' | b'{' | b'}' | b'(' | b')' | b'=' => {
                    if let Some(list) = self.open.last_mut() {
                        list.stopped = true;
                    }
                }
                _ => {}
            }
            self.at += 1;
        }
        self.reading()
    }

    /// The reading of a writing where the line is read to: in no list,
    /// none; in a list stopped at, none; in its first argument, its
    /// template's; else the list around it's.
    fn reading(&self) -> bool {
        self.open.last().is_some_and(|list| {
            !list.stopped && ((!list.past_first && list.sequence) || list.around)
        })
    }
}

/// The name an `auto` range-`for`'s range is, when it is one
/// (`cpp_range_expression`, then `cpp_expression_type`): `items`,
/// `this->items`, `*items`, `(items)`, read from the loop's `:` at byte
/// `colon` of `lines[0]` on to the header's closing `)`, over at most
/// [`RANGE_LINES`] lines, `None` past them or at a literal. Each `(` of the
/// range is paired with its `)` in one pass, so the parentheses around it
/// are stripped pair by pair with no pass over what they hold.
fn range_name(lines: &[String], colon: usize) -> Option<String> {
    let mut depth = 1usize;
    let mut range = String::new();
    'lines: for (offset, line) in lines.iter().take(RANGE_LINES).enumerate() {
        let from = if offset == 0 { colon + 1 } else { 0 };
        for c in line.get(from..)?.chars() {
            step!(c.len_utf8());
            match c {
                '"' | '\'' => return None,
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        break 'lines;
                    }
                }
                _ => {}
            }
            range.push(c);
        }
        range.push(' ');
    }
    if depth != 0 {
        return None;
    }
    // The range's parentheses pair, as it is read on to the `)` that
    // closes the header's `(`: the `)` each `(` at a byte closes.
    let bytes = range.as_bytes();
    let mut closes = vec![usize::MAX; bytes.len()];
    let mut open = Vec::new();
    step!(bytes.len());
    for (at, &byte) in bytes.iter().enumerate() {
        match byte {
            b'(' => open.push(at),
            b')' => {
                if let Some(start) = open.pop() {
                    closes[start] = at;
                }
            }
            _ => {}
        }
    }
    let mut text = range.trim();
    loop {
        let start = text.as_ptr() as usize - range.as_ptr() as usize;
        let inner = if text.starts_with('(')
            && text.ends_with(')')
            && closes[start] == start + text.len() - 1
        {
            text[1..text.len() - 1].trim()
        } else if let Some(rest) = text.strip_prefix('*') {
            rest.trim()
        } else {
            break;
        };
        step!(text.len() - inner.len());
        text = inner;
    }
    let name = text
        .strip_prefix("this")
        .and_then(|rest| rest.trim_start().strip_prefix("->"))
        .map_or(text, str::trim_start);
    let mut words = identifiers(name);
    let word = words.next()?;
    (word == name && words.next().is_none()).then(|| word.to_string())
}

/// A line that gives a receiver [`Readings`]: line `line` (1-based) of
/// text `text` (0 the file's own, then its headers', [`FileReads::headers`]).
/// The names a line gives a reading share it.
#[derive(Debug, Clone)]
struct Given {
    text: usize,
    line: i64,
    readings: Arc<Readings>,
}

/// `readings` as the names a line gives it share them ([`Given`]), counted
/// once ([`held!`]).
fn shared(readings: Readings) -> Arc<Readings> {
    held!(readings);
    count_kept(
        ENTRY
            + readings
                .written
                .iter()
                .map(|path| path.len() + ENTRY)
                .sum::<usize>()
            + readings
                .elements
                .iter()
                .map(|(range, _, _)| range.len() + ENTRY)
                .sum::<usize>(),
    );
    Arc::new(readings)
}

/// The node a reference is made from, as a site lane reads it.
#[derive(Debug, Clone)]
pub(crate) struct FromNode {
    pub(crate) qualified: String,
    pub(crate) is_file: bool,
    /// A function's or method's first line.
    pub(crate) function_start: Option<i64>,
}

/// The nodes of a file a site lane reads ([`from_nodes`]): by id, and the
/// lines its functions and classes take, with their names.
#[derive(Debug, Default)]
pub(crate) struct FileNodes {
    pub(crate) by_id: HashMap<String, FromNode>,
    functions: Vec<(i64, i64, String)>,
    classes: Vec<(i64, i64, String)>,
    /// The functions and classes whose lines hold each line, built on first
    /// use ([`FileNodes::at_line`]).
    lines: std::cell::OnceCell<LineIndex>,
}

/// For each line (1-based) up to the last a span ends on, the indexes of the
/// spans that hold it, as offsets into one list: line `l`'s are
/// `spans[starts[l - 1]..starts[l]]`.
#[derive(Debug, Default)]
struct LineSpans {
    starts: Vec<usize>,
    spans: Vec<usize>,
}

impl LineSpans {
    fn of(spans: &[(i64, i64, String)]) -> Self {
        let last = spans.iter().map(|&(_, end, _)| end).max().unwrap_or(0);
        let lines = usize::try_from(last.max(0)).unwrap_or(0);
        // The lines `start <= line <= end` of a span, line 1 the first.
        let range = |&(start, end, _): &(i64, i64, String)| {
            let first = usize::try_from(start.max(1)).unwrap_or(1);
            let last = usize::try_from(end.max(0)).unwrap_or(0);
            first..=last
        };
        let mut counts = vec![0usize; lines + 1];
        for span in spans {
            for line in range(span) {
                counts[line] += 1;
            }
        }
        let mut starts = Vec::with_capacity(lines + 1);
        let mut total = 0usize;
        for count in counts.iter().skip(1) {
            starts.push(total);
            total += count;
        }
        starts.push(total);
        let mut next = starts.clone();
        let mut out = vec![0usize; total];
        for (index, span) in spans.iter().enumerate() {
            for line in range(span) {
                out[next[line - 1]] = index;
                next[line - 1] += 1;
            }
        }
        Self { starts, spans: out }
    }

    fn at(&self, line: i64) -> &[usize] {
        let Some(index) = usize::try_from(line)
            .ok()
            .and_then(|line| line.checked_sub(1))
        else {
            return &[];
        };
        match (self.starts.get(index), self.starts.get(index + 1)) {
            (Some(&from), Some(&to)) => &self.spans[from..to],
            _ => &[],
        }
    }
}

/// [`LineSpans`] of a file's functions and of its classes.
#[derive(Debug, Default)]
struct LineIndex {
    functions: LineSpans,
    classes: LineSpans,
}

impl FileNodes {
    /// The functions and the classes (indexes into their lists) whose lines
    /// hold `line`.
    fn at_line(&self, line: i64) -> (&[usize], &[usize]) {
        let index = self.lines.get_or_init(|| LineIndex {
            functions: LineSpans::of(&self.functions),
            classes: LineSpans::of(&self.classes),
        });
        (index.functions.at(line), index.classes.at(line))
    }
}

/// Whether receiver inference may take `given`, which gives `word` a type,
/// for a call at line `at` of the file's own text made from `from`; `nodes`
/// are its texts' ([`FileReads::headers`]). The inference reads the file
/// back from the call and its headers whole, and types the receiver by a
/// declaration it finds only when that is the calling function's, from its
/// first line on, or in a class body of the caller's class
/// (`is_cpp_callers_declaration`): one it finds elsewhere keeps the type as
/// before. So another function's line (its locals, parameters and loops)
/// gives nothing, unless it is that function's own name (a return type a
/// member access reads). A line in no function (a data member's, which a
/// class's members are read from wherever they are, or a global's) and a
/// call from no function are taken as maybe read. The site tests read it
/// through each name's [`NameIndex`] and [`NameReads`], for all of a
/// node's calls at once; this is the tests' account of what they read.
#[cfg(test)]
fn may_read(
    nodes: &[FileNodes],
    from: Option<&FromNode>,
    word: &str,
    given: &Given,
    at: i64,
) -> bool {
    let Some(from) = from else {
        return true;
    };
    let Some(start) = from.function_start else {
        return true;
    };
    let line = given.line;
    if given.text == 0 && start <= line && line <= at {
        return true;
    }
    let Some(text) = nodes.get(given.text) else {
        return true;
    };
    let owner = parent_scope(&from.qualified);
    let (functions, classes) = text.at_line(line);
    let callers_class = classes.iter().any(|&class| text.classes[class].2 == owner);
    (callers_class && (given.text != 0 || line <= at))
        || !functions
            .iter()
            .any(|&function| text.functions[function].2 != word)
}

/// The constructed type a constructor reference spells
/// (`codegraph:cpp-constructor:ns::Slice#2` → `ns::Slice`).
fn constructor_spelling(reference_name: &str) -> Option<&str> {
    codegraph_extract::lang::parse_cpp_constructor_reference_name(reference_name)
        .map(|(spelled, _)| spelled)
}

/// The last line a site may be on for a path a reading writes (`written`,
/// from `scope` in `file`) to be found otherwise: the most of
/// [`Lookups::may_find_until`] over the targets of its name. A qualified or
/// global path is told by the targets whose qualified name it can name
/// ([`QualifiedTargets`]) when there are more than a few: a lookup of it
/// finds no other one.
fn written_until(
    seeds: &Seeds,
    lookups: &Lookups,
    usings: &Usings,
    scope: &str,
    file: &str,
    written: &str,
) -> Option<i64> {
    step!(1);
    let name = written
        .rsplit("::")
        .map(str::trim)
        .find(|segment| !segment.is_empty())
        .unwrap_or_default();
    if seeds.open.contains(name) {
        return Some(i64::MAX);
    }
    let targets = seeds.targets.get(name).map_or(&[][..], Vec::as_slice);
    let told: Vec<usize> = match (targets.len() > SCOPES_COMPARED)
        .then(|| seeds.qualified_targets(name))
        .flatten()
        .and_then(|index| index.told(written, lookups, usings))
    {
        Some(told) => told,
        None => (0..targets.len()).collect(),
    };
    let mut until = None;
    for at in told {
        step!(1);
        until = until.max(lookups.may_find_until(&targets[at], written, scope, file, usings, None));
        if until == Some(i64::MAX) {
            break;
        }
    }
    until
}

/// [`written_until`] telling every target of the name, as it did before:
/// what the tests check it against.
#[cfg(test)]
fn written_until_alone(
    seeds: &Seeds,
    lookups: &Lookups,
    usings: &Usings,
    scope: &str,
    file: &str,
    written: &str,
) -> Option<i64> {
    let name = written
        .rsplit("::")
        .map(str::trim)
        .find(|segment| !segment.is_empty())
        .unwrap_or_default();
    if seeds.open.contains(name) {
        return Some(i64::MAX);
    }
    seeds
        .targets
        .get(name)
        .into_iter()
        .flatten()
        .map(|target| lookups.may_find_until(target, written, scope, file, usings, None))
        .max()
        .flatten()
}

/// The targets of one name (indexes into [`Seeds::targets`]' list of it) by
/// what a lookup of a qualified or global name compares of them
/// ([`Lookups::may_find_until`]: `ends_in` either way): each plain one
/// ([`is_plain_path`]) by its qualified name and by each tail of that at a
/// `::`; the others (not narrowable, behind a namespace macro's prefix, or
/// of no plain path) told whatever is written. Built once for the seeds, in
/// proportion to the targets and their names.
#[derive(Debug, Default)]
struct QualifiedTargets {
    aside: Vec<usize>,
    by_qualified: HashMap<String, Vec<usize>>,
    by_tail: HashMap<String, Vec<usize>>,
    /// The longest qualified name.
    longest: usize,
}

impl QualifiedTargets {
    fn of(targets: &[Target]) -> Self {
        let mut out = Self::default();
        for (at, target) in targets.iter().enumerate() {
            step!(1);
            let qualified = target.qualified.as_str();
            if !target.narrowable || target.macro_prefixed || !is_plain_path(qualified) {
                out.aside.push(at);
                continue;
            }
            out.longest = out.longest.max(qualified.len());
            // Its names copied into the indexes, for each seed set holding
            // it (each method's that gained one).
            count_kept(2 * (qualified.len() + ENTRY));
            out.by_qualified
                .entry(qualified.to_string())
                .or_default()
                .push(at);
            out.by_tail
                .entry(qualified.to_string())
                .or_default()
                .push(at);
            for (colons, _) in qualified.match_indices("::") {
                step!(1);
                count_kept(qualified.len() - colons - 2 + ENTRY);
                out.by_tail
                    .entry(qualified[colons + 2..].to_string())
                    .or_default()
                    .push(at);
            }
        }
        out
    }

    /// The targets a lookup of `written` may find, in order: `None` when
    /// `written` is no qualified or global path, or a namespace alias or a
    /// using of its first segment may make it any.
    fn told(&self, written: &str, lookups: &Lookups, usings: &Usings) -> Option<Vec<usize>> {
        let global = written.trim_start().starts_with("::");
        let segments: Vec<&str> = written
            .split("::")
            .map(str::trim)
            .filter(|segment| !segment.is_empty())
            .collect();
        if segments.is_empty()
            || !(segments.len() > 1 || global)
            || lookups.namespace_aliases.contains(segments[0])
            || usings.aliases.contains(segments[0])
            || (!global && usings.names.contains(segments[0]))
        {
            return None;
        }
        let path = segments.join("::");
        step!(path.len());
        let mut told = self.aside.clone();
        // `ends_in(qualified, path)`.
        told.extend(self.by_tail.get(&path).into_iter().flatten());
        // `ends_in(path, qualified)`.
        for at in std::iter::once(0).chain(path.match_indices("::").map(|(at, _)| at + 2)) {
            if path.len() - at <= self.longest {
                told.extend(self.by_qualified.get(&path[at..]).into_iter().flatten());
            }
        }
        told.sort_unstable();
        told.dedup();
        Some(told)
    }
}

/// Whether the reference `reference_name` (of `kind`) in `file`, made from
/// `from`, may resolve otherwise once `seeds` came, went or gained a
/// method, as the site lanes read it:
///  - a base (`extends`) naming a seed, by its base clause's lookup;
///  - a construction of a seed, by the constructor's owner choice;
///  - a qualified reference with a seed as a qualifier or as its name (one
///    written as the seed's name alone the sync retries by that name);
///  - a member call through a receiver whose declaration writes a seed
///    ([`receivers_reading`]) on a line receiver inference may read for the
///    call ([`may_read`]), by the lookup of what it writes from the calling
///    node.
///
/// When the calling node is unknown, every such reference may.
#[allow(clippy::too_many_arguments)]
fn site_may_change(
    seeds: &Seeds,
    lookups: &Lookups,
    reads: &FileReads,
    nodes: &[FileNodes],
    file: &str,
    reference_name: &str,
    kind: EdgeKind,
    from: Option<&FromNode>,
    line: i64,
) -> bool {
    // An import reads no declared type.
    if kind == EdgeKind::Imports {
        return false;
    }
    let written_may_change = |written: &str, scope: &str, exclude: Option<&str>| {
        step!(1);
        let name = written
            .rsplit("::")
            .map(str::trim)
            .find(|segment| !segment.is_empty())
            .unwrap_or_default();
        seeds.open.contains(name)
            || seeds.targets.get(name).is_some_and(|targets| {
                targets.iter().any(|target| {
                    lookups.may_find(target, written, scope, file, line, &reads.usings, exclude)
                })
            })
    };
    // A reference name's segments are whole identifiers: its words.
    if let Some(spelled) = constructor_spelling(reference_name) {
        let segments: Vec<&str> = words(spelled).collect();
        let Some((name, qualifiers)) = segments.split_last() else {
            return false;
        };
        if !seeds.contains(name) && !qualifiers.iter().any(|word| seeds.contains(word)) {
            return false;
        }
        let Some(from) = from else {
            return true;
        };
        return seeds.open.contains(name)
            || qualifiers.iter().any(|word| seeds.contains(word))
            || lookups.alias_names.contains(segments[0])
            || seeds.targets.get(*name).is_some_and(|targets| {
                targets.iter().any(|target| {
                    lookups.may_construct(target, spelled, parent_scope(&from.qualified))
                })
            });
    }
    let words: Vec<&str> = words(reference_name).collect();
    let Some((last, heads)) = words.split_last() else {
        return false;
    };
    if matches!(kind, EdgeKind::Extends | EdgeKind::Implements) {
        if !seeds.contains(last) && !heads.iter().any(|word| seeds.contains(word)) {
            return false;
        }
        let Some(from) = from else {
            return true;
        };
        return written_may_change(
            &strip_template_arguments(reference_name),
            parent_scope(&from.qualified),
            Some(&from.qualified),
        );
    }
    // A seed as a qualifier, or the name of a qualified reference, which
    // the resolver matches by its qualified tail: by the path through the
    // seed. A member access through a seed's name may be anything; a seed's
    // name written alone is one the sync retries by its whole name.
    let seed_qualifies = words
        .iter()
        .position(|word| seeds.contains(word))
        .is_some_and(|at| at + 1 < words.len());
    if seed_qualifies || (!heads.is_empty() && seeds.contains(last)) {
        if reference_name.contains('.') || reference_name.contains("->") {
            return true;
        }
        let segments: Vec<&str> = strip_template_arguments(reference_name)
            .split("::")
            .map(str::trim)
            .filter(|segment| !segment.is_empty())
            .map(|segment| {
                words
                    .iter()
                    .copied()
                    .find(|word| *word == segment)
                    .unwrap_or("")
            })
            .collect();
        let Some(through) = segments.iter().position(|segment| seeds.contains(segment)) else {
            return true;
        };
        let path = segments[..=through].join("::");
        let seed = segments[through];
        // A name past the seed is matched among the nodes of its last name
        // (`match_by_qualified_name`, and a namespace alias's or macro
        // prefix's path the same way): a target reaches it only through a
        // member of that name, which came or went with it.
        let past = through + 1 < segments.len();
        let last_name = segments.last().copied().unwrap_or_default();
        return seeds.open.contains(seed)
            || seeds.targets.get(seed).is_some_and(|targets| {
                targets.iter().any(|target| {
                    !target.narrowable
                        || ((!past || target.members.contains(last_name))
                            && (target.macro_prefixed
                                || reads.usings.names.contains(segments[0])
                                || lookups.namespace_aliases.contains(segments[0])
                                || ends_in(&target.qualified, &path)
                                || ends_in(&path, &target.qualified)))
                })
            });
    }
    // A receiver is a name a member access follows (`it.Next`, `a.b->c`),
    // not a qualifier (`leveldb::Options`).
    let receivers: Vec<&str> = heads
        .iter()
        .copied()
        .filter(|head| {
            let at = head.as_ptr() as usize - reference_name.as_ptr() as usize;
            let after = &reference_name[at + head.len()..];
            after.starts_with('.') || after.starts_with("->")
        })
        .collect();
    // From no node, every declaration of a receiver is read.
    let Some(from) = from else {
        return receivers.iter().any(|head| {
            reads
                .receivers
                .get(*head)
                .is_some_and(|given| !given.is_empty())
        });
    };
    let scope = if from.is_file {
        ""
    } else {
        from.qualified.as_str()
    };
    // The last line a site may be on for a path a reading writes to be
    // found otherwise: the lookup reads the site's line only for the sure
    // usings before it ([`Lookups::may_find_until`]).
    let written_until =
        |written: &str| written_until(seeds, lookups, &reads.usings, scope, file, written);
    let reading_until = |reading: &Readings| {
        if reading.any {
            return Some(i64::MAX);
        }
        let paths = reads.paths_until(seeds, reading, scope, false, || {
            let mut until = None;
            for written in &reading.written {
                until = until.max(written_until(written));
                if until == Some(i64::MAX) {
                    break;
                }
            }
            until
        });
        if paths != Some(i64::MAX)
            && reading.elements.iter().any(|element| {
                element_may_change(seeds, lookups, reads, nodes, file, from, element, 0)
            })
        {
            return Some(i64::MAX);
        }
        // Looked up from a line above the site (an `auto` local's
        // initializer), past the sure usings before that line only: once a
        // path may be found otherwise there, on every line.
        if let Some(at) = reading.declared_at {
            return (paths >= Some(at)).then_some(i64::MAX);
        }
        paths
    };
    // A reading whose answer reads nothing of the calling node, told once
    // for all the nodes ([`SharedReads`]).
    let fixed = |reading: &Readings| {
        reading.any || (reading.elements.is_empty() && !reads.reads_site(seeds, reading))
    };
    // Each receiver's declarations are read once for the calling node,
    // whatever line the site is on ([`NameReads`]).
    receivers.iter().any(|head| {
        step!(1);
        // The calling node's name copied into the key for each site.
        budget::charge(head.len() + from.qualified.len());
        let key = (
            (*head).to_string(),
            from.qualified.clone(),
            from.function_start,
            from.is_file,
        );
        let givens = reads.receivers.get(*head).map_or(&[][..], Vec::as_slice);
        let index = reads.name_index(nodes, head);
        let known = reads.sites.borrow_mut().remove(&key);
        if known.is_none() {
            count_kept(key.0.len() + key.1.len() + ENTRY);
        }
        let mut read = known.unwrap_or_default();
        let (_, changes) = read.read(
            (&reads.shared, false, head),
            &index,
            givens,
            from,
            line,
            &fixed,
            &reading_until,
        );
        reads.sites.borrow_mut().insert(key, read);
        changes
    })
}

/// Whether the element type of the `auto` range-`for` `element` (`(range,
/// text, line)`, [`Readings::elements`]) may come out otherwise for a call
/// from `from`, as `cpp_auto_loop_element` reads it: the range is a name
/// receiver inference reads back from the loop (`cpp_expression_type`), and
/// its element the first template argument of the sequence that name's
/// declaration writes (`cpp_range_element_of`), looked up where that
/// declaration is: the calling function's site when it is the caller's own
/// or of its class's body (`callers.with_text`), else the class's, its data
/// member's (`cpp_data_member_type`). So the readings of the name's
/// declarations the call may read ([`may_read`] from the loop's line) are
/// looked up from the calling node and from its class, with what all the
/// texts write ([`FileReads::loose`]); any when the call is from no
/// function, no such declaration is read, one writes the type as no
/// sequence's element, or nested loops run deeper than the resolver reads
/// ranges. A loop in another text gives nothing: receiver inference reads a
/// range-`for` only on the calling file's own lines
/// (`infer_cpp_receiver_type`; a header's lines only for a declarator, which
/// an `auto` loop variable is none of). The range's declarations are read
/// once for each calling node and depth, whatever line the loop is on
/// ([`NameReads`]), so loops over one name, and loops over their
/// variables, read them once together.
#[allow(clippy::too_many_arguments)]
fn element_may_change(
    seeds: &Seeds,
    lookups: &Lookups,
    reads: &FileReads,
    nodes: &[FileNodes],
    file: &str,
    from: &FromNode,
    element: &(String, usize, i64),
    depth: u32,
) -> bool {
    let (range, text, line) = element;
    if *text != 0 {
        return false;
    }
    if from.function_start.is_none() || depth >= 4 {
        return true;
    }
    step!(1);
    // The calling node's name copied into the key.
    budget::charge(range.len() + from.qualified.len());
    let key = (
        range.clone(),
        from.qualified.clone(),
        from.function_start,
        depth,
    );
    let givens = reads
        .receivers
        .get(range.as_str())
        .map_or(&[][..], Vec::as_slice);
    let index = reads.name_index(nodes, range);
    let known = reads.ranges.borrow_mut().remove(&key);
    if known.is_none() {
        count_kept(key.0.len() + key.1.len() + ENTRY);
    }
    let mut read = known.unwrap_or_default();
    // A reading whose answer reads nothing of the calling node, told once
    // for all the nodes and depths ([`SharedReads`]).
    let fixed = |reading: &Readings| {
        reading.any
            || reading.non_element
            || (reading.elements.is_empty() && !reads.reads_site(seeds, reading))
    };
    let until = |reading: &Readings| {
        range_reading_may_change(seeds, lookups, reads, nodes, file, from, reading, depth)
            .then_some(i64::MAX)
    };
    let (reached, changes) = read.read(
        (&reads.shared, true, range),
        &index,
        givens,
        from,
        *line,
        &fixed,
        &until,
    );
    reads.ranges.borrow_mut().insert(key, read);
    !reached || changes
}

/// How [`may_read`] tells a name's declarations apart for the calls from
/// any function ([`NameReads`]): read by every such call (one in a text
/// with no nodes, or on a line no function holds but one named as the
/// name), or held by the classes whose bodies hold its line, and the file's
/// own ones by line. Indexes into the name's [`Given`]s.
#[derive(Debug, Default)]
struct NameIndex {
    /// Read by a call from any function, from every line.
    free: Vec<usize>,
    /// The file's own others, by line.
    own: Vec<usize>,
    /// For each class whose body holds one of the others, the file's own
    /// ones it holds, by line, and the headers' ones.
    classes: HashMap<String, (Vec<usize>, Vec<usize>)>,
}

impl NameIndex {
    fn of(nodes: &[FileNodes], word: &str, givens: &[Given]) -> Self {
        let mut out = Self::default();
        for (index, given) in givens.iter().enumerate() {
            step!(1);
            let Some(text) = nodes.get(given.text) else {
                out.free.push(index);
                continue;
            };
            let (functions, classes) = text.at_line(given.line);
            if !functions
                .iter()
                .any(|&function| text.functions[function].2 != word)
            {
                out.free.push(index);
                continue;
            }
            for &class in classes {
                let (own, other) = out
                    .classes
                    .entry(text.classes[class].2.clone())
                    .or_default();
                if given.text == 0 {
                    own.push(index);
                } else {
                    other.push(index);
                }
            }
            if given.text == 0 {
                out.own.push(index);
            }
        }
        let line = |index: &usize| givens[*index].line;
        out.own.sort_by_key(line);
        for (own, _) in out.classes.values_mut() {
            own.sort_by_key(line);
        }
        out
    }
}

/// What the declarations of a name give the calls from one node, told for
/// a call (or a loop) on any line ([`NameReads::read`]): [`may_read`] reads
/// a declaration from every line (a free one, [`NameIndex`], or a header's
/// in a class body of the caller's class), or only from its own line on (one
/// of the file's own from the calling function's first line on, or in a
/// class body of the caller's class before it), or never. So a call on a
/// line reads those read from every line and those read from their lines on
/// up to its own, and a later call reads all an earlier one does; the latter
/// are told in line order up to the latest call asked, once, and up to the
/// first that may change on any line. What one gives is the last line a
/// site may be on for it to change (`None`: none, `i64::MAX`: any): a
/// site's lookup reads its line only for the sure usings before it
/// ([`Lookups::may_find_until`]); a loop's element is looked up from where
/// its range is declared, past no sure using ([`FileReads::loose`],
/// [`element_may_change`]), and changes on every line or none. Those whose
/// answer reads nothing of the calling node are told once for every node
/// ([`SharedReads`]).
#[derive(Debug, Default)]
struct NameReads {
    started: bool,
    /// A declaration read from every line, and the last line those give.
    always: bool,
    always_until: Option<i64>,
    /// The caller's class's ([`SharedReads::classes`]).
    class: Option<std::rc::Rc<ClassReads>>,
    /// Where the file's own declarations from the calling function's first
    /// line on start ([`NameIndex::own`]), and the next of them to tell.
    own_from: usize,
    own_at: usize,
    /// The next of the class's own declarations before that line whose
    /// answer reads the node to tell ([`ClassReads::rest`]).
    rest_at: usize,
    /// The lines of those told, in order, each with the last line the ones
    /// up to it give.
    told: Vec<(i64, Option<i64>)>,
    /// One told changes on every line.
    any: bool,
}

/// The declarations [`SharedReads`] tells apart: those whose answer reads
/// nothing of the calling node, told once (the last line the most of them
/// give), and the others.
#[derive(Debug, Default)]
struct Split {
    until: Option<i64>,
    rest: Vec<usize>,
}

impl Split {
    fn of(
        at: impl Iterator<Item = usize>,
        givens: &[Given],
        fixed: &dyn Fn(&Readings) -> bool,
        until: &dyn Fn(&Readings) -> Option<i64>,
    ) -> Self {
        let mut out = Self::default();
        for at in at {
            step!(1);
            let readings = &givens[at].readings;
            if !fixed(readings) {
                out.rest.push(at);
            } else if out.until != Some(i64::MAX) {
                out.until = out.until.max(until(readings));
            }
        }
        out
    }
}

/// What the declarations of a class's body give every call from a method
/// of it ([`SharedReads`]): the headers' ([`Split`]), and its own by line:
/// the last line the first `i` of them give that read nothing of the
/// calling node (`fixed[i]`), and the others.
#[derive(Debug, Default)]
struct ClassReads {
    other: Split,
    fixed: Vec<Option<i64>>,
    rest: Vec<usize>,
}

/// What the declarations of a name read alike from every calling node give
/// the calls of one lane, told once for all the nodes ([`NameReads`]): every
/// declaration, for a call from no function; those a call from any
/// function reads ([`NameIndex::free`]); and for each class, its body's.
/// A reading's answer reads nothing of the node when the lookups of its
/// paths read neither the scope nor the line ([`FileReads::reads_site`])
/// and it has no element, whose range is read from the node.
#[derive(Debug, Default)]
struct SharedReads {
    all: Option<std::rc::Rc<Split>>,
    free: Option<std::rc::Rc<Split>>,
    classes: HashMap<String, std::rc::Rc<ClassReads>>,
}

impl SharedReads {
    /// The declarations it holds.
    #[cfg(test)]
    fn kept(&self) -> usize {
        let split = |split: &Split| 1 + split.rest.len();
        self.all.as_deref().map_or(0, split)
            + self.free.as_deref().map_or(0, split)
            + self
                .classes
                .values()
                .map(|class| split(&class.other) + class.fixed.len() + class.rest.len())
                .sum::<usize>()
    }
}

/// The lane's [`SharedReads`] of a name: where they are kept, whether they
/// are a range's, and the name.
type Shared<'r> = (
    &'r std::cell::RefCell<HashMap<(bool, String), SharedReads>>,
    bool,
    &'r str,
);

impl NameReads {
    /// Whether a call from `from` on `line` reads a declaration of the name
    /// (`index`, `givens`), and whether it reads one that may change on its
    /// line: `until` tells the last line a site may be on for one to, and
    /// `fixed` whether that reads nothing of the calling node, which
    /// `shared` then keeps for every node.
    #[allow(clippy::too_many_arguments)]
    fn read(
        &mut self,
        shared: Shared<'_>,
        index: &NameIndex,
        givens: &[Given],
        from: &FromNode,
        line: i64,
        fixed: &dyn Fn(&Readings) -> bool,
        until: &dyn Fn(&Readings) -> Option<i64>,
    ) -> (bool, bool) {
        let (kept, lane, name) = shared;
        let shared = |pick: &dyn Fn(&mut SharedReads) -> std::rc::Rc<Split>| {
            budget::charge(name.len());
            let mut kept = kept.borrow_mut();
            pick(kept.entry((lane, name.to_string())).or_default())
        };
        let rest_until = |rest: &[usize], mut known: Option<i64>| {
            for &at in rest {
                if known == Some(i64::MAX) {
                    break;
                }
                step!(1);
                known = known.max(until(&givens[at].readings));
            }
            known
        };
        // From no function, every declaration is read.
        let Some(start) = from.function_start else {
            if !self.started {
                self.started = true;
                let all = shared(&|reads| {
                    std::rc::Rc::clone(reads.all.get_or_insert_with(|| {
                        std::rc::Rc::new(Split::of(0..givens.len(), givens, fixed, until))
                    }))
                });
                self.always = !givens.is_empty();
                self.always_until = rest_until(&all.rest, all.until);
            }
            return (self.always, self.always_until >= Some(line));
        };
        let owner = parent_scope(&from.qualified);
        let held = index.classes.get(owner);
        let (held_own, held_other) = held.map_or((&[][..], &[][..]), |(own, other)| {
            (own.as_slice(), other.as_slice())
        });
        if !self.started {
            self.started = true;
            let free = shared(&|reads| {
                std::rc::Rc::clone(reads.free.get_or_insert_with(|| {
                    std::rc::Rc::new(Split::of(index.free.iter().copied(), givens, fixed, until))
                }))
            });
            if held.is_some() {
                budget::charge(name.len() + owner.len());
                let mut kept = kept.borrow_mut();
                let reads = kept.entry((lane, name.to_string())).or_default();
                let class = reads.classes.entry(owner.to_string()).or_insert_with(|| {
                    let mut class = ClassReads {
                        other: Split::of(held_other.iter().copied(), givens, fixed, until),
                        fixed: vec![None],
                        rest: Vec::new(),
                    };
                    let mut known = None;
                    for &at in held_own {
                        step!(1);
                        let readings = &givens[at].readings;
                        if !fixed(readings) {
                            class.rest.push(at);
                        } else if known != Some(i64::MAX) {
                            known = known.max(until(readings));
                        }
                        class.fixed.push(known);
                    }
                    std::rc::Rc::new(class)
                });
                self.class = Some(std::rc::Rc::clone(class));
            }
            self.always = !index.free.is_empty() || !held_other.is_empty();
            let mut known = free.until;
            if let Some(class) = &self.class {
                known = known.max(class.other.until);
                known = rest_until(&class.other.rest, known);
            }
            self.always_until = rest_until(&free.rest, known);
            self.own_from = index.own.partition_point(|&at| givens[at].line < start);
            self.own_at = self.own_from;
        }
        // The node's own telling, in line order: the class's own before the
        // function's first line whose answer reads the node, then the
        // file's own from that line on.
        let class_rest = self
            .class
            .as_ref()
            .map_or(&[][..], |class| class.rest.as_slice());
        while !self.any {
            let (next, in_class) = match class_rest.get(self.rest_at) {
                Some(&at) if givens[at].line < start => (at, true),
                _ => match index.own.get(self.own_at) {
                    Some(&at) => (at, false),
                    None => break,
                },
            };
            let given = &givens[next];
            if given.line > line {
                break;
            }
            step!(1);
            if in_class {
                self.rest_at += 1;
            } else {
                self.own_at += 1;
            }
            let known = until(&given.readings).max(self.told.last().and_then(|(_, known)| *known));
            count_kept(std::mem::size_of::<(i64, Option<i64>)>());
            self.told.push((given.line, known));
            self.any = known == Some(i64::MAX);
        }
        // Read up to the line: the class's own before the function's first
        // line, and the file's own from it.
        let class_upto =
            held_own.partition_point(|&at| givens[at].line < start.min(line.saturating_add(1)));
        let own_upto = index.own.partition_point(|&at| givens[at].line <= line);
        let reached = self.always || class_upto > 0 || own_upto > self.own_from;
        let mut known = self.always_until;
        if let Some(class) = &self.class {
            known = known.max(class.fixed[class_upto]);
        }
        let told = self.told.partition_point(|(at, _)| *at <= line);
        if told > 0 {
            known = known.max(self.told[told - 1].1);
        }
        (reached, known >= Some(line))
    }
}

/// Whether a reading of a range's declaration, for a call from `from` (a
/// function's node) with the range read at `depth`, may change the loop's
/// element: it is any, no sequence's element, a path it writes is found
/// otherwise, or an element it has may.
#[allow(clippy::too_many_arguments)]
fn range_reading_may_change(
    seeds: &Seeds,
    lookups: &Lookups,
    reads: &FileReads,
    nodes: &[FileNodes],
    file: &str,
    from: &FromNode,
    reading: &Readings,
    depth: u32,
) -> bool {
    debug_assert!(reads.loose.sure.is_empty());
    let scopes = [from.qualified.as_str(), parent_scope(&from.qualified)];
    reading.any
        || reading.non_element
        || reads
            .paths_until(seeds, reading, &from.qualified, true, || {
                reading
                    .written
                    .iter()
                    .any(|written| {
                        step!(1);
                        let name = written
                            .rsplit("::")
                            .map(str::trim)
                            .find(|segment| !segment.is_empty())
                            .unwrap_or_default();
                        seeds.open.contains(name)
                            || seeds.targets.get(name).is_some_and(|targets| {
                                targets.iter().any(|target| {
                                    scopes.iter().any(|scope| {
                                        lookups.may_find(
                                            target,
                                            written,
                                            scope,
                                            file,
                                            i64::MAX,
                                            &reads.loose,
                                            None,
                                        )
                                    })
                                })
                            })
                    })
                    .then_some(i64::MAX)
            })
            .is_some()
        || reading.elements.iter().any(|inner| {
            element_may_change(seeds, lookups, reads, nodes, file, from, inner, depth + 1)
        })
}

/// [`Usings`] of `texts` together, none of them surely read.
fn loose_usings(texts: &[&str]) -> Usings {
    let mut out = Usings::default();
    for text in texts {
        let usings = usings_from(&cpp_usings_of_source(text), false);
        out.directives.extend(usings.directives);
        out.declarations.extend(usings.declarations);
        out.names.extend(usings.names);
        out.aliases.extend(usings.aliases);
    }
    out
}

/// Add to `names` every alias whose declaration mentions one of them, until
/// none does. Each declaration is read once, into the aliases each of its
/// words brings in, and each name added tells only the aliases mentioning it,
/// so a chain of aliases listed in any order is closed in one pass over it.
/// `reached` with every name joining one of its names through `joins`, and
/// so on: each class deriving from a class of the name, by its base's name,
/// and each alias whose declaration writes it. Each name once.
fn close_over_joins<'a>(reached: &mut HashSet<&'a str>, joins: &Joins<'a>) {
    let mut queue: Vec<&str> = reached.iter().copied().collect();
    while let Some(name) = queue.pop() {
        let deriving = joins
            .bases_of
            .get(name)
            .into_iter()
            .flatten()
            .map(|base| base.class_name.as_str());
        let writing = joins
            .aliases_of
            .get(name)
            .into_iter()
            .flatten()
            .map(|&at| joins.aliases[at].1.as_str());
        for joined in deriving.chain(writing) {
            step!(1);
            if reached.insert(joined) {
                queue.push(joined);
            }
        }
    }
}

fn close_over_aliases(names: &mut HashSet<String>, aliases: &[(String, String, String)]) {
    let mut by_word: HashMap<&str, Vec<&str>> = HashMap::new();
    for (_, name, declaration) in aliases {
        for word in identifiers(declaration) {
            step!(1);
            by_word.entry(word).or_default().push(name);
        }
    }
    let mut added: Vec<String> = names.iter().cloned().collect();
    while let Some(word) = added.pop() {
        for &name in by_word.get(word.as_str()).into_iter().flatten() {
            step!(1);
            if !names.contains(name) {
                names.insert(name.to_string());
                added.push(name.to_string());
            }
        }
    }
}

/// [`close_over_aliases`] by passing over every alias until a pass adds
/// none, as it did before: what the tests check it against.
#[cfg(test)]
fn close_over_aliases_alone(names: &mut HashSet<String>, aliases: &[(String, String, String)]) {
    loop {
        let before = names.len();
        for (_, name, declaration) in aliases {
            if !names.contains(name) && mentions(declaration, names) {
                names.insert(name.clone());
            }
        }
        if names.len() == before {
            break;
        }
    }
}

/// For each file `mentioning` (path → text) a `declared` name, and each
/// same-stem source of such a header, the names its references may read a
/// declared type through ([`receivers_reading`]): a source reads its own
/// text and its same-stem headers', as receiver inference does. `whole`
/// files go whole anyway; `read` reads a source the map lacks. A file the
/// file-level test leaves alone ([`Seeds::file_test`], with the store's
/// nodes of all the files at once, then the stored references of those it
/// sends there, at once too) is not read further; one whose sites do not
/// come from its stored references (`stored_refs`) is read whenever its
/// references would be.
#[allow(clippy::too_many_arguments)]
fn declared_type_reads(
    store: &Store,
    mentioning: &BTreeMap<String, String>,
    sources: &HashMap<&str, Vec<String>>,
    whole: &BTreeSet<String>,
    declared: &Seeds,
    lookups: &Lookups,
    stored_refs: &dyn Fn(&str) -> bool,
    read: impl Fn(&str) -> Option<String>,
) -> Result<BTreeMap<String, FileReads>> {
    let mut out = BTreeMap::new();
    if declared.is_empty() || mentioning.is_empty() {
        return Ok(out);
    }
    // Each source with the mentioning headers it reads.
    let mut headers_of: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for path in mentioning.keys() {
        if is_header_path(path) {
            for source in sources.get(header_stem(path)).into_iter().flatten() {
                headers_of
                    .entry(source.as_str())
                    .or_default()
                    .push(path.as_str());
            }
        }
    }
    let mut files: BTreeSet<&str> = mentioning.keys().map(String::as_str).collect();
    files.extend(headers_of.keys().copied());
    files.retain(|file| !whole.contains(*file));
    // Each file's own text (a mentioning one borrowed) and the headers
    // whose texts follow it.
    let mut texts_of: Vec<(&str, std::borrow::Cow<'_, str>, Vec<String>)> = Vec::new();
    for file in files {
        let own = match mentioning.get(file) {
            Some(text) => Some(std::borrow::Cow::Borrowed(text.as_str())),
            None => read(file).map(std::borrow::Cow::Owned),
        };
        let Some(own) = own else {
            continue;
        };
        let headers = headers_of
            .get(file)
            .into_iter()
            .flatten()
            .filter(|header| mentioning.contains_key(**header))
            .map(|header| (*header).to_string())
            .collect();
        texts_of.push((file, own, headers));
    }
    fn texts_with<'t>(
        own: &'t str,
        headers: &[String],
        mentioning: &'t BTreeMap<String, String>,
    ) -> Vec<&'t str> {
        let mut texts = vec![own];
        texts.extend(
            headers
                .iter()
                .filter_map(|header| mentioning.get(header))
                .map(String::as_str),
        );
        texts
    }
    let texts = |own, headers| texts_with(own, headers, mentioning);
    // The file-level test, with the nodes of every file and header at once.
    let mut keep: Vec<bool> = vec![true; texts_of.len()];
    if declared.file_test_applies() {
        let mut text_files: BTreeSet<&str> = BTreeSet::new();
        for (file, _, headers) in &texts_of {
            text_files.insert(file);
            text_files.extend(headers.iter().map(String::as_str));
        }
        let text_files: Vec<String> = text_files.into_iter().map(str::to_string).collect();
        let nodes = store.node_names_and_spans_in_files(&text_files, &SCOPE_AND_CALLER_KINDS)?;
        budget::read(nodes.values().map(Vec::len).sum());
        let tests = declared.name_tests(lookups);
        let mut names: Vec<&str> = tests.keys().copied().collect();
        names.sort_unstable();
        let table = TestNames::of(&names);
        // Each text read once, for every file whose test reads it (a header
        // is its own and its sources').
        let mut test_texts: HashMap<&str, TestText<'_>> = HashMap::new();
        for (file, own, headers) in &texts_of {
            test_texts
                .entry(*file)
                .or_insert_with(|| declared.test_text_of(own, &table));
            for header in headers {
                if let Some(text) = mentioning.get(header) {
                    test_texts
                        .entry(header.as_str())
                        .or_insert_with(|| declared.test_text_of(text, &table));
                }
            }
        }
        let mut by_refs = Vec::new();
        for (at, (file, _, headers)) in texts_of.iter().enumerate() {
            let mut paths = vec![*file];
            let mut read = vec![&test_texts[*file]];
            for header in headers {
                if let Some(text) = test_texts.get(header.as_str()) {
                    paths.push(header.as_str());
                    read.push(text);
                }
            }
            match declared.file_test_texts(lookups, &tests, &names, &paths, &read, &nodes) {
                FileTest::MayChange => {}
                FileTest::Unchanged => keep[at] = false,
                FileTest::ReadRefs if stored_refs(file) => by_refs.push(at),
                FileTest::ReadRefs => {}
            }
        }
        #[cfg(test)]
        DECLARED_HELD.with(|counted| {
            let held: usize = test_texts.values().map(TestText::held_bytes).sum();
            counted.set(counted.get().saturating_add(held));
        });
        if !by_refs.is_empty() {
            let ref_files: Vec<String> = by_refs
                .iter()
                .map(|&at| texts_of[at].0.to_string())
                .collect();
            let mut needles: Vec<String> = declared.targets.keys().cloned().collect();
            needles.sort_unstable();
            let refs = store.stored_ref_names_through(&ref_files, &needles)?;
            budget::read(refs.values().map(Vec::len).sum());
            for at in by_refs {
                let (file, _, headers) = &texts_of[at];
                let own_nodes = nodes.get(*file).map_or(&[][..], Vec::as_slice);
                let file_refs = refs.get(*file).map_or(&[][..], Vec::as_slice);
                let read: Vec<&TestText<'_>> = std::iter::once(*file)
                    .chain(headers.iter().map(String::as_str))
                    .filter_map(|path| test_texts.get(path))
                    .collect();
                keep[at] = declared.refs_may_change(lookups, file, &read, own_nodes, file_refs);
            }
        }
    }
    for ((file, own, headers), keep) in texts_of.iter().zip(keep) {
        if !keep {
            continue;
        }
        let texts = texts(own, headers);
        let receivers = receivers_reading(&texts, declared);
        if !receivers.is_empty() {
            // Only an `auto` loop's element reads the texts' usings together.
            let elements = receivers
                .values()
                .flatten()
                .any(|given| !given.readings.elements.is_empty());
            out.insert(
                file.to_string(),
                FileReads {
                    receivers,
                    usings: Arc::new(usings_of(own)),
                    headers: headers.clone(),
                    loose: Arc::new(if elements {
                        loose_usings(&texts)
                    } else {
                        Usings::default()
                    }),
                    paths: std::cell::RefCell::default(),
                    sited: std::cell::RefCell::default(),
                    ranges: std::cell::RefCell::default(),
                    sites: std::cell::RefCell::default(),
                    shared: std::cell::RefCell::default(),
                    names: std::cell::RefCell::default(),
                },
            );
        }
    }
    Ok(out)
}

/// Bytes that end or open a statement, or close a template argument list:
/// inside a literal they are text, so a literal's are blanked.
fn is_structural(byte: u8) -> bool {
    matches!(byte, b';' | b'{' | b'}' | b'>')
}

/// The raw string literal whose `R"` opens at `bytes[quote - 1..]`, read as
/// C++ reads one (`R"delim(` … `)delim"`, a delimiter of at most 16
/// characters): the closing sequence to look for, or `None` when `R` is part
/// of a longer name or the delimiter is no delimiter.
fn raw_string_close(bytes: &[u8], quote: usize) -> Option<Vec<u8>> {
    // `R`, `u8R`, `uR`, `UR` or `LR`, starting a token.
    let mut start = quote - 1;
    while start > 0 && (bytes[start - 1] == b'_' || bytes[start - 1].is_ascii_alphanumeric()) {
        start -= 1;
    }
    if !matches!(&bytes[start..quote], b"R" | b"u8R" | b"uR" | b"UR" | b"LR") {
        return None;
    }
    let open = bytes[quote + 1..]
        .iter()
        .take(17)
        .position(|&byte| byte == b'(')?;
    let delimiter = &bytes[quote + 1..quote + 1 + open];
    if delimiter
        .iter()
        .any(|&byte| byte.is_ascii_whitespace() || matches!(byte, b'\\' | b')' | b'"'))
    {
        return None;
    }
    let mut close = vec![b')'];
    close.extend_from_slice(delimiter);
    close.push(b'"');
    Some(close)
}

/// Each line of a C or C++ `text` as code, byte for byte: comments blanked
/// (a block comment across lines, a line comment to its line's end), and in
/// string, character and raw string literals the bytes that end or open a
/// statement or close a template argument list ([`is_structural`]) and the
/// comment markers lose their meaning. A literal's names stay: a misread
/// literal can only leave more names, more open `<`s and fewer statement
/// ends than the code has, never fewer names or `<`s. Linear in the text.
#[cfg(test)]
fn code_lines(text: &str) -> Vec<String> {
    code_text(text).split('\n').map(str::to_string).collect()
}

/// Each line of a C or C++ `text` as receiver inference reads it for a
/// declaration: the resolver's own reading
/// ([`codegraph_resolve::name_matcher::cpp_code_lines`]), a `// …` line
/// empty.
fn resolver_code_lines(text: &str) -> Vec<String> {
    codegraph_resolve::name_matcher::cpp_code_lines(text)
        .into_iter()
        .map(Option::unwrap_or_default)
        .collect()
}

/// `text` as a C++ lexer reads it, as one text of the same bytes and lines:
/// each line as [`code_lines`] reads it.
fn code_text(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = bytes.to_vec();
    let blank = |out: &mut Vec<u8>, from: usize, to: usize| {
        for byte in &mut out[from..to] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    };
    let literal = |out: &mut Vec<u8>, from: usize, to: usize| {
        for byte in &mut out[from..to] {
            if is_structural(*byte) || matches!(*byte, b'/' | b'*') {
                *byte = b' ';
            }
        }
    };
    let mut at = 0usize;
    while at < bytes.len() {
        match bytes[at] {
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                let end = bytes[at..]
                    .iter()
                    .position(|&byte| byte == b'\n')
                    .map_or(bytes.len(), |offset| at + offset);
                blank(&mut out, at, end);
                at = end;
            }
            // A block comment never closed is code to the extractor's
            // parser, which reads past its `/*` on error.
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                match bytes[at + 2..].windows(2).position(|pair| pair == b"*/") {
                    Some(offset) => {
                        let end = at + 2 + offset + 2;
                        blank(&mut out, at, end);
                        at = end;
                    }
                    None => at += 2,
                }
            }
            b'"' => {
                if at > 0
                    && bytes[at - 1] == b'R'
                    && let Some(close) = raw_string_close(bytes, at)
                {
                    let contents_end = bytes[at + 1..]
                        .windows(close.len())
                        .position(|window| window == close.as_slice())
                        .map_or(bytes.len(), |offset| at + 1 + offset);
                    literal(&mut out, at + 1, contents_end);
                    at = (contents_end + close.len()).min(bytes.len());
                    continue;
                }
                at = literal_end(bytes, at, b'"', &mut out);
            }
            // A `'` after a digit or a name separates digits (`1'000`), past
            // a character literal's prefix (`u8'x'`, `L'x'`).
            b'\'' => {
                let mut start = at;
                while start > 0
                    && (bytes[start - 1] == b'_' || bytes[start - 1].is_ascii_alphanumeric())
                {
                    start -= 1;
                }
                if start == at || matches!(&bytes[start..at], b"u8" | b"u" | b"U" | b"L") {
                    at = literal_end(bytes, at, b'\'', &mut out);
                } else {
                    at += 1;
                }
            }
            _ => at += 1,
        }
    }
    // Only ASCII bytes were blanked: the text stays UTF-8.
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

/// Past the string or character literal whose `quote` opens at
/// `bytes[open]`: the byte after its closing quote, or its line's end (a
/// backslash ending a line splices the next one in, as the extractor's
/// parser reads an escape). Its contents lose their structure in `out`
/// ([`code_lines`]).
fn literal_end(bytes: &[u8], open: usize, quote: u8, out: &mut [u8]) -> usize {
    let mut at = open + 1;
    while at < bytes.len() && bytes[at] != quote && bytes[at] != b'\n' {
        if bytes[at] == b'\\' && bytes.get(at + 1) == Some(&b'\n') {
            at += 2;
            continue;
        }
        if bytes[at] == b'\\' && at + 1 < bytes.len() && bytes[at + 1] != b'\n' {
            out[at + 1] = if is_structural(bytes[at + 1]) || matches!(bytes[at + 1], b'/' | b'*') {
                b' '
            } else {
                bytes[at + 1]
            };
            at += 2;
            continue;
        }
        if is_structural(bytes[at]) || matches!(bytes[at], b'/' | b'*') {
            out[at] = b' ';
        }
        at += 1;
    }
    if at < bytes.len() && bytes[at] == quote {
        at + 1
    } else {
        at
    }
}

/// The `<`s a declaration's template argument lists leave open after
/// `line` (code), counted on from `open`, those of the lines before since
/// the last `;`, `{` or `}`: every `<` opens one (a comparison or shift
/// included), a `>` closes one unless it is half of `->` or `>=`.
fn open_template_arguments(line: &str, mut open: usize) -> usize {
    let bytes = line.as_bytes();
    for (at, &byte) in bytes.iter().enumerate() {
        match byte {
            b';' | b'{' | b'}' => open = 0,
            b'<' => open += 1,
            b'>' if !(at > 0 && bytes[at - 1] == b'-') && bytes.get(at + 1) != Some(&b'=') => {
                open = open.saturating_sub(1);
            }
            _ => {}
        }
    }
    open
}

/// For each method a class gained (`gained`: the method's name, the
/// classes whose receivers may now reach it), the C/C++ calls of its name
/// waiting unresolved whose receiver may be typed with one of them
/// ([`receivers_reading`] over the calling file and its same-stem headers,
/// [`site_may_change`]: the lookup of the receiver's declared type from the
/// calling node may find one), at their sites. A typed call on a class that
/// surely lacks a method waits unresolved (upstream #2530); the sync's
/// retry by a name's tail wakes at most a ceiling of such calls, so this
/// lane takes every one, and re-resolves only those. `read` reads a file's
/// text. A file's texts are read once ([`TextsRead`]) and for each set of
/// classes that gained a method it calls only at the lines that write one of
/// them, an alias of one, or a declaration they begin.
fn gained_method_sites(
    store: &Store,
    gained: &BTreeMap<String, Seeds>,
    lookups: &Lookups,
    read: impl Fn(&str) -> Option<String>,
) -> Result<BTreeMap<String, BTreeSet<ReferenceSite>>> {
    let mut out: BTreeMap<String, BTreeSet<ReferenceSite>> = BTreeMap::new();
    if gained.is_empty() {
        return Ok(out);
    }
    let names: Vec<String> = gained.keys().cloned().collect();
    // Each file's waiting calls, by the method they name.
    let mut by_file: BTreeMap<String, Vec<(String, codegraph_core::types::UnresolvedRef)>> =
        BTreeMap::new();
    let waiting = store.unresolved_refs_by_name_tails(&names, usize::MAX)?;
    budget::read(waiting.len());
    for reference in waiting {
        if !is_c_family(reference.language) || reference.reference_kind != EdgeKind::Calls {
            continue;
        }
        let tail = codegraph_store::reference_name_tail(
            &reference.reference_name,
            reference.reference_kind,
        );
        if gained.contains_key(&tail) {
            by_file
                .entry(reference.file_path.clone())
                .or_default()
                .push((tail, reference));
        }
    }
    // Methods gained by the same classes read a file alike: once for all
    // ([`Seeds::targets_key`]). The open names are read by the closures they
    // are made of ([`OpenNames`]), each read once for every method's seeds
    // sharing it, and its names told apart by what they are: seeds made of
    // closures alike, less the same names, read a file alike.
    let mut seed_names: HashSet<String> = HashSet::new();
    // A name joins once, its bytes kept.
    let mut seed_name = |name: &String| {
        budget::charge(1);
        if !seed_names.contains(name) {
            count_kept(name.len() + ENTRY);
            seed_names.insert(name.clone());
        }
    };
    let mut parts: HashMap<*const HashSet<String>, usize> = HashMap::new();
    let mut part_keys: HashMap<String, usize> = HashMap::new();
    // Each distinct key once, by its number: a method's key is two numbers.
    let mut keyed: HashMap<String, usize> = HashMap::new();
    let mut number = |key: String| -> usize {
        let next = keyed.len();
        *keyed.entry(key).or_insert_with_key(|key| {
            count_kept(key.len() + ENTRY);
            next
        })
    };
    let mut lists = FileLists::default();
    let mut keys: HashMap<&str, (usize, usize)> = HashMap::new();
    for (method, seeds) in gained {
        step!(1);
        seeds.targets.keys().for_each(&mut seed_name);
        let mut made_of: Vec<usize> = Vec::new();
        for part in &seeds.open.parts {
            step!(1);
            let shared = Arc::as_ptr(part);
            let id = match parts.get(&shared) {
                Some(&id) => id,
                None => {
                    part.iter().for_each(&mut seed_name);
                    let mut names: Vec<&str> = part.iter().map(String::as_str).collect();
                    names.sort_unstable();
                    let key = format!("{names:?}");
                    budget::charge(names.len() + key.len());
                    let next = part_keys.len();
                    let id = *part_keys.entry(key).or_insert_with_key(|key| {
                        count_kept(key.len() + ENTRY);
                        next
                    });
                    parts.insert(shared, id);
                    id
                }
            };
            made_of.push(id);
        }
        made_of.sort_unstable();
        made_of.dedup();
        let mut removed: Vec<&str> = seeds.open.removed.iter().map(String::as_str).collect();
        removed.sort_unstable();
        let open = format!("{made_of:?} {removed:?}");
        budget::charge(removed.len() + open.len());
        let key = (number(seeds.targets_key(&mut lists)), number(open));
        count_kept(ENTRY);
        keys.insert(method.as_str(), key);
    }
    #[cfg(test)]
    GAINED_HELD.with(|counted| {
        let held: usize = keyed.keys().map(String::len).sum::<usize>()
            + keys.len() * std::mem::size_of::<(usize, usize)>();
        counted.set(counted.get().saturating_add(held));
    });
    for (file, references) in by_file {
        let Some(own) = read(&file) else {
            continue;
        };
        // A source reads its same-stem headers' declarations.
        let (header_paths, headers): (Vec<String>, Vec<String>) = same_stem_headers(&file)
            .into_iter()
            .filter_map(|header| read(&header).map(|text| (header, text)))
            .unzip();
        let mut texts = vec![own.as_str()];
        texts.extend(headers.iter().map(String::as_str));
        // A file whose texts write no seed declares no receiver with one.
        if !texts.iter().any(|text| mentions(text, &seed_names)) {
            continue;
        }
        // Read once for every set of classes.
        let usings = Arc::new(usings_of(&own));
        let loose = Arc::new(loose_usings(&texts));
        let mut nodes = vec![from_nodes(store, &file)?];
        for header in &header_paths {
            nodes.push(file_nodes(store, header, false)?);
        }
        // The texts' lines read once for every set of classes.
        let code = texts_code(&texts);
        let read_texts = TextsRead::of(&code);
        let mut reads: HashMap<(usize, usize), FileReads> = HashMap::new();
        for (tail, reference) in references {
            let Some((method, classes)) = gained.get_key_value(&tail) else {
                continue;
            };
            let key = keys[method.as_str()];
            let read = reads.entry(key).or_insert_with(|| {
                // The file's headers for each set of classes reading it.
                count_kept(
                    header_paths
                        .iter()
                        .map(|path| path.len() + ENTRY)
                        .sum::<usize>(),
                );
                FileReads {
                    receivers: receivers_reading_in(&read_texts, classes),
                    usings: Arc::clone(&usings),
                    headers: header_paths.clone(),
                    loose: Arc::clone(&loose),
                    paths: std::cell::RefCell::default(),
                    sited: std::cell::RefCell::default(),
                    ranges: std::cell::RefCell::default(),
                    sites: std::cell::RefCell::default(),
                    shared: std::cell::RefCell::default(),
                    names: std::cell::RefCell::default(),
                }
            });
            if site_may_change(
                classes,
                lookups,
                read,
                &nodes,
                &file,
                &reference.reference_name,
                reference.reference_kind,
                nodes[0].by_id.get(&reference.from_node_id),
                reference.line,
            ) {
                out.entry(file.clone()).or_default().insert(ReferenceSite {
                    from_node_id: reference.from_node_id,
                    line: reference.line,
                    col: reference.col,
                });
            }
        }
    }
    Ok(out)
}

/// How many lines of code a chained call's receiver is read over from the
/// call's column (`cpp_chains::CHAIN_LINES`, `cpp_members::CHAIN_LINES`).
const CHAIN_LINES: usize = 4;

/// The code a C++ reference to `method` starting at byte `col` of the
/// 0-based line `line` of `code` reads as its receiver, as the resolver's
/// chain readers read it (`cpp_chains::cpp_call_chain_receiver`,
/// `cpp_members::cpp_member_chain_receiver`): from there over at most
/// [`CHAIN_LINES`] lines, up to the first `;` or a bracket the chain does not
/// open, the text outside the brackets it opens (an argument list's or a
/// subscript's contents are no receiver's: the readers count a call's
/// arguments, never read their types), up to the last name `method` there.
/// Literals and comments are blanked already. Each byte once.
fn chain_window(code: &[String], line: usize, col: usize, method: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    'lines: for (at, text) in code.iter().enumerate().skip(line).take(CHAIN_LINES) {
        let from = if at == line {
            let mut from = col.min(text.len());
            while !text.is_char_boundary(from) {
                from -= 1;
            }
            from
        } else {
            0
        };
        let part = &text[from..];
        step!(part.len());
        // The run of bytes outside brackets since the last one entered.
        let mut kept = 0usize;
        for (offset, byte) in part.bytes().enumerate() {
            match byte {
                b';' => {
                    if depth == 0 {
                        out.push_str(&part[kept..offset]);
                    }
                    break 'lines;
                }
                b'(' | b'[' | b'{' if depth > 0 || byte != b'{' => {
                    if depth == 0 {
                        out.push_str(&part[kept..offset]);
                        // (An argument list stays marked: a seed it follows
                        // is called, [`read_as_object`].)
                        out.push(if byte == b'(' { '(' } else { ' ' });
                    }
                    depth += 1;
                }
                b')' | b']' | b'}' if depth > 0 => {
                    depth -= 1;
                    if depth == 0 {
                        kept = offset + 1;
                    }
                }
                b'{' | b'}' | b')' | b']' => {
                    out.push_str(&part[kept..offset]);
                    break 'lines;
                }
                _ => {}
            }
        }
        if depth == 0 {
            out.push_str(&part[kept..]);
        }
        out.push(' ');
    }
    // Up to the method's name, the last time it is written there.
    if let Some(end) = identifiers(&out)
        .filter(|word| *word == method)
        .last()
        .map(|word| word.as_ptr() as usize - out.as_ptr() as usize + word.len())
    {
        out.truncate(end);
    }
    out
}

/// The locals of the first text `read` reads whose type receiver inference
/// may read through one of `seeds`, each with the first 1-based line it is
/// declared on: an `auto` statement's variables, when a line of the
/// statement writes a seed (`cpp_chains::cpp_auto_local_type` reads the
/// initializer), a range-`for`'s over `auto` elements, when its range
/// writes one (`cpp_receivers::cpp_auto_loop_element`), and so on through
/// the locals so given (`auto jt = it;`). A declaration that writes its type
/// is typed by it, whatever its initializer reads. Each statement and loop
/// once.
fn seeded_locals<'c>(read: &TextsRead<'c>, seeds: &HashSet<String>) -> HashMap<&'c str, i64> {
    let mut out: HashMap<&'c str, i64> = HashMap::new();
    let mut statements_read: HashSet<usize> = HashSet::new();
    let mut flows_read: HashSet<usize> = HashSet::new();
    let mut frontier: Vec<&str> = seeds.iter().map(String::as_str).collect();
    fn give<'c: 'f, 'f>(
        name: &'c str,
        line: i64,
        frontier: &mut Vec<&'f str>,
        out: &mut HashMap<&'c str, i64>,
    ) {
        step!(1);
        match out.get_mut(name) {
            Some(first) if *first <= line => {}
            Some(first) => *first = line,
            None => {
                out.insert(name, line);
                frontier.push(name);
            }
        }
    }
    while let Some(word) = frontier.pop() {
        step!(1);
        for &(text, at) in read.statement_words.get(word).into_iter().flatten() {
            if text != 0 || !statements_read.insert(at) {
                continue;
            }
            let statement = &read.statements[0][at];
            let line = i64::try_from(statement.first + 1).unwrap_or(i64::MAX);
            for &variable in &statement.variables {
                give(variable, line, &mut frontier, &mut out);
            }
        }
        for &at in read.by_word.get(word).into_iter().flatten() {
            let flow = &read.flows[at];
            if flow.text != 0 || !flow.ranged || !flows_read.insert(at) {
                continue;
            }
            let line = i64::try_from(flow.index + 1).unwrap_or(i64::MAX);
            for &variable in &flow.given {
                give(variable, line, &mut frontier, &mut out);
            }
        }
    }
    out
}

/// The member-site lane: of the unchanged C/C++ files whose text writes a
/// member-row seed (`texts`), the references whose resolution may read one
/// (a member's declaration, a function's written return type, a method a
/// class declares, the bases a member lookup walks), at their sites. C++
/// resolution reads those through two things only: the chain a call is
/// written on, from its column (an implicit `this` member, a member chain, a
/// call chained on a call, read at most [`CHAIN_LINES`] lines on,
/// [`chain_window`]), and the initializer of an `auto` local or the range of
/// an `auto` loop of the calling file ([`seeded_locals`]; a same-stem header's
/// declarations are read only when they write their type). So a reference is
/// re-resolved when its chain writes a seed, or a local the file gives a
/// reading from a line at or above its own; a seed only a data member's
/// entries gave (`data_only`) counts where the chain reads it as an object
/// ([`read_as_object`]), the only way resolution reads a data member
/// ([`crate::cpp_member_rows::SeedReadings`]). The references are read from
/// the store, on the lines writing a seed or such a local and the three
/// above each, not the whole file's. A file whose references are not read
/// from the store (`stored_refs`) goes `whole`. `counted` adds the files
/// whose references it read and how many.
#[allow(clippy::too_many_arguments)]
fn member_row_sites(
    store: &Store,
    texts: &BTreeMap<String, String>,
    seeds: &HashSet<String>,
    data_only: &HashSet<String>,
    stored_refs: &dyn Fn(&str) -> bool,
    whole: &mut BTreeSet<String>,
    counted: &mut (usize, usize),
) -> Result<BTreeMap<String, BTreeSet<ReferenceSite>>> {
    let mut out: BTreeMap<String, BTreeSet<ReferenceSite>> = BTreeMap::new();
    let mut files: Vec<(&String, &String)> = Vec::new();
    for (file, own) in texts {
        if whole.contains(file) {
            continue;
        }
        if !stored_refs(file) {
            whole.insert(file.clone());
            continue;
        }
        files.push((file, own));
    }
    // A batch of files read on the pool at a time ([`MemberSiteText`]), each
    // one's work charged here before its references are read, as when it
    // was read here.
    for batch in files.chunks(TEXTS_READ_AT_ONCE) {
        let read: Vec<(MemberSiteText, PoolWork)> = batch
            .par_iter()
            .map(|(_, own)| PoolWork::of(|| MemberSiteText::of(own, seeds)))
            .collect();
        for (&(file, _), (text, work)) in batch.iter().zip(read) {
            work.charge();
            member_sites_of_file(store, file, &text, seeds, data_only, &mut out, counted)?;
        }
    }
    Ok(out)
}

/// What a lane's task on the pool counted ([`budget::apart`]): its work, and
/// in a test build the steps and kept bytes the lanes' tests count, charged
/// on the lanes' own thread.
struct PoolWork {
    work: u64,
    #[cfg(test)]
    steps: usize,
    #[cfg(test)]
    kept: usize,
}

impl PoolWork {
    /// Runs `f`, its counts apart from the thread's own.
    fn of<T>(f: impl FnOnce() -> T) -> (T, Self) {
        #[cfg(test)]
        let before = (
            STEPS.with(|steps| steps.replace(0)),
            KEPT.with(|kept| kept.replace(0)),
        );
        let (out, work) = budget::apart(f);
        #[cfg(test)]
        let (steps, kept) = (
            STEPS.with(|steps| steps.replace(before.0)),
            KEPT.with(|kept| kept.replace(before.1)),
        );
        (
            out,
            Self {
                work,
                #[cfg(test)]
                steps,
                #[cfg(test)]
                kept,
            },
        )
    }

    /// Counts it on this thread.
    fn charge(self) {
        #[cfg(test)]
        {
            STEPS.with(|counted| counted.set(counted.get().saturating_add(self.steps)));
            KEPT.with(|counted| counted.set(counted.get().saturating_add(self.kept)));
        }
        budget::charge(usize::try_from(self.work).unwrap_or(usize::MAX));
    }
}

/// What the member-site lane reads of one file's own text, whatever its
/// stored references: its lines as receiver inference reads them, the
/// locals a seed types ([`seeded_locals`]), each with the first line it is
/// given on, and the line ranges its references are read on.
struct MemberSiteText {
    code: Vec<String>,
    locals: HashMap<String, i64>,
    ranges: Vec<(i64, i64)>,
}

impl MemberSiteText {
    fn of(own: &str, seeds: &HashSet<String>) -> Self {
        let mut code = texts_code(&[own]);
        let (locals, ranges) = {
            let read_texts = TextsRead::statements_of(&code);
            let locals = seeded_locals(&read_texts, seeds);
            // The lines writing a seed or such a local, and the three above
            // each: a chain read from there may reach it.
            let mut names: HashSet<&str> = seeds.iter().map(String::as_str).collect();
            names.extend(locals.keys().copied());
            let ranges: Vec<(i64, i64)> = lines_writing(&code[0], &names)
                .into_iter()
                .map(|index| {
                    step!(1);
                    let line = i64::try_from(index + 1).unwrap_or(i64::MAX);
                    ((line - (CHAIN_LINES as i64 - 1)).max(1), line)
                })
                .collect();
            let locals: HashMap<String, i64> = locals
                .into_iter()
                .map(|(name, line)| (name.to_string(), line))
                .collect();
            (locals, ranges)
        };
        Self {
            code: code.pop().unwrap_or_default(),
            locals,
            ranges,
        }
    }
}

/// The indexes of the lines of `lines` that write one of `names` as the
/// resolver reads a name ([`identifiers`]), in order. A line holding none of
/// a few names as bytes is told apart before its names are read.
fn lines_writing(lines: &[String], names: &HashSet<&str>) -> Vec<usize> {
    let few = names.len() <= SCOPES_COMPARED;
    let mut out = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        step!(1);
        if few && !names.iter().any(|name| line.contains(name)) {
            continue;
        }
        if identifiers(line).any(|word| names.contains(word)) {
            out.push(index);
        }
    }
    out
}

/// Whether the chain `window` ([`chain_window`]) reads its name `word` as
/// an object, as a data member is read: not as the method the reference
/// calls, where the window ends, nor as a call, an argument list right
/// after it.
fn read_as_object(window: &str, word: &str, method: &str) -> bool {
    let after = word.as_ptr() as usize - window.as_ptr() as usize + word.len();
    let rest = &window[after..];
    !((word == method && rest.trim().is_empty()) || rest.trim_start().starts_with('('))
}

/// [`member_row_sites`] of one file, `text` what it read of its own text.
fn member_sites_of_file(
    store: &Store,
    file: &str,
    text: &MemberSiteText,
    seeds: &HashSet<String>,
    data_only: &HashSet<String>,
    out: &mut BTreeMap<String, BTreeSet<ReferenceSite>>,
    counted: &mut (usize, usize),
) -> Result<()> {
    let MemberSiteText {
        code,
        locals,
        ranges,
    } = text;
    if ranges.is_empty() {
        return Ok(());
    }
    let references = store.stored_ref_names_of_file_in_lines(file, ranges)?;
    budget::read(references.len());
    counted.0 += 1;
    counted.1 += references.len();
    for reference in references {
        if reference.reference_kind == EdgeKind::Imports {
            continue;
        }
        let (Ok(line), Ok(col)) = (
            usize::try_from(reference.site.line - 1),
            usize::try_from(reference.site.col),
        ) else {
            continue;
        };
        let method = reference
            .reference_name
            .rsplit(['.', ':', '>'])
            .next()
            .unwrap_or(&reference.reference_name);
        let window = chain_window(code, line, col, method);
        let reads = identifiers(&window).any(|word| {
            (seeds.contains(word)
                && (!data_only.contains(word) || read_as_object(&window, word, method)))
                || locals
                    .get(word)
                    .is_some_and(|&from| from <= reference.site.line)
        });
        if reads {
            count_kept(reference.site.from_node_id.len() + ENTRY);
            out.entry(file.to_string())
                .or_default()
                .insert(reference.site);
        }
    }
    Ok(())
}

/// The path receiver inference's declarator pattern reads a type written
/// with around the name at `line[start..end]`: its qualifiers written with
/// no white space around their `::`s, past no leading `::`
/// (`[A-Za-z_][\w:]*`). [`written_path`] reads past white space too, as a
/// range-`for`'s type and the extracted references are read.
fn contiguous_path(line: &str, start: usize, end: usize) -> String {
    contiguous_path_by(line, start, end, Reading::Words)
}

/// [`contiguous_path`] with each qualifier's name read as `reading` reads
/// it: by ASCII bytes, as the range-`for` type's `[A-Za-z_][0-9A-Za-z_:]*`
/// reads a qualifier (`e::Iterator` of `Größe::Iterator`).
fn contiguous_path_by(line: &str, start: usize, end: usize, reading: Reading) -> String {
    let bytes = line.as_bytes();
    let mut begin = start;
    while begin >= 3
        && &bytes[begin - 2..begin] == b"::"
        && let Some(start) = name_before(line, begin - 2, reading)
    {
        begin = start;
    }
    line[begin..end].to_string()
}

/// The paths a type is written with around the name at `line[start..end]`,
/// its qualifiers included, through the name (`leveldb::Slice` of
/// `const leveldb::Slice&`, `Outer::Inner` of `Outer::Inner::Deep` for
/// `Inner`, `::Slice` for a global one). A `::` white space parts from the
/// name before it may follow a keyword (`static ::ns::Slice`, read
/// `::ns::Slice`) or a qualifier (`ns ::Slice`, read `ns::Slice`), as
/// receiver inference's list declarator reads them: both are given, the
/// global one first. `None` when a qualifier is a template's
/// (`Box<T>::Slice`), whose lookup no file writes alone, and when reading
/// the qualifiers back and copying the paths would take more than `budget`
/// bytes ([`COPY_BUDGET`]); with the bytes it took. A path is spelled from
/// the names and `::`s read back (the line's text there with no white
/// space), so the line is read back once, past the white space right
/// before the name and then each qualifier's bytes; but each path copies
/// those before it, so `k` qualifiers that white space parts from their
/// `::`s copy some `k * k` bytes, and a writing that a seed's writing
/// qualifies reads that one's qualifiers again.
fn written_path(
    line: &str,
    start: usize,
    end: usize,
    budget: usize,
) -> (Option<Vec<String>>, usize) {
    written_path_by(line, start, end, budget, Reading::Words)
}

/// [`written_path`] with each qualifier's name read as `reading` reads it.
fn written_path_by(
    line: &str,
    start: usize,
    end: usize,
    budget: usize,
    reading: Reading,
) -> (Option<Vec<String>>, usize) {
    let bytes = line.as_bytes();
    // The names and `::`s read back, the name first, and their bytes.
    let mut tokens: Vec<&str> = vec![&line[start..end]];
    let mut spelled = end - start;
    let spell = |tokens: &[&str]| tokens.iter().rev().copied().collect::<String>();
    let mut paths = Vec::new();
    let mut begin = start;
    let mut took = 0usize;
    loop {
        let at = back_space(line, begin);
        if begin != start {
            took += begin - at;
        }
        if at < 2 || &bytes[at - 2..at] != b"::" {
            break;
        }
        let mut before = back_space(line, at - 2);
        took += at - before;
        if let Some(start) = name_before(line, before, reading) {
            tokens.push("::");
            spelled += 2;
            if before != at - 2 {
                took += spelled;
                if took > budget {
                    return (None, took);
                }
                paths.push(spell(&tokens));
            }
            let name_end = before;
            before = start;
            took += name_end - before;
            if took > budget {
                return (None, took);
            }
            tokens.push(&line[before..name_end]);
            spelled += name_end - before;
            begin = before;
            continue;
        }
        if before > 0 && bytes[before - 1] == b'>' {
            return (None, took);
        }
        tokens.push("::");
        spelled += 2;
        break;
    }
    took += spelled;
    if took > budget {
        return (None, took);
    }
    paths.push(spell(&tokens));
    (Some(paths), took)
}

/// How `line` (code, `words` its identifiers, in order) writes `seeds`:
/// the paths it writes each with ([`written_path`], [`contiguous_path`]),
/// or `any` for an alias the text declares (`local`), a seed whose every
/// mention counts, or a template's member. Whether a writing is a
/// sequence's element is read for all of them in one reading of the line
/// ([`SequenceArguments`]), until one is none. A writing read back to its
/// qualifiers' start copies them into its paths: once the line's writings
/// have read and copied [`COPY_BUDGET`] bytes for each of its bytes, the
/// one past it and the rest are read as any.
fn seeds_written(line: &str, words: &[&str], seeds: &Seeds, local: &HashSet<&str>) -> Readings {
    let mut written = Readings::default();
    let mut sequences = SequenceArguments::new(line);
    let mut budget = COPY_BUDGET * line.len();
    // On a line holding a byte outside ASCII the readings of a qualifier
    // may differ: each is a path ([`Reading`]).
    let ascii = line.is_ascii();
    for word in words {
        if local.contains(word) || seeds.open.contains(word) {
            written.any = true;
        } else if seeds.targets.contains_key(*word) {
            let start = word.as_ptr() as usize - line.as_ptr() as usize;
            let (paths, took) = written_path(line, start, start + word.len(), budget);
            step!(took);
            budget = budget.saturating_sub(took);
            match paths {
                Some(paths) => {
                    if !written.non_element {
                        written.non_element = !sequences.holds(start);
                    }
                    let contiguous = contiguous_path(line, start, start + word.len());
                    step!(contiguous.len());
                    budget = budget.saturating_sub(contiguous.len());
                    // The declarator pattern's `[A-Za-z_][\w:]*` reads a path
                    // starting outside ASCII from its first ASCII name
                    // character on, or not at all: any.
                    written.any |= !contiguous.as_bytes()[0].is_ascii();
                    written.written.insert(contiguous);
                    written.written.extend(paths);
                    if !ascii {
                        let (paths, took) = written_path_by(
                            line,
                            start,
                            start + word.len(),
                            budget,
                            Reading::Ascii,
                        );
                        step!(took);
                        budget = budget.saturating_sub(took);
                        match paths {
                            Some(paths) => written.written.extend(paths),
                            None => written.any = true,
                        }
                        let contiguous =
                            contiguous_path_by(line, start, start + word.len(), Reading::Ascii);
                        step!(contiguous.len());
                        budget = budget.saturating_sub(contiguous.len());
                        written.written.insert(contiguous);
                    }
                }
                None => written.any = true,
            }
        }
    }
    written
}

/// A line [`receivers_reading`] hands a type on from.
struct Flow<'t> {
    /// The identifiers it gives a type to.
    given: Vec<&'t str>,
    /// The identifiers it reads one from.
    reads: Vec<&'t str>,
    /// A range-`for`'s header rather than an `auto` line.
    ranged: bool,
    /// The byte of its line a range-`for`'s `:` is at, when it is on the
    /// line the loop declares its variable on: the name its range is
    /// ([`range_name`]) is read from there once the loop hands a type on.
    colon: Option<usize>,
    /// Its text and line index.
    text: usize,
    index: usize,
}

/// The names in `texts` a reference may read a type named in `seeds`
/// through, with how their declarations write it ([`Readings`]), an
/// over-approximation read from each line as receiver inference reads it
/// ([`resolver_code_lines`]): every
/// identifier from the first seed on a line that writes one but the
/// variables right after an `auto` ([`auto_variables`]), which take their
/// initializers' types, of the line after it when it ends no
/// statement (a type written alone above its name, upstream #2555) and,
/// when a template argument list is open after it (one it opens or one
/// opened on a line above, since the last `;`, `{` or `}`), of the
/// [`DECLARATION_LINES`] lines a declaration begun there may run on to,
/// each name of such a line also with what the text receiver inference
/// joins for its declaration writes (the resolver's
/// `cpp_declaration_text_begun_above`, read for the line's names at once by
/// `CppDeclarationsBegunAbove`, a qualifier ending a line above); an
/// alias the text declares of a seed (`typedef`, `using =`) is a seed from
/// there on; then every variable of a range-`for` over `auto` elements whose
/// range (read on to [`RANGE_LINES`] lines while its parentheses stay open)
/// names one of those, and every identifier of an `auto` line that does,
/// until none is added: the loop's variable has its range's element type
/// (upstream #2492), the local its initializer's; a loop that writes its
/// variable's type is read as any declaration. The variables of an `auto`
/// statement ([`AutoStatement`], a `for` or an `if` statement's own
/// included) are given the seeds its lines write (past its `auto` on its
/// first line) as a declaration's, looked up from the `auto`'s line
/// ([`Readings::declared_at`], upstream #2532), and any when its lines
/// read another variable given a reading ([`give_through_auto_locals`]).
/// Each reading keeps the line
/// that gives it ([`Given`]), for [`may_read`]. The joining is linear in the
/// texts: a line holding a `>` is read once more with the
/// [`DECLARATION_LINES`] lines above it, and once for each text its names
/// join (at most that many), however many names the line gives, where a
/// name is first written and whether only white space, `*` and `&` come
/// before it found by a lookup, wherever the name is. The rest of a line's
/// reading is linear in the line too, as the step model counts it
/// ([`step!`], [`held!`]): the names a line gives a reading share one copy
/// of it ([`Given`]); its writings are told sequences' elements or not in
/// one pass over the line ([`SequenceArguments`]); its `auto`s' variables
/// are read once, each `[` to its `]` once, and told from its other names by
/// a set ([`auto_variables`]); and what its writings read back and copy
/// into their paths ([`written_path`]), and what a run of lines carries
/// down into each line's reading, stays within [`COPY_BUDGET`] bytes for
/// each of their bytes, past which the rest reads as any. A range-`for`'s
/// range is read only for a loop whose flow fires, once, its parentheses
/// paired in one pass ([`range_name`]). Work that counts no step is outside
/// that account.
fn receivers_reading(texts: &[&str], seeds: &Seeds) -> HashMap<String, Vec<Given>> {
    let code = texts_code(texts);
    receivers_reading_in(&TextsRead::of(&code), seeds)
}

/// Each text's lines as receiver inference reads them
/// ([`resolver_code_lines`]), which [`TextsRead`] reads.
fn texts_code(texts: &[&str]) -> Vec<Vec<String>> {
    texts.iter().map(|text| resolver_code_lines(text)).collect()
}

/// What [`receivers_reading`] reads of a file's texts whatever the seeds,
/// read once however many sets of seeds the texts are read for
/// ([`gained_method_sites`]): the lines each word is written on, the
/// template argument lists open after each line, and what each range-`for`
/// and `auto` line hands a type on from and to ([`Flow`]). A line past every
/// reach that writes no seed and no alias of one gives and carries nothing,
/// so a set of seeds reads only the lines that write them, their aliases'
/// and the lines a declaration they begin runs on to.
struct TextsRead<'c> {
    code: &'c [Vec<String>],
    /// For each text, the lines each word is written on, in order.
    lines_of: Vec<HashMap<&'c str, Vec<usize>>>,
    /// For each text, the template argument lists open after each line
    /// ([`open_template_arguments`]).
    opens: Vec<Vec<usize>>,
    flows: Vec<Flow<'c>>,
    /// The flows reading each word.
    by_word: HashMap<&'c str, Vec<usize>>,
    /// For each text, its `auto` declarations' statements, by their first
    /// lines ([`AutoStatement`]).
    statements: Vec<Vec<AutoStatement<'c>>>,
    /// The statements (text, index) whose lines write each word,
    /// [`NOT_RECEIVERS`] aside.
    statement_words: HashMap<&'c str, Vec<(usize, usize)>>,
    /// For each text, the variables each line its statements begin on
    /// declares right after an `auto` ([`auto_variables`]), by the line's
    /// index: read once for every set of seeds.
    autos: Vec<HashMap<usize, Option<Vec<&'c str>>>>,
}

/// The statement an `auto` line declares its variables in, as receiver
/// inference reads an `auto` local's initializer
/// (`cpp_auto_initializer_statement`): from the line on to the `;` that ends
/// it outside brackets ([`auto_statement_last`]).
struct AutoStatement<'c> {
    /// Its first line (the `auto`'s) and its last, indexes into the text's,
    /// and the byte its first line's first `auto` starts at: what comes
    /// before it is no initializer of its.
    first: usize,
    last: usize,
    from: usize,
    /// The variables right after its `auto`s ([`auto_variables`]), or every
    /// name of its first line when those can't be told.
    variables: Vec<&'c str>,
}

/// The lines past an `auto` line receiver inference may read an `auto`
/// local's initializer on (`cpp_auto_initializer_statement`: at most four).
const STATEMENT_LINES: usize = 4;

/// The last line (an index into `lines`) of the statement the `auto` line
/// `lines[index]` declares its variables in: brackets counted from each
/// `auto` as receiver inference counts them from the local's `=`, the
/// statement ending at the first `;` outside the brackets open there once
/// every `auto` of the line is past such a `;`, else [`STATEMENT_LINES`]
/// lines on (a line spliced by a `\` is read on too). Each byte of the lines
/// read is read once.
fn auto_statement_last(lines: &[String], index: usize) -> usize {
    let line = &lines[index];
    let mut autos = identifiers(line)
        .filter(|word| *word == "auto")
        .map(|word| word.as_ptr() as usize - line.as_ptr() as usize)
        .peekable();
    let end = lines.len().min(index + 1 + STATEMENT_LINES);
    let mut depth = 0i64;
    // The least depth an `auto` still open was written at.
    let mut open: Option<i64> = None;
    for (at, text) in lines[index..end].iter().enumerate() {
        step!(text.len());
        for (byte_at, byte) in text.bytes().enumerate() {
            if at == 0 {
                while autos.next_if(|&start| start <= byte_at).is_some() {
                    open = Some(open.map_or(depth, |least| least.min(depth)));
                }
            }
            match byte {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth -= 1,
                b';' if open.is_some_and(|least| depth <= least) => open = None,
                _ => {}
            }
        }
        if at == 0 && autos.next().is_some() {
            open = Some(open.map_or(depth, |least| least.min(depth)));
        }
        if open.is_none() {
            return index + at;
        }
    }
    end - 1
}

impl<'c> TextsRead<'c> {
    fn of(code: &'c [Vec<String>]) -> Self {
        Self::read(code, true)
    }

    /// The `auto` statements and range-`for` loops of the texts alone, as
    /// [`Self::of`] reads them: no word's lines and no template argument
    /// list, and a line that writes neither `auto` nor `for` as bytes is not
    /// read (a word the resolver reads is a run of the line's bytes). What
    /// the member-site lane reads ([`seeded_locals`]).
    fn statements_of(code: &'c [Vec<String>]) -> Self {
        Self::read(code, false)
    }

    /// [`Self::of`], or [`Self::statements_of`] unless `every_line`.
    fn read(code: &'c [Vec<String>], every_line: bool) -> Self {
        let mut lines_of = Vec::with_capacity(code.len());
        let mut opens = Vec::with_capacity(code.len());
        let mut flows: Vec<Flow<'c>> = Vec::new();
        let mut statements = Vec::with_capacity(code.len());
        let mut statement_words: HashMap<&'c str, Vec<(usize, usize)>> = HashMap::new();
        let mut autos = Vec::with_capacity(code.len());
        for (text, lines) in code.iter().enumerate() {
            let mut of: HashMap<&'c str, Vec<usize>> = HashMap::new();
            let mut own: Vec<AutoStatement<'c>> = Vec::new();
            let mut variables_of: HashMap<usize, Option<Vec<&'c str>>> = HashMap::new();
            let mut after = Vec::with_capacity(lines.len());
            let mut open = 0usize;
            for (index, line) in lines.iter().enumerate() {
                if !every_line && !(line.contains("auto") || line.contains("for")) {
                    continue;
                }
                step!(1);
                if every_line {
                    open = open_template_arguments(line, open);
                    after.push(open);
                }
                let all: Vec<&'c str> = identifiers(line).collect();
                if every_line {
                    for word in &all {
                        let at = of.entry(*word).or_default();
                        if at.last() != Some(&index) {
                            at.push(index);
                        }
                    }
                }
                let is_for = all.contains(&"for");
                let is_auto = all.contains(&"auto");
                if !(is_for || is_auto) {
                    continue;
                }
                let words: Vec<&'c str> = all
                    .iter()
                    .copied()
                    .filter(|word| !NOT_RECEIVERS.contains(word))
                    .collect();
                let mut range_for = false;
                if is_for {
                    // The range runs on past the line only while the header's
                    // parentheses stay open.
                    let parens_open = line.bytes().filter(|&byte| byte == b'(').count()
                        > line.bytes().filter(|&byte| byte == b')').count();
                    let lines_read = if parens_open { RANGE_LINES } else { 1 };
                    let header = &lines[index..lines.len().min(index + lines_read)];
                    // Only a range-`for` (a `:` that is no half of `::`, after
                    // `for`) over `auto` elements types its variables, the names
                    // before the colon, from its range; one that writes their
                    // type is read as any declaration is.
                    let single_colon = |line: &str| {
                        let bytes = line.as_bytes();
                        (0..bytes.len()).find(|&at| {
                            bytes[at] == b':'
                                && (at == 0 || bytes[at - 1] != b':')
                                && bytes.get(at + 1) != Some(&b':')
                        })
                    };
                    let from = line.find("for").unwrap_or(0);
                    let mut variables: Vec<&str> = Vec::new();
                    let mut ranged = false;
                    let mut range_colon = None;
                    for (offset, header_line) in header.iter().enumerate() {
                        let start = if offset == 0 { from } else { 0 };
                        let part = header_line.get(start..).unwrap_or("");
                        match single_colon(part) {
                            Some(colon) => {
                                variables.extend(identifiers(&part[..colon]));
                                ranged = true;
                                // Receiver inference reads a loop whose `:` is on
                                // the line it declares its variable on.
                                if offset == 0 {
                                    range_colon = Some(start + colon);
                                }
                                break;
                            }
                            None => variables.extend(identifiers(part)),
                        }
                    }
                    range_for = ranged;
                    if ranged && variables.contains(&"auto") {
                        let range_words = header
                            .iter()
                            .flat_map(|line| identifiers(line))
                            .filter(|word| !NOT_RECEIVERS.contains(word))
                            .collect();
                        let given = variables
                            .into_iter()
                            .filter(|word| !NOT_RECEIVERS.contains(word))
                            .collect();
                        flows.push(Flow {
                            given,
                            reads: range_words,
                            ranged: true,
                            colon: range_colon,
                            text,
                            index,
                        });
                    }
                }
                // An `auto` local's initializer, a `for` or an `if`
                // statement's own included; a range-`for`'s variable has its
                // range's element type ([`Flow`]).
                if is_auto && !range_for {
                    let last = auto_statement_last(lines, index);
                    let read = auto_variables(line);
                    let variables = read.clone().unwrap_or_else(|| words.clone());
                    variables_of.insert(index, read);
                    let from = all
                        .iter()
                        .find(|word| **word == "auto")
                        .map_or(0, |word| word.as_ptr() as usize - line.as_ptr() as usize);
                    // Its names: its first line's from the `auto` on.
                    let start = line.as_ptr() as usize + from;
                    let mut statement_names: Vec<&'c str> = words
                        .iter()
                        .copied()
                        .filter(|word| word.as_ptr() as usize >= start)
                        .collect();
                    for next in &lines[index + 1..=last] {
                        statement_names
                            .extend(identifiers(next).filter(|word| !NOT_RECEIVERS.contains(word)));
                    }
                    step!(statement_names.len());
                    for word in &statement_names {
                        let at = statement_words.entry(*word).or_default();
                        if at.last() != Some(&(text, own.len())) {
                            at.push((text, own.len()));
                        }
                    }
                    own.push(AutoStatement {
                        first: index,
                        last,
                        from,
                        variables,
                    });
                }
                if is_auto && !is_for {
                    flows.push(Flow {
                        given: words.clone(),
                        reads: words,
                        ranged: false,
                        colon: None,
                        text,
                        index,
                    });
                }
            }
            lines_of.push(of);
            opens.push(after);
            statements.push(own);
            autos.push(variables_of);
        }
        let mut by_word: HashMap<&'c str, Vec<usize>> = HashMap::new();
        for (at, flow) in flows.iter().enumerate() {
            for word in &flow.reads {
                by_word.entry(*word).or_default().push(at);
            }
        }
        Self {
            code,
            lines_of,
            opens,
            flows,
            by_word,
            statements,
            statement_words,
            autos,
        }
    }

    /// The statements of text `text` whose lines hold line `index`: those
    /// begun on it or on one of the [`STATEMENT_LINES`] lines above it and
    /// run on to it (at most that many and one), found by their first lines.
    fn statements_holding(
        &self,
        text: usize,
        index: usize,
    ) -> impl Iterator<Item = &AutoStatement<'c>> {
        let own = &self.statements[text];
        let from = own.partition_point(|statement| statement.first + STATEMENT_LINES < index);
        step!(1);
        own[from..]
            .iter()
            .take_while(move |statement| statement.first <= index)
            .filter(move |statement| statement.last >= index)
    }
}

/// [`receivers_reading`] of the texts `read` reads.
fn receivers_reading_in(read: &TextsRead<'_>, seeds: &Seeds) -> HashMap<String, Vec<Given>> {
    let mut receivers: HashMap<String, Vec<Given>> = HashMap::new();
    let give = |receivers: &mut HashMap<String, Vec<Given>>,
                words: &[&str],
                text: usize,
                index: usize,
                readings: &Arc<Readings>| {
        for word in words {
            count_kept(word.len() + ENTRY);
            receivers
                .entry((*word).to_string())
                .or_default()
                .push(Given {
                    text,
                    line: i64::try_from(index + 1).unwrap_or(i64::MAX),
                    readings: Arc::clone(readings),
                });
        }
    };
    let code = read.code;
    let flows = &read.flows;
    // The names an `auto` gives a type to: receiver inference types them
    // from their initializers (by the seeds those write, given below), and
    // a range-`for` over one reads its element type from there (upstream
    // #2492): any.
    let mut carriers: HashSet<String> = HashSet::new();
    for (text, lines) in code.iter().enumerate() {
        let mut reach = 0usize;
        let mut carried = Readings::default();
        // What the run of lines `carried` comes down may still copy of it
        // into its lines' readings ([`COPY_BUDGET`]), the bytes of the
        // paths carried, and whether the run spent it: from there on it
        // carries any.
        let mut budget = 0usize;
        let mut carried_bytes = 0usize;
        let mut spent = false;
        // The aliases the text declares of a seed (`typedef Iterator It;`,
        // `using It = Iterator;`), which receiver inference follows from the
        // calling function's own lines and no node holds: seeds from there
        // on.
        let mut local: HashSet<&str> = HashSet::new();
        let lines_of = &read.lines_of[text];
        // The lines past every reach that write a seed or an alias of one;
        // the others give and carry nothing (a `for` or `auto` line hands a
        // type on by its flow, [`TextsRead::flows`]).
        // The seeds' names looked up in the text's words, or its words told
        // by the seeds, whichever are fewer.
        let seeds_told = seeds.targets.len()
            + seeds
                .open
                .parts
                .iter()
                .map(|part| part.len())
                .sum::<usize>();
        let mut pending: BTreeSet<usize> = if seeds_told <= lines_of.len() {
            seeds
                .targets
                .keys()
                .chain(seeds.open.iter())
                .filter_map(|word| {
                    step!(1);
                    lines_of.get(word.as_str())
                })
                .flatten()
                .copied()
                .collect()
        } else {
            lines_of
                .iter()
                .filter(|(word, _)| {
                    step!(1);
                    seeds.contains(word)
                })
                .flat_map(|(_, lines)| lines.iter().copied())
                .collect()
        };
        let mut next = 0usize;
        loop {
            let index = if next < reach.min(lines.len()) {
                next
            } else if let Some(&at) = pending.range(next..).next() {
                at
            } else {
                break;
            };
            next = index + 1;
            let line = &lines[index];
            step!(1);
            let open = read.opens[text][index];
            if index >= reach
                && !identifiers(line).any(|word| local.contains(word) || seeds.contains(word))
            {
                continue;
            }
            let all: Vec<&str> = identifiers(line).collect();
            let is_auto = all.contains(&"auto");
            let words: Vec<&str> = all
                .iter()
                .copied()
                .filter(|word| !NOT_RECEIVERS.contains(word))
                .collect();
            // How the line writes its seeds.
            let written = seeds_written(line, &all, seeds, &local);
            // A line a declaration begun above runs on to names its
            // variables anywhere; on the line a type is written, they come
            // after it, unless an `auto` initializer names the type.
            let seeded = words
                .iter()
                .position(|word| seeds.contains(word) || local.contains(word));
            if let Some(seed) = seeded {
                let mut aliases: Vec<&str> = Vec::new();
                if let Some(alias) = words.iter().position(|word| *word == "using")
                    && line.contains('=')
                    && let Some(name) = words.get(alias + 1)
                {
                    aliases.push(*name);
                }
                if words.contains(&"typedef") {
                    aliases.extend(words[seed + 1..].iter().copied());
                }
                // An alias is a seed from here on: the lines below that
                // write it are read.
                for alias in aliases {
                    if local.insert(alias) {
                        pending.extend(
                            lines_of
                                .get(alias)
                                .into_iter()
                                .flatten()
                                .copied()
                                .filter(|&at| at > index),
                        );
                    }
                }
            }
            // The variables right after an `auto` take their types from their
            // initializers, read for their statements (below): carriers. The
            // line's other names are read as on a line without `auto` (a lambda's
            // parameter, a parameter of a function whose return type is
            // `auto` or trails, a declaration after another); all of them
            // carry, and read as any, when a name after an `auto` can't be
            // told (`decltype(auto)`).
            let mut autos: HashSet<&str> = HashSet::new();
            let mut unread_auto = false;
            if is_auto && (index < reach || seeded.is_some()) {
                // Read once for every set of seeds ([`TextsRead::autos`]).
                let variables = match read.autos[text].get(&index) {
                    Some(known) => {
                        step!(known.as_ref().map_or(1, Vec::len));
                        known.clone()
                    }
                    None => auto_variables(line),
                };
                match variables {
                    Some(variables) => autos = variables.into_iter().collect(),
                    None => {
                        unread_auto = true;
                        carriers.extend(words.iter().map(|word| (*word).to_string()));
                    }
                }
                carriers.extend(autos.iter().map(|word| (*word).to_string()));
            }
            let declared = |from: usize| -> Vec<&str> {
                words[from..]
                    .iter()
                    .copied()
                    .filter(|word| {
                        step!(1);
                        !autos.contains(word)
                    })
                    .collect()
            };
            if index < reach || seeded.is_some() {
                budget = budget.saturating_add(COPY_BUDGET * line.len());
            }
            let given = if index < reach {
                let given = declared(0);
                // A run that copied what it carries into its lines' readings
                // for as many bytes as its own reads the rest as any.
                if !spent && carried_bytes > budget {
                    spent = true;
                    carried = Readings {
                        any: true,
                        ..Readings::default()
                    };
                    carried_bytes = 0;
                }
                budget = budget.saturating_sub(carried_bytes);
                step!(carried_bytes);
                let mut readings = carried.clone();
                readings.add(&written);
                readings.any |= unread_auto;
                give(&mut receivers, &given, text, index, &shared(readings));
                given
            } else if let Some(seed) = seeded {
                let given = declared(seed);
                let mut readings = written.clone();
                readings.any |= unread_auto;
                give(&mut receivers, &given, text, index, &shared(readings));
                given
            } else {
                Vec::new()
            };
            // The variables of an `auto` statement this line is of have the
            // types its initializer writes (upstream #2532): its seeds are
            // read as a declaration's, looked up from the `auto`'s line. On
            // that line, those written past its first `auto`.
            if seeded.is_some() && (written.any || !written.written.is_empty()) {
                for statement in read.statements_holding(text, index) {
                    let mut readings = if statement.first == index && statement.from > 0 {
                        let part = &line[statement.from..];
                        // The line's names in order: those from the `auto`
                        // on.
                        let start = all.partition_point(|word| {
                            (word.as_ptr() as usize) < part.as_ptr() as usize
                        });
                        step!(1);
                        seeds_written(part, &all[start..], seeds, &local)
                    } else {
                        written.clone()
                    };
                    if !readings.any && readings.written.is_empty() {
                        continue;
                    }
                    step!(readings.written.iter().map(String::len).sum::<usize>());
                    readings.declared_at =
                        Some(i64::try_from(statement.first + 1).unwrap_or(i64::MAX));
                    give(
                        &mut receivers,
                        &statement.variables,
                        text,
                        statement.first,
                        &shared(readings),
                    );
                    carriers.extend(statement.variables.iter().map(|word| (*word).to_string()));
                }
            }
            // A name whose declaration's type a line above opens (a `>`
            // before it closing a `<` written there) is also given what the
            // text receiver inference joins for it writes, by the resolver's
            // own joining (`cpp_declaration_text_begun_above`, read for all
            // the line's names at once by `CppDeclarationsBegunAbove`): a
            // qualifier may end a line above, the type's name starting this
            // one (`std::unique_ptr<ns::inner::` above `Iterator> it;`). A
            // line with no `>` is joined only to a type line alone above a
            // name starting it, whose seeds the reach already carries here.
            // The line and the lines above it are read once, and each text
            // its names join, named by its first line, once.
            if line.contains('>') && !given.is_empty() {
                step!(
                    lines[index.saturating_sub(DECLARATION_LINES)..=index]
                        .iter()
                        .map(String::len)
                        .sum::<usize>()
                );
                let begun =
                    codegraph_resolve::name_matcher::CppDeclarationsBegunAbove::new(lines, index);
                let mut tried: HashSet<&str> = HashSet::new();
                let mut joined: HashMap<usize, Arc<Readings>> = HashMap::new();
                for &word in &given {
                    if !tried.insert(word) {
                        continue;
                    }
                    step!(1);
                    let Some(first) = begun.first_line(word) else {
                        continue;
                    };
                    let readings = joined.entry(first).or_insert_with(|| {
                        let joined = begun.text(first);
                        step!(joined.len());
                        let words: Vec<&str> = identifiers(&joined).collect();
                        let mut readings = seeds_written(&joined, &words, seeds, &local);
                        readings.any |= unread_auto;
                        shared(readings)
                    });
                    if readings.any || !readings.written.is_empty() {
                        give(&mut receivers, &[word], text, index, readings);
                    }
                }
            }
            if seeded.is_some() {
                if index >= reach {
                    carried = Readings::default();
                    budget = COPY_BUDGET * line.len();
                    carried_bytes = 0;
                    spent = false;
                }
                if spent {
                    carried.any |= written.any;
                    carried.non_element |= written.non_element;
                } else {
                    for path in &written.written {
                        if !carried.written.contains(path) {
                            carried_bytes += path.len();
                        }
                    }
                    carried.add(&written);
                }
                if is_auto {
                    carried.any = true;
                }
                // A type line ends no statement.
                reach = reach.max(if line.contains(';') {
                    index + 1
                } else {
                    index + 2
                });
                // The receiver's own line is read with at most six above
                // (`cpp_declaration_begun_above`), so it is at most six
                // below a type line inside an open list.
                if open > 0 {
                    reach = reach.max(index + 1 + DECLARATION_LINES);
                }
            }
        }
    }
    let by_word = &read.by_word;
    // A range-`for`'s variable has the element type of what it reads,
    // looked up where that is written: the element of the name the range is
    // (its declarations' readings, [`element_may_change`]), else read as any;
    // an `auto` line hands a type on to the loops over what it declares.
    let mut fired: HashSet<usize> = HashSet::new();
    let mut typed: HashSet<String> = receivers.keys().chain(&carriers).cloned().collect();
    let mut queue: Vec<String> = typed.iter().cloned().collect();
    let mut loops = Vec::new();
    while let Some(word) = queue.pop() {
        for &at in by_word.get(word.as_str()).into_iter().flatten() {
            if !fired.insert(at) {
                continue;
            }
            let flow = &flows[at];
            if flow.ranged {
                loops.push(at);
            }
            for given in &flow.given {
                if !flow.ranged {
                    carriers.insert((*given).to_string());
                }
                if typed.insert((*given).to_string()) {
                    queue.push((*given).to_string());
                }
            }
        }
    }
    // An `auto` local's type comes from its initializer, read from wherever
    // it is written: a range over one is read as any. A loop's range is read
    // only here, for the loops that hand a type on.
    for at in loops {
        let Flow {
            given,
            colon,
            text,
            index,
            ..
        } = &flows[at];
        let range = colon.and_then(|colon| range_name(&code[*text][*index..], colon));
        let readings = match range {
            Some(range) if !carriers.contains(&range) => Readings {
                elements: vec![(range, *text, i64::try_from(index + 1).unwrap_or(i64::MAX))],
                ..Readings::default()
            },
            _ => Readings {
                any: true,
                ..Readings::default()
            },
        };
        give(&mut receivers, given, *text, *index, &shared(readings));
    }
    give_through_auto_locals(
        &mut receivers,
        &read.statements,
        &read.statement_words,
        seeds,
    );
    receivers
}

/// Gives the variables of every `auto` statement of `statements` (each
/// text's, `words` the statements writing each word) whose lines read a
/// name `receivers` gives a reading to, other than a seed (whose writings
/// the statement's own reading takes, [`receivers_reading_in`]) and than
/// its own variables, given on some line outside the statement's, any
/// reading, until none is added: receiver inference types an `auto` local
/// read through another local by that local's declaration
/// (`cpp_expression_type`: `auto jt = it;`, `auto q = p->m_;`). A name
/// given on a statement's own lines only is the seeds' it writes there.
/// Each statement is given once; a name's givens are told by where they
/// lie (a text and a span of lines), so each test is a lookup, and a name
/// is read again only while its givens lie within the span of lines of a
/// statement (at most [`STATEMENT_LINES`] and one lines): linear in the
/// statements' words.
fn give_through_auto_locals(
    receivers: &mut HashMap<String, Vec<Given>>,
    statements: &[Vec<AutoStatement<'_>>],
    words: &HashMap<&str, Vec<(usize, usize)>>,
    seeds: &Seeds,
) {
    if statements.iter().all(Vec::is_empty) || receivers.is_empty() {
        return;
    }
    // Where each name's givens lie: the least and the most `(text, line)`.
    let mut extents: HashMap<String, Extent> = HashMap::new();
    for (name, givens) in receivers.iter() {
        step!(givens.len());
        if let Some(extent) = extent_of(givens.iter()) {
            extents.insert(name.clone(), extent);
        }
    }
    let any = shared(Readings {
        any: true,
        ..Readings::default()
    });
    let mut fired: HashSet<(usize, usize)> = HashSet::new();
    // A name read while its givens lie beyond any statement's span is read
    // no more: every statement writing it was given then.
    let mut spread: HashSet<String> = HashSet::new();
    let mut queue: Vec<String> = extents
        .keys()
        .filter(|name| !seeds.contains(name.as_str()))
        .cloned()
        .collect();
    queue.sort_unstable();
    while let Some(name) = queue.pop() {
        if spread.contains(&name) {
            continue;
        }
        let Some(&(least, most)) = extents.get(&name) else {
            continue;
        };
        let wide = least.0 != most.0
            || most.1 - least.1 > i64::try_from(STATEMENT_LINES).unwrap_or(i64::MAX);
        if wide {
            spread.insert(name.clone());
        }
        for &(text, at) in words.get(name.as_str()).into_iter().flatten() {
            step!(1);
            if fired.contains(&(text, at)) {
                continue;
            }
            let statement = &statements[text][at];
            if statement.variables.contains(&name.as_str()) {
                continue;
            }
            let first = i64::try_from(statement.first + 1).unwrap_or(i64::MAX);
            let last = i64::try_from(statement.last + 1).unwrap_or(i64::MAX);
            let outside = wide || least.0 != text || least.1 < first || most.1 > last;
            if !outside {
                continue;
            }
            fired.insert((text, at));
            count_kept(ENTRY);
            for variable in &statement.variables {
                count_kept(variable.len() + ENTRY);
                let given = Given {
                    text,
                    line: first,
                    readings: Arc::clone(&any),
                };
                let extent = extents
                    .entry((*variable).to_string())
                    .or_insert(((text, first), (text, first)));
                extent.0 = extent.0.min((text, first));
                extent.1 = extent.1.max((text, first));
                receivers
                    .entry((*variable).to_string())
                    .or_default()
                    .push(given);
                if !seeds.contains(variable) && !spread.contains(*variable) {
                    queue.push((*variable).to_string());
                }
            }
        }
    }
}

/// Where givens lie: the least and the most `(text, line)` of them.
type Extent = ((usize, i64), (usize, i64));

/// The [`Extent`] of `givens`.
fn extent_of<'g>(givens: impl Iterator<Item = &'g Given>) -> Option<Extent> {
    givens.fold(None, |extent, given| {
        let at = (given.text, given.line);
        Some(match extent {
            None => (at, at),
            Some((least, most)) => (std::cmp::min(least, at), std::cmp::max(most, at)),
        })
    })
}

/// The variables `line` declares right after an `auto` (`auto x`, `const
/// auto& x`, `auto* const x`, `auto [a, b]`), whose types receiver
/// inference reads from their initializers, each a word as its `\w` reads
/// one, outside ASCII too (`auto größe_it`), and those its statements
/// declare after a comma outside brackets (`auto n = 0, b = Iterator();`,
/// [`comma_declarators`]); `None` when what follows an `auto` is no such
/// name (`decltype(auto)`, an `auto` ending the line). The callers read them
/// as a set: a `[` before the `]` that closed the last one read closes there
/// too, its names among those read, so it reads nothing again, and the line
/// is read once more for the commas.
fn auto_variables(line: &str) -> Option<Vec<&str>> {
    let bytes = line.as_bytes();
    let mut variables = Vec::new();
    // Past the `]` of the last `[` read.
    let mut read_to = 0usize;
    step!(line.len());
    for word in identifiers(line).filter(|word| *word == "auto") {
        let mut at = word.as_ptr() as usize - line.as_ptr() as usize + word.len();
        loop {
            let from = at;
            while at < bytes.len()
                && (bytes[at].is_ascii_whitespace() || matches!(bytes[at], b'*' | b'&'))
            {
                at += 1;
            }
            step!(at - from);
            match bytes.get(at) {
                // A name as receiver inference's `\w` reads one, outside
                // ASCII too (`größe_it`, `ürsprung`): no digit starts it.
                Some(&byte) if !byte.is_ascii_digit() && word_char_at(line, at).is_some() => {
                    let start = at;
                    while let Some(len) = word_char_at(line, at) {
                        at += len;
                    }
                    step!(at - start);
                    let name = &line[start..at];
                    if !matches!(name, "const" | "volatile" | "__restrict" | "__restrict__") {
                        variables.push(name);
                        break;
                    }
                }
                Some(b'[') if at < read_to => break,
                Some(b'[') => {
                    let close = line[at..].find(']')? + at;
                    step!(2 * (close - at));
                    variables.extend(identifiers(&line[at + 1..close]));
                    read_to = close;
                    break;
                }
                _ => return None,
            }
        }
    }
    comma_declarators(line, &mut variables);
    Some(variables)
}

/// The name a declarator starting at byte `at` of `line` declares, past
/// white space, `*`, `&` and cv-qualifiers (`*const b`): a word as receiver
/// inference's `\w` reads one, no digit starting it.
fn declarator_name_at(line: &str, mut at: usize) -> Option<&str> {
    let bytes = line.as_bytes();
    loop {
        let from = at;
        while at < bytes.len()
            && (bytes[at].is_ascii_whitespace() || matches!(bytes[at], b'*' | b'&'))
        {
            at += 1;
        }
        step!(at - from);
        let byte = *bytes.get(at)?;
        if byte.is_ascii_digit() || word_char_at(line, at).is_none() {
            return None;
        }
        let start = at;
        while let Some(len) = word_char_at(line, at) {
            at += len;
        }
        step!(at - start);
        let name = &line[start..at];
        if !matches!(name, "const" | "volatile" | "__restrict" | "__restrict__") {
            return Some(name);
        }
    }
}

/// Each variable an `auto` statement of `line` declares after a comma
/// outside brackets (`auto n = 0, b = Iterator();`), which receiver
/// inference reads as the first one's: the statement runs from its `auto`
/// to the `;` at the brackets open there, or to the bracket that closes one
/// of those. One pass over the line, the statements open kept by the
/// brackets open where each began.
fn comma_declarators<'l>(line: &'l str, variables: &mut Vec<&'l str>) {
    let bytes = line.as_bytes();
    let mut autos = identifiers(line)
        .filter(|word| *word == "auto")
        .map(|word| word.as_ptr() as usize - line.as_ptr() as usize)
        .peekable();
    step!(line.len());
    let mut depth = 0i64;
    let mut open: Vec<i64> = Vec::new();
    for (at, &byte) in bytes.iter().enumerate() {
        while autos.next_if(|&start| start <= at).is_some() {
            open.push(depth);
        }
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth -= 1;
                while open.last().is_some_and(|&opened| opened > depth) {
                    open.pop();
                }
            }
            b';' => {
                while open.last() == Some(&depth) {
                    open.pop();
                }
            }
            b',' if open.last() == Some(&depth) => {
                if let Some(name) = declarator_name_at(line, at + 1) {
                    variables.push(name);
                }
            }
            _ => {}
        }
    }
}

/// The items of `a` and `b` (sorted multisets) that one has more of.
fn symmetric_difference<'s, T: Ord>(a: &'s [T], b: &'s [T]) -> Vec<&'s T> {
    let mut out = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() || j < b.len() {
        match (a.get(i), b.get(j)) {
            (Some(x), Some(y)) if x == y => {
                i += 1;
                j += 1;
            }
            (Some(x), Some(y)) if x < y => {
                out.push(x);
                i += 1;
            }
            (Some(_), Some(y)) => {
                out.push(y);
                j += 1;
            }
            (Some(x), None) => {
                out.push(x);
                i += 1;
            }
            (None, Some(y)) => {
                out.push(y);
                j += 1;
            }
            (None, None) => break,
        }
    }
    out
}

/// `db/memtable` of `db/memtable.h`.
fn header_stem(header: &str) -> &str {
    header.rsplit_once('.').map_or(header, |(stem, _)| stem)
}

/// The indexed sources by stem, for the extensions receiver inference reads
/// a same-stem header from.
fn same_stem_sources<'p>(paths: impl Iterator<Item = &'p str>) -> HashMap<&'p str, Vec<String>> {
    let mut sources: HashMap<&str, Vec<String>> = HashMap::new();
    for path in paths {
        if let Some((stem, extension)) = path.rsplit_once('.')
            && !stem.ends_with('/')
            && SOURCE_EXTENSIONS
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        {
            sources.entry(stem).or_default().push(path.to_string());
        }
    }
    sources
}

/// The headers a source's receiver inference reads as its own
/// (`infer_cpp_receiver_type`): `x.h`, `x.hpp` and `x.hxx` of `x.cc`, `x.c`,
/// `x.cpp` or `x.cxx` in any case. None for a header.
fn same_stem_headers(path: &str) -> Vec<String> {
    match path.rsplit_once('.') {
        Some((stem, extension))
            if SOURCE_EXTENSIONS
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known)) =>
        {
            ["h", "hpp", "hxx"]
                .iter()
                .map(|header| format!("{stem}.{header}"))
                .collect()
        }
        _ => Vec::new(),
    }
}

/// Whether the index holds no proof that every C/C++ dependent is current.
pub(crate) fn needs_bootstrap(store: &Store) -> Result<bool> {
    Ok(store.get_project_metadata(VERSION_KEY)?.as_deref() != Some(VERSION))
}

/// Record that every C/C++ dependent is current: a full index, a migration,
/// or a sync whose resolution is persisted.
pub fn write_marker(store: &Store) -> Result<()> {
    store.set_project_metadata(VERSION_KEY, VERSION)?;
    Ok(())
}

/// Withdraw the marker before a sync's first change.
pub(crate) fn withdraw_marker(store: &Store) -> Result<()> {
    store.delete_project_metadata(VERSION_KEY)?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    std::thread_local! {
        /// The names the last non-bootstrap [`CppChanges::dependent_files`]
        /// on this thread touched, sorted.
        pub(crate) static LAST_NAMES: std::cell::RefCell<Option<Vec<String>>> =
            const { std::cell::RefCell::new(None) };
        /// What the last sync's C/C++ lanes on this thread did of their work
        /// budget, `(work, read, limit, the lane that passed it)` (lanes from
        /// 1 in the order they ran, 0 for none), when a sync recorded it.
        pub(crate) static LAST_BUDGET: std::cell::Cell<Option<(u64, u64, u64, u32)>> =
            const { std::cell::Cell::new(None) };
    }

    /// The steps the lanes counted on this thread since the last call
    /// ([`step!`]).
    pub(crate) fn take_steps() -> usize {
        STEPS.with(|steps| steps.replace(0))
    }

    /// The bytes the lanes counted as kept on this thread since the last call
    /// ([`count_kept`]).
    pub(crate) fn take_kept() -> usize {
        KEPT.with(|kept| kept.replace(0))
    }

    /// The bytes the gained-method lane held of its classes' files and its
    /// keys on this thread since the last call ([`GAINED_HELD`]).
    pub(crate) fn take_gained_held() -> usize {
        GAINED_HELD.with(|held| held.replace(0))
    }

    /// The bytes the declared-type lane's file-level test held of where its
    /// texts write the tested names, on this thread since the last call
    /// ([`DECLARED_HELD`]).
    pub(crate) fn take_declared_held() -> usize {
        DECLARED_HELD.with(|held| held.replace(0))
    }

    #[test]
    fn a_base_reads_as_its_last_segment_without_template_arguments() {
        assert_eq!(base_name("ns::Base<T, U<V>>"), "Base");
        assert_eq!(base_name("::Base"), "Base");
        assert_eq!(base_name("Base"), "Base");
    }

    #[test]
    fn a_declared_type_reaches_the_names_its_declarations_type() {
        let seeds = open_seeds(&["Iterator"]);
        let text = "class Holder {\n  std::vector<Iterator*> items_;\n  Other* o;\n};\n\n\n\n\n\nvoid F(Iterator* it, Other* p) {\n  it->Next();\n  for (auto* x : items_)\n    x->Next();\n  for (auto* y : others_) y->Go();\n  auto z = items_.front();\n  Iterator*\n      alone = nullptr;\n  std::map<Iterator*,\n           int,\n           int> table;\n}\n";
        let receivers = receivers_reading(&[text], &seeds);
        for name in ["items_", "it", "p", "x", "alone", "table", "Iterator"] {
            assert!(receivers.contains_key(name), "{name} in {receivers:?}");
        }
        // Names left of the type on its line, as `F`, declare nothing with
        // it.
        for name in ["o", "y", "others_", "F", "Holder"] {
            assert!(!receivers.contains_key(name), "{name} in {receivers:?}");
        }
        // An `auto` local whose initializer reads a name declared with the
        // seed is typed through that name's declaration: any.
        assert!(
            receivers["z"]
                .iter()
                .all(|given| given.readings.any && given.line == 15),
            "{receivers:?}"
        );
        // A source reads its same-stem header's declarations.
        let header = "class Holder {\n  Iterator* member_;\n};\n";
        let source = "void Holder::Run() {\n  member_->Next();\n  for (auto* m : member_->All()) m->Next();\n}\n";
        let receivers = receivers_reading(&[source, header], &seeds);
        assert!(receivers.contains_key("member_") && receivers.contains_key("m"));
        assert!(receivers_reading(&[source], &seeds).is_empty());
    }

    #[test]
    fn a_line_as_code_keeps_its_bytes_and_drops_comments_and_literal_structure() {
        let text = "Foo* a;  // b; c<d\nx = \"//; not a comment\"; /* e;\n f< */ g<h;\nR\"q(/* ; > )\" )q\"; '\"'; 1'000; u8'>';\n// é; ü\n";
        let lines = code_lines(text);
        assert_eq!(
            lines,
            [
                "Foo* a;           ",
                "x = \"    not a comment\";      ",
                "       g<h;",
                "R\"q(       )\" )q\"; '\"'; 1'000; u8' ';",
                "         ",
                "",
            ]
        );
        for (line, code) in text.split('\n').zip(&lines) {
            assert_eq!(line.len(), code.len(), "{line:?}");
        }
        // An unclosed raw string or block comment runs to the end.
        assert_eq!(code_lines("a R\"(x;\ny;"), ["a R\"(x ", "y "]);
        // A block comment never closed is code to the extractor's parser.
        assert_eq!(code_lines("a /* x;\ny;"), ["a /* x;", "y;"]);
        assert_eq!(code_lines("a /* x;\ny; */ z"), ["a      ", "      z"]);
        // `R` ending a longer name opens an ordinary string.
        assert_eq!(code_lines("BAR\"(;\"x;"), ["BAR\"( \"x;"]);
        // A backslash ending a line splices the next one into a literal,
        // whose `//` then opens no comment; past a CRLF line's backslash
        // the literal ends, as the extractor's parser reads it.
        assert_eq!(code_lines("s = \"a\\\n//\"; x;"), ["s = \"a\\", "  \"; x;"]);
        assert_eq!(code_lines("c = '\\\n;'; x;"), ["c = '\\", " '; x;"]);
        assert_eq!(
            code_lines("s = \"a\\\r\n//\"; x;"),
            ["s = \"a\\\r", "       "]
        );
    }

    #[test]
    fn open_template_arguments_carry_over_lines_until_a_statement_ends() {
        assert_eq!(open_template_arguments("std::vector<", 0), 1);
        assert_eq!(open_template_arguments("  Iterator*,", 1), 1);
        assert_eq!(open_template_arguments("  PoolAlloc<", 1), 2);
        assert_eq!(open_template_arguments("  int>> its;", 2), 0);
        assert_eq!(open_template_arguments("a->b >= c > d", 2), 1);
        assert_eq!(open_template_arguments("x; y<", 3), 1);
        assert_eq!(open_template_arguments("} z", 3), 0);
    }

    #[test]
    fn a_declaration_over_lines_reaches_its_name() {
        let seeds = open_seeds(&["Iterator"]);
        for (text, name) in [
            // A list opened above the type, the name two lines below it.
            (
                "void W() {\n  std::vector<\n      Iterator*,\n      PoolAlloc<\n          int>> its;\n  for (auto* it : its) it->Next();\n}\n",
                "it",
            ),
            // A type alone on its line before a comment holding a `;`.
            (
                "void W() {\n  Iterator*  // borrowed; may be null\n      it = Get();\n}\n",
                "it",
            ),
            (
                "void W() {\n  std::unique_ptr<Iterator>  /* owned; */\n      it = Make();\n}\n",
                "it",
            ),
            // A list over four lines, one of them a comment.
            (
                "void W() {\n  std::unique_ptr<\n      Iterator,\n      // the deleter; or none\n      Deleter> it;\n}\n",
                "it",
            ),
        ] {
            let receivers = receivers_reading(&[text], &seeds);
            assert!(
                receivers.contains_key(name),
                "{name} in {receivers:?} of {text:?}"
            );
        }
        // An alias the walker writes itself names the type on.
        for text in [
            "void W() {\n  typedef Iterator It;\n  It* it = nullptr;\n  it->Next();\n}\n",
            "void W() {\n  using It = Iterator;\n  It* it = nullptr;\n  it->Next();\n}\n",
        ] {
            let receivers = receivers_reading(&[text], &seeds);
            assert!(receivers.contains_key("it"), "{receivers:?} of {text:?}");
        }
        // A type written only in a comment declares nothing.
        let receivers = receivers_reading(
            &["void W() {\n  // Iterator* it;\n  it->Next();\n}\n"],
            &seeds,
        );
        assert!(receivers.is_empty(), "{receivers:?}");
    }

    /// Seeds whose every mention counts.
    fn open_seeds(names: &[&str]) -> Seeds {
        Seeds {
            targets: HashMap::new(),
            open: OpenNames::from(
                names
                    .iter()
                    .map(|name| (*name).to_string())
                    .collect::<HashSet<String>>(),
            ),
            qualified: std::sync::OnceLock::new(),
        }
    }

    fn target(qualified: &str, file: &str) -> Target {
        Target {
            qualified: qualified.to_string(),
            files: DeclaringFiles::of(vec![file.to_string()]),
            narrowable: true,
            macro_prefixed: false,
            came: true,
            members: ["Make".to_string()].into(),
        }
    }

    fn lookups(unchanged: &[(&str, &str)]) -> Lookups {
        let mut out = Lookups::default();
        for (qualified, file) in unchanged {
            out.unchanged
                .entry((*qualified).to_string())
                .or_default()
                .push(Declaration {
                    file: (*file).to_string(),
                    cpp: true,
                    class_like: true,
                });
        }
        out
    }

    #[test]
    fn a_text_s_open_names_are_told_in_proportion_to_the_text_and_the_names() {
        // `n` open names, and a text of `n` lines writing the target's name
        // (none an open one) with one open name in a comment: whether the
        // text, its code and receiver inference's code write an open name
        // is told once for the text, not again for each open name.
        let cost = |n: usize| {
            let names: Vec<String> = (0..n).map(|i| format!("D{i:06}")).collect();
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            let seeds = open_seeds(&names);
            let text: String = std::iter::once("// D000000\n".to_string())
                .chain((0..n).map(|i| format!("void W{i:06}() {{ Iterator* it = nullptr; }}\n")))
                .collect();
            STEPS.with(|steps| steps.set(0));
            let read = seeds.test_text(&text, &["Iterator"]);
            let code = read.code(&["Iterator"], &seeds.open).open;
            let resolver = read.resolver_code(&["Iterator"], &seeds.open).open;
            (
                STEPS.with(std::cell::Cell::get),
                (read.open, code, resolver),
                text.len(),
            )
        };
        let (half, opens, _) = cost(1_000);
        assert_eq!(opens, (true, false, false));
        let (whole, opens, bytes) = cost(2_000);
        assert_eq!(opens, (true, false, false));
        assert!(
            whole <= half * 5 / 2 && whole <= 8 * bytes,
            "{half} steps for 1000 open names and lines, {whole} for 2000 ({bytes} bytes)"
        );
    }

    #[test]
    fn the_lines_writing_seeds_are_found_in_proportion_to_each_text_s_words() {
        // `n` open names, and `n` texts each of a few lines writing the
        // target's name and one of the open names: each text's lines writing
        // a seed are found by the fewer of its words and the seeds' names,
        // not by every open name for every text.
        let cost = |n: usize| {
            let names: Vec<String> = (0..n).map(|i| format!("D{i:06}")).collect();
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            let mut seeds = open_seeds(&refs);
            seeds.targets.insert(
                "Iterator".to_string(),
                vec![target("ns::inner::Iterator", "ns/inner/iter2.h")],
            );
            let texts: Vec<String> = (0..n)
                .map(|i| {
                    format!(
                        "void W{i}() {{\n  Iterator* it = nullptr;\n  {}* d = nullptr;\n  it->Next();\n}}\n",
                        names[i]
                    )
                })
                .collect();
            let codes: Vec<Vec<Vec<String>>> = texts
                .iter()
                .map(|text| texts_code(&[text.as_str()]))
                .collect();
            STEPS.with(|steps| steps.set(0));
            let mut given = 0usize;
            for code in &codes {
                let read = TextsRead::of(code);
                given += receivers_reading_in(&read, &seeds).len();
            }
            (STEPS.with(std::cell::Cell::get), given)
        };
        // Each text gives its receivers alike.
        let (half, given) = cost(500);
        assert!(given >= 2 * 500 && given.is_multiple_of(500));
        let (whole, twice) = cost(1_000);
        assert_eq!(twice, 2 * given);
        assert!(
            whole <= half * 5 / 2 && whole <= 1_000 * 64,
            "{half} steps for 500 texts and open names, {whole} for 1000"
        );
    }

    #[test]
    fn a_reference_reads_a_declared_type_through_a_receiver_or_a_name() {
        let seeds = open_seeds(&["Iterator"]);
        let reads = FileReads {
            receivers: receivers_reading(
                &["void F(Iterator* it) {\n  std::vector<Iterator*> items_;\n}\n"],
                &seeds,
            ),
            usings: Arc::new(Usings::default()),
            headers: Vec::new(),
            loose: Arc::new(Usings::default()),
            ..FileReads::default()
        };
        let from = FromNode {
            qualified: "ns::F".to_string(),
            is_file: false,
            function_start: None,
        };
        let changes = |name: &str| {
            site_may_change(
                &seeds,
                &Lookups::default(),
                &reads,
                &[],
                "a.cc",
                name,
                EdgeKind::Calls,
                Some(&from),
                1,
            )
        };
        assert!(changes("it.Next"));
        assert!(changes("this.items_.front"));
        assert!(changes("ns::Iterator::Make"));
        // The sync retries a reference written as a seed's name by it.
        assert!(!changes("Iterator"));
        // A qualified one by the path through the seed, against the targets.
        let narrow = Seeds {
            targets: [(
                "Iterator".to_string(),
                vec![target("ns::inner::Iterator", "ns/inner/iter.h")],
            )]
            .into(),
            open: OpenNames::default(),
            qualified: std::sync::OnceLock::new(),
        };
        let qualified = |name: &str| {
            site_may_change(
                &narrow,
                &Lookups::default(),
                &reads,
                &[],
                "a.cc",
                name,
                EdgeKind::Calls,
                Some(&from),
                1,
            )
        };
        assert!(qualified("inner::Iterator::Make"));
        // Past the seed, only a member of the target's reaches it.
        assert!(!qualified("inner::Iterator::Prev"));
        assert!(!qualified("other::Iterator::Make"));
        assert!(!qualified("leveldb::Iterator"));
        assert!(qualified("Iterator.size"));
        assert!(!changes("o.Go"));
        assert!(!changes("Next"));
        assert!(!changes("it"));
        // A qualifier is no receiver.
        assert!(!changes("it::Next"));
    }

    /// Steps of the file-level test over `k` walkers `ns{i}::Walk(Iterator*)`,
    /// each in its own file in the namespace of an unchanged
    /// `ns{i}::Iterator` a header declares, when `k` classes `nn{j}::Iterator`
    /// came at once: every file is left alone.
    fn file_test_steps(k: usize) -> usize {
        let mut seeds = Seeds::default();
        for j in 0..k {
            seeds
                .targets
                .entry("Iterator".to_string())
                .or_default()
                .push(target(&format!("nn{j}::Iterator"), "h/new.h"));
        }
        let namesakes: Vec<(String, String)> = (0..k)
            .map(|i| (format!("ns{i}::Iterator"), format!("h/ns{i}.h")))
            .collect();
        let namesakes: Vec<(&str, &str)> = namesakes
            .iter()
            .map(|(qualified, file)| (qualified.as_str(), file.as_str()))
            .collect();
        let lookups = lookups(&namesakes);
        STEPS.with(|steps| steps.set(0));
        let tests = seeds.name_tests(&lookups);
        for i in 0..k {
            let path = format!("w/w{i}.cc");
            let text = format!(
                "#include \"h/ns{i}.h\"\nnamespace ns{i} {{\nvoid Walk(Iterator* it) {{\n  it->Next();\n}}\n}}  // namespace ns{i}\n"
            );
            let span =
                |id: &str, kind: NodeKind, name: &str, qualified: &str, lines: (i64, i64)| {
                    codegraph_store::queries::NodeNamesSpan {
                        id: id.to_string(),
                        kind,
                        name: name.to_string(),
                        qualified_name: qualified.to_string(),
                        start_line: lines.0,
                        end_line: lines.1,
                    }
                };
            let nodes: HashMap<String, Vec<codegraph_store::queries::NodeNamesSpan>> = [(
                path.clone(),
                vec![
                    span(
                        &format!("file:{path}"),
                        NodeKind::File,
                        &path,
                        &path,
                        (1, 6),
                    ),
                    span(
                        "function:w",
                        NodeKind::Function,
                        "Walk",
                        &format!("ns{i}::Walk"),
                        (3, 5),
                    ),
                ],
            )]
            .into();
            assert_eq!(
                seeds.file_test(&lookups, &tests, &[path.as_str()], &[text.as_str()], &nodes),
                FileTest::Unchanged
            );
        }
        STEPS.with(std::cell::Cell::get)
    }

    #[test]
    fn the_file_test_tells_each_node_by_the_lines_near_it_in_proportion_to_both() {
        // `k` functions writing no `Iterator`, then `k` globals declared
        // through it alone, far from them, and no unchanged `Iterator`: no
        // node holds a line the only-namesake fallback reads, so the file
        // is left alone, each node told by the lines near it.
        let mut seeds = Seeds::default();
        seeds
            .targets
            .entry("Iterator".to_string())
            .or_default()
            .push(target("ns::inner::Iterator", "ns/inner/iter2.h"));
        let lookups = lookups(&[]);
        let tests = seeds.name_tests(&lookups);
        let cost = |k: usize| {
            let path = "walk.cc".to_string();
            let functions: String = (0..k).map(|i| format!("void W{i}() {{}}\n")).collect();
            let globals: String = (0..k).map(|i| format!("Iterator* g{i};\n")).collect();
            let text = format!("{functions}{}{globals}", "\n".repeat(DECLARATION_LINES + 1));
            let span = |kind: NodeKind, name: String, line: usize| {
                let line = i64::try_from(line).unwrap();
                codegraph_store::queries::NodeNamesSpan {
                    id: format!("{}:{name}", kind.as_str()),
                    kind,
                    qualified_name: name.clone(),
                    name,
                    start_line: line,
                    end_line: line,
                }
            };
            let mut spans = vec![span(NodeKind::File, path.clone(), 1)];
            spans.extend((0..k).map(|i| span(NodeKind::Function, format!("W{i}"), i + 1)));
            let nodes: HashMap<String, Vec<codegraph_store::queries::NodeNamesSpan>> =
                [(path.clone(), spans)].into();
            STEPS.with(|steps| steps.set(0));
            let test =
                seeds.file_test(&lookups, &tests, &[path.as_str()], &[text.as_str()], &nodes);
            (STEPS.with(std::cell::Cell::get), test, text.len())
        };
        let (half, test, _) = cost(1_000);
        assert_eq!(test, FileTest::Unchanged);
        let (whole, test, bytes) = cost(2_000);
        assert_eq!(test, FileTest::Unchanged);
        assert!(
            whole <= half * 5 / 2 && whole <= 4 * bytes,
            "{half} steps for 1000 nodes and lines, {whole} for 2000 ({bytes} bytes)"
        );
    }

    #[test]
    fn a_name_a_comment_holds_leaves_a_file_alone() {
        let mut seeds = Seeds::default();
        seeds
            .targets
            .entry("Slice".to_string())
            .or_default()
            .push(target("ns::inner::Slice", "ns/inner/slice.h"));
        let lookups = lookups(&[("ns::Slice", "ns/slice.h")]);
        let tests = seeds.name_tests(&lookups);
        let nodes = HashMap::new();
        let test = |text: &str| seeds.file_test(&lookups, &tests, &["a.cc"], &[text], &nodes);
        // A sentence of a comment ends right before the name, or names it.
        assert_eq!(
            test("// in the iterator.\nSlice::Size n;\n/* a Slice. */\n"),
            FileTest::Unchanged
        );
        assert_eq!(test("x = it.\n  Slice::Make;\n"), FileTest::ReadRefs);
    }

    #[test]
    fn a_text_s_usings_are_read_as_the_resolver_reads_them() {
        // (text, names brought in, last names of the paths)
        let samples: [(&str, &[&str], &[&str]); 18] = [
            (
                "using a::b;\nnamespace c = d::e;\n",
                &["b", "c"],
                &["b", "e"],
            ),
            (
                "static const char* kU = \"using namespace ns::inner;\";\n",
                &[],
                &["inner"],
            ),
            (
                "static const char* kR = R\"(using namespace ns::inner;)\";\n",
                &[],
                &["inner"],
            ),
            (
                "static const char* kS = R\"cpp(\nusing ns::inner::It;\n)cpp\";\n",
                &["It"],
                &["It"],
            ),
            (
                "static const char kQ = '\"';  // using a::b;\n",
                &["b"],
                &["b"],
            ),
            ("static const char kQ = '\\'';  // using a::b;\n", &[], &[]),
            (
                "x = \"a\\\nusing c::d;\";\nusing e::f;",
                &["d", "f"],
                &["d", "f"],
            ),
            ("x = \"\\\\\"; using a::b; // c::d;\n", &["b"], &["b"]),
            (
                "x = `a\nusing b::c;` /* d::e; */ f::g /* h */ ;",
                &["c"],
                &["c"],
            ),
            ("/* open using a::b;", &[], &[]),
            (
                "x = \"open using a::b;\nusing c::d;",
                &["b", "d"],
                &["b", "d"],
            ),
            (
                "using a::\u{a0}b\u{3000}; /* é ü */ c::d; // ß\n e::f;",
                &["b"],
                &["b"],
            ),
            ("a/**/::/**/b/**/;//\nnamespace/* */x=y;", &["x"], &["y"]),
            ("x = \"\\é\"; a::b; \\\nc::d;", &[], &[]),
            // An escaped quote or line break leaves the literal open, so a
            // `//` past it is the literal's.
            ("x = \"\\\" // using a::b;\";\n", &["b"], &["b"]),
            ("x = \"a\\\n// using c::d;\";\n", &["d"], &["d"]),
            ("x = `a\\` // using b::c;`;\n", &["c"], &["c"]),
            (
                "using a::b\u{b};\nnamespace\u{c}c\u{85}= d;",
                &["b", "c"],
                &["b", "d"],
            ),
        ];
        for (text, brought, ends) in samples {
            let read = using_reading(text);
            let mut got: Vec<&str> = read.brought.iter().map(String::as_str).collect();
            got.sort_unstable();
            assert_eq!(got, brought, "{text:?}");
            assert_eq!(read.ends, ends, "{text:?}");
        }
    }

    #[test]
    fn names_found_in_one_pass_are_those_found_one_by_one() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut texts = vec![
            "Slice s; DB* db; 1Status x; Status_ y; a::Env e; Options\nIterator\u{e9}Env Env\u{e9} DB".to_string(),
            // Names read from inside a word outside ASCII, past a digit too.
            "é1Status ÖSlice x·1Env 内DB é1x·1s Make1é Iteratoré1Next 0x1 1Make".to_string(),
            String::new(),
        ];
        texts.push(std::fs::read_to_string(root.join("src/cpp_dependents.rs")).unwrap());
        let names = [
            "Slice", "Status", "Options", "Iterator", "Env", "DB", "s", "x", "Make", "Next",
        ];
        for text in &texts {
            for count in 1..=names.len() {
                let names = &names[..count];
                let one_by_one: Vec<Vec<usize>> = names
                    .iter()
                    .map(|name| name_offsets(text, name).collect())
                    .collect();
                let table = TestNames::of(names);
                let found = offsets_of_names(text, &table);
                assert_eq!(found.dense(count), one_by_one, "{count} names");
                assert!(
                    found.iter().all(|(_, offsets)| !offsets.is_empty()),
                    "{count} names: an entry for a name the text does not write"
                );
                for others in [
                    &["Missing"][..],
                    &["Missing", "Status_"],
                    &["e", "y", "x1"],
                    &["Env\u{e9}", "Missing"],
                    &["a::Env", "1Status"],
                    &["Iterator\u{e9}Env"],
                ] {
                    let others: Vec<&str> = others
                        .iter()
                        .copied()
                        .filter(|other| !names.contains(other))
                        .collect();
                    let open = OpenNames::from(
                        others
                            .iter()
                            .map(|other| (*other).to_string())
                            .collect::<HashSet<String>>(),
                    );
                    let (found, written) = names_in(text, &table, &open);
                    assert_eq!(
                        (found.dense(count), written),
                        (
                            one_by_one.clone(),
                            others.iter().any(|other| writes_name(text, other))
                        ),
                        "{count} names, {others:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_using_a_literal_holds_is_one_the_file_test_reads() {
        let mut seeds = Seeds::default();
        seeds
            .targets
            .entry("Iterator".to_string())
            .or_default()
            .push(target("ns::inner::Iterator", "ns/inner/iter2.h"));
        let lookups = lookups(&[("Iterator", "glob.h")]);
        let tests = seeds.name_tests(&lookups);
        let walker = |using: &str| {
            format!("#include \"glob.h\"\n{using}void Walk(Iterator* it) {{\n  it->Next();\n}}\n")
        };
        let test = |using: &str| {
            let text = walker(using);
            let last = i64::try_from(text.lines().count()).unwrap_or(i64::MAX);
            let span = |id: &str, kind: NodeKind, name: &str, lines: (i64, i64)| {
                codegraph_store::queries::NodeNamesSpan {
                    id: id.to_string(),
                    kind,
                    name: name.to_string(),
                    qualified_name: name.to_string(),
                    start_line: lines.0,
                    end_line: lines.1,
                }
            };
            let nodes: HashMap<String, Vec<codegraph_store::queries::NodeNamesSpan>> = [(
                "walk.cc".to_string(),
                vec![
                    span("file:walk.cc", NodeKind::File, "walk.cc", (1, last)),
                    span("function:w", NodeKind::Function, "Walk", (last - 2, last)),
                ],
            )]
            .into();
            seeds.file_test(&lookups, &tests, &["walk.cc"], &[text.as_str()], &nodes)
        };
        // The resolver reads a using out of a literal, and one past a `'"'`
        // (its `"` opens a literal to the line's end), never one a comment
        // holds.
        for using in [
            "static const char* kU = \"using namespace ns::inner;\";\n",
            "static const char* kR = R\"(using namespace ns::inner;)\";\n",
            "static const char* kS = R\"cpp(\nusing namespace ns::inner;\n)cpp\";\n",
            "static const char kQ = '\"';  // using namespace ns::inner;\n",
            "static const char* kD = \"using ns::inner::Iterator;\";\n",
        ] {
            assert_eq!(test(using), FileTest::MayChange, "{using}");
        }
        for using in [
            "// using namespace ns::inner;\n",
            "/* using namespace ns::inner; */\n",
            "static const char kQ = '\\'';  // using namespace ns::inner;\n",
        ] {
            assert_eq!(test(using), FileTest::Unchanged, "{using}");
        }
    }

    #[test]
    fn a_using_past_any_line_comment_is_one_the_file_test_reads() {
        let mut seeds = Seeds::default();
        seeds
            .targets
            .entry("Iterator".to_string())
            .or_default()
            .push(target("ns::inner::Iterator", "ns/inner/iter2.h"));
        let lookups = lookups(&[("Iterator", "glob.h")]);
        let tests = seeds.name_tests(&lookups);
        let test = |using: &str, line_end: &str| {
            let text = format!(
                "#include \"glob.h\"\n{using}void Walk(Iterator* it) {{\n  it->Next();\n}}\n"
            )
            .replace('\n', line_end);
            let last = i64::try_from(text.lines().count()).unwrap_or(i64::MAX);
            let span = |id: &str, kind: NodeKind, name: &str, lines: (i64, i64)| {
                codegraph_store::queries::NodeNamesSpan {
                    id: id.to_string(),
                    kind,
                    name: name.to_string(),
                    qualified_name: name.to_string(),
                    start_line: lines.0,
                    end_line: lines.1,
                }
            };
            let nodes: HashMap<String, Vec<codegraph_store::queries::NodeNamesSpan>> = [(
                "walk.cc".to_string(),
                vec![
                    span("file:walk.cc", NodeKind::File, "walk.cc", (1, last)),
                    span("function:w", NodeKind::Function, "Walk", (last - 2, last)),
                ],
            )]
            .into();
            seeds.file_test(&lookups, &tests, &["walk.cc"], &[text.as_str()], &nodes)
        };
        // A line comment is white space to the resolver whatever it ends
        // in, and so is a run of block comments.
        let runs = format!("using namespace ns::inner {};\n", "/*c*/ ".repeat(200));
        for (using, line_end) in [
            ("using namespace ns::inner  // walkers \n    ;\n", "\n"),
            ("using namespace ns::inner  // walkers\t\n    ;\n", "\n"),
            ("using namespace ns::inner // \n;\n", "\n"),
            ("using namespace ns::inner // a\n// b \n;\n", "\n"),
            ("using namespace ns::inner  // walkers\n    ;\n", "\r\n"),
            ("using ns::inner::Iterator  // walkers\n    ;\n", "\r\n"),
            ("using namespace ns::inner  // 内部命名空间\n    ;\n", "\n"),
            ("using namespace ns::inner  // café\n    ;\n", "\n"),
            ("using namespace ns::inner  // ok 👍\n    ;\n", "\n"),
            ("using namespace ns::inner  // walkers\u{a0}\n    ;\n", "\n"),
            ("using namespace ns::inner  // \u{b}\n    ;\n", "\n"),
            (runs.as_str(), "\n"),
        ] {
            assert_eq!(test(using, line_end), FileTest::MayChange, "{using:?}");
        }
    }

    #[test]
    fn usings_spaced_by_any_white_space_are_read_as_the_resolver_reads_them() {
        for space in ["\u{a0}", "\u{3000}", "\u{b}", "\u{c}", "\u{2028}", "\u{85}"] {
            let usings = usings_of(&format!(
                "using{space}namespace{space}ns{space}::{space}inner{space};\nusing{space}ns{space}::{space}Slice{space};\nnamespace{space}ni{space}={space}ns::inner;\n"
            ));
            assert_eq!(usings.directives, ["ns::inner"], "{space:?}");
            assert_eq!(usings.declarations, ["ns::Slice"], "{space:?}");
            let mut names: Vec<&str> = usings.names.iter().map(String::as_str).collect();
            names.sort_unstable();
            assert_eq!(names, ["Slice", "ni"], "{space:?}");
        }
    }

    /// Random texts for the differential tests: each a run of `atoms` drawn
    /// from a fixed seed (xorshift), so a run is the same everywhere.
    struct RandomTexts(u64);

    impl RandomTexts {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        /// One to `most` atoms of `atoms`, each `code` atom drawn three
        /// times as often as a `noise` one.
        fn text(&mut self, code: &[&str], noise: &[&str], most: usize) -> String {
            let len = 1 + usize::try_from(self.next()).unwrap_or(0) % most;
            let weights = code.len() * 3 + noise.len();
            let mut out = String::new();
            for _ in 0..len {
                let at = usize::try_from(self.next()).unwrap_or(0) % weights;
                out.push_str(if at < code.len() * 3 {
                    code[at / 3]
                } else {
                    noise[at - code.len() * 3]
                });
            }
            out
        }
    }

    /// What every differential test's texts are made of besides their code:
    /// ASCII white space, a vertical tab, a form feed, a no-break, an
    /// ideographic and a line separator space and the other Unicode ones
    /// (next line, paragraph separator, ogham, en quad, narrow no-break,
    /// medium mathematical), a zero-width no-break space, LF, CRLF, CR and
    /// CR CR LF line ends, line comments ending in white space or outside
    /// ASCII or in a backslash, block comments back to back, holding a line
    /// end or a no-break space, or opened as `/*/`, string, raw string and
    /// character literals of every prefix, escapes and a trigraph, a
    /// `#define`, a backslash before CRLF, and text outside ASCII (after a
    /// space, so it starts no name, or alone).
    const NOISE: [&str; 66] = [
        " ",
        "\t",
        "\u{b}",
        "\u{c}",
        "\u{a0}",
        "\u{3000}",
        "\u{2028}",
        "\n",
        "\r\n",
        "\r",
        "//",
        "// c ",
        "// c\t",
        " // é",
        " // 内部",
        " // 👍",
        "/*",
        "*/",
        "/* c */",
        "/**//**/",
        "\"",
        "'",
        "`",
        "\\",
        "R\"(",
        ")\"",
        "R\"d(",
        ")d\"",
        "'\"'",
        "u8'",
        " é",
        " 内",
        "\\\n",
        "\u{85}",
        "\u{2029}",
        "\u{1680}",
        "\u{2000}",
        "\u{202f}",
        "\u{205f}",
        "\u{feff}",
        "// c \\\n",
        "/* a *//* b */",
        "/*/",
        "/**/",
        "// é\u{a0}",
        "// \u{3000}",
        "\r\r\n",
        "L\"",
        "u8R\"(",
        "'\\''",
        "\"\\\"\"",
        "U'",
        "/* é */",
        "/* \n */",
        "??/",
        "#define X ",
        "\\\r\n",
        "// \r",
        "/*\r\n*/",
        "LR\"x(",
        ")x\"",
        "\u{1f44d}",
        "// \u{85}",
        "\t//\t",
        "/*\u{a0}*/",
        "\u{a0}//",
    ];

    /// Cases per differential test: at least 100,000 each.
    const DIFFERENTIAL_CASES: usize = 100_000;

    #[test]
    fn the_file_test_s_using_gates_pass_every_using_the_resolver_reads() {
        let code = [
            "using",
            "namespace",
            "using namespace ",
            "ns",
            "inner",
            "a",
            "::",
            ":",
            ";",
            "=",
            " ",
            "x",
            "\"using namespace inner;",
        ];
        let mut texts = RandomTexts(0x2545_f491_4f6c_dd1d);
        let mut read = 0usize;
        for _ in 0..DIFFERENTIAL_CASES * 2 {
            let text = texts.text(&code, &NOISE, 16);
            let usings = cpp_usings_of_source(&text);
            if usings.is_empty() {
                continue;
            }
            read += usings.len();
            let reading = using_reading(&text);
            for using in &usings {
                let end = using.path.rsplit("::").next().unwrap_or(&using.path);
                // `name_may_change_file` reads a using's path only past these.
                assert!(
                    writes_namespace_path(&text, end, "Q").may_end,
                    "{text:?} {using:?}"
                );
                assert!(identifiers(&text).any(|word| word == end), "{text:?}");
                assert!(reading.path_ends(end), "{text:?}");
                if matches!(using.kind, UsingKind::Declaration | UsingKind::Alias) {
                    assert!(reading.brought.contains(&using.name), "{text:?}");
                }
            }
        }
        assert!(read > 10_000, "{read} usings read");
    }

    #[test]
    fn scopes_around_a_scope_are_those_the_resolver_reads() {
        let code = [
            "a",
            "b",
            "ns",
            "::",
            ":",
            "",
            "_",
            "(anonymous namespace)",
            "<T>",
        ];
        let mut texts = RandomTexts(0x9e37_79b9_7f4a_7c15);
        for _ in 0..DIFFERENTIAL_CASES {
            let scope = texts.text(&code, &[" "], 8);
            let around: Vec<&str> = scopes_around(&scope).collect();
            assert_eq!(
                around,
                codegraph_resolve::cpp_type_aliases::scopes_within(&scope),
                "{scope:?}"
            );
        }
    }

    #[test]
    fn a_name_is_written_wherever_the_resolver_reads_it_as_a_word() {
        let code = [
            "Slice", "Slice", "a::Slice", "x", "_", "1", "::", ".", "(", "é", "Sliceé", "内Slice",
        ];
        let mut texts = RandomTexts(0x6a09_e667_f3bc_c908);
        let mut written = 0usize;
        for _ in 0..DIFFERENTIAL_CASES {
            let text = texts.text(&code, &NOISE, 10);
            for name in ["Slice", "a::Slice"] {
                if !codegraph_resolve::name_matcher::writes_word(&text, name) {
                    continue;
                }
                written += 1;
                assert!(writes_name(&text, name), "{text:?} {name}");
                assert!(writes_path(&text, name), "{text:?} {name}");
                assert!(
                    name_offsets(&text, name).next().is_some(),
                    "{text:?} {name}"
                );
                if name == "Slice" {
                    assert!(identifiers(&text).any(|word| word == name), "{text:?}");
                    assert!(mentions(&text, &[name.to_string()].into()), "{text:?}");
                }
            }
        }
        assert!(written > 10_000, "{written} written");
    }

    #[test]
    fn a_text_s_resolver_code_is_each_line_as_receiver_inference_reads_it_in_place() {
        let code = [
            "it", "Iterator", "x", " ", ";", "=", "(", ")", "{", "}", "<", ">", "*",
        ];
        let seeds = open_seeds(&["Iterator"]);
        let mut texts = RandomTexts(0xbb67_ae85_84ca_a73b);
        for _ in 0..DIFFERENTIAL_CASES {
            let text = texts.text(&code, &NOISE, 18);
            let read = seeds.test_text(&text, &["Iterator"]);
            let ours = &read.resolver_code(&["Iterator"], &seeds.open).text;
            assert_eq!(ours.len(), text.len(), "{text:?}");
            let theirs = codegraph_resolve::name_matcher::cpp_code_lines(&text);
            let lines: Vec<&str> = ours.split('\n').collect();
            assert_eq!(lines.len(), theirs.len(), "{text:?}");
            for (line, theirs) in lines.iter().zip(&theirs) {
                let theirs = theirs.as_deref().unwrap_or_default();
                assert!(line.starts_with(theirs), "{text:?}");
                assert!(
                    line[theirs.len()..].bytes().all(|byte| byte == b' '),
                    "{text:?}"
                );
            }
        }
    }

    #[test]
    fn a_receiver_is_given_every_declared_type_receiver_inference_reads() {
        // A declaration's parts, each with noise around it; any part may be
        // left out, and other code may come before or after.
        let parts: [&[&str]; 8] = [
            &[
                "", "x; ", "for (", "void f(", "return ", "Box<", "a, ", "}", "{ ", "static ",
                "auto ",
            ],
            &[
                "",
                "const ",
                "struct ",
                "typename ",
                "unsigned ",
                "volatile ",
            ],
            &[
                "",
                "ns::",
                "inner::",
                "ns::inner::",
                "::",
                "::ns::inner::",
                "::ns::inner:: ",
                "::ns:: inner::",
                "ns :: inner :: ",
                "Box<int>::",
                "std::vector<",
            ],
            &["Iterator", "Iterator", "Iterator", "Iterato", "Iteratorx"],
            &[
                "", "*", "&", " *", "* const ", "&&", ">", "> *", "<int>", "<int> ",
            ],
            &[" ", "", "\t", "\u{a0}"],
            &["it", "it", "it", "x, it", "it2"],
            &[
                ";",
                " = x;",
                ",",
                ")",
                "{",
                "(",
                "[",
                "",
                " :",
                " : xs)",
                "= Make();",
            ],
        ];
        let noise: Vec<&str> = NOISE
            .iter()
            .copied()
            .filter(|atom| !atom.contains('\n'))
            .collect();
        let mut seeds = Seeds::default();
        seeds
            .targets
            .entry("Iterator".to_string())
            .or_default()
            .push(target("ns::inner::Iterator", "ns/inner/iter2.h"));
        let mut texts = RandomTexts(0x3c6e_f372_fe94_f82b);
        let pick = |texts: &mut RandomTexts, atoms: &[&str]| {
            atoms[usize::try_from(texts.next()).unwrap_or(0) % atoms.len()].to_string()
        };
        let mut declared = 0usize;
        for _ in 0..DIFFERENTIAL_CASES {
            let mut line = String::new();
            for part in parts {
                line.push_str(&pick(&mut texts, part));
                if texts.next().is_multiple_of(4) {
                    line.push_str(&pick(&mut texts, &noise));
                }
            }
            let Some(Some(code_line)) = codegraph_resolve::name_matcher::cpp_code_lines(&line)
                .into_iter()
                .next()
            else {
                continue;
            };
            let Some(normalized) =
                codegraph_resolve::name_matcher::cpp_declared_type_on_line(&code_line, "it")
            else {
                continue;
            };
            let Some(segments) = cpp_type_segments(&normalized) else {
                continue;
            };
            if segments.last().map(String::as_str) != Some("Iterator") {
                continue;
            }
            declared += 1;
            // The lane gives the receiver a reading of the type on its line.
            let receivers = receivers_reading(&[line.as_str()], &seeds);
            let given = receivers.get("it").is_some_and(|given| {
                given.iter().any(|given| {
                    given.text == 0
                        && given.line == 1
                        && (given.readings.any
                            || given.readings.written.iter().any(|written| {
                                cpp_type_segments(written).as_ref() == Some(&segments)
                            }))
                })
            });
            assert!(given, "{line:?}: {normalized:?} {receivers:?}");
            // The file-level test reads the lookup there, from the text and
            // from its code as receiver inference reads it.
            let global = normalized.trim_start().starts_with("::");
            let read = seeds.test_text(&line, &["Iterator"]);
            let resolver_code = &read.resolver_code(&["Iterator"], &seeds.open).text;
            for view in [line.as_str(), resolver_code.as_str()] {
                let offsets: Vec<usize> = name_offsets(view, "Iterator").collect();
                // As the file-level test reads them, every reading of a
                // qualifier outside ASCII among them.
                let firsts = qualified_firsts(view, &offsets, view.is_ascii());
                if segments.len() >= 2 && segments[segments.len() - 2] == "inner" {
                    assert!(
                        writes_namespace_path(view, "inner", "Iterator").path,
                        "{line:?}: {normalized:?}"
                    );
                }
                // `::name` reads by its tail, `::a::name` through `a`.
                if global && segments.len() == 1 {
                    assert!(firsts.is_none(), "{line:?}: {normalized:?}");
                } else if segments.len() >= 2 {
                    assert!(
                        firsts
                            .as_ref()
                            .is_none_or(|firsts| firsts.contains(segments[0].as_str())),
                        "{line:?}: {normalized:?} {firsts:?}"
                    );
                } else if firsts.is_some() {
                    assert!(
                        offsets.iter().any(|&at| written_alone(view.as_bytes(), at)),
                        "{line:?}: {normalized:?}"
                    );
                }
            }
        }
        assert!(declared > 5_000, "{declared} declared");
    }

    /// `a_receiver_is_given_every_declared_type_receiver_inference_reads`
    /// for a type written glued to a word outside ASCII, which receiver
    /// inference reads from inside the word: its declarator pattern's
    /// `[A-Za-z_][\w:]*` has no left boundary (`Größe` of `ÖGröße* it`, of
    /// `é1Größe* it`), nor has the range-`for` type's ASCII
    /// `[A-Za-z_][0-9A-Za-z_:]*` (`ns::Iterator` of `xé1ns::Iterator* it :`,
    /// `Iterator` alone of `xé12::Iterator* it :`). The lane gives the
    /// receiver a reading of each such type, and the file-level test reads
    /// the lookup there.
    #[test]
    fn a_type_receiver_inference_reads_from_inside_a_word_is_given_to_its_receiver() {
        let parts: [&[&str]; 7] = [
            &["", "x; ", "for (", "void f(", "const ", "{ "],
            &[
                "", "", "ns::", "xé1ns::", "xé12::", "·1ns::", "é1ns::", "内ns::", "ns::é1",
            ],
            &["", "Ö", "内", "é1", "x·1", "é", "Ö1", "xé1", "·1"],
            &["Größe", "Iterator"],
            &["* ", "& ", " ", "* const ", "*"],
            &["it"],
            &[";", " = x;", ")", ",", " : xs)", " :"],
        ];
        let mut seeds = Seeds::default();
        for (name, qualified) in [("Größe", "ns::Größe"), ("Iterator", "ns::Iterator")] {
            seeds
                .targets
                .entry(name.to_string())
                .or_default()
                .push(target(qualified, "ns/iter.h"));
        }
        let mut texts = RandomTexts(0x2f8b_c3d1_7e65_a049);
        let pick = |texts: &mut RandomTexts, atoms: &[&str]| {
            atoms[usize::try_from(texts.next()).unwrap_or(0) % atoms.len()].to_string()
        };
        let (mut declared, mut inside) = (0usize, 0usize);
        for _ in 0..DIFFERENTIAL_CASES / 5 {
            let mut line = String::new();
            for part in parts {
                line.push_str(&pick(&mut texts, part));
            }
            let Some(Some(code_line)) = codegraph_resolve::name_matcher::cpp_code_lines(&line)
                .into_iter()
                .next()
            else {
                continue;
            };
            let Some(normalized) =
                codegraph_resolve::name_matcher::cpp_declared_type_on_line(&code_line, "it")
            else {
                continue;
            };
            let Some(segments) = cpp_type_segments(&normalized) else {
                continue;
            };
            let Some(last) = segments
                .last()
                .map(String::as_str)
                .filter(|last| seeds.targets.contains_key(*last))
            else {
                continue;
            };
            declared += 1;
            // Read from inside a word: a word character right before it.
            let first = segments[0].as_str();
            inside += usize::from(
                line.find(segments.join("::").as_str())
                    .and_then(|at| line[..at].chars().next_back())
                    .is_some_and(|c| c.is_alphanumeric() || c == '_'),
            );
            let receivers = receivers_reading(&[line.as_str()], &seeds);
            let given =
                receivers.get("it").is_some_and(|given| {
                    given.iter().any(|given| {
                        given.readings.any
                            || given.readings.written.iter().any(|written| {
                                cpp_type_segments(written).as_ref() == Some(&segments)
                            })
                    })
                });
            assert!(given, "{line:?}: {normalized:?} {receivers:?}");
            assert!(
                mentions(&line, &[last.to_string()].into()),
                "{line:?}: {normalized:?}"
            );
            let offsets: Vec<usize> = name_offsets(&line, last).collect();
            assert!(!offsets.is_empty(), "{line:?}: {normalized:?}");
            let firsts = qualified_firsts(&line, &offsets, line.is_ascii());
            if segments.len() >= 2 {
                assert!(
                    firsts.as_ref().is_none_or(|firsts| firsts.contains(first)),
                    "{line:?}: {normalized:?} {firsts:?}"
                );
            } else if firsts.is_some() {
                assert!(
                    offsets.iter().any(|&at| written_alone(line.as_bytes(), at)),
                    "{line:?}: {normalized:?} {firsts:?}"
                );
            }
        }
        assert!(
            declared > 2_500 && inside > 2_000,
            "{declared} declared, {inside} read from inside a word"
        );
    }

    #[test]
    fn a_receiver_begun_above_is_given_what_receiver_inference_joins_for_it() {
        // A declaration whose type one line opens and a later one ends with
        // the name: each part may be left out, noise (line ends included)
        // may come after any.
        let parts: [&[&str]; 9] = [
            &[
                "",
                "x; ",
                "void f(",
                "static ",
                "const ",
                "a, ",
                "{ ",
                "struct B { ",
            ],
            &[
                "std::unique_ptr<",
                "std::vector<std::unique_ptr<",
                "std::map<int, ",
                "Box<",
                "std::shared_ptr<const ",
                "std::unique_ptr<\n",
                "",
            ],
            &[
                "",
                "ns::",
                "ns::inner::",
                "::ns::inner::",
                "::ni::",
                "ni::",
                "inner::",
                "::",
                "ns :: ",
            ],
            &["\n", "\n\n", "  // c\n", "\r\n", "\n  ", ""],
            &["", "inner::", "::", "ns::inner::", "::inner::"],
            &["Iterator", "Iterator", "Iterato", "Iterator,\n D"],
            &[">", ">>", "*>", "> *", ">&", ", D>", "> const", ">\n", ""],
            &[" ", "", "\t", "\n  "],
            &["it;", "it = x;", "x, it;", "it)", "it,", "it {", "it2;"],
        ];
        let mut seeds = Seeds::default();
        seeds
            .targets
            .entry("Iterator".to_string())
            .or_default()
            .push(target("ns::inner::Iterator", "ns/inner/iter2.h"));
        let mut texts = RandomTexts(0x510e_527f_ade6_82d1);
        let pick = |texts: &mut RandomTexts, atoms: &[&str]| {
            atoms[usize::try_from(texts.next()).unwrap_or(0) % atoms.len()].to_string()
        };
        let mut joined_read = 0usize;
        for _ in 0..DIFFERENTIAL_CASES {
            let mut text = String::new();
            for part in parts {
                text.push_str(&pick(&mut texts, part));
                if texts.next().is_multiple_of(4) {
                    text.push_str(&pick(&mut texts, &NOISE));
                }
            }
            let lines = resolver_code_lines(&text);
            let mut receivers = None;
            for (index, line) in lines.iter().enumerate() {
                // Where receiver inference's scan reads the lines above: the
                // line's own declarators read nothing for the name.
                if !codegraph_resolve::name_matcher::writes_word(line, "it")
                    || codegraph_resolve::name_matcher::cpp_declared_type_on_line(line, "it")
                        .is_some()
                {
                    continue;
                }
                let Some(joined) =
                    codegraph_resolve::name_matcher::cpp_declaration_text_begun_above(
                        &lines, index, "it",
                    )
                else {
                    continue;
                };
                if codegraph_resolve::name_matcher::cpp_declared_type_on_line(&joined, "it")
                    .is_none()
                {
                    continue;
                }
                // What the lane reads of that text on one line, which the
                // line differential above holds to receiver inference's
                // reading, it reads for the name on its own line.
                let alone: Vec<Arc<Readings>> = receivers_reading(&[joined.as_str()], &seeds)
                    .remove("it")
                    .into_iter()
                    .flatten()
                    .map(|given| given.readings)
                    .collect();
                if alone.is_empty() {
                    continue;
                }
                joined_read += 1;
                let receivers =
                    receivers.get_or_insert_with(|| receivers_reading(&[text.as_str()], &seeds));
                let line_number = i64::try_from(index + 1).unwrap_or(i64::MAX);
                let mut read = Readings::default();
                for given in receivers.get("it").into_iter().flatten() {
                    if given.text == 0 && given.line == line_number {
                        read.add(&given.readings);
                    }
                }
                for reading in &alone {
                    assert!(
                        read.any || (!reading.any && reading.written.is_subset(&read.written)),
                        "{text:?} line {line_number}: {joined:?} {reading:?} {read:?}"
                    );
                }
            }
        }
        assert!(joined_read > 5_000, "{joined_read} joined");
    }

    #[test]
    fn a_text_s_brackets_balance_as_its_code_s_do() {
        let code = ["(", ")", "[", "]", "{", "}", "x", "Slice", "1", "u8", "L"];
        let mut texts = RandomTexts(0x7137_4491_23ef_65cd);
        let mut unbalanced = 0usize;
        for _ in 0..DIFFERENTIAL_CASES {
            let text = texts.text(&code, &NOISE, 16);
            let balanced = brackets_balance(&code_text(&text));
            unbalanced += usize::from(!balanced);
            assert_eq!(code_brackets_balance(&text), balanced, "{text:?}");
        }
        assert!(unbalanced > 10_000, "{unbalanced} unbalanced");
    }

    /// [`name_offsets`] and [`writes_path`] find a name where a search from
    /// the left finds it, each match after the one before it, written whole:
    /// over texts of many thousands of bytes, names that overlap themselves,
    /// and characters outside ASCII.
    #[test]
    fn a_name_is_found_whole_where_a_search_from_the_left_finds_it() {
        let code = [
            "aa",
            "a",
            "Slice",
            "SliceSlice",
            "::",
            "a::a",
            "_",
            "9",
            " ",
            "\n",
            "\u{e9}",
            "(",
            "x",
        ];
        let needles = ["aa", "a", "Slice", "SliceS", "::", "a::a", "\u{e9}a", "ceS"];
        let mut texts = RandomTexts(0x6a09_e667_f3bc_c908);
        let is_name = |byte: u8| byte == b'_' || byte.is_ascii_alphanumeric();
        let (mut found, mut long) = (0usize, 0usize);
        for case in 0..2_000 {
            let text = texts.text(&code, &NOISE, if case % 2 == 0 { 6_000 } else { 40 });
            long += usize::from(text.len() > 8_192);
            let bytes = text.as_bytes();
            for needle in needles {
                // From the left, each match after the one before it.
                let mut matches = Vec::new();
                let mut at = 0usize;
                while at + needle.len() <= text.len() {
                    if text.is_char_boundary(at) && text[at..].starts_with(needle) {
                        matches.push(at);
                        at += needle.len();
                    } else {
                        at += 1;
                    }
                }
                // Whole: no name byte right after, none right before but
                // where the resolver starts a name past digits.
                let whole: Vec<usize> = matches
                    .into_iter()
                    .filter(|&at| {
                        name_starts_at(bytes, at)
                            && bytes
                                .get(at + needle.len())
                                .is_none_or(|&byte| !is_name(byte))
                    })
                    .collect();
                found += whole.len();
                assert_eq!(
                    name_offsets(&text, needle).collect::<Vec<_>>(),
                    whole,
                    "{needle:?} in {text:?}"
                );
                assert_eq!(writes_path(&text, needle), !whole.is_empty(), "{needle:?}");
            }
        }
        assert!(
            found > 100_000 && long > 500,
            "{found} found, {long} long texts"
        );
    }

    /// [`matches_in`] finds what `match_indices` does with windows of any
    /// size, matches across their ends and characters outside ASCII among
    /// them.
    #[test]
    fn a_search_a_window_at_a_time_finds_what_one_over_the_text_does() {
        let code = [
            "aa",
            "a",
            "ab",
            "b",
            "\u{e9}",
            "\u{1f600}",
            " ",
            "::",
            "aab",
        ];
        let needles = [
            "",
            "a",
            "aa",
            "aaa",
            "ab",
            "aab",
            "\u{e9}a",
            "a\u{1f600}",
            "b::a",
            "zz",
        ];
        let mut texts = RandomTexts(0x3c6e_f372_fe94_f82b);
        let mut found = 0usize;
        for case in 0..20_000 {
            let text = texts.text(&code, &[], if case % 8 == 0 { 400 } else { 30 });
            for needle in needles {
                let want: Vec<usize> = text.match_indices(needle).map(|(at, _)| at).collect();
                found += want.len();
                for window in [1, 2, 3, 5, 8, 64] {
                    assert_eq!(
                        matches_in(&text, needle, window).collect::<Vec<_>>(),
                        want,
                        "{needle:?} in {text:?}, windows of {window}"
                    );
                }
                assert_eq!(matches_of(&text, needle).collect::<Vec<_>>(), want);
            }
        }
        assert!(found > 1_000_000, "{found} found");
    }

    /// [`TestText::balanced`] tells a text as its counts of each bracket and,
    /// when they disagree, its code ([`code_brackets_balance`]) do, over
    /// texts long and short.
    #[test]
    fn a_text_is_balanced_as_its_bracket_counts_and_its_code_tell() {
        let code = [
            "(", ")", "[", "]", "{", "}", "x", "Slice", "\"(\"", "')'", "/* { */",
        ];
        let mut texts = RandomTexts(0x2b99_0ab4_6e3c_d571);
        let mut unbalanced = 0usize;
        for case in 0..DIFFERENTIAL_CASES / 10 {
            let text = texts.text(&code, &NOISE, if case % 4 == 0 { 2_000 } else { 24 });
            let mut depths = [0i64; 3];
            for byte in text.bytes() {
                match byte {
                    b'(' => depths[0] += 1,
                    b')' => depths[0] -= 1,
                    b'[' => depths[1] += 1,
                    b']' => depths[1] -= 1,
                    b'{' => depths[2] += 1,
                    b'}' => depths[2] -= 1,
                    _ => {}
                }
            }
            let want = depths == [0; 3] || code_brackets_balance(&text);
            unbalanced += usize::from(!want);
            assert_eq!(
                Seeds::default().test_text(&text, &[]).balanced(),
                want,
                "{text:?}"
            );
        }
        assert!(unbalanced > 1_000, "{unbalanced} unbalanced");
    }

    /// [`OpenNames::written_in`] tells a text as its words and its odd names
    /// do: an open identifier is written where it is one of the text's words
    /// ([`identifiers`]), one that is none where [`writes_name`] finds it,
    /// for few names and many, some of the set's own removed.
    #[test]
    fn a_text_writes_an_open_name_where_one_of_its_words_is_one() {
        let pool = [
            "Slice",
            "PinnableSlice",
            "S",
            "_S",
            "S9",
            "Iterator",
            "a::Slice",
            "operator()",
            "x",
            "Slice2",
        ];
        let code = [
            "Slice", "Pinnable", "S", "_", "9", "x", "::", "a", "operator", "()", "2", "\u{e9}",
            ".",
        ];
        let mut texts = RandomTexts(0x51f0_6c3e_9a27_b48d);
        let mut pick = |len: usize| usize::try_from(texts.next()).unwrap_or(0) % len;
        let mut cases = RandomTexts(0x0c4d_9e21_7f36_a5b8);
        let (mut written, mut many) = (0usize, 0usize);
        for _ in 0..DIFFERENTIAL_CASES / 10 {
            let mut parts = Vec::new();
            for _ in 0..1 + pick(2) {
                let mut part: HashSet<String> = HashSet::new();
                for _ in 0..1 + pick(12) {
                    part.insert(pool[pick(pool.len())].to_string());
                }
                if pick(3) == 0 {
                    for at in 0..pick(12) {
                        part.insert(format!("N{at}"));
                    }
                }
                parts.push(Arc::new(part));
            }
            let removed: HashSet<String> = (0..pick(3))
                .map(|_| pool[pick(pool.len())].to_string())
                .collect();
            let open = OpenNames {
                parts,
                removed: Arc::new(removed),
                odd: std::sync::OnceLock::new(),
            };
            many += usize::from(
                open.iter().filter(|name| is_identifier(name)).count() > SCOPES_COMPARED,
            );
            for _ in 0..4 {
                let text = cases.text(&code, &NOISE, 24);
                let want = identifiers(&text).any(|word| open.contains(word))
                    || open
                        .iter()
                        .filter(|name| !is_identifier(name))
                        .any(|name| writes_name(&text, name));
                written += usize::from(want);
                assert_eq!(open.written_in(&text), want, "{text:?} {open:?}");
            }
        }
        assert!(
            written > 5_000 && many > 500,
            "{written} written, {many} with many names"
        );
    }

    /// A name receiver inference reads past digits right after a character
    /// outside ASCII (`Größe` of `é1Größe`, `a::Slice` of `é1a::Slice`,
    /// `Slice` of `x·1Slice`) is written there, an identifier or not, by
    /// [`writes_name`] and by an open set's [`OpenNames::written_in`]; one
    /// past a digit that follows ASCII or another name byte is not.
    #[test]
    fn a_name_read_past_digits_after_a_character_outside_ascii_is_written() {
        let samples = [
            ("é1Größe* g;", "Größe", true),
            ("é1a::Slice* s;", "a::Slice", true),
            ("x·1Slice* s;", "Slice", true),
            ("é12Slice s;", "Slice", true),
            ("1Slice* s;", "Slice", false),
            ("x 1Slice", "Slice", false),
            ("é1xSlice", "Slice", false),
        ];
        for (text, name, written) in samples {
            assert_eq!(writes_name(text, name), written, "{name:?} in {text:?}");
            let open = OpenNames::from([name.to_string()].into_iter().collect::<HashSet<String>>());
            assert_eq!(open.written_in(text), written, "{name:?} in {text:?}");
        }
    }

    #[test]
    fn the_file_test_reads_every_reference_the_extractor_makes_through_a_seed() {
        let code = [
            "Slice",
            "Slice",
            "Make",
            "x",
            "ns",
            ".",
            "->",
            "::",
            "(",
            ")",
            ";",
            " ",
            "{",
            "}",
            "<",
            ">",
            ",",
            "int",
            "Slice::Make()",
            "x.Slice",
            "p->Slice",
            "Slice<int>::Make",
            "a::Slice",
            "class D : public ",
            "class D : public ",
            "\n",
        ];
        let members: BTreeSet<String> = ["Make".to_string()].into();
        // Four runs of a quarter of the cases each, on threads of their own:
        // a parse a case.
        let run = |seed: u64| {
            let mut texts = RandomTexts(seed);
            let (mut through, mut bases) = (0usize, 0usize);
            for _ in 0..DIFFERENTIAL_CASES / 4 {
                let text = format!("void f() {{\n{}\n}}\n", texts.text(&code, &NOISE, 14));
                // A `#define` past code on its line, which no preprocessor
                // reads as a directive, the parser takes in and reads past a
                // `//` the lane reads as a comment: a known gap, left out.
                if text.lines().any(|line| {
                    line.find("#define")
                        .is_some_and(|at| !line[..at].trim().is_empty())
                }) {
                    continue;
                }
                let extracted =
                    codegraph_extract::engine::extract_source("w.cc", &text, Some(Language::Cpp));
                let code_view = code_text(&text);
                for reference in &extracted.unresolved_references {
                    let name = reference.reference_name.as_str();
                    if !identifiers(name).any(|word| word == "Slice") {
                        continue;
                    }
                    if reference.reference_kind == EdgeKind::Extends {
                        // A base the lane reads at its column, when it names the
                        // reference's base, is the path the reference writes.
                        bases += 1;
                        if let Some(written) = base_written_at(&text, reference.line, reference.col)
                            .filter(|written| base_name(written) == base_name(name))
                        {
                            let squashed: String =
                                strip_template_arguments(name).split_whitespace().collect();
                            assert_eq!(written, squashed, "{text:?} {name}");
                        }
                        continue;
                    }
                    // Next to a member access, or a qualifier of a member's name
                    // (or of one the site test can't read): the site test reads it
                    // by its name, so the own text and its code write it so. A
                    // name no member access or qualified name writes is none it
                    // reads ([`Seeds::refs_may_change`]).
                    if !name.contains("operator")
                        && name.contains(['(', ')', '[', ']', '{', '}', ';', '"', '\'', '\n'])
                    {
                        continue;
                    }
                    let bytes = name.as_bytes();
                    let read_through = name_offsets(name, "Slice").any(|at| {
                        let after = &name[at + "Slice".len()..];
                        let member = after.strip_prefix("::").map(|rest| {
                            identifiers(rest).next().is_none_or(|next| {
                                members.contains(next) || !rest.starts_with(next)
                            })
                        });
                        (at > 0 && bytes[at - 1] == b'.')
                            || name[..at].ends_with("->")
                            || after.starts_with('.')
                            || after.starts_with("->")
                            || member == Some(true)
                    });
                    if !read_through {
                        continue;
                    }
                    through += 1;
                    // The own text, and its code, write it so, or leave a
                    // bracket unclosed, past which the parser reads on.
                    for view in [text.as_str(), code_view.as_str()] {
                        let offsets: Vec<usize> = name_offsets(view, "Slice").collect();
                        assert!(
                            writes_seed_through(view, "Slice", &members, &offsets)
                                || (!offsets.is_empty() && !brackets_balance(&code_view)),
                            "{text:?} {name}"
                        );
                    }
                }
            }
            (through, bases)
        };
        let (through, bases) = std::thread::scope(|scope| {
            let runs: Vec<_> = [
                0xa54f_f53a_5f1d_36f1_u64,
                0x510e_527f_ade6_82d1,
                0x9b05_688c_2b3e_6c1f,
                0x1f83_d9ab_fb41_bd6b,
            ]
            .into_iter()
            .map(|seed| scope.spawn(move || run(seed)))
            .collect();
            runs.into_iter()
                .map(|run| run.join().expect("differential run"))
                .fold((0, 0), |(a, b), (c, d)| (a + c, b + d))
        });
        assert!(
            through > 1_000 && bases > 50,
            "{through} through, {bases} bases"
        );
    }

    /// Steps of the file-level test over one walker in `zzz` that writes `n`
    /// names qualified through `n` namespaces `a{i}`, each holding an
    /// unchanged `Iterator` a header declares, when `ns::inner::Iterator`
    /// came: the file is left alone. With `refs`, the steps of reading its
    /// stored references `a{i}::Iterator::Make` instead.
    fn qualifier_steps(n: usize, refs: bool) -> usize {
        let mut seeds = Seeds::default();
        seeds
            .targets
            .entry("Iterator".to_string())
            .or_default()
            .push(target("ns::inner::Iterator", "ns/inner/iter2.h"));
        let namesakes: Vec<String> = (0..n).map(|i| format!("a{i}::Iterator")).collect();
        let namesakes: Vec<(&str, &str)> = namesakes
            .iter()
            .map(|qualified| (qualified.as_str(), "h/a.h"))
            .collect();
        let lookups = lookups(&namesakes);
        let mut text = String::from("#include \"h/a.h\"\nnamespace zzz {\nvoid Walk() {\n");
        for i in 0..n {
            if refs {
                text.push_str(&format!("  a{i}::Iterator::Make();\n"));
            } else {
                text.push_str(&format!("  a{i}::Iterator* p{i} = nullptr;\n"));
            }
        }
        text.push_str("}\n}  // namespace zzz\n");
        let last = i64::try_from(n).unwrap_or(i64::MAX) + 5;
        let span = |id: &str, kind: NodeKind, name: &str, qualified: &str, lines: (i64, i64)| {
            codegraph_store::queries::NodeNamesSpan {
                id: id.to_string(),
                kind,
                name: name.to_string(),
                qualified_name: qualified.to_string(),
                start_line: lines.0,
                end_line: lines.1,
            }
        };
        let own = vec![
            span("file:w.cc", NodeKind::File, "w.cc", "w.cc", (1, last)),
            span(
                "function:w",
                NodeKind::Function,
                "Walk",
                "zzz::Walk",
                (3, last - 1),
            ),
        ];
        STEPS.with(|steps| steps.set(0));
        if refs {
            let stored: Vec<codegraph_store::queries::StoredRefName> = (0..n)
                .map(|i| codegraph_store::queries::StoredRefName {
                    site: codegraph_store::queries::ReferenceSite {
                        from_node_id: "function:w".to_string(),
                        line: i64::try_from(i).unwrap_or(i64::MAX) + 4,
                        col: 2,
                    },
                    reference_name: format!("a{i}::Iterator::Make"),
                    reference_kind: EdgeKind::Calls,
                })
                .collect();
            let read = seeds.test_text(&text, &["Iterator"]);
            assert!(!seeds.refs_may_change(&lookups, "w.cc", &[&read], &own, &stored));
        } else {
            let tests = seeds.name_tests(&lookups);
            let nodes: HashMap<String, Vec<codegraph_store::queries::NodeNamesSpan>> =
                [("w.cc".to_string(), own)].into();
            assert_eq!(
                seeds.file_test(&lookups, &tests, &["w.cc"], &[text.as_str()], &nodes),
                FileTest::Unchanged
            );
        }
        STEPS.with(std::cell::Cell::get)
    }

    #[test]
    fn a_text_is_read_once_for_the_qualifiers_it_writes() {
        for refs in [false, true] {
            let (half, whole) = (qualifier_steps(500, refs), qualifier_steps(1000, refs));
            // Twice the qualifiers: about twice the steps.
            assert!(
                whole <= half * 5 / 2,
                "{half} steps for 500 qualifiers, {whole} for 1000 (stored references: {refs})"
            );
        }
    }

    /// [`qualified_writing`] as it read each writing back on its own: the
    /// account its taking an earlier writing's reading is held to.
    fn qualified_writing_alone<'t>(
        text: &'t str,
        offsets: &[usize],
        reading: Reading,
    ) -> Option<BTreeSet<&'t str>> {
        let bytes = text.as_bytes();
        let back = |at: usize| back_space(text, at);
        let mut firsts = BTreeSet::new();
        // A block comment ending right before may hide a `::`.
        let comment_ends = |at: usize| at >= 2 && &bytes[at - 2..at] == b"*/";
        for &at in offsets {
            let mut cursor = back(at);
            let mut first: Option<&str> = None;
            // A reading may begin at any `::` white space parts from the name
            // before it: receiver inference's declarator pattern reads
            // qualifiers written with no white space around their `::`s
            // (`[A-Za-z_][\w:]*`, so `b` begins `a :: b::name`), and a name
            // white space parts from a `::` may be a keyword before a global
            // one (`struct ::name`). Each such reading's first segment counts.
            // Where the segment right of the next `::` begins.
            let mut right = at;
            loop {
                if comment_ends(cursor) {
                    return None;
                }
                if cursor < 2 || &bytes[cursor - 2..cursor] != b"::" {
                    break;
                }
                let before = back(cursor - 2);
                if comment_ends(before) || (before > 0 && bytes[before - 1] == b'>') {
                    return None;
                }
                let name = name_before(text, before, reading);
                let named = name.is_some();
                let spaced_left = before != cursor - 2;
                if !named || spaced_left || cursor != right {
                    match first {
                        Some(first) => {
                            firsts.insert(first);
                        }
                        // `::name` reads by its tail; `name` past `:: ` alone.
                        None if !named || spaced_left => return None,
                        None => {}
                    }
                    if !named {
                        break;
                    }
                }
                let start = name.unwrap_or(before);
                first = Some(&text[start..before]);
                right = start;
                cursor = back(start);
            }
            firsts.extend(first);
        }
        Some(firsts)
    }

    #[test]
    fn a_text_s_qualified_writings_read_back_once_are_those_read_one_by_one() {
        // Seeds qualifying seeds, through other names, with white space and
        // comments around their `::`s, globals and templates' members.
        let code = [
            "Slice", "Slice::", "Slice::", "Slice ::", "Slice:: ", "ns::", "ns ::", "a::", "a",
            " ", "\t", "\n", "\u{a0}", ";", "é", "struct ", "/*c*/", "Box<T>::", "::",
        ];
        let mut texts = RandomTexts(0x6c62_272e_07bb_0142);
        let (mut read, mut chained) = (0usize, 0usize);
        for _ in 0..DIFFERENTIAL_CASES {
            let text = texts.text(&code, &[], 24);
            let offsets: Vec<usize> = name_offsets(&text, "Slice").collect();
            let alone = qualified_writing_alone(&text, &offsets, Reading::Words);
            assert_eq!(qualified_writing(&text, &offsets), alone, "{text:?}");
            assert_eq!(
                qualified_writing_by(&text, &offsets, Reading::Ascii),
                qualified_writing_alone(&text, &offsets, Reading::Ascii),
                "{text:?}"
            );
            read += usize::from(alone.as_ref().is_some_and(|firsts| !firsts.is_empty()));
            // A writing a seed qualifies, which reaches the seed's.
            chained += usize::from(
                alone.is_some()
                    && offsets.windows(2).any(|pair| {
                        text[pair[0] + "Slice".len()..pair[1]]
                            .chars()
                            .all(|c| c == ':' || c.is_whitespace())
                            && text[pair[0]..pair[1]].contains("::")
                    }),
            );
        }
        assert!(
            read > DIFFERENTIAL_CASES / 10 && chained > DIFFERENTIAL_CASES / 20,
            "{read} texts read, {chained} with a seed qualifying the seed"
        );
    }

    #[test]
    fn a_text_s_qualified_writings_are_read_back_once_however_many_names_they_qualify() {
        // `n` writings of the seed qualifying each other, the chain after
        // 64,000 bytes of white space (a block comment in the code views),
        // and one with white space after each `::`: every writing's reading
        // back reaches the chain's start.
        let chain = |n: usize| {
            format!(
                "void W() {{\n  {}Iterator* a;\n}}\n",
                "Iterator::".repeat(n - 1)
            )
        };
        let led = |n: usize| {
            format!(
                "void W() {{\n{}{}Iterator* a;\n}}\n",
                " ".repeat(64_000),
                "Iterator::".repeat(n - 1)
            )
        };
        let spaced = |n: usize| {
            format!(
                "void W() {{\n  {}Iterator* a;\n}}\n",
                "Iterator:: ".repeat(n - 1)
            )
        };
        let steps = |text: &str| {
            let offsets: Vec<usize> = name_offsets(text, "Iterator").collect();
            STEPS.with(|steps| steps.set(0));
            let firsts: Option<Vec<String>> = qualified_writing(text, &offsets)
                .map(|firsts| firsts.into_iter().map(str::to_string).collect());
            (STEPS.with(std::cell::Cell::get), firsts)
        };
        for (label, shape) in [
            ("chain", &chain as &dyn Fn(usize) -> String),
            ("led", &led),
            ("spaced", &spaced),
        ] {
            let (half, firsts) = steps(&shape(1_000));
            assert_eq!(firsts, Some(vec!["Iterator".to_string()]), "{label}");
            let text = shape(2_000);
            let (whole, firsts) = steps(&text);
            assert_eq!(firsts, Some(vec!["Iterator".to_string()]), "{label}");
            assert!(
                whole <= half * 5 / 2 && whole <= text.len() * 4,
                "{label}: {half} steps for 1000 writings, {whole} for 2000 ({} bytes)",
                text.len()
            );
        }
    }

    #[test]
    fn the_file_level_test_takes_steps_in_proportion_to_its_files_and_namesakes() {
        let (half, whole) = (file_test_steps(200), file_test_steps(400));
        // Twice the files, targets and namesakes: about twice the steps,
        // and a bounded number per file.
        assert!(
            whole <= half * 5 / 2,
            "{half} steps for 200, {whole} for 400"
        );
        // Each file's text is counted once more for its brackets (its
        // length, some 90 bytes).
        assert!(whole <= 400 * 160, "{whole} steps for 400");
    }

    #[test]
    fn a_chain_window_ends_where_the_resolver_stops_reading_the_chain() {
        let code: Vec<String> = [
            "void Holder::Run() {",
            "  item_->Touch();",
            "  f(box.item, g)->Next(); h();",
            "  box",
            "      .item",
            "      ->Touch();",
            "  out.append(key.data(), key.size());",
            "  a.Touch().b->Touch(x);",
            "  a.Touch(); b.Touch();",
            "  if (box.item) { box.item->Touch(); }",
        ]
        .iter()
        .map(|line| (*line).to_string())
        .collect();
        let words = |line: usize, col: usize, method: &str| -> Vec<String> {
            identifiers(&chain_window(&code, line, col, method))
                .map(str::to_string)
                .collect()
        };
        // A function's head ends at its body's `{`.
        assert_eq!(words(0, 5, "Run"), ["Holder", "Run"]);
        // A statement ends at its `;`.
        assert_eq!(words(1, 2, "Touch"), ["item_", "Touch"]);
        assert_eq!(words(8, 2, "Touch"), ["a", "Touch"]);
        // An argument list's contents are no receiver's; one the chain does
        // not open ends it.
        assert_eq!(words(2, 2, "Next"), ["f", "Next"]);
        assert_eq!(words(2, 4, "item"), ["box", "item"]);
        assert_eq!(words(6, 2, "append"), ["out", "append"]);
        assert_eq!(words(9, 6, "item"), ["box", "item"]);
        // A chain runs on over the lines below, four at most.
        assert_eq!(words(3, 2, "Touch"), ["box", "item", "Touch"]);
        // Up to the last time the method is named.
        assert_eq!(words(7, 2, "Touch"), ["a", "Touch", "b", "Touch"]);
        assert_eq!(words(2, 26, "h"), ["h"]);
    }

    #[test]
    fn a_data_member_seed_is_read_where_a_chain_reads_it_as_an_object() {
        let code: Vec<String> = [
            "  item_->Touch();",
            "  iter_->user_key();",
            "  user_key (x).Touch();",
            "  box.user_key.Touch();",
            "  user_key[0].Touch();",
            "  this->user_key();",
            "  user_key.user_key();",
        ]
        .iter()
        .map(|line| (*line).to_string())
        .collect();
        // Whether each time `seed` is written in the reference's window it
        // is read as an object.
        let reads = |line: usize, seed: &str, method: &str| -> Vec<bool> {
            let window = chain_window(&code, line, 2, method);
            identifiers(&window)
                .filter(|word| *word == seed)
                .map(|word| read_as_object(&window, word, method))
                .collect()
        };
        assert_eq!(reads(0, "item_", "Touch"), [true]);
        // The method called, and a call: no object.
        assert_eq!(reads(1, "user_key", "user_key"), [false]);
        assert_eq!(reads(2, "user_key", "Touch"), [false]);
        assert_eq!(reads(5, "user_key", "user_key"), [false]);
        // An object in a chain, and one a subscript follows.
        assert_eq!(reads(3, "user_key", "Touch"), [true]);
        assert_eq!(reads(4, "user_key", "Touch"), [true]);
        assert_eq!(reads(6, "user_key", "user_key"), [true, false]);
    }

    #[test]
    fn the_locals_a_seed_types_are_the_autos_and_loops_reading_it_and_so_on() {
        let text = [
            "void Run() {",
            "  auto a = box.Make();",
            "  auto b = a;",
            "  for (const auto& e : b.items()) {",
            "    Item c = Make();",
            "    auto d = Other();",
            "    auto f = c;",
            "    for (auto& g : d) {}",
            "  }",
            "  auto a = Make();",
            "}",
        ]
        .join("\n");
        let code = texts_code(&[text.as_str()]);
        let read = TextsRead::of(&code);
        let seeds: HashSet<String> = ["Make".to_string()].into();
        let locals: BTreeMap<&str, i64> = seeded_locals(&read, &seeds).into_iter().collect();
        // An `auto` reading the seed, one reading that local, a loop over
        // it, each from its own line; a declared type and what reads it are
        // no local's, nor an `auto` reading no seed.
        assert_eq!(locals, BTreeMap::from([("a", 2), ("b", 3), ("e", 4)]));
    }

    #[test]
    fn the_member_site_lane_reads_a_file_as_every_line_read_would() {
        let text = [
            "void Run() {",
            "  auto a = box.Make();",
            "  auto b = a,",
            "       c = before(Make());",
            "  for (const auto& e : b.items()) {",
            "    Item g = Make(); // auto",
            "    format(e); auto f = c;",
            "    for (auto& größe : f.Make()) { größe.Make(); }",
            "    auto h = [&](Item* x) { return x->Make(); };",
            "  }",
            "  forward(autos, Make);",
            "  auto a = Make<int>(",
            "      2);",
            "}",
        ]
        .join("\n");
        let code = texts_code(&[text.as_str()]);
        let every = TextsRead::of(&code);
        let statements = TextsRead::statements_of(&code);
        for seeds in [
            ["Make"].as_slice(),
            &["Make", "items", "x"],
            &["größe", "nothing"],
        ] {
            let seeds: HashSet<String> = seeds.iter().map(|seed| seed.to_string()).collect();
            let locals = seeded_locals(&every, &seeds);
            assert_eq!(seeded_locals(&statements, &seeds), locals, "{seeds:?}");
            let mut names: HashSet<&str> = seeds.iter().map(String::as_str).collect();
            names.extend(locals.keys().copied());
            let mut lines: Vec<usize> = names
                .iter()
                .flat_map(|name| every.lines_of[0].get(name).into_iter().flatten().copied())
                .collect();
            lines.sort_unstable();
            lines.dedup();
            assert_eq!(lines_writing(&code[0], &names), lines, "{seeds:?}");
        }
    }

    #[test]
    fn only_the_variables_after_an_auto_carry_their_initializers() {
        assert_eq!(auto_variables("  auto x = Make();"), Some(vec!["x"]));
        assert_eq!(
            auto_variables("  auto n = 0, b = Iterator();"),
            Some(vec!["n", "b"])
        );
        assert_eq!(
            auto_variables("  for (auto it = v.begin(), *const end = f(a, b); it;) {"),
            Some(vec!["it", "end"])
        );
        assert_eq!(
            auto_variables("  auto x = f(a, b); g(c, d);"),
            Some(vec!["x"])
        );
        assert_eq!(
            auto_variables("const auto& a = f(); auto* const b = g();"),
            Some(vec!["a", "b"])
        );
        assert_eq!(
            auto_variables("auto& [key, value] = *it;"),
            Some(vec!["key", "value"])
        );
        assert_eq!(
            auto_variables("auto f = [](Iterator* it) { it->Next(); };"),
            Some(vec!["f"])
        );
        assert_eq!(
            auto_variables("auto Walk(Iterator* it) -> int {"),
            Some(vec!["Walk"])
        );
        assert_eq!(auto_variables("decltype(auto) f = g();"), None);
        // A name outside ASCII is one word, as receiver inference reads it.
        assert_eq!(
            auto_variables("  auto größe_it = Iterator();"),
            Some(vec!["größe_it"])
        );
        assert_eq!(
            auto_variables("auto* ürsprung = new Iterator();"),
            Some(vec!["ürsprung"])
        );
        assert_eq!(
            auto_variables("auto 迭代器 = Make();"),
            Some(vec!["迭代器"])
        );
        assert_eq!(auto_variables("int n = 0;"), Some(Vec::new()));
        let seeds = open_seeds(&["Iterator"]);
        let receivers = receivers_reading(
            &[
                "void F() {\n  auto f = [](Iterator* it) { it->Next(); };\n  auto g = Make<Iterator>();\n  decltype(auto) h = [](Iterator* hit) {};\n}\n",
            ],
            &seeds,
        );
        let any = |name: &str| {
            receivers
                .get(name)
                .map(|given| given.iter().any(|given| given.readings.any))
        };
        // The lambda's parameter is declared with an open seed; the
        // variables right after `auto` are read for the seeds their
        // initializers write, looked up from their own lines.
        assert_eq!(any("it"), Some(true));
        assert_eq!(any("f"), Some(true));
        assert_eq!(any("g"), Some(true));
        for (name, line) in [("f", 2), ("g", 3)] {
            assert!(
                receivers[name]
                    .iter()
                    .all(|given| given.line == line && given.readings.declared_at == Some(line)),
                "{name} in {receivers:?}"
            );
        }
        // Past `decltype(auto)`, the declared names read as any.
        assert_eq!(any("hit"), Some(true));
    }

    #[test]
    fn an_auto_statement_runs_on_to_the_semicolon_that_ends_it() {
        let last = |text: &str| {
            let lines: Vec<String> = text.split('\n').map(str::to_string).collect();
            auto_statement_last(&lines, 0)
        };
        assert_eq!(last("auto it = Iterator();\nit.Next();"), 0);
        assert_eq!(last("auto it =\n    Iterator();\nit.Next();"), 1);
        // A `;` inside the brackets open at the `auto` ends nothing.
        assert_eq!(last("auto f = [] {\n  g();\n};\nf();"), 2);
        // Each `auto` of the line runs on to its own end.
        assert_eq!(last("auto a = 1; auto b =\n    Iterator();\nb.Next();"), 1);
        assert_eq!(last("x(); auto a = f(\n    1);\ny();"), 1);
        // A `for` statement's own local ends at its first clause.
        assert_eq!(last("for (auto it = Iterator(); it; it = nullptr) {\n}"), 0);
        // On to four more lines, or the text's end.
        assert_eq!(last("auto x = f(\n1,\n2,\n3,\n4,\n5);"), 4);
        assert_eq!(last("auto x = f(\n1,"), 1);
    }

    #[test]
    fn an_auto_local_reads_the_seeds_its_statement_writes_from_its_own_line() {
        let mut seeds = Seeds::default();
        seeds
            .targets
            .entry("Iterator".to_string())
            .or_default()
            .push(target("ns::inner::Iterator", "ns/inner/iter2.h"));
        let text = "void Walk(Other* o) {\n  Iterator* q = nullptr; auto a = f(q);\n  auto b =\n      new Iterator();\n  auto c = std::make_unique<ns::Iterator>();\n  auto d = b;\n  auto e = d->x_;\n  auto g = o;\n  auto h = q;\n  for (auto* k : Make<Iterator>()) k->Next();\n}\n";
        let receivers = receivers_reading(&[text], &seeds);
        let given = |name: &str| -> Vec<(i64, bool, Option<i64>, Vec<String>)> {
            let mut out: Vec<_> = receivers
                .get(name)
                .into_iter()
                .flatten()
                .map(|given| {
                    (
                        given.line,
                        given.readings.any,
                        given.readings.declared_at,
                        given.readings.written.iter().cloned().collect(),
                    )
                })
                .collect();
            out.sort();
            out
        };
        // What `a`'s line writes before its `auto` is no initializer of its,
        // and `q` is given on that line alone.
        assert!(given("a").is_empty(), "{receivers:?}");
        // `b` over two lines, `c` through a qualifier, each looked up from
        // its own line.
        assert_eq!(
            given("b"),
            [(3, false, Some(3), vec!["Iterator".to_string()])]
        );
        assert_eq!(
            given("c"),
            [(5, false, Some(5), vec!["ns::Iterator".to_string()])]
        );
        // `d` reads `b`, `e` reads `d`, `h` reads `q`: any, from their lines.
        assert_eq!(given("d"), [(6, true, None, Vec::new())]);
        assert_eq!(given("e"), [(7, true, None, Vec::new())]);
        assert_eq!(given("h"), [(9, true, None, Vec::new())]);
        // `g` reads `o`, which no line gives a seed's type.
        assert!(given("g").is_empty(), "{receivers:?}");
        // A range-`for`'s variable keeps its range's reading.
        assert!(
            receivers["k"]
                .iter()
                .all(|given| given.readings.declared_at.is_none()),
            "{receivers:?}"
        );
    }

    #[test]
    fn auto_statements_are_read_in_proportion_to_their_lines() {
        // `n` statements over two lines each writing the seed, each local read
        // by the next two; and `n` locals of one name each read by a local of
        // another.
        let chains = |n: usize| {
            let mut text = String::from("void Walk() {\n");
            for i in 0..n {
                text.push_str(&format!(
                    "  auto a{i} =\n      Iterator();\n  auto b{i} = a{i};\n  auto c{i} = b{i};\n"
                ));
            }
            text.push_str("}\n");
            text
        };
        let names = |n: usize| {
            let mut text = String::from("void Walk() {\n");
            for _ in 0..n {
                text.push_str("  auto it = Iterator();\n  auto x = it;\n");
            }
            text.push_str("}\n");
            text
        };
        for (label, shape, last) in [
            ("chains", &chains as &dyn Fn(usize) -> String, "c3999"),
            ("names", &names, "x"),
        ] {
            KEPT.with(|kept| kept.set(0));
            let (half, _, _) = reading_cost(&shape(2_000));
            let half_kept = take_kept();
            let text = shape(4_000);
            let (whole, _, receivers) = reading_cost(&text);
            let whole_kept = take_kept();
            assert!(reads_path(&receivers, last, "Iterator"), "{label}");
            assert!(
                whole <= half * 5 / 2 && whole <= text.len() * 8,
                "{label}: {half} steps for 2000, {whole} for 4000 ({} bytes)",
                text.len()
            );
            assert!(
                whole_kept <= half_kept * 5 / 2 && whole_kept <= text.len() * 16,
                "{label}: {half_kept} bytes kept for 2000, {whole_kept} for 4000 ({} bytes)",
                text.len()
            );
        }
    }

    /// [`auto_variables`] as it read each `auto` on its own, every `[` to
    /// the `]` after it: the account its reading once for a line is held to.
    fn auto_variables_alone(line: &str) -> Option<Vec<&str>> {
        let bytes = line.as_bytes();
        let mut variables = Vec::new();
        for word in identifiers(line).filter(|word| *word == "auto") {
            let mut at = word.as_ptr() as usize - line.as_ptr() as usize + word.len();
            loop {
                while at < bytes.len()
                    && (bytes[at].is_ascii_whitespace() || matches!(bytes[at], b'*' | b'&'))
                {
                    at += 1;
                }
                match bytes.get(at) {
                    Some(&byte) if !byte.is_ascii_digit() && word_char_at(line, at).is_some() => {
                        let start = at;
                        while let Some(len) = word_char_at(line, at) {
                            at += len;
                        }
                        let name = &line[start..at];
                        if !matches!(name, "const" | "volatile" | "__restrict" | "__restrict__") {
                            variables.push(name);
                            break;
                        }
                    }
                    Some(b'[') => {
                        let close = line[at..].find(']')? + at;
                        variables.extend(identifiers(&line[at + 1..close]));
                        break;
                    }
                    _ => return None,
                }
            }
        }
        // Each statement on its own: the brackets open at its `auto`, then
        // its commas at those brackets up to its `;` or the bracket closing
        // one of them.
        for word in identifiers(line).filter(|word| *word == "auto") {
            let start = word.as_ptr() as usize - line.as_ptr() as usize;
            let depth_at = |end: usize| {
                bytes[..end].iter().fold(0i64, |depth, &byte| match byte {
                    b'(' | b'[' | b'{' => depth + 1,
                    b')' | b']' | b'}' => depth - 1,
                    _ => depth,
                })
            };
            let opened = depth_at(start);
            for (at, &byte) in bytes.iter().enumerate().skip(start) {
                let depth = depth_at(at);
                match byte {
                    b')' | b']' | b'}' if depth - 1 < opened => break,
                    b';' if depth == opened => break,
                    b',' if depth == opened => {
                        if let Some(name) = declarator_name_at(line, at + 1) {
                            variables.push(name);
                        }
                    }
                    _ => {}
                }
            }
        }
        Some(variables)
    }

    #[test]
    fn a_line_s_sequences_and_autos_read_at_once_are_those_read_one_by_one() {
        // What `SequenceArguments` reads for each place of a line, asked in
        // order and once more out of it, is what `in_sequence_argument`
        // reads back from that place alone; the variables `auto_variables`
        // reads once for a line are, as a set, those read for each `auto`
        // on its own.
        let code = [
            "std::vector<",
            "vector <",
            "autovector<",
            "std::set<",
            "std::map<",
            "std::tuple<",
            "std::unique_ptr<",
            "Box<",
            "<",
            ">",
            ">>",
            "> ",
            ",",
            ", ",
            ";",
            "{",
            "}",
            "(",
            ")",
            "=",
            " ",
            "Slice",
            "Slice*",
            "&",
            "::",
            "->",
            "auto ",
            "auto [",
            "auto& [",
            "auto* const ",
            "const auto ",
            "[",
            "]",
            "a",
            "b, ",
            "decltype(auto)",
        ];
        let mut texts = RandomTexts(0x5851_f42d_4c95_7f2d);
        let (mut elements, mut variables, mut skipped) = (0usize, 0usize, 0usize);
        for _ in 0..DIFFERENTIAL_CASES {
            let line = texts.text(&code, &NOISE, 24);
            let starts: Vec<usize> = (0..=line.len())
                .filter(|&at| line.is_char_boundary(at))
                .collect();
            let mut sequences = SequenceArguments::new(&line);
            for &start in &starts {
                let alone = in_sequence_argument(&line, start);
                elements += usize::from(alone);
                assert_eq!(sequences.holds(start), alone, "{line:?} at {start}");
            }
            let back = starts[starts.len() / 2];
            assert_eq!(
                sequences.holds(back),
                in_sequence_argument(&line, back),
                "{line:?} at {back}, asked again"
            );
        }
        // Lines of `auto` declarations and bindings, some left open, with
        // white space (a code line holds no comment).
        let autos = [
            "auto [",
            "auto& [",
            "const auto& [",
            "auto* const x = p; ",
            "auto y = f(); ",
            "auto",
            "a, ",
            "b",
            "c",
            "]",
            "] = f(); ",
            "[",
            "(",
            "*",
            "&",
            " ",
        ];
        for _ in 0..DIFFERENTIAL_CASES {
            let line = texts.text(&autos, &["\t", "\u{a0}", " é"], 24);
            let (alone, at_once) = (auto_variables_alone(&line), auto_variables(&line));
            // A `[` read again by the reading of each `auto` on its own.
            skipped += usize::from(
                alone.as_ref().map_or(0, Vec::len) > at_once.as_ref().map_or(0, Vec::len),
            );
            let alone: Option<BTreeSet<&str>> = alone.map(|found| found.into_iter().collect());
            let at_once: Option<BTreeSet<&str>> = at_once.map(|found| found.into_iter().collect());
            variables += alone.as_ref().map_or(0, BTreeSet::len);
            assert_eq!(at_once, alone, "{line:?}");
        }
        // The texts reach both readings, and lines whose `[`s are read once.
        assert!(
            elements > DIFFERENTIAL_CASES
                && variables > DIFFERENTIAL_CASES / 2
                && skipped > DIFFERENTIAL_CASES / 50,
            "{elements} places in a sequence's element, {variables} variables, {skipped} lines with a `[` read once"
        );
    }

    /// [`written_path`] as it spelled each path from the line's text: the
    /// account its spelling from the names read back is held to.
    fn written_path_alone(
        line: &str,
        start: usize,
        end: usize,
        reading: Reading,
    ) -> Option<Vec<String>> {
        let bytes = line.as_bytes();
        let spelled = |begin: usize| line[begin..end].split_whitespace().collect::<String>();
        let mut paths = Vec::new();
        let mut begin = start;
        loop {
            let at = back_space(line, begin);
            if at < 2 || &bytes[at - 2..at] != b"::" {
                break;
            }
            let before = back_space(line, at - 2);
            if let Some(start) = name_before(line, before, reading) {
                if before != at - 2 {
                    paths.push(spelled(at - 2));
                }
                begin = start;
                continue;
            }
            if before > 0 && bytes[before - 1] == b'>' {
                return None;
            }
            begin = at - 2;
            break;
        }
        paths.push(spelled(begin));
        Some(paths)
    }

    #[test]
    fn a_writing_s_paths_spelled_from_what_is_read_back_are_those_spelled_from_the_line() {
        // Qualifiers parted from their `::`s by white space of every kind,
        // a line break, keywords, templates and a global `::`: each
        // writing's paths are those spelled from the line's text, unless
        // they take more than the budget, then none.
        let code = [
            "Slice", "Slice::", "ns::", "ns ::", "a :: ", "ns", "a", "::", ":: ", " ::", "static ",
            "const ", "Box<T>", "<", ">", "*", "&", ";", "(", " ", "\t", "\u{a0}", "\u{3000}",
            "\u{2028}", "\n", "é",
        ];
        let mut texts = RandomTexts(0x1f83_d9ab_fb41_bd6b);
        let (mut paths, mut parted, mut over) = (0usize, 0usize, 0usize);
        for case in 0..DIFFERENTIAL_CASES {
            let line = texts.text(&code, &[], 24);
            for word in identifiers(&line).filter(|word| *word == "Slice") {
                let start = word.as_ptr() as usize - line.as_ptr() as usize;
                let end = start + word.len();
                let alone = written_path_alone(&line, start, end, Reading::Words);
                let (read, took) = written_path(&line, start, end, usize::MAX);
                assert_eq!(read, alone, "{line:?} at {start}");
                assert_eq!(
                    written_path_by(&line, start, end, usize::MAX, Reading::Ascii).0,
                    written_path_alone(&line, start, end, Reading::Ascii),
                    "{line:?} at {start}"
                );
                paths += read.as_ref().map_or(0, Vec::len);
                parted += usize::from(read.as_ref().is_some_and(|read| read.len() > 1));
                // Short of what it took, none.
                let budget = case % (took + 1);
                let (cut, _) = written_path(&line, start, end, budget);
                if budget < took {
                    assert_eq!(cut, None, "{line:?} at {start}, {budget} of {took}");
                    over += 1;
                } else {
                    assert_eq!(cut, alone, "{line:?} at {start}, {budget} of {took}");
                }
            }
        }
        assert!(
            paths > DIFFERENTIAL_CASES / 2
                && parted > DIFFERENTIAL_CASES / 20
                && over > DIFFERENTIAL_CASES / 4,
            "{paths} paths, {parted} writings with a qualifier parted from its `::`, {over} writings over their budget"
        );
    }

    #[test]
    fn a_shared_reading_is_looked_up_from_each_scope_and_past_each_using_on_its_own() {
        // One global declaration's reading, read by calls from a scope
        // around the class, which finds it; from another namespace, which
        // finds its own class first; and from one function before and after
        // a using that brings another class in, found only before.
        let seeds = Seeds {
            targets: [(
                "Iterator".to_string(),
                vec![target("ns1::Iterator", "ns1/iter.h")],
            )]
            .into(),
            open: OpenNames::default(),
            qualified: std::sync::OnceLock::new(),
        };
        let lookups = lookups(&[("ns2::Iterator", "h/ns2.h"), ("ns4::Iterator", "h/ns4.h")]);
        let text = "Iterator* g = nullptr;\nnamespace ns1 {\nvoid F() { g->Next(); }\n}\nnamespace ns2 {\nvoid G() { g->Next(); }\n}\nvoid H() {\n  g->Next();\n  using namespace ns4;\n  g->Next();\n}\n";
        let reads = FileReads {
            receivers: receivers_reading(&[text], &seeds),
            usings: Arc::new(usings_of(text)),
            ..FileReads::default()
        };
        let nodes = [FileNodes {
            functions: vec![
                (3, 3, "F".to_string()),
                (6, 6, "G".to_string()),
                (8, 12, "H".to_string()),
            ],
            ..FileNodes::default()
        }];
        let changes = |qualified: &str, start: i64, line: i64| {
            let from = FromNode {
                qualified: qualified.to_string(),
                is_file: false,
                function_start: Some(start),
            };
            site_may_change(
                &seeds,
                &lookups,
                &reads,
                &nodes,
                "a.cc",
                "g->Next",
                EdgeKind::Calls,
                Some(&from),
                line,
            )
        };
        assert!(changes("ns1::F", 3, 3));
        assert!(!changes("ns2::G", 6, 6));
        assert!(changes("H", 8, 9));
        assert!(!changes("H", 8, 11));
        // One range's declaration read by a member call through it, looked
        // up with the file's usings, which find another class first, and by
        // a loop over it, looked up with those of the file and its header
        // together, whose `using namespace ns1;` finds the class.
        let own = "namespace ns2 {\nvoid G() {\n  std::vector<Iterator*> v;\n  v.size();\n  for (auto* x : v) x->Next();\n}\n}\n";
        let header = "using namespace ns1;\n";
        let reads = FileReads {
            receivers: receivers_reading(&[own, header], &seeds),
            usings: Arc::new(usings_of(own)),
            headers: vec!["a.h".to_string()],
            loose: Arc::new(loose_usings(&[own, header])),
            ..FileReads::default()
        };
        let nodes = [
            FileNodes {
                functions: vec![(2, 6, "G".to_string())],
                ..FileNodes::default()
            },
            FileNodes::default(),
        ];
        let from = FromNode {
            qualified: "ns2::G".to_string(),
            is_file: false,
            function_start: Some(2),
        };
        let changes = |name: &str, line: i64| {
            site_may_change(
                &seeds,
                &lookups,
                &reads,
                &nodes,
                "a.cc",
                name,
                EdgeKind::Calls,
                Some(&from),
                line,
            )
        };
        assert!(!changes("v.size", 4));
        assert!(changes("x->Next", 5));
    }

    #[test]
    fn a_receiver_reads_the_declarations_its_call_may_read() {
        let seeds = open_seeds(&["Iterator"]);
        let own = "void F() {\n  Iterator* it;\n}\nvoid G() {\n  it->Next();\n}\n\
                   class C {\n  void H() { Iterator* it; }\n  void I() { it->Next(); }\n};\n";
        let header = "struct D {\n  Iterator* member;\n  Iterator* Make();\n  \
                      void K() { Iterator* local; }\n};\n";
        let reads = FileReads {
            receivers: receivers_reading(&[own, header], &seeds),
            usings: Arc::new(Usings::default()),
            headers: vec!["a.h".to_string()],
            loose: Arc::new(Usings::default()),
            ..FileReads::default()
        };
        let spans = |spans: &[(i64, i64, &str)]| {
            spans
                .iter()
                .map(|&(start, end, name)| (start, end, name.to_string()))
                .collect()
        };
        let nodes = [
            FileNodes {
                functions: spans(&[(1, 3, "F"), (4, 6, "G"), (8, 8, "H"), (9, 9, "I")]),
                classes: spans(&[(7, 10, "ns::C")]),
                ..FileNodes::default()
            },
            FileNodes {
                functions: spans(&[(3, 3, "Make"), (4, 4, "K")]),
                classes: spans(&[(1, 5, "ns::D")]),
                ..FileNodes::default()
            },
        ];
        let function = |qualified: &str, start: i64| FromNode {
            qualified: qualified.to_string(),
            is_file: false,
            function_start: Some(start),
        };
        let changes = |name: &str, from: Option<&FromNode>, line: i64| {
            site_may_change(
                &seeds,
                &Lookups::default(),
                &reads,
                &nodes,
                "a.cc",
                name,
                EdgeKind::Calls,
                from,
                line,
            )
        };
        let f = function("ns::F", 1);
        let g = function("ns::G", 4);
        // Its own function's declaration, before the call.
        assert!(changes("it->Next", Some(&f), 3));
        assert!(!changes("it->Next", Some(&f), 1));
        // Not another function's, not even an inline method's of a class
        // that is not the caller's.
        assert!(!changes("it->Next", Some(&g), 5));
        assert!(changes("it->Next", Some(&function("ns::C::I", 9)), 9));
        // Its class's method's, but after the call: never read back to.
        assert!(!changes("it->Next", Some(&function("ns::C::I", 7)), 7));
        // A header's data member and a method's return type, not another
        // function's local, unless it is of the caller's class.
        assert!(changes("member->Next", Some(&g), 5));
        assert!(changes("Make->Next", Some(&g), 5));
        assert!(!changes("local->Next", Some(&g), 5));
        assert!(changes("local->Next", Some(&function("ns::D::K", 4)), 5));
        // Any for a call from no function.
        assert!(changes("it->Next", None, 5));
        assert!(changes(
            "it->Next",
            Some(&FromNode {
                function_start: None,
                ..g.clone()
            }),
            5
        ));
    }

    #[test]
    fn a_base_reads_as_written_at_its_column() {
        let text = "class D : public ::ns :: Base<T>, private Other {\n};\n";
        let at = |word: &str| i64::try_from(text.find(word).unwrap()).unwrap();
        assert_eq!(
            base_written_at(text, 1, at("::ns")).as_deref(),
            Some("::ns::Base")
        );
        assert_eq!(
            base_written_at(text, 1, at("Other")).as_deref(),
            Some("Other")
        );
        assert_eq!(base_written_at(text, 2, 0), None);
        assert_eq!(base_written_at(text, 9, 0), None);
    }

    #[test]
    fn a_declaration_writes_the_path_through_the_seed() {
        let path = |line: &str, word: &str| {
            let start = line.find(word).unwrap();
            written_path(line, start, start + word.len(), usize::MAX).0
        };
        assert_eq!(
            path("const leveldb::Slice& key", "Slice").unwrap(),
            ["leveldb::Slice"]
        );
        assert_eq!(path("  ::Slice s;", "Slice").unwrap(), ["::Slice"]);
        assert_eq!(
            path("a :: b ::Slice* s", "Slice").unwrap(),
            ["::Slice", "::b::Slice", "a::b::Slice"]
        );
        assert_eq!(
            path("static ::ns::Slice s", "Slice").unwrap(),
            ["::ns::Slice", "static::ns::Slice"]
        );
        assert_eq!(
            path("Outer::Inner::Deep d", "Inner").unwrap(),
            ["Outer::Inner"]
        );
        assert_eq!(
            path("std::unique_ptr<Slice> p", "Slice").unwrap(),
            ["Slice"]
        );
        assert_eq!(path("typename Box<T>::Slice s", "Slice"), None);
    }

    #[test]
    fn a_global_qualifier_past_a_keyword_is_a_reading_of_its_own() {
        // Receiver inference reads `static ::ns::inner:: Iterator x, it` as
        // `::ns::inner::Iterator` (a keyword before a global `::`), and
        // `ns ::inner::Iterator x, it` as `ns::inner::Iterator` (a qualifier
        // white space parts from its `::`).
        let mut seeds = Seeds::default();
        seeds
            .targets
            .entry("Iterator".to_string())
            .or_default()
            .push(target("ns::inner::Iterator", "ns/inner/iter2.h"));
        let written = |line: &str| -> BTreeSet<String> {
            receivers_reading(&[line], &seeds)
                .get("it")
                .into_iter()
                .flatten()
                .flat_map(|given| given.readings.written.iter().cloned())
                .collect()
        };
        for line in [
            "static ::ns::inner:: Iterator&& x, it = x;",
            "const ::ns::inner::Iterator x, it;",
            "struct ::ns::inner::Iterator* it;",
            "x; static\t::ns :: inner::Iterator x, it;",
        ] {
            let written = written(line);
            assert!(
                written.contains("::ns::inner::Iterator"),
                "{line:?}: {written:?}"
            );
        }
        for line in [
            "ns ::inner::Iterator x, it;",
            "ns :: inner :: Iterator x, it;",
        ] {
            let written = written(line);
            assert!(
                written.contains("ns::inner::Iterator"),
                "{line:?}: {written:?}"
            );
        }
    }

    #[test]
    fn a_declaration_begun_above_reads_the_qualifier_a_line_above_writes() {
        // Receiver inference reads a declaration whose type a line above
        // opens with the lines it began on (`cpp_declaration_begun_above`):
        // `std::unique_ptr<ns::inner::` above `Iterator> it;` declares `it`
        // a `std::unique_ptr<ns::inner::Iterator>`, whatever comment or
        // blank line comes between, and so for a parameter or a member.
        let mut seeds = Seeds::default();
        seeds
            .targets
            .entry("Iterator".to_string())
            .or_default()
            .push(target("ns::inner::Iterator", "ns/inner/iter2.h"));
        for (text, path) in [
            (
                "void W() {\n  std::unique_ptr<ns::inner::\n      Iterator> it;\n}\n",
                "ns::inner::Iterator",
            ),
            (
                "void W(int n, std::unique_ptr<::ni::\n                  Iterator> it) {\n}\n",
                "::ni::Iterator",
            ),
            (
                "struct B {\n  std::shared_ptr<const ns::inner::  // held\n\n      Iterator> it;\n};\n",
                "ns::inner::Iterator",
            ),
            (
                "void W() {\n  std::unique_ptr<ns::\n      inner::Iterator,\n      D> it;\n}\n",
                "ns::inner::Iterator",
            ),
        ] {
            let written: BTreeSet<String> = receivers_reading(&[text], &seeds)
                .get("it")
                .into_iter()
                .flatten()
                .flat_map(|given| given.readings.written.iter().cloned())
                .collect();
            assert!(written.contains(path), "{text:?}: {written:?}");
        }
    }

    /// The steps [`receivers_reading`] takes, with those the resolver
    /// counts for it, on a function under six lines whose seeded line
    /// writes `statements` names, each one of `names` names of one width:
    /// after a `->` (`Iterator* q = nullptr; q->Next(); v00000->Next(); …`,
    /// every name past a `>` that closes no `<` of the lines above, so none
    /// joins them), or listed after a type a line above opens
    /// (`std::unique_ptr<ns::inner::` above `Iterator> it, v00000, …;`,
    /// every name joining that line). A block comment of `lead` bytes
    /// starts the seeded line when `lead` is not 0 (white space as the line
    /// is read).
    fn joining_steps(listed: bool, statements: usize, names: usize, lead: usize) -> usize {
        let mut seeds = Seeds::default();
        seeds
            .targets
            .entry("Iterator".to_string())
            .or_default()
            .push(target("ns::inner::Iterator", "ns/inner/iter2.h"));
        let name = |i: usize| format!("v{:05}", i % names);
        let comment = if lead == 0 {
            String::new()
        } else {
            format!("/*{}*/ ", "c".repeat(lead.saturating_sub(5)))
        };
        let text = if listed {
            let list: String = (0..statements).map(|i| format!(", {}", name(i))).collect();
            format!(
                "// one\n// two\n// three\n// four\nvoid Walk() {{\n  std::unique_ptr<ns::inner::\n      {comment}Iterator> it{list};\n}}\n"
            )
        } else {
            let calls: String = (0..statements)
                .map(|i| format!(" {}->Next();", name(i)))
                .collect();
            format!(
                "#include \"glob.h\"\n// one\n// two\n// three\n// four\n// five\nvoid Walk() {{\n  {comment}Iterator* q = nullptr; q->Next();{calls}\n}}\n"
            )
        };
        STEPS.with(|steps| steps.set(0));
        codegraph_resolve::name_matcher::take_steps();
        let receivers = receivers_reading(&[text.as_str()], &seeds);
        let steps =
            STEPS.with(std::cell::Cell::get) + codegraph_resolve::name_matcher::take_steps();
        // Every name is given its line's reading, and a listed one the
        // joined text's too.
        for i in [0, names - 1] {
            let written: BTreeSet<String> = receivers
                .get(&name(i))
                .into_iter()
                .flatten()
                .flat_map(|given| given.readings.written.iter().cloned())
                .collect();
            assert!(written.contains("Iterator"), "{}: {written:?}", name(i));
            assert_eq!(
                written.contains("ns::inner::Iterator"),
                listed,
                "{}: {written:?}",
                name(i)
            );
        }
        // At most a bounded number of steps per byte of the text.
        assert!(
            steps <= text.len() * 4,
            "{steps} steps for {} bytes, {names} names (listed: {listed})",
            text.len()
        );
        steps
    }

    #[test]
    fn a_line_s_joined_reading_takes_steps_in_proportion_to_its_text_not_its_names() {
        for listed in [false, true] {
            // The same line with twice the names: about the same steps.
            let (half, whole) = (
                joining_steps(listed, 4_000, 500, 0),
                joining_steps(listed, 4_000, 1_000, 0),
            );
            assert!(
                whole <= half * 5 / 4,
                "{half} steps for 500 names, {whole} for 1000 (listed: {listed})"
            );
            // So too after a long comment that starts the line, which is
            // white space before every name.
            let (half, whole) = (
                joining_steps(listed, 4_000, 500, 64_000),
                joining_steps(listed, 4_000, 1_000, 64_000),
            );
            assert!(
                whole <= half * 5 / 4,
                "{half} steps for 500 names after a comment, {whole} for 1000 (listed: {listed})"
            );
            // Twice the names on a line twice as long: about twice the steps.
            let (half, whole) = (
                joining_steps(listed, 1_000, 1_000, 0),
                joining_steps(listed, 2_000, 2_000, 0),
            );
            assert!(
                whole <= half * 5 / 2,
                "{half} steps for 1000 names, {whole} for 2000 (listed: {listed})"
            );
        }
    }

    /// The steps [`receivers_reading`] takes on `text`, with those the
    /// resolver counts for it, the readings its givens hold ([`held!`]) and
    /// the receivers, when `ns::inner::Iterator` came.
    fn reading_cost(text: &str) -> (usize, (usize, usize), HashMap<String, Vec<Given>>) {
        let mut seeds = Seeds::default();
        seeds
            .targets
            .entry("Iterator".to_string())
            .or_default()
            .push(target("ns::inner::Iterator", "ns/inner/iter2.h"));
        STEPS.with(|steps| steps.set(0));
        HELD.with(|held| held.set((0, 0)));
        codegraph_resolve::name_matcher::take_steps();
        let receivers = receivers_reading(&[text], &seeds);
        let steps =
            STEPS.with(std::cell::Cell::get) + codegraph_resolve::name_matcher::take_steps();
        (steps, HELD.with(std::cell::Cell::get), receivers)
    }

    /// A function whose seeded line is `Iterator* q = nullptr; q->Next();`,
    /// then `body`, then a call through an undeclared receiver.
    fn one_line_walk(body: &str) -> String {
        format!(
            "// one\n// two\n// three\nvoid Walk() {{\n  Iterator* q = nullptr; q->Next();{body} z0->Next();\n}}\n"
        )
    }

    /// Whether `receivers` give `name` a reading of `path`, or one read as
    /// any.
    fn reads_path(receivers: &HashMap<String, Vec<Given>>, name: &str, path: &str) -> bool {
        receivers.get(name).is_some_and(|given| {
            given
                .iter()
                .any(|given| given.readings.any || given.readings.written.contains(path))
        })
    }

    #[test]
    fn a_line_s_names_share_its_readings_however_many_it_gives() {
        // `n` declarations through a namespace each, three names apiece,
        // each given the line's reading of `n + 1` paths; and `n` names
        // listed after a type a line above opens, each given the joined
        // text's reading too.
        let paths = |n: usize| {
            one_line_walk(
                &(0..n)
                    .map(|i| format!(" n{i}::Iterator* a{i};"))
                    .collect::<String>(),
            )
        };
        let listed = |n: usize| {
            let names: String = (0..n).map(|i| format!(", a{i}")).collect();
            format!(
                "// one\n// two\n// three\n// four\nvoid Walk() {{\n  std::unique_ptr<ns::inner::\n      Iterator> it{names};\n}}\n"
            )
        };
        for (label, shape, path) in [
            (
                "paths",
                &paths as &dyn Fn(usize) -> String,
                "n999::Iterator",
            ),
            ("listed", &listed, "ns::inner::Iterator"),
        ] {
            let (_, (half_copies, half_entries), receivers) = reading_cost(&shape(1_000));
            assert!(reads_path(&receivers, "a999", path), "{label}");
            let whole = shape(2_000);
            let (_, (whole_copies, whole_entries), receivers) = reading_cost(&whole);
            assert!(reads_path(&receivers, "a999", path), "{label}");
            assert!(reads_path(&receivers, "a1999", "Iterator"), "{label}");
            // As many readings held for twice the names, and about twice
            // their entries.
            assert_eq!(
                half_copies, whole_copies,
                "{label}: {half_copies} readings held for 1000 names a line, {whole_copies} for 2000"
            );
            assert!(
                whole_entries <= half_entries * 5 / 2 && whole_entries <= whole.len(),
                "{label}: {half_entries} entries held for 1000 names, {whole_entries} for 2000 ({} bytes)",
                whole.len()
            );
        }
    }

    #[test]
    fn a_line_s_writings_are_read_in_proportion_to_it_not_to_their_number() {
        // `n` writings in one template argument list, after one that is no
        // sequence's element; `n` in a sequence's first argument, each an
        // element; `n` qualifying each other, each a seed's.
        let tuple = |n: usize| {
            one_line_walk(&format!(
                " std::tuple<{}> t;",
                vec!["Iterator"; n].join(", ")
            ))
        };
        let elements = |n: usize| {
            format!(
                "void Walk() {{\n  std::vector<std::tuple<{}>> v; v.size();\n}}\n",
                vec!["Iterator"; n].join(", ")
            )
        };
        let chain =
            |n: usize| one_line_walk(&format!(" {}Iterator* a;", "Iterator::".repeat(n - 1)));
        // One writing past `n` qualifiers white space parts from their
        // `::`s, each a path of its own.
        let spaced = |n: usize| one_line_walk(&format!(" {}Iterator* a;", "b ::".repeat(n)));
        // The chain after a comment, white space as the line is read, that
        // each writing reads back to past the chain's start.
        let led = |n: usize| {
            one_line_walk(&format!(
                " /*{}*/ {}Iterator* a;",
                "c".repeat(64_000),
                "Iterator::".repeat(n - 1)
            ))
        };
        // The chain's and the spaced writings copy their qualifiers: fewer
        // of them, so that copying them for each name stays in memory.
        for (label, shape, name, n) in [
            ("tuple", &tuple as &dyn Fn(usize) -> String, "q", 2_000),
            ("elements", &elements, "v", 2_000),
            ("chain", &chain, "a", 200),
            ("spaced", &spaced, "a", 200),
            ("led", &led, "a", 200),
        ] {
            let (half, _, _) = reading_cost(&shape(n));
            let text = shape(2 * n);
            let (whole, _, receivers) = reading_cost(&text);
            assert!(reads_path(&receivers, name, "Iterator"), "{label}");
            // The last writing's whole path, or any.
            let last = match label {
                "chain" | "led" => format!("{}Iterator", "Iterator::".repeat(2 * n - 1)),
                "spaced" => format!("{}Iterator", "b::".repeat(2 * n)),
                _ => "Iterator".to_string(),
            };
            assert!(reads_path(&receivers, name, &last), "{label}");
            assert!(
                whole <= half * 5 / 2 && whole <= text.len() * 24,
                "{label}: {half} steps for {n} writings, {whole} for {} ({} bytes)",
                2 * n,
                text.len()
            );
        }
    }

    #[test]
    fn a_line_s_autos_are_read_once_however_many_it_writes() {
        // `n` `auto [` before one `]`, and `n` `auto` declarations.
        let bound = |n: usize| {
            one_line_walk(&format!(
                " {} ] = f();",
                (0..n).map(|i| format!("auto [a{i},")).collect::<String>()
            ))
        };
        let autos = |n: usize| {
            one_line_walk(
                &(0..n)
                    .map(|i| format!(" auto a{i} = f();"))
                    .collect::<String>(),
            )
        };
        for (label, shape) in [
            ("bound", &bound as &dyn Fn(usize) -> String),
            ("autos", &autos),
        ] {
            let (half, _, _) = reading_cost(&shape(2_000));
            let text = shape(4_000);
            let (whole, _, receivers) = reading_cost(&text);
            // The variables after an `auto` carry and are read for no
            // lookup; the line's seed's name is read.
            assert!(
                !receivers.contains_key("a0") && !receivers.contains_key("a3999"),
                "{label}"
            );
            assert!(reads_path(&receivers, "q", "Iterator"), "{label}");
            assert!(
                whole <= half * 5 / 2 && whole <= text.len() * 8,
                "{label}: {half} steps for 2000 autos, {whole} for 4000 ({} bytes)",
                text.len()
            );
        }
    }

    #[test]
    fn a_run_of_lines_copies_what_it_carries_in_proportion_to_its_bytes() {
        // A parameter list over `n` lines, each writing the seed through a
        // namespace of its own and ending no statement.
        let run = |n: usize| {
            format!(
                "void Walk(\n{}    int z) {{\n  Iterator* q = nullptr; q->Next();\n}}\n",
                (0..n)
                    .map(|i| format!("    n{i}::Iterator* a{i},\n"))
                    .collect::<String>()
            )
        };
        let (half_steps, (_, half_entries), _) = reading_cost(&run(1_000));
        let text = run(2_000);
        let (whole_steps, (_, whole_entries), receivers) = reading_cost(&text);
        for i in [0, 999, 1_999] {
            assert!(reads_path(
                &receivers,
                &format!("a{i}"),
                &format!("n{i}::Iterator")
            ));
        }
        // What the run's first line wrote, or any, comes down to its last.
        assert!(reads_path(&receivers, "a1999", "n0::Iterator"));
        assert!(reads_path(&receivers, "q", "Iterator"));
        assert!(
            whole_entries <= half_entries * 5 / 2
                && whole_entries <= text.len()
                && whole_steps <= half_steps * 5 / 2,
            "{half_entries} entries held ({half_steps} steps) for 1000 lines, {whole_entries} ({whole_steps}) for 2000 ({} bytes)",
            text.len()
        );
    }

    #[test]
    fn the_sites_reading_one_line_s_declarations_look_its_paths_up_once() {
        let mut seeds = Seeds::default();
        seeds
            .targets
            .entry("Iterator".to_string())
            .or_default()
            .push(target("ns::inner::Iterator", "ns/inner/iter2.h"));
        // A global `Iterator` every unqualified lookup finds first.
        let lookups = lookups(&[("Iterator", "glob.h")]);
        // One line declaring `n` names through a namespace each, then a
        // call through each on a line of its own; one declaring a range and
        // `n` containers of `n` paths, then `n` loops over the range, each
        // through a variable of its own.
        let calls = |n: usize| {
            let line: String = (0..n).map(|i| format!(" n{i}::Iterator* a{i};")).collect();
            let calls: String = (0..n).map(|i| format!("  a{i}->Next();\n")).collect();
            let sites = (0..n).map(|i| (format!("a{i}->Next"), i + 3)).collect();
            (format!("void Walk() {{\n {line}\n{calls}}}\n"), sites)
        };
        let loops = |n: usize| {
            let line: String = (0..n)
                .map(|i| format!(" std::vector<n{i}::Iterator*> a{i};"))
                .collect();
            let loops: String = (0..n)
                .map(|i| format!("  for (auto* x{i} : v) x{i}->Next();\n"))
                .collect();
            let sites = (0..n).map(|i| (format!("x{i}->Next"), i + 3)).collect();
            (
                format!("void Walk() {{\n  std::vector<Iterator*> v;{line}\n{loops}}}\n"),
                sites,
            )
        };
        for (label, shape) in [
            (
                "calls",
                &calls as &dyn Fn(usize) -> (String, Vec<(String, usize)>),
            ),
            ("loops", &loops),
        ] {
            let cost = |n: usize| {
                let (text, sites) = shape(n);
                let lines = i64::try_from(text.lines().count()).unwrap();
                let reads = FileReads {
                    receivers: receivers_reading(&[text.as_str()], &seeds),
                    ..FileReads::default()
                };
                let nodes = [FileNodes {
                    functions: vec![(1, lines, "Walk".to_string())],
                    ..FileNodes::default()
                }];
                let from = FromNode {
                    qualified: "Walk".to_string(),
                    is_file: false,
                    function_start: Some(1),
                };
                STEPS.with(|steps| steps.set(0));
                let changed = sites
                    .iter()
                    .filter(|(name, line)| {
                        site_may_change(
                            &seeds,
                            &lookups,
                            &reads,
                            &nodes,
                            "walk.cc",
                            name,
                            EdgeKind::Calls,
                            Some(&from),
                            i64::try_from(*line).unwrap(),
                        )
                    })
                    .count();
                (STEPS.with(std::cell::Cell::get), changed, text.len())
            };
            let (half, changed, _) = cost(1_000);
            // No lookup of a path the declarations write finds the class.
            assert_eq!(changed, 0, "{label}");
            let (whole, changed, bytes) = cost(2_000);
            assert_eq!(changed, 0, "{label}");
            assert!(
                whole <= half * 5 / 2 && whole <= bytes,
                "{label}: {half} steps for 1000 sites, {whole} for 2000 ({bytes} bytes)"
            );
        }
    }

    #[test]
    fn the_calls_of_one_function_read_a_receiver_s_declarations_once() {
        let mut seeds = Seeds::default();
        seeds
            .targets
            .entry("Iterator".to_string())
            .or_default()
            .push(target("ns::inner::Iterator", "ns/inner/iter2.h"));
        // A global `Iterator` every unqualified lookup finds first.
        let lookups = lookups(&[("Iterator", "glob.h")]);
        // One function declaring `it` through a namespace of its own on
        // each of `n` lines, each line then calling through it.
        let shape = |n: usize| {
            let body: String = (0..n)
                .map(|i| format!("  n{i}::Iterator* it = nullptr; it->Next();\n"))
                .collect();
            format!("void Walk() {{\n{body}}}\n")
        };
        let cost = |n: usize| {
            let text = shape(n);
            let lines = i64::try_from(text.lines().count()).unwrap();
            let reads = FileReads {
                receivers: receivers_reading(&[text.as_str()], &seeds),
                ..FileReads::default()
            };
            let nodes = [FileNodes {
                functions: vec![(1, lines, "Walk".to_string())],
                ..FileNodes::default()
            }];
            let from = FromNode {
                qualified: "Walk".to_string(),
                is_file: false,
                function_start: Some(1),
            };
            STEPS.with(|steps| steps.set(0));
            let changed = (0..n)
                .filter(|&i| {
                    site_may_change(
                        &seeds,
                        &lookups,
                        &reads,
                        &nodes,
                        "walk.cc",
                        "it->Next",
                        EdgeKind::Calls,
                        Some(&from),
                        i64::try_from(i + 2).unwrap(),
                    )
                })
                .count();
            (STEPS.with(std::cell::Cell::get), changed, text.len())
        };
        let (half, changed, _) = cost(1_000);
        // No lookup of a path the declarations write finds the class.
        assert_eq!(changed, 0);
        let (whole, changed, bytes) = cost(2_000);
        assert_eq!(changed, 0);
        assert!(
            whole <= half * 5 / 2 && whole <= bytes,
            "{half} steps for 1000 calls, {whole} for 2000 ({bytes} bytes)"
        );
    }

    #[test]
    fn the_calls_of_many_functions_read_their_own_declarations() {
        let mut seeds = Seeds::default();
        seeds
            .targets
            .entry("Iterator".to_string())
            .or_default()
            .push(target("ns::inner::Iterator", "ns/inner/iter2.h"));
        // A global `Iterator` every unqualified lookup finds first.
        let lookups = lookups(&[("Iterator", "glob.h")]);
        // `n` functions, each declaring `it` through a namespace of its own
        // and calling through it; and `n` functions, each declaring a range
        // `v` of its own and calling through a loop over it.
        let calls = |i: usize| format!("  n{i}::Iterator* it = nullptr;\n  it->Next();\n");
        let loops = |i: usize| {
            format!("  std::vector<n{i}::Iterator*> v;\n  for (auto* x : v) x->Next();\n")
        };
        for (label, body, name) in [
            ("calls", &calls as &dyn Fn(usize) -> String, "it->Next"),
            ("loops", &loops, "x->Next"),
        ] {
            let cost = |n: usize| {
                let text: String = (0..n)
                    .map(|i| format!("void W{i}() {{\n{}}}\n", body(i)))
                    .collect();
                let reads = FileReads {
                    receivers: receivers_reading(&[text.as_str()], &seeds),
                    ..FileReads::default()
                };
                // Function `i` takes lines 4i + 1 to 4i + 4, its call on the
                // third.
                let line = |i: usize| i64::try_from(4 * i).unwrap();
                let nodes = [FileNodes {
                    functions: (0..n)
                        .map(|i| (line(i) + 1, line(i) + 4, format!("W{i}")))
                        .collect(),
                    ..FileNodes::default()
                }];
                STEPS.with(|steps| steps.set(0));
                let changed = (0..n)
                    .filter(|&i| {
                        let from = FromNode {
                            qualified: format!("W{i}"),
                            is_file: false,
                            function_start: Some(line(i) + 1),
                        };
                        site_may_change(
                            &seeds,
                            &lookups,
                            &reads,
                            &nodes,
                            "walk.cc",
                            name,
                            EdgeKind::Calls,
                            Some(&from),
                            line(i) + 3,
                        )
                    })
                    .count();
                (STEPS.with(std::cell::Cell::get), changed, text.len())
            };
            let (half, changed, _) = cost(1_000);
            // No lookup of a path the declarations write finds the class.
            assert_eq!(changed, 0, "{label}");
            let (whole, changed, bytes) = cost(2_000);
            assert_eq!(changed, 0, "{label}");
            assert!(
                whole <= half * 5 / 2 && whole <= bytes,
                "{label}: {half} steps for 1000 functions, {whole} for 2000 ({bytes} bytes)"
            );
        }
    }

    #[test]
    fn the_calls_past_many_usings_count_the_usings_before_them_in_proportion() {
        let mut seeds = Seeds::default();
        seeds
            .targets
            .entry("Iterator".to_string())
            .or_default()
            .push(target("ns::inner::Iterator", "ns/inner/iter2.h"));
        let lookups = lookups(&[("Iterator", "glob.h")]);
        // `n` using-directives, then one line declaring `n` names through a
        // namespace each, and a call through each on a line of its own.
        let cost = |n: usize| {
            let usings: String = (0..n).map(|i| format!("using namespace u{i};\n")).collect();
            let line: String = (0..n).map(|i| format!(" n{i}::Iterator* a{i};")).collect();
            let calls: String = (0..n).map(|i| format!("  a{i}->Next();\n")).collect();
            let text = format!("{usings}void Walk() {{\n{line}\n{calls}}}\n");
            let lines = i64::try_from(text.lines().count()).unwrap();
            let reads = FileReads {
                receivers: receivers_reading(&[text.as_str()], &seeds),
                usings: Arc::new(usings_of(&text)),
                ..FileReads::default()
            };
            let start = i64::try_from(n + 1).unwrap();
            let nodes = [FileNodes {
                functions: vec![(start, lines, "Walk".to_string())],
                ..FileNodes::default()
            }];
            let from = FromNode {
                qualified: "Walk".to_string(),
                is_file: false,
                function_start: Some(start),
            };
            STEPS.with(|steps| steps.set(0));
            let changed = (0..n)
                .filter(|&i| {
                    site_may_change(
                        &seeds,
                        &lookups,
                        &reads,
                        &nodes,
                        "walk.cc",
                        &format!("a{i}->Next"),
                        EdgeKind::Calls,
                        Some(&from),
                        start + 2 + i64::try_from(i).unwrap(),
                    )
                })
                .count();
            (STEPS.with(std::cell::Cell::get), changed, text.len())
        };
        let (half, changed, _) = cost(1_000);
        assert_eq!(changed, 0);
        let (whole, changed, bytes) = cost(2_000);
        assert_eq!(changed, 0);
        assert!(
            whole <= half * 5 / 2 && whole <= bytes,
            "{half} steps for 1000 usings and calls, {whole} for 2000 ({bytes} bytes)"
        );
    }

    /// How many answers a file's site reads keep ([`FileReads::kept`]).
    fn kept(reads: &FileReads) -> usize {
        reads.kept()
    }

    #[test]
    fn calls_past_many_usings_or_from_many_nodes_keep_what_their_declarations_give_once() {
        let mut seeds = Seeds::default();
        seeds
            .targets
            .entry("Iterator".to_string())
            .or_default()
            .push(target("ns::inner::Iterator", "ns/inner/iter2.h"));
        // A global `Iterator` every unqualified lookup finds first.
        let lookups = lookups(&[("Iterator", "glob.h")]);
        let function = |qualified: String, start: usize| FromNode {
            qualified,
            is_file: false,
            function_start: Some(i64::try_from(start).unwrap()),
        };
        type Shape = (String, FileNodes, Vec<(FromNode, usize)>);
        // One function declaring `it` through a namespace of its own on
        // each of `n` lines, each followed by a using-directive and a call
        // through it: each call past a count of sure usings of its own.
        let usings = |n: usize| -> Shape {
            let body: String = (0..n)
                .map(|i| {
                    format!(
                        "  n{i}::Iterator* it = nullptr;\n  using namespace u{i};\n  it->Next();\n"
                    )
                })
                .collect();
            let nodes = FileNodes {
                functions: vec![(1, i64::try_from(3 * n + 2).unwrap(), "Walk".to_string())],
                ..FileNodes::default()
            };
            let calls = (0..n)
                .map(|i| (function("Walk".to_string(), 1), 3 * i + 4))
                .collect();
            (format!("void Walk() {{\n{body}}}\n"), nodes, calls)
        };
        // `n` declarations of `it` in no function, each through a namespace
        // of its own, and `n` functions, each calling through it: every
        // call reads every declaration.
        let globals = |n: usize| -> Shape {
            let declarations: String = (0..n).map(|i| format!("n{i}::Iterator* it;\n")).collect();
            let functions: String = (0..n)
                .map(|i| format!("void W{i}() {{ it->Next(); }}\n"))
                .collect();
            let line = |i: usize| n + i + 1;
            let nodes = FileNodes {
                functions: (0..n)
                    .map(|i| {
                        let line = i64::try_from(line(i)).unwrap();
                        (line, line, format!("W{i}"))
                    })
                    .collect(),
                ..FileNodes::default()
            };
            let calls = (0..n)
                .map(|i| (function(format!("W{i}"), line(i)), line(i)))
                .collect();
            (format!("{declarations}{functions}"), nodes, calls)
        };
        // A class of `n` inline methods, each declaring `it` through a
        // namespace of its own and calling through it: every call reads the
        // declarations of the methods before its own, in the class's body.
        let methods = |n: usize| -> Shape {
            let body: String = (0..n)
                .map(|i| format!("  void W{i}() {{ n{i}::Iterator* it = nullptr; it->Next(); }}\n"))
                .collect();
            let line = |i: usize| i + 3;
            let nodes = FileNodes {
                functions: (0..n)
                    .map(|i| {
                        let line = i64::try_from(line(i)).unwrap();
                        (line, line, format!("W{i}"))
                    })
                    .collect(),
                classes: vec![(1, i64::try_from(n + 3).unwrap(), "Holder".to_string())],
                ..FileNodes::default()
            };
            let calls = (0..n)
                .map(|i| (function(format!("Holder::W{i}"), line(i)), line(i)))
                .collect();
            (
                format!("class Holder {{\n public:\n{body}}};\n"),
                nodes,
                calls,
            )
        };
        for (label, shape) in [
            ("usings", &usings as &dyn Fn(usize) -> Shape),
            ("globals", &globals),
            ("methods", &methods),
        ] {
            let cost = |n: usize| {
                let (text, nodes, calls) = shape(n);
                let reads = FileReads {
                    receivers: receivers_reading(&[text.as_str()], &seeds),
                    usings: Arc::new(usings_of(&text)),
                    ..FileReads::default()
                };
                let nodes = [nodes];
                STEPS.with(|steps| steps.set(0));
                let changed = calls
                    .iter()
                    .filter(|(from, line)| {
                        site_may_change(
                            &seeds,
                            &lookups,
                            &reads,
                            &nodes,
                            "walk.cc",
                            "it->Next",
                            EdgeKind::Calls,
                            Some(from),
                            i64::try_from(*line).unwrap(),
                        )
                    })
                    .count();
                (
                    STEPS.with(std::cell::Cell::get),
                    kept(&reads),
                    changed,
                    text.len(),
                )
            };
            let (half, half_kept, changed, _) = cost(1_000);
            // No lookup of a path the declarations write finds the class.
            assert_eq!(changed, 0, "{label}");
            let (whole, whole_kept, changed, bytes) = cost(2_000);
            assert_eq!(changed, 0, "{label}");
            assert!(
                whole <= half * 5 / 2 && whole <= bytes,
                "{label}: {half} steps for 1000 declarations and calls, {whole} for 2000 ({bytes} bytes)"
            );
            assert!(
                whole_kept <= half_kept * 5 / 2 && whole_kept <= 8 * 2_000,
                "{label}: {half_kept} answers kept for 1000 declarations and calls, {whole_kept} for 2000"
            );
        }
    }

    #[test]
    fn calls_past_usings_of_classes_found_first_tell_each_using_once() {
        let mut seeds = Seeds::default();
        seeds
            .targets
            .entry("Iterator".to_string())
            .or_default()
            .push(target("ns::inner::Iterator", "ns/inner/iter2.h"));
        // One function declaring `it` through the bare name on each of `n`
        // lines, each followed by a using-directive of a namespace holding
        // an unchanged `Iterator`, which the lookup finds first from the
        // next line on, and a call through it.
        let cost = |n: usize| {
            let held: Vec<(String, String)> = (0..n)
                .map(|i| (format!("u{i}::Iterator"), "held.h".to_string()))
                .collect();
            let held: Vec<(&str, &str)> = held
                .iter()
                .map(|(qualified, file)| (qualified.as_str(), file.as_str()))
                .collect();
            let lookups = lookups(&held);
            let body: String = (0..n)
                .map(|i| {
                    format!("  Iterator* it = nullptr;\n  using namespace u{i};\n  it->Next();\n")
                })
                .collect();
            let text = format!("void Walk() {{\n{body}}}\n");
            let reads = FileReads {
                receivers: receivers_reading(&[text.as_str()], &seeds),
                usings: Arc::new(usings_of(&text)),
                ..FileReads::default()
            };
            let nodes = [FileNodes {
                functions: vec![(1, i64::try_from(3 * n + 2).unwrap(), "Walk".to_string())],
                ..FileNodes::default()
            }];
            let from = FromNode {
                qualified: "Walk".to_string(),
                is_file: false,
                function_start: Some(1),
            };
            STEPS.with(|steps| steps.set(0));
            let changed = (0..n)
                .filter(|&i| {
                    site_may_change(
                        &seeds,
                        &lookups,
                        &reads,
                        &nodes,
                        "walk.cc",
                        "it->Next",
                        EdgeKind::Calls,
                        Some(&from),
                        i64::try_from(3 * i + 4).unwrap(),
                    )
                })
                .count();
            (STEPS.with(std::cell::Cell::get), changed, text.len())
        };
        let (half, changed, _) = cost(1_000);
        // Each call is past the first using, whose class comes first.
        assert_eq!(changed, 0);
        let (whole, changed, bytes) = cost(2_000);
        assert_eq!(changed, 0);
        assert!(
            whole <= half * 5 / 2 && whole <= bytes,
            "{half} steps for 1000 usings and calls, {whole} for 2000 ({bytes} bytes)"
        );
    }

    #[test]
    fn receivers_past_many_usings_of_no_class_tell_the_usings_once() {
        let mut seeds = Seeds::default();
        seeds
            .targets
            .entry("Iterator".to_string())
            .or_default()
            .push(target("ns::inner::Iterator", "ns/inner/iter2.h"));
        // No unchanged `Iterator`: `n` using-directives of namespaces holding
        // none, then one function declaring `n` receivers through the bare
        // name, each on a line of its own, and a call through each. Every
        // call's lookup may reach the class by the only-namesake fallback.
        let lookups = lookups(&[]);
        let cost = |n: usize| {
            let usings: String = (0..n).map(|i| format!("using namespace u{i};\n")).collect();
            let declarations: String = (0..n)
                .map(|i| format!("  Iterator* a{i} = nullptr;\n"))
                .collect();
            let calls: String = (0..n).map(|i| format!("  a{i}->Next();\n")).collect();
            let text = format!("{usings}void Walk() {{\n{declarations}{calls}}}\n");
            let reads = FileReads {
                receivers: receivers_reading(&[text.as_str()], &seeds),
                usings: Arc::new(usings_of(&text)),
                ..FileReads::default()
            };
            let start = i64::try_from(n + 1).unwrap();
            let nodes = [FileNodes {
                functions: vec![(
                    start,
                    start + i64::try_from(2 * n + 1).unwrap(),
                    "Walk".to_string(),
                )],
                ..FileNodes::default()
            }];
            let from = FromNode {
                qualified: "Walk".to_string(),
                is_file: false,
                function_start: Some(start),
            };
            STEPS.with(|steps| steps.set(0));
            let changed = (0..n)
                .filter(|&i| {
                    site_may_change(
                        &seeds,
                        &lookups,
                        &reads,
                        &nodes,
                        "walk.cc",
                        &format!("a{i}->Next"),
                        EdgeKind::Calls,
                        Some(&from),
                        start + i64::try_from(n + 1 + i).unwrap(),
                    )
                })
                .count();
            (STEPS.with(std::cell::Cell::get), changed, text.len())
        };
        let (half, changed, _) = cost(1_000);
        assert_eq!(changed, 1_000);
        let (whole, changed, bytes) = cost(2_000);
        assert_eq!(changed, 2_000);
        assert!(
            whole <= half * 5 / 2 && whole <= bytes,
            "{half} steps for 1000 usings and receivers, {whole} for 2000 ({bytes} bytes)"
        );
    }

    #[test]
    fn a_chain_of_loops_reads_each_range_s_declarations_once_for_a_call() {
        let mut seeds = Seeds::default();
        seeds
            .targets
            .entry("Iterator".to_string())
            .or_default()
            .push(target("ns::inner::Iterator", "ns/inner/iter2.h"));
        // `std::vector<Iterator*> w;`, then `n` range-`for`s over `auto` at
        // each of `levels` levels, each level's variable the next one's
        // range (`for (auto v1 : w) {}`, `for (auto v2 : v1) {}`, …), and one
        // call through the last level's variable.
        let shape = |n: usize, levels: usize| {
            let mut names = vec!["w".to_string()];
            names.extend((1..levels).map(|level| format!("v{level}")));
            names.push("a".to_string());
            let mut body = String::from("  std::vector<Iterator*> w;\n");
            for level in 0..levels {
                for _ in 0..n {
                    body.push_str(&format!(
                        "  for (auto {} : {}) {{}}\n",
                        names[level + 1],
                        names[level]
                    ));
                }
            }
            body.push_str("  a->Next();\n");
            let text = format!("void Walk() {{\n{body}}}\n");
            let line = i64::try_from(text.lines().count() - 1).unwrap();
            (text, line)
        };
        let cost = |n: usize, levels: usize, lookups: &Lookups| {
            let (text, line) = shape(n, levels);
            let lines = i64::try_from(text.lines().count()).unwrap();
            let reads = FileReads {
                receivers: receivers_reading(&[text.as_str()], &seeds),
                ..FileReads::default()
            };
            let nodes = [FileNodes {
                functions: vec![(1, lines, "Walk".to_string())],
                ..FileNodes::default()
            }];
            let from = FromNode {
                qualified: "Walk".to_string(),
                is_file: false,
                function_start: Some(1),
            };
            STEPS.with(|steps| steps.set(0));
            let changed = site_may_change(
                &seeds,
                lookups,
                &reads,
                &nodes,
                "walk.cc",
                "a->Next",
                EdgeKind::Calls,
                Some(&from),
                line,
            );
            (STEPS.with(std::cell::Cell::get), changed, text.len())
        };
        // A global `Iterator` every unqualified lookup finds first.
        let global = lookups(&[("Iterator", "glob.h")]);
        let none = lookups(&[]);
        for (levels, n) in [(3usize, 40usize), (4, 16)] {
            let (half, changed, _) = cost(n, levels, &global);
            assert!(!changed, "{levels} levels");
            let (whole, changed, bytes) = cost(2 * n, levels, &global);
            assert!(!changed, "{levels} levels");
            assert!(
                whole <= half * 5 / 2 && whole <= bytes,
                "{levels} levels: {half} steps for n={n}, {whole} for n={} ({bytes} bytes)",
                2 * n
            );
            // The chain reaches `w`'s declaration, whose lookup finds the
            // class when nothing else is found first.
            assert!(cost(2, levels, &none).1, "{levels} levels");
        }
        // Loops nested deeper than the resolver reads ranges read as any.
        assert!(cost(2, 5, &global).1);
    }

    /// [`element_may_change`] as each loop read its range's declarations on
    /// its own, those [`may_read`] reads from the loop's line: the account
    /// [`NameReads`] is held to.
    #[allow(clippy::too_many_arguments)]
    fn element_may_change_alone(
        seeds: &Seeds,
        lookups: &Lookups,
        reads: &FileReads,
        nodes: &[FileNodes],
        file: &str,
        from: &FromNode,
        element: &(String, usize, i64),
        depth: u32,
    ) -> bool {
        let (range, text, line) = element;
        if *text != 0 {
            return false;
        }
        if from.function_start.is_none() || depth >= 4 {
            return true;
        }
        let declared: Vec<&Readings> = reads
            .receivers
            .get(range.as_str())
            .into_iter()
            .flatten()
            .filter(|given| may_read(nodes, Some(from), range, given, *line))
            .map(|given| &*given.readings)
            .collect();
        if declared.is_empty()
            || declared
                .iter()
                .any(|reading| reading.any || reading.non_element)
        {
            return true;
        }
        let scopes = [from.qualified.as_str(), parent_scope(&from.qualified)];
        declared.iter().any(|reading| {
            reading.written.iter().any(|written| {
                let name = written
                    .rsplit("::")
                    .map(str::trim)
                    .find(|segment| !segment.is_empty())
                    .unwrap_or_default();
                seeds.open.contains(name)
                    || seeds.targets.get(name).is_some_and(|targets| {
                        targets.iter().any(|target| {
                            scopes.iter().any(|scope| {
                                lookups.may_find(
                                    target,
                                    written,
                                    scope,
                                    file,
                                    *line,
                                    &reads.loose,
                                    None,
                                )
                            })
                        })
                    })
            })
        }) || declared.iter().any(|reading| {
            reading.elements.iter().any(|inner| {
                element_may_change_alone(seeds, lookups, reads, nodes, file, from, inner, depth + 1)
            })
        })
    }

    /// The functions and classes the lines of `text` (as the site
    /// differentials write them) open and close.
    fn nodes_of(text: &str) -> FileNodes {
        let mut nodes = FileNodes::default();
        let mut open: Vec<(bool, i64, String)> = Vec::new();
        let count = i64::try_from(text.lines().count()).unwrap();
        for (index, line) in text.lines().enumerate() {
            let at = i64::try_from(index + 1).unwrap();
            if let Some(name) = line
                .strip_prefix("void ")
                .and_then(|rest| rest.strip_suffix("() {"))
            {
                open.push((true, at, name.to_string()));
            } else if line == "class C {" {
                open.push((false, at, "C".to_string()));
            } else if (line == "}" && open.last().is_some_and(|node| node.0))
                || (line == "};" && open.last().is_some_and(|node| !node.0))
            {
                let (function, start, name) = open.pop().unwrap();
                if function {
                    nodes.functions.push((start, at, name));
                } else {
                    nodes.classes.push((start, at, name));
                }
            }
        }
        for (function, start, name) in open {
            if function {
                nodes.functions.push((start, count, name));
            } else {
                nodes.classes.push((start, count, name));
            }
        }
        nodes
    }

    /// One to `most` lines of `lines` and `noise`, each `lines` one drawn
    /// three times as often.
    fn random_lines(
        texts: &mut RandomTexts,
        lines: &[&str],
        noise: &[&str],
        most: usize,
    ) -> String {
        let count = 1 + usize::try_from(texts.next()).unwrap_or(0) % most;
        let mut text = String::new();
        for _ in 0..count {
            let at = usize::try_from(texts.next()).unwrap_or(0) % (lines.len() * 3 + noise.len());
            text.push_str(if at < lines.len() * 3 {
                lines[at / 3]
            } else {
                noise[at - lines.len() * 3]
            });
            text.push('\n');
        }
        text
    }

    #[test]
    fn a_range_s_declarations_read_once_give_each_loop_what_it_reads_on_its_own() {
        // Texts of functions, classes and loops over names their lines
        // declare, one the file's and one a header's; every element of
        // every reading asked from each function, from a namespace's class
        // and from a function named as a range, at each depth, in an order
        // of its own, of one `FileReads` for all of them.
        let lines = [
            "void F() {",
            "void G() {",
            "void w() {",
            "}",
            "class C {",
            "};",
            "  std::vector<Iterator*> w;",
            "  std::vector<ns::inner::Iterator*> v;",
            "  std::map<int, Iterator*> a;",
            "  Iterator* w;",
            "  std::vector<Iterator*> F;",
            "  for (auto v : w) {}",
            "  for (auto w : v) {}",
            "  for (auto a : v) {}",
            "  for (auto* a : w) {}",
            "  for (auto& v : a) {}",
            "  for (auto F : a) {}",
            "  for (auto x : x) {}",
            "  auto a = Make();",
            "using namespace ns::inner;",
        ];
        let noise = ["", "  int x;", "  // for (auto v : w) {}"];
        let seeds = Seeds {
            targets: [(
                "Iterator".to_string(),
                vec![target("ns::inner::Iterator", "ns/inner/iter2.h")],
            )]
            .into(),
            open: OpenNames::default(),
            qualified: std::sync::OnceLock::new(),
        };
        let all_lookups = [
            lookups(&[]),
            lookups(&[("Iterator", "glob.h")]),
            lookups(&[("C::Iterator", "c.h")]),
        ];
        let mut texts = RandomTexts(0x2545_f491_4f6c_dd1d);
        let (mut asked, mut changed) = (0usize, 0usize);
        for case in 0..DIFFERENTIAL_CASES / 20 {
            let own = random_lines(&mut texts, &lines, &noise, 30);
            let header = random_lines(&mut texts, &lines, &noise, 8);
            let reads = FileReads {
                receivers: receivers_reading(&[own.as_str(), header.as_str()], &seeds),
                usings: Arc::new(usings_of(&own)),
                headers: vec!["walk.h".to_string()],
                loose: Arc::new(loose_usings(&[own.as_str(), header.as_str()])),
                ..FileReads::default()
            };
            let nodes = [nodes_of(&own), nodes_of(&header)];
            let mut froms: Vec<FromNode> = nodes[0]
                .functions
                .iter()
                .map(|(start, _, name)| {
                    let class = nodes[0]
                        .classes
                        .iter()
                        .any(|(from, to, _)| from <= start && start <= to);
                    FromNode {
                        qualified: if class {
                            format!("C::{name}")
                        } else {
                            name.clone()
                        },
                        is_file: false,
                        function_start: Some(*start),
                    }
                })
                .collect();
            froms.push(FromNode {
                qualified: "ns::C::G".to_string(),
                is_file: false,
                function_start: Some(1),
            });
            froms.push(FromNode {
                qualified: "w".to_string(),
                is_file: false,
                function_start: Some(2),
            });
            let mut elements: Vec<(String, usize, i64)> = reads
                .receivers
                .values()
                .flatten()
                .flat_map(|given| given.readings.elements.iter().cloned())
                .collect();
            elements.sort();
            elements.dedup();
            let lookups = &all_lookups[case % all_lookups.len()];
            let mut questions: Vec<(usize, usize, u32)> = (0..froms.len())
                .flat_map(|from| {
                    (0..elements.len())
                        .flat_map(move |element| (0..=4).map(move |depth| (from, element, depth)))
                })
                .collect();
            // An order of its own: later loops and deeper ranges asked first
            // as often as not.
            for at in (1..questions.len()).rev() {
                let other = usize::try_from(texts.next()).unwrap_or(0) % (at + 1);
                questions.swap(at, other);
            }
            for (from, element, depth) in questions {
                let (from, element) = (&froms[from], &elements[element]);
                let alone = element_may_change_alone(
                    &seeds, lookups, &reads, &nodes, "walk.cc", from, element, depth,
                );
                asked += 1;
                changed += usize::from(alone);
                assert_eq!(
                    element_may_change(
                        &seeds, lookups, &reads, &nodes, "walk.cc", from, element, depth
                    ),
                    alone,
                    "{own:?} with {header:?}, from {from:?}, {element:?} at depth {depth}"
                );
            }
        }
        // The texts reach both answers.
        assert!(
            changed > asked / 10 && changed < asked * 9 / 10,
            "{changed} of {asked} loops may change"
        );
    }

    /// [`site_may_change`] of a member call as each call read its
    /// receivers' declarations on its own, those [`may_read`] reads from the
    /// call's line: the account [`NameReads`] is held to for sites.
    #[allow(clippy::too_many_arguments)]
    fn receivers_may_change_alone(
        seeds: &Seeds,
        lookups: &Lookups,
        reads: &FileReads,
        nodes: &[FileNodes],
        file: &str,
        reference_name: &str,
        from: Option<&FromNode>,
        line: i64,
    ) -> bool {
        let written_may_change = |written: &str, scope: &str| {
            let name = written
                .rsplit("::")
                .map(str::trim)
                .find(|segment| !segment.is_empty())
                .unwrap_or_default();
            seeds.open.contains(name)
                || seeds.targets.get(name).is_some_and(|targets| {
                    targets.iter().any(|target| {
                        lookups.may_find(target, written, scope, file, line, &reads.usings, None)
                    })
                })
        };
        let words: Vec<&str> = identifiers(reference_name).collect();
        let Some((_, heads)) = words.split_last() else {
            return false;
        };
        let mut read: Vec<&Readings> = Vec::new();
        for head in heads {
            let at = head.as_ptr() as usize - reference_name.as_ptr() as usize;
            let after = &reference_name[at + head.len()..];
            if !(after.starts_with('.') || after.starts_with("->")) {
                continue;
            }
            for given in reads.receivers.get(*head).into_iter().flatten() {
                if may_read(nodes, from, head, given, line) {
                    read.push(&given.readings);
                }
            }
        }
        if read.is_empty() {
            return false;
        }
        let Some(from) = from else {
            return true;
        };
        let scope = if from.is_file {
            ""
        } else {
            from.qualified.as_str()
        };
        read.iter().any(|reading| reading.any)
            || read.iter().any(|reading| {
                reading
                    .written
                    .iter()
                    .any(|written| written_may_change(written, scope))
            })
            || read.iter().any(|reading| {
                reading.elements.iter().any(|element| {
                    element_may_change_alone(seeds, lookups, reads, nodes, file, from, element, 0)
                })
            })
    }

    #[test]
    fn a_receiver_s_declarations_read_once_give_each_call_what_it_reads_on_its_own() {
        // Texts of functions, classes, declarations of receivers, loops and
        // usings between them, one the file's and one a header's; member
        // calls through each name, on every line, from each function, from
        // a class's and the file's node and from no node, in an order of
        // their own, of one `FileReads` for all of them.
        let lines = [
            "void F() {",
            "void G() {",
            "void it() {",
            "}",
            "class C {",
            "};",
            "  Iterator* it;",
            "  ns::inner::Iterator* it;",
            "  n0::Iterator* it;",
            "  std::vector<Iterator*> v;",
            "  std::map<int, Iterator*> v;",
            "  Iterator* a; C* b;",
            "  for (auto* x : v) {}",
            "  for (auto x : it) {}",
            "  auto it = Make();",
            "using namespace ns::inner;",
            "using namespace n0;",
            "using ns::inner::Iterator;",
            "namespace n0 { class Iterator {}; }",
        ];
        let noise = ["", "  int x;", "  // Iterator* it;"];
        let names = ["it->Next", "v.size", "x->Next", "a.b->Next", "b.it.Next"];
        let seeds = Seeds {
            targets: [(
                "Iterator".to_string(),
                vec![target("ns::inner::Iterator", "ns/inner/iter2.h")],
            )]
            .into(),
            open: OpenNames::default(),
            qualified: std::sync::OnceLock::new(),
        };
        let all_lookups = [
            lookups(&[]),
            lookups(&[("Iterator", "glob.h")]),
            lookups(&[("C::Iterator", "c.h"), ("n0::Iterator", "n0.h")]),
        ];
        let mut texts = RandomTexts(0xd1b5_4a32_d192_ed03);
        let (mut asked, mut changed) = (0usize, 0usize);
        for case in 0..DIFFERENTIAL_CASES / 50 {
            let own = random_lines(&mut texts, &lines, &noise, 30);
            let header = random_lines(&mut texts, &lines, &noise, 8);
            let reads = FileReads {
                receivers: receivers_reading(&[own.as_str(), header.as_str()], &seeds),
                usings: Arc::new(usings_of(&own)),
                headers: vec!["walk.h".to_string()],
                loose: Arc::new(loose_usings(&[own.as_str(), header.as_str()])),
                ..FileReads::default()
            };
            let nodes = [nodes_of(&own), nodes_of(&header)];
            let mut froms: Vec<Option<FromNode>> = nodes[0]
                .functions
                .iter()
                .map(|(start, _, name)| {
                    let class = nodes[0]
                        .classes
                        .iter()
                        .any(|(from, to, _)| from <= start && start <= to);
                    Some(FromNode {
                        qualified: if class {
                            format!("C::{name}")
                        } else {
                            name.clone()
                        },
                        is_file: false,
                        function_start: Some(*start),
                    })
                })
                .collect();
            froms.push(Some(FromNode {
                qualified: "C".to_string(),
                is_file: false,
                function_start: None,
            }));
            froms.push(Some(FromNode {
                qualified: "walk.cc".to_string(),
                is_file: true,
                function_start: None,
            }));
            froms.push(None);
            let count = i64::try_from(own.lines().count()).unwrap();
            let lookups = &all_lookups[case % all_lookups.len()];
            let mut questions: Vec<(usize, usize, i64)> = (0..froms.len())
                .flat_map(|from| {
                    (0..names.len())
                        .flat_map(move |name| (1..=count).map(move |line| (from, name, line)))
                })
                .collect();
            for at in (1..questions.len()).rev() {
                let other = usize::try_from(texts.next()).unwrap_or(0) % (at + 1);
                questions.swap(at, other);
            }
            for (from, name, line) in questions {
                let (from, name) = (froms[from].as_ref(), names[name]);
                let alone = receivers_may_change_alone(
                    &seeds, lookups, &reads, &nodes, "walk.cc", name, from, line,
                );
                asked += 1;
                changed += usize::from(alone);
                assert_eq!(
                    site_may_change(
                        &seeds,
                        lookups,
                        &reads,
                        &nodes,
                        "walk.cc",
                        name,
                        EdgeKind::Calls,
                        from,
                        line
                    ),
                    alone,
                    "{own:?} with {header:?}, {name} on line {line} from {from:?}"
                );
            }
        }
        // The texts reach both answers.
        assert!(
            changed > asked / 20 && changed < asked * 19 / 20,
            "{changed} of {asked} calls may change"
        );
    }

    #[test]
    fn a_loop_s_range_is_read_once_for_its_parentheses_and_only_when_it_hands_a_type_on() {
        let mut seeds = Seeds::default();
        seeds
            .targets
            .entry("Iterator".to_string())
            .or_default()
            .push(target("ns::inner::Iterator", "ns/inner/iter2.h"));
        let parens = |n: usize| format!("{}v{}", "(".repeat(n), ")".repeat(n));
        // A loop over `v` in `n` parentheses that types its variable from
        // the range's declaration.
        let handed = |n: usize| {
            format!(
                "void Walk() {{\n  std::vector<Iterator*> v;\n  for (auto x : {}) x->Next();\n}}\n",
                parens(n)
            )
        };
        // One in a macro, over a name no line gives a type.
        let unread = |n: usize| {
            format!(
                "#define LOOP for (auto x : {}) {{}}\nvoid Walk() {{\n  Iterator* q = nullptr; q->Next();\n}}\n",
                parens(n)
            )
        };
        let cost = |text: &str| {
            let (steps, _, receivers) = reading_cost(text);
            (steps, receivers, text.len())
        };
        let (half, receivers, _) = cost(&handed(2_000));
        assert_eq!(
            receivers["x"][0].readings.elements,
            [("v".to_string(), 0, 3)]
        );
        let (whole, receivers, bytes) = cost(&handed(4_000));
        assert_eq!(
            receivers["x"][0].readings.elements,
            [("v".to_string(), 0, 3)]
        );
        assert!(
            whole <= half * 5 / 2 && whole <= 3 * bytes,
            "handed: {half} steps for 2000 parentheses, {whole} for 4000 ({bytes} bytes)"
        );
        // Each byte the deeper parentheses add is read once, as code.
        let (half, receivers, fewer) = cost(&unread(2_000));
        assert!(!receivers.contains_key("x"));
        let (whole, receivers, bytes) = cost(&unread(4_000));
        assert!(!receivers.contains_key("x"));
        assert!(
            whole <= half + (bytes - fewer),
            "unread: {half} steps for 2000 parentheses, {whole} for 4000 ({fewer} and {bytes} bytes)"
        );
    }

    /// [`range_name`] as it stripped each pair of parentheses around the
    /// range with a pass over what they hold: the account its pairing in
    /// one pass is held to.
    fn range_name_alone(lines: &[String], colon: usize) -> Option<String> {
        let mut depth = 1usize;
        let mut range = String::new();
        'lines: for (offset, line) in lines.iter().take(RANGE_LINES).enumerate() {
            let from = if offset == 0 { colon + 1 } else { 0 };
            for c in line.get(from..)?.chars() {
                match c {
                    '"' | '\'' => return None,
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            break 'lines;
                        }
                    }
                    _ => {}
                }
                range.push(c);
            }
            range.push(' ');
        }
        if depth != 0 {
            return None;
        }
        let mut text = range.trim();
        loop {
            if text.starts_with('(') && text.ends_with(')') {
                let mut open = 0usize;
                let closes_first = text.char_indices().all(|(at, c)| {
                    match c {
                        '(' => open += 1,
                        ')' => open -= 1,
                        _ => {}
                    }
                    open > 0 || at == text.len() - 1
                });
                if closes_first {
                    text = text[1..text.len() - 1].trim();
                    continue;
                }
            }
            if let Some(rest) = text.strip_prefix('*') {
                text = rest.trim();
                continue;
            }
            break;
        }
        let name = text
            .strip_prefix("this")
            .and_then(|rest| rest.trim_start().strip_prefix("->"))
            .map_or(text, str::trim_start);
        let mut words = identifiers(name);
        let word = words.next()?;
        (word == name && words.next().is_none()).then(|| word.to_string())
    }

    #[test]
    fn a_range_s_parentheses_paired_at_once_strip_as_those_read_pair_by_pair() {
        // Headers past a loop's `:`, over lines, of parentheses, `*`s,
        // names, member accesses, literals and white space.
        let code = [
            "(", "(", "(", ")", ")", ")", "((", "))", "*", "* ", "*(", "this", "this->", " -> ",
            "items", "v", "a.b", "f()", ",", " ", "\n", "\"", "'", "é",
        ];
        let mut texts = RandomTexts(0x9e37_79b9_7f4a_7c15);
        let (mut names, mut stripped) = (0usize, 0usize);
        for _ in 0..DIFFERENTIAL_CASES {
            let text = format!(
                "for (auto x : {}",
                texts.text(&code, &["\t", "\u{a0}", "\u{3000}"], 24)
            );
            let lines: Vec<String> = text.split('\n').map(str::to_string).collect();
            let colon = text.find(':').unwrap();
            let alone = range_name_alone(&lines, colon);
            names += usize::from(alone.is_some());
            stripped += usize::from(
                alone.is_some() && text[colon + 1..].trim_start().starts_with(['(', '*']),
            );
            assert_eq!(range_name(&lines, colon), alone, "{text:?}");
        }
        // The texts reach names, many of them in parentheses or past `*`s.
        assert!(
            names > DIFFERENTIAL_CASES / 50 && stripped > DIFFERENTIAL_CASES / 200,
            "{names} names, {stripped} past parentheses or `*`s"
        );
    }

    /// [`Seeds::close`] as it passed over every base and alias until none
    /// joined: the account its telling once is held to.
    fn close_alone(
        seeds: &mut Seeds,
        bases: &[&Derivation],
        aliases: &[(String, String, String)],
        owners: Option<&Lookups>,
        base_joins: &mut dyn FnMut(&Target, &Derivation) -> bool,
    ) {
        loop {
            let before = seeds.open.len();
            for base in bases {
                step!(1);
                if seeds.contains(&base.class_name) {
                    continue;
                }
                let joins = seeds.open.contains(&base.base_name)
                    || seeds.targets.get(&base.base_name).is_some_and(|targets| {
                        targets.iter().any(|target| base_joins(target, base))
                    });
                if joins {
                    seeds.open.insert(base.class_name.clone());
                }
            }
            for (qualified, name, declaration) in aliases {
                step!(1);
                if seeds.contains(name) {
                    continue;
                }
                let names_one = identifiers(declaration).any(|word| {
                    seeds.open.contains(word)
                        || seeds.targets.get(word).is_some_and(|targets| {
                            targets.iter().any(|target| {
                                !target.narrowable
                                    || alias_may_name(&target.qualified, qualified, declaration)
                                    || owners.is_some_and(|lookups| {
                                        alias_may_own(
                                            lookups,
                                            &target.qualified,
                                            qualified,
                                            name,
                                            declaration,
                                        )
                                    })
                            })
                        })
                });
                if names_one {
                    seeds.open.insert(name.clone());
                }
            }
            if seeds.open.len() == before {
                break;
            }
        }
    }

    #[test]
    fn seeds_closed_by_telling_each_base_and_alias_once_are_those_closed_by_passes() {
        // Bases and aliases over a few names, the targets', some open, in
        // random orders, with a base's answer and an alias's lookups of
        // their own: the open seeds are those the passes give.
        let names = ["A", "B", "C", "D", "E", "Iterator", "Slice"];
        let lookups = lookups(&[("A", "a.h"), ("ns::B", "b.h")]);
        let mut texts = RandomTexts(0x3c6e_f372_fe94_f82b);
        let mut joined = 0usize;
        for _ in 0..DIFFERENTIAL_CASES / 10 {
            let mut pick = || names[usize::try_from(texts.next()).unwrap_or(0) % names.len()];
            let bases: Vec<Derivation> = (0..6)
                .map(|line| Derivation {
                    class: format!("ns::{}", pick()),
                    class_name: pick().to_string(),
                    file: "chain.h".to_string(),
                    base_name: pick().to_string(),
                    target: None,
                    line,
                    col: 0,
                })
                .collect();
            let aliases: Vec<(String, String, String)> = (0..6)
                .map(|_| {
                    let (name, written) = (pick(), pick());
                    let declaration = if written == "Iterator" {
                        format!("typedef ns::inner::Iterator {name}")
                    } else {
                        format!("using {name} = {written}")
                    };
                    (format!("ns::{name}"), name.to_string(), declaration)
                })
                .collect();
            let open = pick();
            let start = || Seeds {
                targets: [
                    (
                        "Iterator".to_string(),
                        vec![target("ns::inner::Iterator", "ns/inner/iter2.h")],
                    ),
                    (
                        "Slice".to_string(),
                        vec![Target {
                            narrowable: false,
                            ..target("ns::Slice", "ns/slice.h")
                        }],
                    ),
                ]
                .into(),
                open: if open == "E" || open == "D" {
                    OpenNames::from(HashSet::from([open.to_string()]))
                } else {
                    OpenNames::default()
                },
                qualified: std::sync::OnceLock::new(),
            };
            let bases: Vec<&Derivation> = bases.iter().collect();
            let joins = |target: &Target, base: &Derivation| {
                !(target.qualified.len()
                    + base.class_name.len()
                    + usize::try_from(base.line).unwrap())
                .is_multiple_of(3)
            };
            let (mut closed, mut alone) = (start(), start());
            closed.close(&bases, &aliases, Some(&lookups), &mut |targets, base| {
                targets.targets.iter().any(|target| joins(target, base))
            });
            close_alone(
                &mut alone,
                &bases,
                &aliases,
                Some(&lookups),
                &mut |target, base| joins(target, base),
            );
            joined += alone.open.len();
            assert_eq!(closed.open, alone.open, "{bases:?} {aliases:?}");
        }
        assert!(joined > DIFFERENTIAL_CASES / 10, "{joined} joined");
    }

    /// The first 2,000 cases are enough: with the prefixes of an alias's
    /// scope cut to the root, or to the root and its first segment, any
    /// prefix taken as one a path's tail is joined past, a run of what the
    /// alias writes read back past any separator, or its paths told whatever
    /// names they write, this test fails by its 14th case.
    #[test]
    fn aliases_told_by_an_index_of_their_names_targets_are_those_told_by_each_target() {
        // Many targets of a few names, qualified as plain paths and not
        // (`ns:::Iterator`, `ns:Iterator`), some not narrowable; aliases in
        // scopes around and apart from them, declaring paths spelled with
        // white space, leading `::`s, digits, template arguments, pointers
        // and other declarators; unchanged classes of the spellings around
        // them. With the owners and without, the open seeds are those
        // [`close_alone`] gives, telling each alias by each target.
        let names = ["Iterator", "Slice", "A"];
        let qualified = [
            "Iterator",
            "ns::Iterator",
            "ns::inner::Iterator",
            "e1::Iterator",
            "x::y::Iterator",
            "ns:::Iterator",
            "ns:Iterator",
            "Slice",
            "ns::Slice",
            "x::Slice",
            "ns::inner::A",
            "A",
        ];
        let scopes = [
            "",
            "ns",
            "ns::inner",
            "e1",
            "x::y",
            "x",
            "ns::inner::deep",
            "q",
        ];
        let written = [
            "Iterator",
            "ns::Iterator",
            "ns :: inner ::Iterator",
            "::ns::inner::Iterator",
            "inner::Iterator",
            "y::Iterator",
            "x::y::Iterator",
            "e1::Iterator<int>",
            "1ns::Iterator",
            "const ns::Slice*",
            "Slice",
            "x:::Slice",
            "ns:Iterator",
            "inner::A",
            "A",
            "std::vector<A>",
            "Iterator::Iterator",
        ];
        let mut texts = RandomTexts(0x5be0_cd19_137e_2179);
        let mut pick = |len: usize| usize::try_from(texts.next()).unwrap_or(0) % len;
        let mut joined = 0usize;
        for case in 0..DIFFERENTIAL_CASES / 50 {
            let mut targets: HashMap<String, Vec<Target>> = HashMap::new();
            for _ in 0..1 + pick(6) {
                let at = qualified[pick(qualified.len())];
                let name = if pick(8) == 0 {
                    names[pick(names.len())]
                } else {
                    at.rsplit(':').next().unwrap_or(at)
                };
                targets.entry(name.to_string()).or_default().push(Target {
                    narrowable: pick(10) != 0,
                    ..target(at, "ns/inner/iter2.h")
                });
            }
            let aliases: Vec<(String, String, String)> = (0..1 + pick(6))
                .map(|i| {
                    let scope = scopes[pick(scopes.len())];
                    let name = format!("T{i}");
                    let path = written[pick(written.len())];
                    let declaration = match pick(4) {
                        0 => format!("using {name} = {path}"),
                        1 => format!("typedef {path}* P, {name}"),
                        2 => format!("typedef {path} (*{name})(int)"),
                        _ => format!("typedef {path} {name}"),
                    };
                    let qualified = if scope.is_empty() {
                        name.clone()
                    } else {
                        format!("{scope}::{name}")
                    };
                    (qualified, name, declaration)
                })
                .collect();
            let unchanged: Vec<(&str, &str)> = qualified
                .iter()
                .chain(&["q::Iterator", "x::y::Slice", "ns::inner::Iterator"])
                .filter(|_| pick(3) == 0)
                .map(|qualified| (*qualified, "glob.h"))
                .collect();
            let lookups = lookups(&unchanged);
            let owners = (case % 2 == 0).then_some(&lookups);
            let start = || Seeds {
                targets: targets.clone(),
                open: OpenNames::default(),
                qualified: std::sync::OnceLock::new(),
            };
            let (mut closed, mut alone) = (start(), start());
            closed.close(&[], &aliases, owners, &mut |_, _| true);
            close_alone(&mut alone, &[], &aliases, owners, &mut |_, _| true);
            joined += alone.open.len();
            assert_eq!(
                closed.open, alone.open,
                "{targets:?} {aliases:?} {unchanged:?}"
            );
        }
        assert!(joined > DIFFERENTIAL_CASES / 50, "{joined} joined");
    }

    /// The first 2,000 cases are enough: with the prefixes of an alias's
    /// scope cut to the root, or to the root and its first segment, any
    /// prefix taken as one a path's tail is joined past, or a run of what
    /// the alias writes read back past any separator, this test fails by
    /// its 42nd case.
    #[test]
    fn aliases_told_by_the_segments_of_their_names_targets_are_those_told_by_each_target() {
        // Targets of a few names in random namespaces of a few segments, the
        // aliases' scopes and the paths they write drawn from the same
        // segments, so that a prefix of an alias's scope joined to a run of
        // what it writes is often a target, and as often a segment off;
        // runs parted by `::`, ` :: `, white space and other punctuation,
        // some led by `::`; odd and wide targets among them. With the owners
        // and without, the open seeds are those [`close_alone`] gives,
        // telling each alias by each target past each scope around it.
        let segments = ["a", "b", "q", "T", "U", "a1"];
        let mut texts = RandomTexts(0x9b05_688c_2b3e_6c1f);
        let mut pick = |len: usize| usize::try_from(texts.next()).unwrap_or(0) % len;
        let mut joined = 0usize;
        for case in 0..DIFFERENTIAL_CASES / 50 {
            let path = |pick: &mut dyn FnMut(usize) -> usize, most: usize| {
                (0..pick(most + 1))
                    .map(|_| segments[pick(segments.len())])
                    .collect::<Vec<_>>()
                    .join("::")
            };
            let mut targets: HashMap<String, Vec<Target>> = HashMap::new();
            for _ in 0..1 + pick(8) {
                let name = ["T", "U"][pick(2)];
                let scope = path(&mut pick, 5);
                let qualified = match (scope.is_empty(), pick(12)) {
                    (_, 0) => format!("{scope}:::{name}"),
                    (true, _) => name.to_string(),
                    (false, _) => format!("{scope}::{name}"),
                };
                targets.entry(name.to_string()).or_default().push(Target {
                    narrowable: pick(16) != 0,
                    ..target(&qualified, "deep.h")
                });
            }
            let separators = ["::", "::", "::", " :: ", " ", "<", ", ", ":::"];
            let aliases: Vec<(String, String, String)> = (0..1 + pick(5))
                .map(|i| {
                    let scope = path(&mut pick, 5);
                    let name = format!("X{i}");
                    let mut written = if pick(4) == 0 {
                        "::".to_string()
                    } else {
                        String::new()
                    };
                    for at in 0..1 + pick(7) {
                        if at > 0 {
                            written.push_str(separators[pick(separators.len())]);
                        }
                        written.push_str(segments[pick(segments.len())]);
                    }
                    let declaration = if pick(2) == 0 {
                        format!("typedef {written} {name}")
                    } else {
                        format!("using {name} = {written}")
                    };
                    let qualified = if scope.is_empty() {
                        name.clone()
                    } else {
                        format!("{scope}::{name}")
                    };
                    (qualified, name, declaration)
                })
                .collect();
            let unchanged: Vec<(String, &str)> = (0..pick(4))
                .map(|_| {
                    let scope = path(&mut pick, 3);
                    let name = ["T", "U"][pick(2)];
                    let qualified = if scope.is_empty() {
                        name.to_string()
                    } else {
                        format!("{scope}::{name}")
                    };
                    (qualified, "glob.h")
                })
                .collect();
            let unchanged: Vec<(&str, &str)> = unchanged
                .iter()
                .map(|(qualified, file)| (qualified.as_str(), *file))
                .collect();
            let lookups = lookups(&unchanged);
            let owners = (case % 2 == 0).then_some(&lookups);
            let start = || Seeds {
                targets: targets.clone(),
                open: OpenNames::default(),
                qualified: std::sync::OnceLock::new(),
            };
            let (mut closed, mut alone) = (start(), start());
            closed.close(&[], &aliases, owners, &mut |_, _| true);
            close_alone(&mut alone, &[], &aliases, owners, &mut |_, _| true);
            joined += alone.open.len();
            assert_eq!(
                closed.open, alone.open,
                "{targets:?} {aliases:?} {unchanged:?}"
            );
        }
        assert!(joined > DIFFERENTIAL_CASES / 250, "{joined} joined");
    }

    /// [`writes_namespace_path`] as each skip read the comment it met to its
    /// end: the account its comment ends found once are held to.
    fn writes_namespace_path_alone(text: &str, last: &str, name: &str) -> NamespaceWriting {
        let bytes = text.as_bytes();
        let code_space = |mut at: usize| loop {
            while at < bytes.len() && bytes[at].is_ascii_whitespace() {
                at += 1;
            }
            let rest = bytes.get(at..).unwrap_or_default();
            if rest.starts_with(b"//") {
                at = rest
                    .iter()
                    .position(|&byte| byte == b'\n')
                    .map_or(bytes.len(), |offset| at + offset);
            } else if rest.starts_with(b"/*") {
                at = rest[2..]
                    .windows(2)
                    .position(|pair| pair == b"*/")
                    .map_or(bytes.len(), |offset| at + 2 + offset + 2);
            } else {
                return at;
            }
        };
        let using_space = |mut at: usize| loop {
            at = code_space(at);
            match bytes.get(at) {
                Some(0x0b) => at += 1,
                Some(byte) if !byte.is_ascii() => match text[at..].chars().next() {
                    Some(c) if c.is_whitespace() => at += c.len_utf8(),
                    _ => return at,
                },
                _ => return at,
            }
        };
        let is_name = |byte: u8| byte == b'_' || byte.is_ascii_alphanumeric();
        let mut out = NamespaceWriting::default();
        for at in name_offsets(text, last) {
            let after = using_space(at + last.len());
            if !bytes[after..].starts_with(b"::") {
                out.may_end |= bytes[after..].starts_with(b";");
                continue;
            }
            let rest = &bytes[using_space(after + 2)..];
            out.path |= rest.starts_with(name.as_bytes())
                && rest.get(name.len()).is_none_or(|&byte| !is_name(byte));
        }
        out
    }

    #[test]
    fn a_namespace_s_writings_read_past_comments_once_are_those_read_one_by_one() {
        let code = [
            "inner",
            "inner ",
            "::",
            ":: ",
            ";",
            "Iterator",
            "x",
            "/*",
            "*/",
            "/* c */",
            "*",
            "/",
            "//",
            "// c\n",
            "\n",
            " ",
            "inner::Iterator",
        ];
        let mut texts = RandomTexts(0xa54f_f53a_5f1d_36f1);
        let (mut paths, mut ends) = (0usize, 0usize);
        for _ in 0..DIFFERENTIAL_CASES {
            let text = texts.text(&code, &NOISE, 24);
            let alone = writes_namespace_path_alone(&text, "inner", "Iterator");
            paths += usize::from(alone.path);
            ends += usize::from(alone.may_end);
            assert_eq!(
                writes_namespace_path(&text, "inner", "Iterator"),
                alone,
                "{text:?}"
            );
        }
        assert!(
            paths > DIFFERENTIAL_CASES / 100 && ends > DIFFERENTIAL_CASES / 100,
            "{paths} paths, {ends} ends"
        );
    }

    #[test]
    fn a_namespace_s_writings_are_read_past_comments_in_proportion_to_the_text() {
        // `n` writings of a namespace's last segment, each opening a block
        // comment that the last one's close ends, or each opening a line
        // comment on one line, then a path through it.
        let block = |n: usize| format!("{}*/ inner::Iterator* a;\n", "inner /* ".repeat(n));
        let line = |n: usize| format!("{}\ninner::Iterator* a;\n", "inner // ".repeat(n));
        for (label, shape) in [
            ("block", &block as &dyn Fn(usize) -> String),
            ("line", &line),
        ] {
            let cost = |n: usize| {
                let text = shape(n);
                STEPS.with(|steps| steps.set(0));
                let written = writes_namespace_path(&text, "inner", "Iterator");
                assert_eq!(
                    written,
                    NamespaceWriting {
                        path: true,
                        may_end: false
                    },
                    "{label}"
                );
                (STEPS.with(std::cell::Cell::get), text.len())
            };
            let (half, _) = cost(2_000);
            let (whole, bytes) = cost(4_000);
            assert!(
                whole <= half * 5 / 2 && whole <= bytes * 4,
                "{label}: {half} steps for 2000 writings, {whole} for 4000 ({bytes} bytes)"
            );
        }
    }

    #[test]
    fn a_chain_of_aliases_or_bases_closes_in_proportion_to_its_length() {
        // `k` typedefs, each of the one before it, from one of the target,
        // and `k` classes, each deriving from the one before it, from the
        // target: written last to first, so a pass over them in order joins
        // one at a time.
        let seeds = || Seeds {
            targets: [(
                "Iterator".to_string(),
                vec![target("ns::inner::Iterator", "ns/inner/iter2.h")],
            )]
            .into(),
            open: OpenNames::default(),
            qualified: std::sync::OnceLock::new(),
        };
        let name = |prefix: &str, i: usize| format!("{prefix}{i:07}");
        let aliases = |k: usize| -> Vec<(String, String, String)> {
            (0..=k)
                .map(|i| {
                    let declaration = if i == k {
                        format!("typedef ns::inner::Iterator {}", name("T", i))
                    } else {
                        format!("typedef {} {}", name("T", i + 1), name("T", i))
                    };
                    (name("T", i), name("T", i), declaration)
                })
                .collect()
        };
        let bases = |k: usize| -> Vec<Derivation> {
            (0..=k)
                .map(|i| Derivation {
                    class: name("D", i),
                    class_name: name("D", i),
                    file: "chain.h".to_string(),
                    base_name: if i == k {
                        "Iterator".to_string()
                    } else {
                        name("D", i + 1)
                    },
                    target: None,
                    line: i64::try_from(i + 1).unwrap(),
                    col: 0,
                })
                .collect()
        };
        let lookups = lookups(&[]);
        let cost = |k: usize| {
            let (aliases, bases) = (aliases(k), bases(k));
            let bases: Vec<&Derivation> = bases.iter().collect();
            let mut closed = seeds();
            STEPS.with(|steps| steps.set(0));
            closed.close(&bases, &aliases, Some(&lookups), &mut |_, _| true);
            let steps = STEPS.with(std::cell::Cell::get);
            assert!((0..=k).all(|i| closed.open.contains(&name("T", i))));
            assert!((0..=k).all(|i| closed.open.contains(&name("D", i))));
            steps
        };
        let (half, whole) = (cost(1_000), cost(2_000));
        assert!(
            whole <= half * 5 / 2 && whole <= 2_000 * 16,
            "{half} steps for 1000, {whole} for 2000"
        );
    }

    #[test]
    fn the_aliases_of_a_name_many_targets_share_are_told_in_proportion_to_both() {
        // `n` namespaces each bring an `Iterator`, and a header writes `n`
        // `typedef Iterator A_i;` in the global scope, where the unchanged
        // global `Iterator` is what each alias names: no alias may name a
        // target or own one, so none joins. With no global `Iterator`, each
        // may own every target, and each joins.
        let seeds = |n: usize| Seeds {
            targets: [(
                "Iterator".to_string(),
                (0..n)
                    .map(|i| target(&format!("e{i}::Iterator"), "ns/inner/iter2.h"))
                    .collect(),
            )]
            .into(),
            open: OpenNames::default(),
            qualified: std::sync::OnceLock::new(),
        };
        let aliases = |n: usize| -> Vec<(String, String, String)> {
            (0..n)
                .map(|i| {
                    let name = format!("A{i:06}");
                    (
                        name.clone(),
                        name.clone(),
                        format!("typedef Iterator {name}"),
                    )
                })
                .collect()
        };
        let cost = |n: usize, unchanged: &[(&str, &str)]| {
            let (aliases, lookups) = (aliases(n), lookups(unchanged));
            let mut closed = seeds(n);
            STEPS.with(|steps| steps.set(0));
            closed.close(&[], &aliases, Some(&lookups), &mut |_, _| true);
            let bytes: usize = aliases
                .iter()
                .map(|(_, _, declaration)| declaration.len())
                .sum();
            (STEPS.with(std::cell::Cell::get), closed.open.len(), bytes)
        };
        let global = [("Iterator", "glob.h")];
        let (half, joined, _) = cost(300, &global);
        assert_eq!(joined, 0);
        let (whole, joined, bytes) = cost(600, &global);
        assert_eq!(joined, 0);
        assert!(
            whole <= half * 5 / 2 && whole <= 4 * (bytes + 600),
            "{half} steps for 300 aliases and targets, {whole} for 600 ({bytes} bytes)"
        );
        let (_, joined, _) = cost(300, &[]);
        assert_eq!(joined, 300);
    }

    #[test]
    fn the_aliases_deep_in_namespaces_are_told_in_proportion_to_their_scopes_and_paths() {
        // `T` comes in `a::…::a` (`d` segments), and `n` aliases in
        // `q::…::q` (`d` segments) each write `b::a::…::a::T` (`d - 1`
        // `a`s): no scope around an alias joined to a run of the names its
        // declaration writes is the target, so none joins. An alias in
        // `a::…::a` (`k` segments) writing the rest of the target's path, a
        // path ending in it, or the whole of it with a leading `::`, joins;
        // one writing a segment too few, or one in a scope that is no prefix
        // of the target's, does not.
        let deep = |segment: &str, k: usize| vec![segment; k].join("::");
        let seeds = |d: usize| Seeds {
            targets: [(
                "T".to_string(),
                vec![target(&format!("{}::T", deep("a", d)), "deep.h")],
            )]
            .into(),
            open: OpenNames::default(),
            qualified: std::sync::OnceLock::new(),
        };
        let cost = |n: usize, d: usize| {
            let aliases: Vec<(String, String, String)> = (0..n)
                .map(|i| {
                    let name = format!("X{i:06}");
                    (
                        format!("{}::{name}", deep("q", d)),
                        name.clone(),
                        format!("typedef b::{}::T {name}", deep("a", d - 1)),
                    )
                })
                .collect();
            let mut closed = seeds(d);
            STEPS.with(|steps| steps.set(0));
            closed.close(&[], &aliases, None, &mut |_, _| true);
            let bytes: usize = aliases
                .iter()
                .map(|(qualified, _, declaration)| qualified.len() + declaration.len())
                .sum();
            (STEPS.with(std::cell::Cell::get), closed.open.len(), bytes)
        };
        let (half, joined, _) = cost(4, 40);
        assert_eq!(joined, 0);
        let (many, joined, many_bytes) = cost(8, 40);
        assert_eq!(joined, 0);
        let (deeper, joined, deeper_bytes) = cost(4, 80);
        assert_eq!(joined, 0);
        assert!(
            many <= half * 5 / 2
                && deeper <= half * 5 / 2
                && many <= 4 * many_bytes
                && deeper <= 4 * deeper_bytes,
            "{half} steps for 4 aliases 40 deep, {many} for 8 ({many_bytes} bytes), \
             {deeper} for 4 aliases 80 deep ({deeper_bytes} bytes)"
        );
        let joins = |scope: String, written: String| {
            let mut closed = seeds(40);
            let alias = (
                if scope.is_empty() {
                    "A".to_string()
                } else {
                    format!("{scope}::A")
                },
                "A".to_string(),
                format!("typedef {written} A"),
            );
            closed.close(&[], &[alias], None, &mut |_, _| true);
            closed.open.contains("A")
        };
        for k in [0, 1, 20, 39, 40] {
            let rest = format!("{}::T", deep("a", 40 - k))
                .trim_start_matches("::")
                .to_string();
            assert!(joins(deep("a", k), rest.clone()), "{k} past a::…::a");
            assert!(
                joins(deep("a", k), format!("b::{rest}")),
                "{k} ending in it"
            );
            assert!(
                joins(deep("a", k), format!("::{}::T", deep("a", 40))),
                "{k} past ::"
            );
            if k > 0 {
                let short = rest.split_once("::").map_or("", |(_, short)| short);
                assert!(
                    !joins(deep("a", k), short.to_string()),
                    "{k} a segment short"
                );
                assert!(!joins(deep("q", k), rest.clone()), "{k} in q::…::q");
            }
        }
    }

    #[test]
    fn a_type_s_members_by_owner_are_those_its_owners_filter_gives() {
        // Owners of random scopes, some the type's, some inside it, some
        // sharing its prefix without a `::` (`a::bc`, `a:`): the members
        // looked up by owner are those the owners' filter gives.
        let scopes = [
            "a", "a::b", "a::bc", "a::b::c", "ab", "a:", "a::", "b", "", "a::b::",
        ];
        let mut texts = RandomTexts(0x6a09_e667_f3bc_c908);
        let mut found = 0usize;
        for _ in 0..DIFFERENTIAL_CASES / 10 {
            let count = usize::try_from(texts.next()).unwrap_or(0) % 12;
            let members: Vec<(String, String)> = (0..count)
                .map(|i| {
                    let at = usize::try_from(texts.next()).unwrap_or(0) % scopes.len();
                    (scopes[at].to_string(), format!("m{i}"))
                })
                .collect();
            let by_owner = members_by_owner(&members);
            for qualified in scopes {
                let inside = format!("{qualified}::");
                let filtered: BTreeSet<String> = members
                    .iter()
                    .filter(|(owner, _)| owner == qualified || owner.starts_with(&inside))
                    .map(|(_, member)| member.clone())
                    .collect();
                found += filtered.len();
                assert_eq!(
                    members_of_type(&by_owner, qualified),
                    filtered,
                    "{members:?} {qualified:?}"
                );
            }
        }
        assert!(found > DIFFERENTIAL_CASES / 2, "{found} members found");
    }

    #[test]
    fn a_file_of_many_types_reads_each_type_s_members_once() {
        // A header that comes with `k` classes `n_i::x::Iterator`, each with
        // a method `Next`: each declared type takes its own members.
        let cost = |k: usize| {
            let dir = std::env::temp_dir().join(format!(
                "cg-cpp-type-members-{}-{k}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("clock after epoch")
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).expect("mkdir");
            let mut store = Store::open(&dir.join("index.db")).expect("open");
            let file = "types.h".to_string();
            let node = |kind: NodeKind, qualified: String, name: &str, line: i64| Node {
                id: format!("{}:{file}:{qualified}", kind.as_str()),
                kind,
                name: name.to_string(),
                qualified_name: qualified,
                file_path: file.clone(),
                language: Language::Cpp,
                start_line: line,
                end_line: line,
                start_column: 0,
                end_column: 0,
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
            };
            let mut changes = CppChanges::default();
            changes.before_change(&store, &file, true).expect("before");
            let nodes: Vec<Node> = (0..k)
                .flat_map(|i| {
                    let line = i64::try_from(i + 1).unwrap();
                    let class = format!("n{i}::x::Iterator");
                    [
                        node(NodeKind::Class, class.clone(), "Iterator", line),
                        node(NodeKind::Method, format!("{class}::Next"), "Next", line),
                    ]
                })
                .collect();
            store.upsert_nodes(&nodes).expect("nodes");
            changes
                .after_change(&store, &file, true, true)
                .expect("after");
            STEPS.with(|steps| steps.set(0));
            let touched = changes.touched_names(&store, |_| None).expect("touched");
            let steps = STEPS.with(std::cell::Cell::get);
            let targets = touched
                .declared
                .targets
                .get("Iterator")
                .cloned()
                .unwrap_or_default();
            assert_eq!(targets.len(), k);
            assert!(
                targets
                    .iter()
                    .all(|target| target.members == ["Next".to_string()].into())
            );
            drop(store);
            let _ = std::fs::remove_dir_all(&dir);
            steps
        };
        let (half, whole) = (cost(1_000), cost(2_000));
        assert!(
            whole <= half * 5 / 2 && whole <= 2_000 * 8,
            "{half} steps for 1000 types, {whole} for 2000"
        );
    }

    /// A store holding the global class `Iterator` (`glob.h`) and `k`
    /// classes `D_i` deriving from it, one a line of `bases.h` (`struct D_i :
    /// Iterator {};`, its edge reaching the class), with the text of
    /// `bases.h`, for [`CppChanges::touched_names`].
    fn derived_from_global(dir: &Path, k: usize) -> (Store, String) {
        let mut store = Store::open(&dir.join("index.db")).expect("open");
        let node = |file: &str, qualified: String, line: i64| Node {
            id: format!("class:{file}:{qualified}"),
            kind: NodeKind::Struct,
            name: qualified
                .rsplit("::")
                .next()
                .unwrap_or_default()
                .to_string(),
            qualified_name: qualified,
            file_path: file.to_string(),
            language: Language::Cpp,
            start_line: line,
            end_line: line,
            start_column: 0,
            end_column: 0,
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
        };
        let global = node("glob.h", "Iterator".to_string(), 1);
        let derived: Vec<Node> = (0..k)
            .map(|i| node("bases.h", format!("D{i:06}"), i64::try_from(i + 1).unwrap()))
            .collect();
        let edges: Vec<codegraph_core::types::Edge> = derived
            .iter()
            .map(|class| codegraph_core::types::Edge {
                id: None,
                source: class.id.clone(),
                target: global.id.clone(),
                kind: EdgeKind::Extends,
                metadata: None,
                line: Some(class.start_line),
                col: Some(17),
                provenance: None,
            })
            .collect();
        store.upsert_nodes(&[global]).expect("global");
        store.upsert_nodes(&derived).expect("derived");
        store.insert_edges(&edges).expect("edges");
        let text: String = (0..k)
            .map(|i| format!("struct D{i:06} : Iterator {{}};\n"))
            .collect();
        (store, text)
    }

    #[test]
    fn the_bases_of_a_name_many_types_came_under_are_told_in_proportion_to_both() {
        // `k` namespaces each bring an `Iterator`, and `k` classes of an
        // unchanged header derive from the global `Iterator`, which their
        // base clauses' lookups find first: no class joins, each base told
        // by every type that came under its name.
        let cost = |k: usize| {
            let dir = std::env::temp_dir().join(format!(
                "cg-cpp-base-targets-{}-{k}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("clock after epoch")
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).expect("mkdir");
            let (mut store, text) = derived_from_global(&dir, k);
            let file = "ns/inner/iter2.h".to_string();
            let mut changes = CppChanges::default();
            changes.before_change(&store, &file, true).expect("before");
            let came: Vec<Node> = (0..k)
                .map(|i| Node {
                    id: format!("class:{file}:e{i}::Iterator"),
                    kind: NodeKind::Class,
                    name: "Iterator".to_string(),
                    qualified_name: format!("e{i}::Iterator"),
                    file_path: file.clone(),
                    language: Language::Cpp,
                    start_line: i64::try_from(i + 1).unwrap(),
                    end_line: i64::try_from(i + 1).unwrap(),
                    start_column: 0,
                    end_column: 0,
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
                .collect();
            store.upsert_nodes(&came).expect("came");
            changes
                .after_change(&store, &file, true, true)
                .expect("after");
            STEPS.with(|steps| steps.set(0));
            let touched = changes
                .touched_names(&store, |path| (path == "bases.h").then(|| text.clone()))
                .expect("touched");
            let steps = STEPS.with(std::cell::Cell::get);
            assert_eq!(
                touched.declared.targets.get("Iterator").map_or(0, Vec::len),
                k
            );
            let joined = touched.declared.open.len();
            drop(store);
            let _ = std::fs::remove_dir_all(&dir);
            (steps, joined, text.len())
        };
        let (half, joined, _) = cost(300);
        assert_eq!(joined, 0);
        let (whole, joined, bytes) = cost(600);
        assert_eq!(joined, 0);
        assert!(
            whole <= half * 5 / 2 && whole <= 4 * (bytes + 600),
            "{half} steps for 300 bases and types, {whole} for 600 ({bytes} bytes)"
        );
    }

    #[test]
    fn the_methods_one_class_gained_share_one_closure_of_its_seeds() {
        // `ns::inner::Iterator` gains `k` methods, and an unchanged header
        // declares `k` aliases of no class (`typedef int A_i;`), or `k`
        // classes deriving from it: each method's seeds are the class and,
        // with the classes, every one of them.
        let cost = |k: usize, derived: bool| {
            let dir = std::env::temp_dir().join(format!(
                "cg-cpp-gained-close-{}-{k}-{derived}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("clock after epoch")
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).expect("mkdir");
            let mut store = Store::open(&dir.join("index.db")).expect("open");
            let node = |kind: NodeKind, file: &str, qualified: String, line: usize| Node {
                id: format!("{}:{file}:{qualified}", kind.as_str()),
                kind,
                name: qualified
                    .rsplit("::")
                    .next()
                    .unwrap_or_default()
                    .to_string(),
                qualified_name: qualified,
                file_path: file.to_string(),
                language: Language::Cpp,
                start_line: i64::try_from(line).unwrap(),
                end_line: i64::try_from(line).unwrap(),
                start_column: 0,
                end_column: 0,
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
            };
            let file = "ns/inner/iter2.h";
            let class = node(NodeKind::Class, file, "ns::inner::Iterator".to_string(), 1);
            store
                .upsert_nodes(std::slice::from_ref(&class))
                .expect("class");
            if derived {
                let classes: Vec<Node> = (0..k)
                    .map(|i| node(NodeKind::Struct, "bases.h", format!("D{i:06}"), i + 1))
                    .collect();
                let edges: Vec<codegraph_core::types::Edge> = classes
                    .iter()
                    .map(|derived| codegraph_core::types::Edge {
                        id: None,
                        source: derived.id.clone(),
                        target: class.id.clone(),
                        kind: EdgeKind::Extends,
                        metadata: None,
                        line: Some(derived.start_line),
                        col: Some(17),
                        provenance: None,
                    })
                    .collect();
                store.upsert_nodes(&classes).expect("classes");
                store.insert_edges(&edges).expect("edges");
            } else {
                let aliases: Vec<Node> = (0..k)
                    .map(|i| {
                        let name = format!("A{i:06}");
                        Node {
                            signature: Some(format!("typedef int {name}")),
                            ..node(NodeKind::TypeAlias, "aliases.h", name, i + 1)
                        }
                    })
                    .collect();
                store.upsert_nodes(&aliases).expect("aliases");
            }
            let mut changes = CppChanges::default();
            changes.before_change(&store, file, true).expect("before");
            let methods: Vec<Node> = (0..k)
                .map(|i| {
                    node(
                        NodeKind::Method,
                        file,
                        format!("ns::inner::Iterator::M{i}"),
                        i + 2,
                    )
                })
                .collect();
            store.upsert_nodes(&methods).expect("methods");
            changes
                .after_change(&store, file, true, true)
                .expect("after");
            STEPS.with(|steps| steps.set(0));
            let touched = changes.touched_names(&store, |_| None).expect("touched");
            let steps = STEPS.with(std::cell::Cell::get);
            assert_eq!(touched.gained.len(), k);
            for (method, seeds) in &touched.gained {
                let targets = &seeds.targets["Iterator"];
                assert_eq!(targets.len(), 1);
                assert_eq!(targets[0].qualified, "ns::inner::Iterator");
                assert_eq!(targets[0].members, [method.clone()].into());
                assert_eq!(seeds.open.len(), if derived { k } else { 0 });
            }
            drop(store);
            let _ = std::fs::remove_dir_all(&dir);
            steps
        };
        for derived in [false, true] {
            let (half, whole) = (cost(1_000, derived), cost(2_000, derived));
            assert!(
                whole <= half * 5 / 2 && whole <= 2_000 * 16,
                "derived {derived}: {half} steps for 1000 methods, {whole} for 2000"
            );
        }
    }

    /// The open names the gained methods' seeds keep, each kept set once.
    fn open_held(gained: &BTreeMap<String, Seeds>) -> usize {
        let mut seen: HashSet<usize> = HashSet::new();
        gained
            .values()
            .map(|seeds| seeds.open.held(&mut seen))
            .sum()
    }

    #[test]
    fn the_methods_many_sets_of_classes_gained_share_each_class_s_closure() {
        // `g::C0` gains `k` methods `M_j`, each also gained by `g::C_j`: `k`
        // sets of classes `{C0, C_j}`. An unchanged header declares `k`
        // classes deriving from `C0`, or `k` aliases of it (`typedef g::C0
        // A_i;`), or the `C_j` themselves derive from it: each set's seeds
        // open those of `C0`'s closure that are not the set's own classes.
        #[derive(Clone, Copy, PartialEq, Debug)]
        enum Kind {
            Derived,
            Aliases,
            Members,
        }
        let cost = |k: usize, kind: Kind| {
            let dir = std::env::temp_dir().join(format!(
                "cg-cpp-gained-sets-{}-{k}-{kind:?}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("clock after epoch")
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).expect("mkdir");
            let mut store = Store::open(&dir.join("index.db")).expect("open");
            let node = |kind: NodeKind, file: &str, qualified: String, line: usize| Node {
                id: format!("{}:{file}:{qualified}", kind.as_str()),
                kind,
                name: qualified
                    .rsplit("::")
                    .next()
                    .unwrap_or_default()
                    .to_string(),
                qualified_name: qualified,
                file_path: file.to_string(),
                language: Language::Cpp,
                start_line: i64::try_from(line).unwrap(),
                end_line: i64::try_from(line).unwrap(),
                start_column: 0,
                end_column: 0,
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
            };
            let extends = |from: &Node, to: &Node| codegraph_core::types::Edge {
                id: None,
                source: from.id.clone(),
                target: to.id.clone(),
                kind: EdgeKind::Extends,
                metadata: None,
                line: Some(from.start_line),
                col: Some(17),
                provenance: None,
            };
            let file = "g.h";
            let base = node(NodeKind::Struct, file, "g::C0".to_string(), 1);
            let members: Vec<Node> = (0..k)
                .map(|j| node(NodeKind::Struct, file, format!("g::C{j:06}"), j + 2))
                .collect();
            store
                .upsert_nodes(std::slice::from_ref(&base))
                .expect("base");
            store.upsert_nodes(&members).expect("members");
            let mut expected: Vec<String> = Vec::new();
            match kind {
                Kind::Derived => {
                    let derived: Vec<Node> = (0..k)
                        .map(|i| node(NodeKind::Struct, "d.h", format!("g::D{i:06}"), i + 1))
                        .collect();
                    let edges: Vec<_> = derived.iter().map(|d| extends(d, &base)).collect();
                    store.upsert_nodes(&derived).expect("derived");
                    store.insert_edges(&edges).expect("edges");
                    expected.extend(derived.iter().map(|d| d.name.clone()));
                }
                Kind::Aliases => {
                    let aliases: Vec<Node> = (0..k)
                        .map(|i| {
                            let name = format!("A{i:06}");
                            Node {
                                signature: Some(format!("typedef g::C0 {name}")),
                                ..node(NodeKind::TypeAlias, "a.h", name, i + 1)
                            }
                        })
                        .collect();
                    store.upsert_nodes(&aliases).expect("aliases");
                    expected.extend(aliases.iter().map(|a| a.name.clone()));
                }
                Kind::Members => {
                    let edges: Vec<_> = members.iter().map(|m| extends(m, &base)).collect();
                    store.insert_edges(&edges).expect("edges");
                    expected.extend(members.iter().map(|m| m.name.clone()));
                }
            }
            let mut changes = CppChanges::default();
            changes.before_change(&store, file, true).expect("before");
            let mut methods: Vec<Node> = Vec::new();
            for j in 0..k {
                methods.push(node(NodeKind::Method, file, format!("g::C0::M{j:06}"), 1));
                methods.push(node(
                    NodeKind::Method,
                    file,
                    format!("g::C{j:06}::M{j:06}"),
                    j + 2,
                ));
            }
            store.upsert_nodes(&methods).expect("methods");
            changes
                .after_change(&store, file, true, true)
                .expect("after");
            STEPS.with(|steps| steps.set(0));
            let touched = changes.touched_names(&store, |_| None).expect("touched");
            assert_eq!(touched.gained.len(), k);
            for (method, seeds) in &touched.gained {
                let own = format!("C{}", &method[1..]);
                let mut targets: Vec<&str> = seeds.targets.keys().map(String::as_str).collect();
                targets.sort_unstable();
                assert_eq!(targets, ["C0", own.as_str()]);
                let open: BTreeSet<&str> = expected
                    .iter()
                    .map(String::as_str)
                    .filter(|name| *name != own)
                    .collect();
                assert_eq!(seeds.open.len(), open.len(), "{method}");
                assert!(
                    open.iter().all(|name| seeds.open.contains(name)),
                    "{method}"
                );
            }
            let steps = STEPS.with(std::cell::Cell::get);
            let held = open_held(&touched.gained);
            drop(store);
            let _ = std::fs::remove_dir_all(&dir);
            (steps, held)
        };
        for kind in [Kind::Derived, Kind::Aliases, Kind::Members] {
            let ((half, half_held), (whole, whole_held)) = (cost(300, kind), cost(600, kind));
            assert!(
                whole <= half * 5 / 2
                    && whole <= 600 * 64
                    && whole_held <= half_held * 5 / 2
                    && whole_held <= 600 * 4,
                "{kind:?}: {half} steps, {half_held} names kept for 300 sets, \
                 {whole} steps, {whole_held} kept for 600"
            );
        }
    }

    #[test]
    fn a_method_many_classes_of_one_name_gained_closes_their_seeds_once() {
        // `k` namespaces each bring a class `Iterator` with a method
        // `Next`: one set of `k` classes gained `Next`. An unchanged header
        // writes `k` aliases `typedef Iterator A_i;` in the global scope,
        // none of which names a class of the set (none is global): the set's
        // seeds are told past each alias once, not once for each class.
        let cost = |k: usize| {
            let dir = std::env::temp_dir().join(format!(
                "cg-cpp-gained-namesakes-{}-{k}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("clock after epoch")
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).expect("mkdir");
            let mut store = Store::open(&dir.join("index.db")).expect("open");
            let node = |kind: NodeKind, file: &str, qualified: String, line: usize| Node {
                id: format!("{}:{file}:{qualified}", kind.as_str()),
                kind,
                name: qualified
                    .rsplit("::")
                    .next()
                    .unwrap_or_default()
                    .to_string(),
                qualified_name: qualified,
                file_path: file.to_string(),
                language: Language::Cpp,
                start_line: i64::try_from(line).unwrap(),
                end_line: i64::try_from(line).unwrap(),
                start_column: 0,
                end_column: 0,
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
            };
            let file = "ns/inner/iter2.h";
            let classes: Vec<Node> = (0..k)
                .map(|i| node(NodeKind::Class, file, format!("e{i}::Iterator"), i + 1))
                .collect();
            store.upsert_nodes(&classes).expect("classes");
            let aliases: Vec<Node> = (0..k)
                .map(|i| {
                    let name = format!("A{i:06}");
                    Node {
                        signature: Some(format!("typedef Iterator {name}")),
                        ..node(NodeKind::TypeAlias, "aliases.h", name, i + 1)
                    }
                })
                .collect();
            store.upsert_nodes(&aliases).expect("aliases");
            let mut changes = CppChanges::default();
            changes.before_change(&store, file, true).expect("before");
            let methods: Vec<Node> = (0..k)
                .map(|i| {
                    node(
                        NodeKind::Method,
                        file,
                        format!("e{i}::Iterator::Next"),
                        i + 1,
                    )
                })
                .collect();
            store.upsert_nodes(&methods).expect("methods");
            changes
                .after_change(&store, file, true, true)
                .expect("after");
            STEPS.with(|steps| steps.set(0));
            let touched = changes.touched_names(&store, |_| None).expect("touched");
            let steps = STEPS.with(std::cell::Cell::get);
            let seeds = &touched.gained["Next"];
            assert_eq!(seeds.targets["Iterator"].len(), k);
            assert!(seeds.open.is_empty());
            drop(store);
            let _ = std::fs::remove_dir_all(&dir);
            steps
        };
        let (half, whole) = (cost(500), cost(1_000));
        assert!(
            whole <= half * 5 / 2 && whole <= 1_000 * 64,
            "{half} steps for 500 classes and aliases, {whole} for 1000"
        );
    }

    #[test]
    fn the_open_names_of_a_set_made_of_its_classes_closures_are_those_it_closes_to() {
        // Classes of a few names in a few namespaces (namesakes among them),
        // bases of those names whose edges reach a class of the name, one
        // of another or none, aliases writing them, some of the classes'
        // names; sets of one to four of the classes, some not narrowable,
        // sharing the closures of their classes: a set's open names made of
        // its classes' closures, when they can be, are those the set's seeds
        // close to on their own.
        let names = ["A", "B", "C", "D", "E"];
        let spaces = ["ns", "h", ""];
        let mut texts = RandomTexts(0x510e_527f_ade6_82d1);
        let mut pick = |len: usize| usize::try_from(texts.next()).unwrap_or(0) % len;
        let qualified = |space: &str, name: &str| {
            if space.is_empty() {
                name.to_string()
            } else {
                format!("{space}::{name}")
            }
        };
        let (mut composed, mut removed, mut alone) = (0usize, 0usize, 0usize);
        for _ in 0..DIFFERENTIAL_CASES / 20 {
            let bases: Vec<Derivation> = (0..pick(10))
                .map(|line| {
                    let (class_name, base_name) =
                        (names[pick(names.len())], names[pick(names.len())]);
                    let reached = match pick(4) {
                        0 => None,
                        1 => Some(qualified(
                            spaces[pick(spaces.len())],
                            names[pick(names.len())],
                        )),
                        _ => Some(qualified(spaces[pick(spaces.len())], base_name)),
                    };
                    Derivation {
                        class: qualified(spaces[pick(spaces.len())], class_name),
                        class_name: class_name.to_string(),
                        file: "d.h".to_string(),
                        base_name: base_name.to_string(),
                        target: reached,
                        line: i64::try_from(line).unwrap(),
                        col: 0,
                    }
                })
                .collect();
            let aliases: Vec<(String, String, String)> = (0..pick(5))
                .map(|i| {
                    let name = if pick(3) == 0 {
                        names[pick(names.len())].to_string()
                    } else {
                        format!("T{i}")
                    };
                    let written = qualified(spaces[pick(spaces.len())], names[pick(names.len())]);
                    let declaration = match pick(3) {
                        0 => format!("using {name} = {written}"),
                        1 => format!("typedef {written}* {name}"),
                        _ => format!("typedef {written} {name}"),
                    };
                    (
                        qualified(spaces[pick(spaces.len())], &name),
                        name,
                        declaration,
                    )
                })
                .collect();
            let bases: Vec<&Derivation> = bases.iter().collect();
            let joins = Joins::of(&bases, &aliases);
            let mut gained_joins = |targets: &NameTargets<'_>, base: &Derivation| {
                targets.wide
                    || base
                        .target
                        .as_deref()
                        .is_some_and(|reached| targets.qualified.contains(reached))
            };
            // One target a class, as `touched_names` keeps one by owner.
            let mut classes: Vec<(String, Target)> = Vec::new();
            for _ in 0..6 {
                let name = names[pick(names.len())];
                let mut target = target(&qualified(spaces[pick(spaces.len())], name), "g.h");
                target.narrowable = pick(8) != 0;
                target.members = BTreeSet::new();
                if !classes
                    .iter()
                    .any(|(_, other)| other.qualified == target.qualified)
                {
                    classes.push((name.to_string(), target));
                }
            }
            let mut closures = GainedClosures::new(&joins);
            for _ in 0..6 {
                let mut set: BTreeMap<String, (String, Target)> = BTreeMap::new();
                for _ in 0..1 + pick(4) {
                    let (name, target) = &classes[pick(classes.len())];
                    set.insert(target.qualified.clone(), (name.clone(), target.clone()));
                }
                let owned: Vec<(&str, &Target)> = set
                    .values()
                    .map(|(name, target)| (name.as_str(), target))
                    .collect();
                let mut seeds = Seeds::default();
                for (name, target) in &owned {
                    seeds
                        .targets
                        .entry((*name).to_string())
                        .or_default()
                        .push((*target).clone());
                }
                let made = closures.open_of(&owned, &mut gained_joins);
                seeds.close_with(&joins, None, &mut gained_joins);
                match made {
                    Some(open) => {
                        composed += 1;
                        removed += usize::from(!open.removed.is_empty());
                        assert_eq!(open, seeds.open, "{bases:?} {aliases:?} {set:?}");
                    }
                    None => alone += 1,
                }
            }
        }
        assert!(
            composed > DIFFERENTIAL_CASES / 10 && removed > 100 && alone > 100,
            "{composed} composed, {removed} with names removed, {alone} alone"
        );
    }

    #[test]
    fn a_file_of_many_usings_is_read_once_for_the_methods_many_classes_gained() {
        // `k` classes `g::C_i` each gain a method `M_i`, which a file of `k`
        // using-directives calls through a receiver of each class.
        let dir = std::env::temp_dir().join(format!(
            "cg-cpp-gained-usings-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let mut store = Store::open(&dir.join("index.db")).expect("open");
        let mut cost = |k: usize| {
            let file = format!("walk{k}.cc");
            let usings: String = (0..k).map(|i| format!("using namespace u{i};\n")).collect();
            let declarations: String = (0..k)
                .map(|i| format!("  g::C{i}* c{i} = nullptr;\n"))
                .collect();
            let calls: String = (0..k).map(|i| format!("  c{i}->M{i}();\n")).collect();
            let text = format!("{usings}void Walk() {{\n{declarations}{calls}}}\n");
            let start = i64::try_from(k + 1).unwrap();
            let walk = Node {
                id: format!("function:{file}:Walk"),
                kind: NodeKind::Function,
                name: "Walk".to_string(),
                qualified_name: "Walk".to_string(),
                file_path: file.clone(),
                language: Language::Cpp,
                start_line: start,
                end_line: start + i64::try_from(2 * k + 1).unwrap(),
                start_column: 0,
                end_column: 0,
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
            };
            let refs: Vec<codegraph_core::types::UnresolvedRef> = (0..k)
                .map(|i| codegraph_core::types::UnresolvedRef {
                    id: None,
                    from_node_id: walk.id.clone(),
                    reference_name: format!("c{i}.M{i}"),
                    reference_kind: EdgeKind::Calls,
                    line: start + i64::try_from(k + 1 + i).unwrap(),
                    col: 2,
                    candidates: None,
                    file_path: file.clone(),
                    language: Language::Cpp,
                    is_function_ref: false,
                    reference_subkind: None,
                })
                .collect();
            store.upsert_nodes(&[walk]).expect("nodes");
            store.insert_unresolved_refs(&refs).expect("refs");
            let gained: BTreeMap<String, Seeds> = (0..k)
                .map(|i| {
                    let mut gainer = target(&format!("g::C{i}"), "g.h");
                    gainer.members = [format!("M{i}")].into();
                    let seeds = Seeds {
                        targets: [(format!("C{i}"), vec![gainer])].into(),
                        open: OpenNames::default(),
                        qualified: std::sync::OnceLock::new(),
                    };
                    (format!("M{i}"), seeds)
                })
                .collect();
            STEPS.with(|steps| steps.set(0));
            let sites = gained_method_sites(&store, &gained, &Lookups::default(), |path: &str| {
                (path == file).then(|| text.clone())
            })
            .expect("sites");
            let found = sites.get(&file).map_or(0, BTreeSet::len);
            (STEPS.with(std::cell::Cell::get), found, text.len())
        };
        let (half, found, _) = cost(500);
        assert_eq!(found, 500);
        let (whole, found, bytes) = cost(1_000);
        assert_eq!(found, 1_000);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            whole <= half * 5 / 2 && whole <= bytes * 4,
            "{half} steps for 500 classes and usings, {whole} for 1000 ({bytes} bytes)"
        );
    }

    #[test]
    fn a_file_is_read_once_for_all_the_methods_its_receivers_class_gained() {
        let dir = std::env::temp_dir().join(format!(
            "cg-cpp-gained-reads-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let mut store = Store::open(&dir.join("index.db")).expect("open");
        // A file calling `k` methods `ns::inner::Iterator` gained, each
        // through one declared receiver on a line of its own, each call
        // parked unresolved.
        let mut cost = |k: usize| {
            let file = format!("walk{k}.cc");
            let text = format!(
                "void Walk() {{\n  ns::inner::Iterator* it = nullptr;\n{}}}\n",
                (0..k)
                    .map(|i| format!("  it->M{i}();\n"))
                    .collect::<String>()
            );
            let walk = Node {
                id: format!("function:{file}:Walk"),
                kind: NodeKind::Function,
                name: "Walk".to_string(),
                qualified_name: "Walk".to_string(),
                file_path: file.clone(),
                language: Language::Cpp,
                start_line: 1,
                end_line: i64::try_from(k + 3).unwrap(),
                start_column: 0,
                end_column: 0,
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
            };
            let refs: Vec<codegraph_core::types::UnresolvedRef> = (0..k)
                .map(|i| codegraph_core::types::UnresolvedRef {
                    id: None,
                    from_node_id: walk.id.clone(),
                    reference_name: format!("it.M{i}"),
                    reference_kind: EdgeKind::Calls,
                    line: i64::try_from(i + 3).unwrap(),
                    col: 2,
                    candidates: None,
                    file_path: file.clone(),
                    language: Language::Cpp,
                    is_function_ref: false,
                    reference_subkind: None,
                })
                .collect();
            store.upsert_nodes(&[walk]).expect("nodes");
            store.insert_unresolved_refs(&refs).expect("refs");
            let gained: BTreeMap<String, Seeds> = (0..k)
                .map(|i| {
                    let mut gainer = target("ns::inner::Iterator", "ns/inner/iter2.h");
                    gainer.members = [format!("M{i}")].into();
                    let seeds = Seeds {
                        targets: [("Iterator".to_string(), vec![gainer])].into(),
                        open: OpenNames::default(),
                        qualified: std::sync::OnceLock::new(),
                    };
                    (format!("M{i}"), seeds)
                })
                .collect();
            STEPS.with(|steps| steps.set(0));
            let sites = gained_method_sites(&store, &gained, &Lookups::default(), |path: &str| {
                (path == file).then(|| text.clone())
            })
            .expect("sites");
            let found = sites.get(&file).map_or(0, BTreeSet::len);
            (STEPS.with(std::cell::Cell::get), found, text.len())
        };
        let (half, found, _) = cost(500);
        assert_eq!(found, 500);
        let (whole, found, bytes) = cost(1_000);
        assert_eq!(found, 1_000);
        // Methods two classes gained, each called through a receiver of its
        // own class: the file is read for each class's.
        let file = "two.cc";
        let text = "void Walk() {\n  ns::inner::Iterator* it = nullptr;\n  ns::inner::Slice* s = nullptr;\n  it->Ma();\n  s->Mb();\n}\n";
        let walk = Node {
            id: format!("function:{file}:Walk"),
            kind: NodeKind::Function,
            name: "Walk".to_string(),
            qualified_name: "Walk".to_string(),
            file_path: file.to_string(),
            language: Language::Cpp,
            start_line: 1,
            end_line: 6,
            start_column: 0,
            end_column: 0,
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
        };
        let refs: Vec<codegraph_core::types::UnresolvedRef> = [("it.Ma", 4), ("s.Mb", 5)]
            .into_iter()
            .map(|(name, line)| codegraph_core::types::UnresolvedRef {
                id: None,
                from_node_id: walk.id.clone(),
                reference_name: name.to_string(),
                reference_kind: EdgeKind::Calls,
                line,
                col: 2,
                candidates: None,
                file_path: file.to_string(),
                language: Language::Cpp,
                is_function_ref: false,
                reference_subkind: None,
            })
            .collect();
        store.upsert_nodes(&[walk]).expect("nodes");
        store.insert_unresolved_refs(&refs).expect("refs");
        let gained: BTreeMap<String, Seeds> = [("Ma", "Iterator"), ("Mb", "Slice")]
            .into_iter()
            .map(|(method, class)| {
                let mut gainer = target(&format!("ns::inner::{class}"), "ns/inner/iter2.h");
                gainer.members = [method.to_string()].into();
                let seeds = Seeds {
                    targets: [(class.to_string(), vec![gainer])].into(),
                    open: OpenNames::default(),
                    qualified: std::sync::OnceLock::new(),
                };
                (method.to_string(), seeds)
            })
            .collect();
        let sites = gained_method_sites(&store, &gained, &Lookups::default(), |path: &str| {
            (path == file).then(|| text.to_string())
        })
        .expect("sites");
        assert_eq!(sites.get(file).map_or(0, BTreeSet::len), 2);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            whole <= half * 5 / 2 && whole <= bytes * 4,
            "{half} steps for 500 methods, {whole} for 1000 ({bytes} bytes)"
        );
    }

    /// [`receivers_reading`] as it read every line of the texts for each set
    /// of seeds, and built each line's flows with it: the account its reading
    /// of [`TextsRead`] is held to.
    fn receivers_reading_alone(texts: &[&str], seeds: &Seeds) -> HashMap<String, Vec<Given>> {
        let mut receivers: HashMap<String, Vec<Given>> = HashMap::new();
        let give = |receivers: &mut HashMap<String, Vec<Given>>,
                    words: &[&str],
                    text: usize,
                    index: usize,
                    readings: &Arc<Readings>| {
            for word in words {
                receivers
                    .entry((*word).to_string())
                    .or_default()
                    .push(Given {
                        text,
                        line: i64::try_from(index + 1).unwrap_or(i64::MAX),
                        readings: Arc::clone(readings),
                    });
            }
        };
        let code: Vec<Vec<String>> = texts.iter().map(|text| resolver_code_lines(text)).collect();
        let mut flows: Vec<Flow> = Vec::new();
        // The names an `auto` gives a type to: receiver inference types them
        // from their initializers (by the seeds those write, given below),
        // and a range-`for` over one reads its element type from there
        // (upstream #2492): any.
        let mut carriers: HashSet<String> = HashSet::new();
        // Each text's `auto` statements: first and last line, variables,
        // names, and where on its first line it starts.
        #[allow(clippy::type_complexity)]
        let mut statements: Vec<Vec<(usize, usize, Vec<&str>, Vec<&str>, usize)>> = Vec::new();
        for (text, lines) in code.iter().enumerate() {
            statements.push(Vec::new());
            let mut reach = 0usize;
            let mut carried = Readings::default();
            // What the run of lines `carried` comes down may still copy of it
            // into its lines' readings ([`COPY_BUDGET`]), the bytes of the
            // paths carried, and whether the run spent it: from there on it
            // carries any.
            let mut budget = 0usize;
            let mut carried_bytes = 0usize;
            let mut spent = false;
            let mut open = 0usize;
            // The aliases the text declares of a seed (`typedef Iterator It;`,
            // `using It = Iterator;`), which receiver inference follows from the
            // calling function's own lines and no node holds: seeds from there
            // on.
            let mut local: HashSet<&str> = HashSet::new();
            for (index, line) in lines.iter().enumerate() {
                step!(1);
                open = open_template_arguments(line, open);
                // A line past every reach that writes no seed, no alias of one,
                // no `for` and no `auto` gives and carries nothing.
                if index >= reach
                    && !identifiers(line).any(|word| {
                        word == "for"
                            || word == "auto"
                            || local.contains(word)
                            || seeds.contains(word)
                    })
                {
                    continue;
                }
                let all: Vec<&str> = identifiers(line).collect();
                let is_for = all.contains(&"for");
                let is_auto = all.contains(&"auto");
                let words: Vec<&str> = all
                    .iter()
                    .copied()
                    .filter(|word| !NOT_RECEIVERS.contains(word))
                    .collect();
                // How the line writes its seeds.
                let written = seeds_written(line, &all, seeds, &local);
                // A line a declaration begun above runs on to names its
                // variables anywhere; on the line a type is written, they come
                // after it, unless an `auto` initializer names the type.
                let seeded = words
                    .iter()
                    .position(|word| seeds.contains(word) || local.contains(word));
                if let Some(seed) = seeded {
                    if let Some(alias) = words.iter().position(|word| *word == "using")
                        && line.contains('=')
                        && let Some(name) = words.get(alias + 1)
                    {
                        local.insert(*name);
                    }
                    if words.contains(&"typedef") {
                        local.extend(words[seed + 1..].iter().copied());
                    }
                }
                // The variables right after an `auto` take their types from their
                // initializers, read for their statements (below): carriers. The line's
                // other names are read as on a line without `auto` (a lambda's
                // parameter, a parameter of a function whose return type is
                // `auto` or trails, a declaration after another); all of them
                // carry, and read as any, when a name after an `auto` can't be
                // told (`decltype(auto)`).
                let mut autos: HashSet<&str> = HashSet::new();
                let mut unread_auto = false;
                if is_auto && (index < reach || seeded.is_some()) {
                    match auto_variables(line) {
                        Some(variables) => autos = variables.into_iter().collect(),
                        None => {
                            unread_auto = true;
                            carriers.extend(words.iter().map(|word| (*word).to_string()));
                        }
                    }
                    carriers.extend(autos.iter().map(|word| (*word).to_string()));
                }
                let declared = |from: usize| -> Vec<&str> {
                    words[from..]
                        .iter()
                        .copied()
                        .filter(|word| {
                            step!(1);
                            !autos.contains(word)
                        })
                        .collect()
                };
                if index < reach || seeded.is_some() {
                    budget = budget.saturating_add(COPY_BUDGET * line.len());
                }
                let given = if index < reach {
                    let given = declared(0);
                    // A run that copied what it carries into its lines' readings
                    // for as many bytes as its own reads the rest as any.
                    if !spent && carried_bytes > budget {
                        spent = true;
                        carried = Readings {
                            any: true,
                            ..Readings::default()
                        };
                        carried_bytes = 0;
                    }
                    budget = budget.saturating_sub(carried_bytes);
                    step!(carried_bytes);
                    let mut readings = carried.clone();
                    readings.add(&written);
                    readings.any |= unread_auto;
                    give(&mut receivers, &given, text, index, &shared(readings));
                    given
                } else if let Some(seed) = seeded {
                    let given = declared(seed);
                    let mut readings = written.clone();
                    readings.any |= unread_auto;
                    give(&mut receivers, &given, text, index, &shared(readings));
                    given
                } else {
                    Vec::new()
                };
                // A name whose declaration's type a line above opens (a `>`
                // before it closing a `<` written there) is also given what the
                // text receiver inference joins for it writes, by the resolver's
                // own joining (`cpp_declaration_text_begun_above`, read for all
                // the line's names at once by `CppDeclarationsBegunAbove`): a
                // qualifier may end a line above, the type's name starting this
                // one (`std::unique_ptr<ns::inner::` above `Iterator> it;`). A
                // line with no `>` is joined only to a type line alone above a
                // name starting it, whose seeds the reach already carries here.
                // The line and the lines above it are read once, and each text
                // its names join, named by its first line, once.
                if line.contains('>') && !given.is_empty() {
                    step!(
                        lines[index.saturating_sub(DECLARATION_LINES)..=index]
                            .iter()
                            .map(String::len)
                            .sum::<usize>()
                    );
                    let begun = codegraph_resolve::name_matcher::CppDeclarationsBegunAbove::new(
                        lines, index,
                    );
                    let mut tried: HashSet<&str> = HashSet::new();
                    let mut joined: HashMap<usize, Arc<Readings>> = HashMap::new();
                    for &word in &given {
                        if !tried.insert(word) {
                            continue;
                        }
                        step!(1);
                        let Some(first) = begun.first_line(word) else {
                            continue;
                        };
                        let readings = joined.entry(first).or_insert_with(|| {
                            let joined = begun.text(first);
                            step!(joined.len());
                            let words: Vec<&str> = identifiers(&joined).collect();
                            let mut readings = seeds_written(&joined, &words, seeds, &local);
                            readings.any |= unread_auto;
                            shared(readings)
                        });
                        if readings.any || !readings.written.is_empty() {
                            give(&mut receivers, &[word], text, index, readings);
                        }
                    }
                }
                if seeded.is_some() {
                    if index >= reach {
                        carried = Readings::default();
                        budget = COPY_BUDGET * line.len();
                        carried_bytes = 0;
                        spent = false;
                    }
                    if spent {
                        carried.any |= written.any;
                        carried.non_element |= written.non_element;
                    } else {
                        for path in &written.written {
                            if !carried.written.contains(path) {
                                carried_bytes += path.len();
                            }
                        }
                        carried.add(&written);
                    }
                    if is_auto {
                        carried.any = true;
                    }
                    // A type line ends no statement.
                    reach = reach.max(if line.contains(';') {
                        index + 1
                    } else {
                        index + 2
                    });
                    // The receiver's own line is read with at most six above
                    // (`cpp_declaration_begun_above`), so it is at most six
                    // below a type line inside an open list.
                    if open > 0 {
                        reach = reach.max(index + 1 + DECLARATION_LINES);
                    }
                }
                let mut range_for = false;
                if is_for {
                    // The range runs on past the line only while the header's
                    // parentheses stay open.
                    let parens_open = line.bytes().filter(|&byte| byte == b'(').count()
                        > line.bytes().filter(|&byte| byte == b')').count();
                    let lines_read = if parens_open { RANGE_LINES } else { 1 };
                    let header = &lines[index..lines.len().min(index + lines_read)];
                    // Only a range-`for` (a `:` that is no half of `::`, after
                    // `for`) over `auto` elements types its variables, the names
                    // before the colon, from its range; one that writes their
                    // type is read as any declaration is.
                    let single_colon = |line: &str| {
                        let bytes = line.as_bytes();
                        (0..bytes.len()).find(|&at| {
                            bytes[at] == b':'
                                && (at == 0 || bytes[at - 1] != b':')
                                && bytes.get(at + 1) != Some(&b':')
                        })
                    };
                    let from = line.find("for").unwrap_or(0);
                    let mut variables: Vec<&str> = Vec::new();
                    let mut ranged = false;
                    let mut range_colon = None;
                    for (offset, header_line) in header.iter().enumerate() {
                        let start = if offset == 0 { from } else { 0 };
                        let part = header_line.get(start..).unwrap_or("");
                        match single_colon(part) {
                            Some(colon) => {
                                variables.extend(identifiers(&part[..colon]));
                                ranged = true;
                                // Receiver inference reads a loop whose `:` is on
                                // the line it declares its variable on.
                                if offset == 0 {
                                    range_colon = Some(start + colon);
                                }
                                break;
                            }
                            None => variables.extend(identifiers(part)),
                        }
                    }
                    range_for = ranged;
                    if ranged && variables.contains(&"auto") {
                        let range_words = header
                            .iter()
                            .flat_map(|line| identifiers(line))
                            .filter(|word| !NOT_RECEIVERS.contains(word))
                            .collect();
                        let given = variables
                            .into_iter()
                            .filter(|word| !NOT_RECEIVERS.contains(word))
                            .collect();
                        flows.push(Flow {
                            given,
                            reads: range_words,
                            ranged: true,
                            colon: range_colon,
                            text,
                            index,
                        });
                    }
                }
                if is_auto && !range_for {
                    let last = auto_statement_last(lines, index);
                    let variables = auto_variables(line).unwrap_or_else(|| words.clone());
                    let from_auto = identifiers(line)
                        .find(|word| *word == "auto")
                        .map_or(0, |word| word.as_ptr() as usize - line.as_ptr() as usize);
                    let names: Vec<&str> = std::iter::once(&line[from_auto..])
                        .chain(lines[index + 1..=last].iter().map(String::as_str))
                        .flat_map(identifiers)
                        .filter(|word| !NOT_RECEIVERS.contains(word))
                        .collect();
                    let from = identifiers(line)
                        .find(|word| *word == "auto")
                        .map_or(0, |word| word.as_ptr() as usize - line.as_ptr() as usize);
                    statements[text].push((index, last, variables, names, from));
                }
                // The statements this line is of read its seeds.
                if seeded.is_some() && (written.any || !written.written.is_empty()) {
                    for (first, last, variables, _, from) in &statements[text] {
                        if *first <= index && index <= *last {
                            let mut readings = if *first == index {
                                let part = &line[*from..];
                                let words: Vec<&str> = identifiers(part).collect();
                                seeds_written(part, &words, seeds, &local)
                            } else {
                                written.clone()
                            };
                            if !readings.any && readings.written.is_empty() {
                                continue;
                            }
                            readings.declared_at = Some(i64::try_from(first + 1).unwrap());
                            give(&mut receivers, variables, text, *first, &shared(readings));
                            carriers.extend(variables.iter().map(|word| (*word).to_string()));
                        }
                    }
                }
                if is_auto && !is_for {
                    flows.push(Flow {
                        given: words.clone(),
                        reads: words,
                        ranged: false,
                        colon: None,
                        text,
                        index,
                    });
                }
            }
        }
        let mut by_word: HashMap<&str, Vec<usize>> = HashMap::new();
        for (at, flow) in flows.iter().enumerate() {
            for word in &flow.reads {
                by_word.entry(*word).or_default().push(at);
            }
        }
        // A range-`for`'s variable has the element type of what it reads,
        // looked up where that is written: the element of the name the range is
        // (its declarations' readings, [`element_may_change`]), else read as any;
        // an `auto` line hands a type on to the loops over what it declares.
        let mut fired = vec![false; flows.len()];
        let mut typed: HashSet<String> = receivers.keys().chain(&carriers).cloned().collect();
        let mut queue: Vec<String> = typed.iter().cloned().collect();
        let mut loops = Vec::new();
        while let Some(word) = queue.pop() {
            for &at in by_word.get(word.as_str()).into_iter().flatten() {
                if std::mem::replace(&mut fired[at], true) {
                    continue;
                }
                let flow = &flows[at];
                if flow.ranged {
                    loops.push(at);
                }
                for given in &flow.given {
                    if !flow.ranged {
                        carriers.insert((*given).to_string());
                    }
                    if typed.insert((*given).to_string()) {
                        queue.push((*given).to_string());
                    }
                }
            }
        }
        // An `auto` local's type comes from its initializer, read from wherever
        // it is written: a range over one is read as any. A loop's range is read
        // only here, for the loops that hand a type on.
        for at in loops {
            let Flow {
                given,
                colon,
                text,
                index,
                ..
            } = &flows[at];
            let range = colon.and_then(|colon| range_name(&code[*text][*index..], colon));
            let readings = match range {
                Some(range) if !carriers.contains(&range) => Readings {
                    elements: vec![(range, *text, i64::try_from(index + 1).unwrap_or(i64::MAX))],
                    ..Readings::default()
                },
                _ => Readings {
                    any: true,
                    ..Readings::default()
                },
            };
            give(&mut receivers, given, *text, *index, &shared(readings));
        }
        // A statement reading a name given outside its lines (no seed, none
        // of its variables) gives its variables any, until none is added.
        let any = Arc::new(Readings {
            any: true,
            ..Readings::default()
        });
        let mut fired: HashSet<(usize, usize)> = HashSet::new();
        loop {
            let mut added = false;
            for (text, own) in statements.iter().enumerate() {
                for (at, (first, last, variables, names, _)) in own.iter().enumerate() {
                    if fired.contains(&(text, at)) {
                        continue;
                    }
                    let (first, last) = (*first as i64 + 1, *last as i64 + 1);
                    let reads = names.iter().any(|name| {
                        !seeds.contains(name)
                            && !variables.contains(name)
                            && receivers.get(*name).is_some_and(|givens| {
                                givens.iter().any(|given| {
                                    given.text != text || given.line < first || given.line > last
                                })
                            })
                    });
                    if reads {
                        fired.insert((text, at));
                        added = true;
                        give(&mut receivers, variables, text, first as usize - 1, &any);
                    }
                }
            }
            if !added {
                break;
            }
        }
        receivers
    }

    /// `receivers` as sets of `(name, text, line, readings)`, the order of a
    /// name's givens aside.
    fn receivers_set(receivers: &HashMap<String, Vec<Given>>) -> BTreeSet<String> {
        receivers
            .iter()
            .flat_map(|(name, given)| {
                given.iter().map(move |given| {
                    format!("{name} {} {} {:?}", given.text, given.line, given.readings)
                })
            })
            .collect()
    }

    #[test]
    fn a_text_read_once_for_every_set_of_seeds_gives_what_each_set_reads_alone() {
        // Texts of declarations of seeds and of other classes, aliases,
        // declarations over lines, template argument lists left open,
        // `auto` lines and range-`for`s, a file's and a header's, read for
        // seeds of their own, an open one, and none, against the reading of
        // every line for each set.
        let lines = [
            "void F() {",
            "}",
            "  Iterator* it;",
            "  ns::Iterator* a, *b;",
            "  std::map<int,",
            "      Iterator> m;",
            "  std::unique_ptr<ns::inner::",
            "  Iterator> u; u->Next();",
            "  typedef Iterator It;",
            "  using Al = Slice;",
            "  It* x;",
            "  Al y;",
            "  auto z = it;",
            "  for (auto w : m) {}",
            "  for (auto* v :",
            "       u) {}",
            "  for (auto& [k, q] : it) {}",
            "  auto [r, t] = Make();",
            "  Slice s(",
            "      1);",
            "  Opened o;",
            "  int n = 0;",
            "  x->Next(); y.Next();",
            "  Box<Box<Iterator>> bb;",
            "  const auto& c = bb;",
            "  Iterator",
            "  *p = nullptr;",
            "void G(Iterator* i,",
            "       Slice* j) {",
            "  std::vector<Slice*> vs; for (auto* e : vs) e->Next();",
            "  auto g =",
            "      Iterator();",
            "  auto h = g; auto* n2 = new Slice();",
            "  if (auto* f = static_cast<Iterator*>(it); f) {}",
            "  for (auto i2 = std::make_unique<It>(); i2; ) {}",
        ];
        let noise = ["", "  // Iterator* hidden;"];
        let seed_sets = [
            Seeds {
                targets: [(
                    "Iterator".to_string(),
                    vec![target("ns::inner::Iterator", "ns/inner/iter2.h")],
                )]
                .into(),
                open: OpenNames::default(),
                qualified: std::sync::OnceLock::new(),
            },
            Seeds {
                targets: [("Slice".to_string(), vec![target("ns::Slice", "ns/slice.h")])].into(),
                open: OpenNames::from(HashSet::from(["Opened".to_string()])),
                qualified: std::sync::OnceLock::new(),
            },
            Seeds {
                targets: [
                    (
                        "Iterator".to_string(),
                        vec![target("ns::inner::Iterator", "ns/inner/iter2.h")],
                    ),
                    ("Slice".to_string(), vec![target("ns::Slice", "ns/slice.h")]),
                ]
                .into(),
                open: OpenNames::default(),
                qualified: std::sync::OnceLock::new(),
            },
            Seeds::default(),
        ];
        let mut texts = RandomTexts(0xbb67_ae85_84ca_a73b);
        let mut given = 0usize;
        for _ in 0..DIFFERENTIAL_CASES / 20 {
            let own = random_lines(&mut texts, &lines, &noise, 40);
            let header = random_lines(&mut texts, &lines, &noise, 10);
            let both = [own.as_str(), header.as_str()];
            let code = texts_code(&both);
            let read = TextsRead::of(&code);
            for seeds in &seed_sets {
                let alone = receivers_set(&receivers_reading_alone(&both, seeds));
                given += alone.len();
                assert_eq!(
                    receivers_set(&receivers_reading_in(&read, seeds)),
                    alone,
                    "{own:?} with {header:?}"
                );
            }
        }
        assert!(given > DIFFERENTIAL_CASES, "{given} givens");
    }

    #[test]
    fn a_file_is_read_in_proportion_to_it_for_the_methods_many_classes_gained() {
        let dir = std::env::temp_dir().join(format!(
            "cg-cpp-gained-sets-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let mut store = Store::open(&dir.join("index.db")).expect("open");
        // A file calling `k` methods, each gained by a class of its own,
        // each through a receiver of that class declared on a line of its
        // own, each call parked unresolved.
        let mut cost = |k: usize| {
            let file = format!("sets{k}.cc");
            let text = format!(
                "void Walk() {{\n{}{}}}\n",
                (0..k)
                    .map(|i| format!("  ns::inner::C{i}* c{i} = nullptr;\n"))
                    .collect::<String>(),
                (0..k)
                    .map(|i| format!("  c{i}->M{i}();\n"))
                    .collect::<String>()
            );
            let walk = Node {
                id: format!("function:{file}:Walk"),
                kind: NodeKind::Function,
                name: "Walk".to_string(),
                qualified_name: "Walk".to_string(),
                file_path: file.clone(),
                language: Language::Cpp,
                start_line: 1,
                end_line: i64::try_from(2 * k + 2).unwrap(),
                start_column: 0,
                end_column: 0,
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
            };
            let refs: Vec<codegraph_core::types::UnresolvedRef> = (0..k)
                .map(|i| codegraph_core::types::UnresolvedRef {
                    id: None,
                    from_node_id: walk.id.clone(),
                    reference_name: format!("c{i}.M{i}"),
                    reference_kind: EdgeKind::Calls,
                    line: i64::try_from(k + i + 2).unwrap(),
                    col: 2,
                    candidates: None,
                    file_path: file.clone(),
                    language: Language::Cpp,
                    is_function_ref: false,
                    reference_subkind: None,
                })
                .collect();
            store.upsert_nodes(&[walk]).expect("nodes");
            store.insert_unresolved_refs(&refs).expect("refs");
            let gained: BTreeMap<String, Seeds> = (0..k)
                .map(|i| {
                    let mut gainer = target(&format!("ns::inner::C{i}"), "ns/inner/c.h");
                    gainer.members = [format!("M{i}")].into();
                    let seeds = Seeds {
                        targets: [(format!("C{i}"), vec![gainer])].into(),
                        open: OpenNames::default(),
                        qualified: std::sync::OnceLock::new(),
                    };
                    (format!("M{i}"), seeds)
                })
                .collect();
            STEPS.with(|steps| steps.set(0));
            let sites = gained_method_sites(&store, &gained, &Lookups::default(), |path: &str| {
                (path == file).then(|| text.clone())
            })
            .expect("sites");
            let found = sites.get(&file).map_or(0, BTreeSet::len);
            (STEPS.with(std::cell::Cell::get), found, text.len())
        };
        let (half, found, _) = cost(500);
        assert_eq!(found, 500);
        let (whole, found, bytes) = cost(1_000);
        assert_eq!(found, 1_000);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            whole <= half * 5 / 2 && whole <= bytes * 4,
            "{half} steps for 500 classes, {whole} for 1000 ({bytes} bytes)"
        );
    }

    #[test]
    fn usings_are_read_wherever_they_are_written() {
        let usings = usings_of(
            "using namespace a::b;\nnamespace {\n  using ::c::Slice;\n}\nnamespace io = d::e;\nusing Alias = Slice;\n// using namespace f;\nusing namespace g  // c\n  ;\nusing /* c */ h:: /* c */ Iter;\nconst char* s = \"using namespace k;\";\nconst char* u = \"a//b\"; using namespace m;\n",
        );
        // As the resolver reads them: a comment is white space and a
        // commented using none; a literal's text is read.
        assert_eq!(usings.directives, ["a::b", "g", "k", "m"]);
        // Each with the line it starts on, which a later site reads.
        assert_eq!(
            usings.sure,
            [
                (1, true, "a::b".to_string()),
                (3, false, "::c::Slice".to_string()),
                (8, true, "g".to_string()),
                (10, false, "h::Iter".to_string()),
                (11, true, "k".to_string()),
                (12, true, "m".to_string())
            ]
        );
        assert_eq!(usings.declarations, ["::c::Slice", "h::Iter"]);
        let mut names: Vec<&str> = usings.names.iter().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!(names, ["Iter", "Slice", "io"]);
    }

    #[test]
    fn a_lookup_may_find_a_class_only_where_cpp_lookup_reads_it() {
        let none = Usings::default();
        let probe = target("leveldb::cgprobe::Slice", "include/env.h");
        let held = lookups(&[("leveldb::Slice", "include/slice.h")]);
        let find = |lookups: &Lookups, written: &str, scope: &str, usings: &Usings| {
            lookups.may_find(&probe, written, scope, "db/a.cc", i64::MAX, usings, None)
        };
        // A scope around the site holds the namespace's own Slice first.
        assert!(!find(&held, "Slice", "leveldb::DBImpl::Get", &none));
        assert!(!find(
            &held,
            "leveldb::Slice",
            "leveldb::DBImpl::Get",
            &none
        ));
        // Inside the new class's namespace.
        assert!(find(&held, "Slice", "leveldb::cgprobe::Use", &none));
        // Spelled with its namespace, or past a macro's prefix.
        assert!(find(&held, "cgprobe::Slice", "leveldb::F", &none));
        assert!(find(&held, "x::leveldb::cgprobe::Slice", "F", &none));
        // Through a directive or a declaration the file writes.
        let directive = usings_of("using namespace cgprobe;\n");
        assert!(find(&held, "Slice", "leveldb::F", &directive));
        let declaration = usings_of("using leveldb::cgprobe::Slice;\n");
        assert!(find(&held, "Slice", "F", &declaration));
        // A qualifier the file or the project aliases may spell anything.
        let alias = usings_of("namespace cg = leveldb::cgprobe;\n");
        assert!(find(&held, "cg::Slice", "F", &alias));
        let mut aliased = lookups(&[("leveldb::Slice", "include/slice.h")]);
        aliased.namespace_aliases.insert("cg".to_string());
        assert!(find(&aliased, "cg::Slice", "F", &none));
        // Written globally too, as `cpp_class_written` reads `::_pbi::X`;
        // a using-declaration's name is none it reads for one.
        assert!(find(&aliased, "::cg::Slice", "F", &none));
        assert!(find(&aliased, ":: cg :: Slice", "F", &none));
        assert!(find(&held, "::cg::Slice", "F", &alias));
        let declared = usings_of("using other::cg;\n");
        assert!(find(&held, "cg::Slice", "F", &declared));
        assert!(!find(&held, "::cg::Slice", "F", &declared));
        // No scope around the site holds one: the only-namesake fallback,
        // unless a using the file writes before the site spells one.
        assert!(find(&held, "Slice", "F", &none));
        let sure = usings_of("using leveldb::Slice;\nusing namespace leveldb;  // all\n");
        assert!(!held.may_find(&probe, "Slice", "F", "db/a.cc", 3, &sure, None));
        assert!(held.may_find(&probe, "Slice", "F", "db/a.cc", 1, &sure, None));
        let directive = usings_of("using namespace leveldb;\n");
        assert!(!held.may_find(&probe, "Slice", "F", "db/a.cc", 2, &directive, None));
        let commented = usings_of("// using leveldb::Slice;\n");
        assert!(held.may_find(&probe, "Slice", "F", "db/a.cc", 2, &commented, None));
        assert!(find(&lookups(&[]), "Slice", "leveldb::F", &none));
        // One in another translation unit only it sees.
        assert!(!lookups(&[]).may_find(
            &target("leveldb::cgprobe::Slice", "db/other.cc"),
            "Slice",
            "F",
            "db/a.cc",
            i64::MAX,
            &none,
            None
        ));
        // A global class, unless a scope short of the global one holds one.
        let global = target("Slice", "include/env.h");
        assert!(!held.may_find(
            &global,
            "Slice",
            "leveldb::F",
            "db/a.cc",
            i64::MAX,
            &none,
            None
        ));
        assert!(held.may_find(&global, "Slice", "F", "db/a.cc", i64::MAX, &none, None));
        // A class not narrowed is found from anywhere.
        let mut nested = target("leveldb::DB::Slice", "include/db.h");
        nested.narrowable = false;
        assert!(held.may_find(
            &nested,
            "Slice",
            "leveldb::F",
            "db/a.cc",
            i64::MAX,
            &none,
            None
        ));
        // A base clause never finds the class deriving from it.
        let base = lookups(&[("ns::Slice", "a.h")]);
        let outer = target("Slice", "b.h");
        assert!(base.may_find(
            &outer,
            "Slice",
            "ns",
            "a.h",
            i64::MAX,
            &none,
            Some("ns::Slice")
        ));
        assert!(!base.may_find(&outer, "Slice", "ns", "a.h", i64::MAX, &none, None));
    }

    #[test]
    fn a_lookup_of_many_targets_at_once_finds_one_as_the_lookup_of_each_does() {
        // Sets of 1 to 16 narrowable targets of one name (plain and odd
        // qualified names, global and nested, a header's or only a source's,
        // some past a macro's prefix), looked up as written plain, through
        // namespaces, globally, spaced, with template arguments or as
        // nothing, from random scopes of random files, with random usings
        // (sure ones on random lines), unchanged classes and namespace
        // aliases, a class excluded or none: one lookup of the set finds a
        // target exactly when one of its lookups does.
        let qualified = [
            "Iterator",
            "ns::Iterator",
            "ns::inner::Iterator",
            "e1::Iterator",
            "e2::Iterator",
            "x::y::Iterator",
            "ns::inner::deep::Iterator",
            "ns:::Iterator",
            "ns:Iterator",
            "q::Iterator",
            "ns::D::Iterator",
            "u::Iterator",
        ];
        let files = ["glob.h", "ns/inner/iter2.h", "a.cc", "b.cc", "x.hpp"];
        let written = [
            "Iterator",
            "ns::Iterator",
            "ns :: inner ::Iterator",
            "::ns::inner::Iterator",
            "inner::Iterator",
            "y::Iterator",
            "::Iterator",
            "x::y::Iterator",
            "e1::Iterator<int>",
            "cg::Iterator",
            "u::Iterator",
            "deep::Iterator",
            "a:::Iterator",
            "",
            "::",
        ];
        let scopes = [
            "",
            "ns",
            "ns::inner",
            "ns::inner::F",
            "e1::G",
            "x",
            "x::y::H",
            "F",
            "ns::D",
            "q::r",
            "ns:::odd",
        ];
        let usings_texts = [
            "using namespace ns;\n",
            "using namespace ns::inner;\n",
            "using namespace inner;\n",
            "using ns::inner::Iterator;\n",
            "using x::y::Iterator;\n",
            "using namespace ::q;\n",
            "using ::e1::Iterator;\n",
            "namespace cg = ns::inner;\n",
            "using u::Other;\n",
            "using namespace e2;\n",
            "// nothing\n",
        ];
        let unchanged_pool = [
            "Iterator",
            "ns::Iterator",
            "ns::inner::F::Iterator",
            "x::Iterator",
            "q::Iterator",
            "q::r::Iterator",
            "e2::Iterator",
            "ns::D",
            "u::Iterator",
            "ns::inner::Iterator",
        ];
        let mut texts = RandomTexts(0x9b05_688c_2b3e_6c1f);
        let mut pick = |len: usize| usize::try_from(texts.next()).unwrap_or(0) % len;
        let (mut found, mut indexed) = (0usize, 0usize);
        for _ in 0..DIFFERENTIAL_CASES / 5 {
            let count = 1 + pick(16);
            let targets: Vec<Target> = (0..count)
                .map(|_| {
                    let mut target =
                        target(qualified[pick(qualified.len())], files[pick(files.len())]);
                    if pick(4) == 0 {
                        let mut both: Vec<String> = target.files.iter().cloned().collect();
                        both.push(files[pick(files.len())].to_string());
                        target.files = DeclaringFiles::of(both);
                    }
                    target.macro_prefixed = pick(12) == 0;
                    target
                })
                .collect();
            let mut text = String::new();
            for _ in 0..pick(5) {
                text.push_str(usings_texts[pick(usings_texts.len())]);
            }
            let usings = usings_of(&text);
            let mut unchanged: Vec<(&str, &str)> = Vec::new();
            for qualified in unchanged_pool {
                if pick(3) == 0 {
                    unchanged.push((qualified, files[pick(files.len())]));
                }
            }
            let mut lookups = lookups(&unchanged);
            if pick(4) == 0 {
                lookups.namespace_aliases.insert("cg".to_string());
            }
            let written = written[pick(written.len())];
            let scope = scopes[pick(scopes.len())];
            let file = files[pick(files.len())];
            let line = i64::try_from(pick(7)).unwrap();
            let exclude = [
                None,
                Some("ns::D"),
                Some("Iterator"),
                Some("q::r::Iterator"),
            ][pick(4)];
            let set = FindTargets::of(targets.iter());
            indexed += usize::from(count > SCOPES_COMPARED);
            let each = targets.iter().any(|target| {
                lookups.may_find(target, written, scope, file, line, &usings, exclude)
            });
            found += usize::from(each);
            assert_eq!(
                lookups.may_find_any(&set, written, scope, file, line, &usings, exclude),
                each,
                "{targets:?} {written:?} {scope:?} {file:?} {line} {text:?} {unchanged:?} {exclude:?}"
            );
        }
        assert!(found > DIFFERENTIAL_CASES / 50, "{found} found");
        assert!(indexed > DIFFERENTIAL_CASES / 20, "{indexed} indexed");
    }

    #[test]
    fn a_lookup_s_last_line_is_where_the_lookup_from_each_line_stops_finding() {
        // Targets global and nested, a header's or a source's, looked up as
        // written plain, through namespaces or globally, from random scopes,
        // with random usings (sure ones between the lines), unchanged classes
        // and a class excluded or none: from each line, and from no line, the
        // lookup may find the target exactly when that line is at most the
        // last line [`Lookups::may_find_until`] gives. Some usings spell two
        // classes the lookup finds from the scopes around the site (`u` in
        // `ns` and globally), some the target itself among the unchanged
        // classes, and the next using another.
        let qualified = [
            "Iterator",
            "ns::Iterator",
            "ns::inner::Iterator",
            "e1::Iterator",
            "x::y::Iterator",
            "ns:::Iterator",
        ];
        let files = ["glob.h", "ns/inner/iter2.h", "a.cc", "b.cc"];
        let written = [
            "Iterator",
            "Iterator",
            "Iterator",
            "ns::Iterator",
            "::ns::inner::Iterator",
            "inner::Iterator",
            "::Iterator",
            "e1::Iterator<int>",
            "u::Iterator",
            "",
        ];
        let scopes = ["", "ns", "ns::inner::F", "e1::G", "x::y::H", "F", "q::r"];
        let usings_texts = [
            "using namespace ns;\n",
            "using namespace q;\n",
            "using namespace q;\n",
            "using namespace u;\n",
            "using namespace u;\n",
            "using ns::inner::Iterator;\n",
            "using x::y::Iterator;\n",
            "using ::q::Iterator;\n",
            "using namespace ::e1;\n",
            "namespace cg = ns::inner;\n",
            "using ns::Iterator;\n",
            "using namespace inner;\n",
            "using namespace r;\n",
            "int x;\n",
        ];
        let unchanged_pool = [
            "Iterator",
            "ns::Iterator",
            "q::Iterator",
            "q::r::Iterator",
            "u::Iterator",
            "x::Iterator",
            "e1::G::Iterator",
            "ns::u::Iterator",
            "ns::inner::Iterator",
            "ns::Iterator",
            "q::r::Iterator",
            "r::Iterator",
        ];
        let mut texts = RandomTexts(0x1f83_d9ab_fb41_bd6b);
        let mut pick = |len: usize| usize::try_from(texts.next()).unwrap_or(0) % len;
        let (mut asked, mut found, mut bounded) = (0usize, 0usize, 0usize);
        for _ in 0..DIFFERENTIAL_CASES / 10 {
            // Three targets looked up past the same usings, whose first using
            // each lookup reads is told once for all of them.
            let targets: Vec<Target> = (0..3)
                .map(|_| {
                    let mut target =
                        target(qualified[pick(qualified.len())], files[pick(files.len())]);
                    target.narrowable = pick(10) != 0;
                    target.macro_prefixed = pick(12) == 0;
                    target
                })
                .collect();
            let mut text = String::new();
            for _ in 0..pick(7) {
                text.push_str(usings_texts[pick(usings_texts.len())]);
            }
            let usings = usings_of(&text);
            let mut unchanged: Vec<(&str, &str)> = Vec::new();
            for qualified in unchanged_pool {
                if pick(3) == 0 {
                    unchanged.push((qualified, files[pick(files.len())]));
                }
            }
            let lookups = lookups(&unchanged);
            let written = written[pick(written.len())];
            let scope = scopes[pick(scopes.len())];
            let file = files[pick(files.len())];
            let exclude = [None, Some("q::Iterator"), Some("Iterator")][pick(3)];
            for target in &targets {
                let until = lookups.may_find_until(target, written, scope, file, &usings, exclude);
                bounded += usize::from(until.is_some_and(|until| until < i64::MAX));
                for line in (0..9).chain([i64::MAX]) {
                    let each =
                        lookups.may_find(target, written, scope, file, line, &usings, exclude);
                    asked += 1;
                    found += usize::from(each);
                    assert_eq!(
                        until.is_some_and(|until| line <= until),
                        each,
                        "{target:?} {written:?} {scope:?} {file:?} {line} {text:?} {unchanged:?} {exclude:?}"
                    );
                }
            }
        }
        assert!(
            found > asked / 10 && found < asked * 9 / 10,
            "{found} of {asked} found"
        );
        assert!(bounded > DIFFERENTIAL_CASES / 1_000, "{bounded} bounded");
    }

    #[test]
    fn a_lookup_s_last_line_from_many_scopes_past_one_file_s_usings_is_where_each_stops() {
        // One file's usings (directives and declarations, some led by `::`,
        // of paths drawn from a few segments) read by lookups of a few names
        // from many scopes drawn from the same segments, some led by `::`,
        // some with `:::`; unchanged classes of those names in scopes of
        // the same segments, some with `:::` or led by `::`, a header's or
        // a source's, some the targets; a class excluded or none: from each
        // line, and from no
        // line, the lookup may find the target exactly when that line is at
        // most the last line [`Lookups::may_find_until`] gives, what the
        // usings spell told once for every scope.
        let segments = ["a", "b", "u", "ns", "Iterator", "Slice"];
        let files = ["glob.h", "a.cc", "b.cc"];
        let mut texts = RandomTexts(0x6a09_e667_f3bc_c908);
        let mut pick = |len: usize| usize::try_from(texts.next()).unwrap_or(0) % len;
        let (mut asked, mut found, mut bounded) = (0usize, 0usize, 0usize);
        for _ in 0..DIFFERENTIAL_CASES / 20 {
            let path = |pick: &mut dyn FnMut(usize) -> usize, most: usize| -> String {
                let mut out = String::new();
                for at in 0..pick(most + 1) {
                    if at > 0 {
                        out.push_str(if pick(16) == 0 { ":::" } else { "::" });
                    }
                    out.push_str(segments[pick(4)]);
                }
                out
            };
            let mut text = String::new();
            for _ in 0..pick(8) {
                let lead = if pick(5) == 0 { "::" } else { "" };
                let mut written = path(&mut pick, 3);
                if written.is_empty() || written.contains(":::") {
                    written = segments[pick(4)].to_string();
                }
                text.push_str(&match pick(3) {
                    0 => format!("using {lead}{written}::{};\n", segments[4 + pick(2)]),
                    _ => format!("using namespace {lead}{written};\n"),
                });
            }
            let usings = usings_of(&text);
            let unchanged: Vec<(String, &str)> = (0..pick(8))
                .map(|_| {
                    let scope = path(&mut pick, 4);
                    let name = segments[4 + pick(2)];
                    let lead = if pick(12) == 0 { "::" } else { "" };
                    let qualified = if scope.is_empty() {
                        name.to_string()
                    } else {
                        format!("{lead}{scope}::{name}")
                    };
                    (qualified, files[pick(files.len())])
                })
                .collect();
            let unchanged: Vec<(&str, &str)> = unchanged
                .iter()
                .map(|(qualified, file)| (qualified.as_str(), *file))
                .collect();
            let lookups = lookups(&unchanged);
            let file = files[pick(files.len())];
            let exclude = unchanged.get(pick(unchanged.len() + 2)).map(|(q, _)| *q);
            // Some targets among the unchanged classes: a lookup of one
            // reads past the first using spelling it alone.
            let targets: Vec<Target> = (0..2)
                .map(|_| {
                    let scope = path(&mut pick, 3);
                    let name = segments[4 + pick(2)];
                    let qualified = match unchanged.get(pick(2 * unchanged.len() + 1)) {
                        Some((qualified, _)) => (*qualified).to_string(),
                        None if scope.is_empty() => name.to_string(),
                        None => format!("{scope}::{name}"),
                    };
                    target(&qualified, files[pick(files.len())])
                })
                .collect();
            // Many scopes past the same usings, each target's name.
            for _ in 0..6 {
                let lead = if pick(10) == 0 { "::" } else { "" };
                let scope = format!("{lead}{}", path(&mut pick, 4));
                let target = &targets[pick(targets.len())];
                let written = target.qualified.rsplit("::").next().unwrap_or_default();
                let until = lookups.may_find_until(target, written, &scope, file, &usings, exclude);
                bounded += usize::from(until.is_some_and(|until| until < i64::MAX));
                for line in (0..10).chain([i64::MAX]) {
                    let each =
                        lookups.may_find(target, written, &scope, file, line, &usings, exclude);
                    asked += 1;
                    found += usize::from(each);
                    assert_eq!(
                        until.is_some_and(|until| line <= until),
                        each,
                        "{target:?} {written:?} {scope:?} {file:?} {line} {text:?} {unchanged:?} {exclude:?}"
                    );
                }
            }
        }
        assert!(
            found > asked / 10 && found < asked * 9 / 10,
            "{found} of {asked} found"
        );
        assert!(bounded > DIFFERENTIAL_CASES / 1_000, "{bounded} bounded");
    }

    #[test]
    fn a_lookup_s_first_using_is_told_in_proportion_to_its_scopes_and_usings() {
        // A file writes `k` using-directives of namespaces holding nothing,
        // then `k` functions each in its own namespace look `Iterator` up
        // (`ns::inner::Iterator` came; `g::Iterator` is unchanged): no
        // directive spells a class the lookups find, so each finds the
        // target from every line. With `u_last::Iterator` unchanged, the
        // last directive spells it from every scope, and with
        // `m_i::u_last::Iterator` too, from each function's namespace a
        // second class: each lookup finds the target up to that line.
        let target = target("ns::inner::Iterator", "ns/inner/iter2.h");
        let cost = |k: usize, spelled: usize| {
            let text: String = (0..k)
                .map(|i| format!("using namespace u{i:06};\n"))
                .collect();
            let usings = usings_of(&text);
            let last = format!("u{:06}", k - 1);
            let mut unchanged: Vec<String> = vec!["g::Iterator".to_string()];
            if spelled > 0 {
                unchanged.push(format!("{last}::Iterator"));
            }
            if spelled > 1 {
                unchanged.extend((0..k).map(|i| format!("m{i:06}::{last}::Iterator")));
            }
            let unchanged: Vec<(&str, &str)> = unchanged
                .iter()
                .map(|qualified| (qualified.as_str(), "glob.h"))
                .collect();
            let lookups = lookups(&unchanged);
            STEPS.with(|steps| steps.set(0));
            let untils: Vec<Option<i64>> = (0..k)
                .map(|i| {
                    lookups.may_find_until(
                        &target,
                        "Iterator",
                        &format!("m{i:06}::W"),
                        "walk.cc",
                        &usings,
                        None,
                    )
                })
                .collect();
            (STEPS.with(std::cell::Cell::get), untils)
        };
        for spelled in 0..3 {
            let line = |k: usize| {
                if spelled == 0 {
                    i64::MAX
                } else {
                    i64::try_from(k).unwrap()
                }
            };
            let (half, untils) = cost(1_000, spelled);
            assert!(untils.iter().all(|until| *until == Some(line(1_000))));
            let (whole, untils) = cost(2_000, spelled);
            assert!(untils.iter().all(|until| *until == Some(line(2_000))));
            assert!(
                whole <= half * 5 / 2 && whole <= 2_000 * 40,
                "spelled {spelled}: {half} steps for 1000 scopes and usings, {whole} for 2000"
            );
        }
    }

    #[test]
    fn a_construction_may_pick_a_class_as_the_owner_choice_reads_it() {
        let held = lookups(&[("leveldb::Slice", "include/slice.h")]);
        let probe = target("leveldb::cgprobe::Slice", "include/env.h");
        assert!(!held.may_construct(&probe, "Slice", "leveldb"));
        assert!(held.may_construct(&probe, "Slice", "leveldb::cgprobe"));
        assert!(held.may_construct(&probe, "cgprobe::Slice", "leveldb"));
        assert!(!held.may_construct(&probe, "other::Slice", "leveldb"));
        // The only owner otherwise, not around the caller.
        assert!(held.may_construct(&probe, "Slice", "F"));
    }

    #[test]
    fn an_alias_names_a_class_its_declaration_writes_past_a_scope_around_it() {
        assert!(alias_may_name(
            "ns::blob::Slice",
            "ns::blob::Ptr",
            "using Ptr = Slice*"
        ));
        assert!(alias_may_name(
            "ns::blob::Slice",
            "ns::Ptr",
            "using Ptr = blob :: Slice*"
        ));
        assert!(!alias_may_name(
            "ns::blob::Slice",
            "ns::Ptr",
            "using Ptr = Slice*"
        ));
        assert!(!alias_may_name(
            "ns::blob::Slice",
            "ns::Ptr",
            "using Ptr = MySlice*"
        ));
        // A construction's owner choice through it: the only class of the
        // spelling, unless one around the alias is taken either way.
        let none = lookups(&[]);
        let around = lookups(&[("other::Iterator", "other/iter.h")]);
        let elsewhere = lookups(&[("zzz::Iterator", "zzz/iter.h")]);
        let owns = |lookups: &Lookups, declaration: &str, name: &str| {
            alias_may_own(
                lookups,
                "ns::inner::Iterator",
                "other::It",
                name,
                declaration,
            )
        };
        assert!(owns(&none, "using It = Iterator", "It"));
        assert!(owns(&none, "typedef Iterator It", "It"));
        assert!(owns(&elsewhere, "using It = Iterator", "It"));
        assert!(!owns(&around, "using It = Iterator", "It"));
        assert!(owns(&none, "using It = inner::Iterator", "It"));
        assert!(!owns(&none, "using It = ns::Iterator", "It"));
        assert!(!owns(&none, "using It = std::vector<Iterator>", "It"));
        // Past cv-qualifiers, pointers and references, the class it names.
        assert!(owns(&none, "using It = const Iterator*", "It"));
        assert!(!owns(&around, "using It = const Iterator&", "It"));
        assert!(!owns(&none, "using It = const ns::Iterator*", "It"));
        // A typedef of a function pointer names no class it constructs.
        assert!(!owns(&none, "typedef void (*It)(Iterator*)", "It"));
        // A type that is no plain path may.
        assert!(owns(&none, "using It = Iterator (*)[2]", "It"));
        // A typedef's first declarator gives the type, as the resolver reads
        // one; a later declarator's name gets none.
        assert!(owns(&none, "typedef Iterator It, *ItPtr", "It"));
        assert!(owns(&none, "typedef Iterator It , Other", "It"));
        assert!(owns(&none, "__extension__ typedef Iterator It", "It"));
        assert!(!owns(&none, "typedef Iterator *ItPtr, It", "It"));
        assert!(!owns(&none, "typedef Iterator MyIt", "It"));
        assert!(!owns(&none, "typedef It", "It"));
        assert!(!owns(&around, "typedef Iterator It, *ItPtr", "It"));
        // As the resolver reads the type (`\b` and `\w` Unicode): a type
        // that is no plain path may, no type can't.
        assert!(!owns(&none, "typedef std::map<int, Iterator> It, *P", "It"));
        assert!(!owns(&none, "mytypedef Iterator It", "It"));
        assert!(owns(&none, "typedef Iteratoré It", "It"));
        assert!(!owns(&none, "typedef Iterator éIt", "It"));
        assert!(!owns(&none, "étypedef Iterator It", "It"));
    }

    #[test]
    fn a_text_writes_a_seed_through_its_namespace_or_another_name() {
        // Through the namespace's last segment to the class, past comments,
        // which a qualified name holds none of.
        let path = |text: &str| {
            let written = writes_namespace_path(text, "blob_db", "Slice");
            (written.path, written.may_end)
        };
        assert_eq!(path("x = blob_db :: Slice();"), (true, false));
        assert_eq!(path("blob_db /* c */ ::Slice"), (true, false));
        assert_eq!(path("blob_db:: // c\n /* d */ Slice"), (true, false));
        // Written otherwise: a `;` after it, past white space and comments,
        // where a using's path may end.
        assert_eq!(path("using namespace ns::blob_db\n;"), (false, true));
        assert_eq!(path("using namespace ns::blob_db /* c */ ;"), (false, true));
        assert_eq!(
            path("using namespace ns::blob_db\u{a0}\u{b};"),
            (false, true)
        );
        assert_eq!(
            path("x = blob_db::Slice(); using namespace blob_db;"),
            (true, true)
        );
        assert_eq!(path("blob_db /* c */ x"), (false, false));
        assert_eq!(path("blob_db::BlobDBOptions()"), (false, false));
        assert_eq!(
            path("#include \"blob_db/x.h\"\nnamespace blob_db {"),
            (false, false)
        );
        assert_eq!(path("blob_db::SliceX"), (false, false));
        assert_eq!(path("blob_dbx::Slice;"), (false, false));
        // The names a using's path ends in, past comments, which the
        // resolver reads as white space.
        let ends = |text: &str| using_reading(text).path_ends("blob_db");
        assert!(ends("using namespace ns::blob_db\n;"));
        assert!(ends("using namespace ns::blob_db  // c\n  ;"));
        assert!(ends("namespace bd = ns::blob_db /* c */;"));
        assert!(!ends("blob_db /* c */ x;"));
        assert!(!ends("// using namespace ns::blob_db;\n"));
        // `::Slice`, a template's member, past a block comment, through an alias.
        let none = |_: &str| false;
        let aliased = |first: &str| first == "bd";
        assert!(qualified_writing_may_reach("f(::Slice s)", "Slice", &none));
        assert!(qualified_writing_may_reach(
            "typename Box<T>::Slice s",
            "Slice",
            &none
        ));
        assert!(qualified_writing_may_reach(
            "ns:: /* x */ Slice s",
            "Slice",
            &none
        ));
        assert!(qualified_writing_may_reach(
            "bd::Slice s",
            "Slice",
            &aliased
        ));
        assert!(qualified_writing_may_reach(
            "::bd::Slice s",
            "Slice",
            &aliased
        ));
        assert!(!qualified_writing_may_reach(
            "ns::Slice s; // Slice",
            "Slice",
            &none
        ));
        assert!(!qualified_writing_may_reach(
            "::ns::Slice s",
            "Slice",
            &none
        ));
        assert!(!qualified_writing_may_reach("Slice s", "Slice", &none));
        // Next to a member access, as a qualifier of a member's name (or of
        // one it can't read) or in a qualifier's template arguments.
        let members: BTreeSet<String> = ["kMax".to_string(), "Make".to_string()].into();
        for text in [
            "x.Slice()",
            "x->\n  Slice()",
            "Slice.size()",
            "Slice::kMax",
            "Slice::~Slice()",
            "Slice::operator==",
            "Slice<int>::Make()",
            "Box<int, Slice>::Type t",
            "Box<Slice> >::T",
        ] {
            let offsets: Vec<usize> = name_offsets(text, "Slice").collect();
            assert!(
                writes_seed_through(text, "Slice", &members, &offsets),
                "{text:?}"
            );
        }
        for text in [
            "ns::Slice s;",
            "std::vector<Slice> v;",
            "f(Slice s, int t)",
            "Slice(a).ToString()",
            "std::pair<Slice, int> p;",
            "Slice<int> s;",
            "Slice::kOther",
            "Slice<int>::Other()",
        ] {
            let offsets: Vec<usize> = name_offsets(text, "Slice").collect();
            assert!(
                !writes_seed_through(text, "Slice", &members, &offsets),
                "{text:?}"
            );
        }
        // A using-declaration's last name, a namespace alias's own.
        let brings = |text: &str| using_reading(text).brought.contains("b");
        assert!(brings("using a::b ;"));
        assert!(brings("namespace\n b = a;"));
        assert!(!brings("namespace a = b;"));
        assert!(!brings("using b = a::c;"));
        assert!(!brings("mynamespace b = a;"));
        // Past comments on either side.
        assert!(brings("using a::b // c\n ;"));
        assert!(brings("using a:: /* c */ b /* d */;"));
        assert!(brings("using a:: // c\n b;"));
        assert!(brings("namespace /* c */ b = a;"));
        assert!(brings("namespace // c\n b = a;"));
        // A `//` in a literal is none; a literal's text is read, to its
        // quote, past an escaped line break, or to its line's end.
        assert!(!brings("x = \"a://b\";\nb;"));
        assert!(brings("x = \"using a::b;\";"));
        assert!(!brings("x = \"a\\\nb;"));
        assert!(brings("x = \"a\\\nusing a::b;"));
        assert!(brings("x = '\"'; // using a::b;"));
        assert!(!brings("x = '\\''; // using a::b;"));
        // White space as the resolver reads it.
        assert!(brings("using a::\u{a0}b\u{3000};"));
    }

    #[test]
    fn an_auto_loop_over_a_name_has_its_declarations_element() {
        let range = |text: &str| range_name(&code_lines(text), text.find(':').unwrap());
        assert_eq!(range("for (auto* x : items_) {").as_deref(), Some("items_"));
        assert_eq!(
            range("for (auto& x : *this->items) {").as_deref(),
            Some("items")
        );
        assert_eq!(range("for (auto& x : (items)) {").as_deref(), Some("items"));
        assert_eq!(
            range("for (auto& x :\n     items) {").as_deref(),
            Some("items")
        );
        assert_eq!(range("for (auto& x : holder->items()) {"), None);
        assert_eq!(range("for (auto& x : Make(\"a\")) {"), None);
        // A container's first template argument, through templates around it.
        let at = |line: &str, word: &str| in_sequence_argument(line, line.find(word).unwrap());
        assert!(at("std::vector<Slice*> v;", "Slice"));
        assert!(at("autovector<std::unique_ptr<Slice>> v;", "Slice"));
        assert!(at("std::array<Slice, 4> a;", "Slice"));
        assert!(!at("std::map<int, Slice> m;", "Slice"));
        assert!(!at("std::map<Slice, int> m;", "Slice"));
        assert!(!at("Slice* s;", "Slice"));
        assert!(!at("MyList<Slice> l;", "Slice"));
        // The loop variable's readings are the range's declaration's.
        let seeds = Seeds {
            targets: [(
                "Iterator".to_string(),
                vec![target("ns::inner::Iterator", "ns/inner/iter.h")],
            )]
            .into(),
            open: OpenNames::default(),
            qualified: std::sync::OnceLock::new(),
        };
        let text = "void W() {\n  std::vector<Iterator*> its;\n  for (auto* it : its) it->Next();\n  auto all = Get();\n  for (auto* a : all) a->Next();\n}\n";
        let receivers = receivers_reading(&[text], &seeds);
        let it: Vec<&Given> = receivers["it"].iter().collect();
        assert_eq!(it.len(), 1);
        assert!(!it[0].readings.any);
        assert_eq!(it[0].readings.elements, [("its".to_string(), 0, 3)]);
        assert!(
            receivers
                .get("a")
                .is_none_or(|given| given.iter().all(|g| g.readings.any))
        );
    }

    #[test]
    fn identifiers_skip_number_suffixes() {
        assert_eq!(
            identifiers("Table t = 0x1F + Lookup_2;").collect::<Vec<_>>(),
            ["Table", "t", "Lookup_2"]
        );
    }

    #[test]
    fn multiset_differences_count_duplicates() {
        let a = ["a", "a", "b"];
        let b = ["a", "c"];
        assert_eq!(symmetric_difference(&a, &b), [&"a", &"b", &"c"]);
        assert!(symmetric_difference(&a, &a).is_empty());
    }

    #[test]
    fn a_header_reaches_its_sources_of_any_extension_case() {
        let paths = [
            "db/memtable.cc",
            "db/memtable.h",
            "db/MemTable.CPP",
            "db/other.cxx",
        ];
        let sources = same_stem_sources(paths.into_iter());
        assert_eq!(
            sources.get(header_stem("db/memtable.h")),
            Some(&vec!["db/memtable.cc".to_string()])
        );
        assert!(is_header_path("a.hpp") && is_header_path("a.hxx") && !is_header_path("a.H"));
    }

    /// A chain of `n` typedefs, each of the next, listed sorted as the sync
    /// lists them (the chain's last first), and the name at its end touched:
    /// closing the touched names over them tells each alias a few times, not
    /// once for each alias the closure added before it.
    #[test]
    fn a_chain_of_aliases_is_closed_over_in_proportion_to_its_length() {
        let steps = |n: usize| -> usize {
            let mut aliases: Vec<(String, String, String)> = (0..n)
                .map(|i| {
                    let name = format!("T{i:07}");
                    let declaration = format!("typedef T{:07} {name};", i + 1);
                    (name.clone(), name, declaration)
                })
                .collect();
            aliases.sort();
            let mut names: HashSet<String> = HashSet::from([format!("T{n:07}")]);
            STEPS.with(|steps| steps.set(0));
            close_over_aliases(&mut names, &aliases);
            assert_eq!(names.len(), n + 1, "the whole chain is touched");
            STEPS.with(std::cell::Cell::get)
        };
        let (half, whole) = (steps(1000), steps(2000));
        assert!(
            whole <= half * 5 / 2 && whole <= 8 * 2000,
            "{half} steps for a chain of 1000 aliases, {whole} for 2000"
        );
    }

    /// Random sets of aliases, some sharing a name, whose declarations
    /// mention names of the set, names outside it, digits and template
    /// arguments, in a random order, and random touched names: the closure
    /// by the aliases each word brings in is the one passing over every alias
    /// until a pass adds none finds.
    #[test]
    fn touched_names_closed_by_the_words_of_aliases_are_those_every_pass_finds() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |bound: usize| -> usize {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            usize::try_from(seed % u64::try_from(bound).expect("bound")).expect("index")
        };
        let pool = ["A", "B", "C", "D", "E", "F", "G", "H", "Base", "T1", "u8"];
        let (mut cases, mut grew) = (0usize, 0usize);
        for _ in 0..DIFFERENTIAL_CASES {
            let mut aliases: Vec<(String, String, String)> = (0..next(9))
                .map(|_| {
                    let name = pool[next(pool.len())].to_string();
                    let words: Vec<&str> = (0..next(4)).map(|_| pool[next(pool.len())]).collect();
                    let declaration = match next(3) {
                        0 => format!("typedef {} {name};", words.join("::")),
                        1 => format!(
                            "using {name} = {}<{}>;",
                            pool[next(pool.len())],
                            words.join(", ")
                        ),
                        _ => format!("typedef 0x{} {name};", words.join("")),
                    };
                    (format!("ns::{name}"), name, declaration)
                })
                .collect();
            if next(2) == 0 {
                aliases.sort();
            }
            let touched: HashSet<String> = (0..next(3))
                .map(|_| pool[next(pool.len())].to_string())
                .collect();
            let (mut by_words, mut every_pass) = (touched.clone(), touched.clone());
            close_over_aliases(&mut by_words, &aliases);
            close_over_aliases_alone(&mut every_pass, &aliases);
            assert_eq!(by_words, every_pass, "touched {touched:?} over {aliases:?}");
            cases += 1;
            grew += usize::from(every_pass.len() > touched.len() + 1);
        }
        assert!(
            grew > cases / 10,
            "{grew} of {cases} closures added more than one alias"
        );
    }

    /// `n` namespaces each bring an `Iterator`, and a function declares `n`
    /// receivers `e{i}::Iterator* a{i}`, each called: each call's reading
    /// writes a qualified path that one target's qualified name ends in, and
    /// is told by the targets that path can name, not by every target of
    /// the name, so the steps grow with the receivers and the targets, not
    /// their product.
    #[test]
    fn qualified_receivers_of_a_name_many_targets_share_are_told_in_proportion_to_both() {
        let steps = |n: usize| -> (usize, usize, usize) {
            let seeds = Seeds {
                targets: [(
                    "Iterator".to_string(),
                    (0..n)
                        .map(|i| target(&format!("e{i}::Iterator"), "ns/inner/iter2.h"))
                        .collect(),
                )]
                .into(),
                open: OpenNames::default(),
                qualified: std::sync::OnceLock::new(),
            };
            let lookups = lookups(&[]);
            let mut text = String::from("void Walk() {\n");
            for i in 0..n {
                text.push_str(&format!("  e{i}::Iterator* a{i} = nullptr;\n"));
            }
            for i in 0..n {
                text.push_str(&format!("  a{i}->Next();\n"));
            }
            text.push_str("}\n");
            let reads = FileReads {
                receivers: receivers_reading(&[&text], &seeds),
                usings: Arc::new(usings_of(&text)),
                ..FileReads::default()
            };
            let last = i64::try_from(2 * n + 2).expect("lines");
            let nodes = [FileNodes {
                functions: vec![(1, last, "Walk".to_string())],
                ..FileNodes::default()
            }];
            let from = FromNode {
                qualified: "Walk".to_string(),
                is_file: false,
                function_start: Some(1),
            };
            STEPS.with(|steps| steps.set(0));
            let mut changed = 0usize;
            for i in 0..n {
                let line = i64::try_from(n + 2 + i).expect("line");
                changed += usize::from(site_may_change(
                    &seeds,
                    &lookups,
                    &reads,
                    &nodes,
                    "a.cc",
                    &format!("a{i}->Next"),
                    EdgeKind::Calls,
                    Some(&from),
                    line,
                ));
            }
            (STEPS.with(std::cell::Cell::get), changed, text.len())
        };
        let (half, changed, _) = steps(300);
        assert_eq!(changed, 300, "every call's receiver names a target");
        let (whole, changed, bytes) = steps(600);
        assert_eq!(changed, 600, "every call's receiver names a target");
        assert!(
            whole <= half * 5 / 2 && whole <= 4 * bytes,
            "{half} steps for 300 receivers and targets, {whole} for 600 ({bytes} bytes)"
        );
    }

    /// Random lists of targets of one name (more than a few or not; plain,
    /// odd, behind a namespace macro's prefix or not narrowable; in headers
    /// or sources) and paths a reading writes, qualified, global or plain,
    /// past usings that bring a name or an alias of a first segment in:
    /// the last line told by the targets the path can name is the one told
    /// by every target of the name.
    #[test]
    fn a_path_told_by_the_targets_it_can_name_ends_where_every_target_tells() {
        let qualified = [
            "Iterator",
            "e1::Iterator",
            "ns::Iterator",
            "ns::inner::Iterator",
            "x::y::Iterator",
            "a::ns::Iterator",
            "ns:::Iterator",
        ];
        let files = ["glob.h", "ns/inner/iter2.h", "a.cc", "b.cc"];
        let written = [
            "Iterator",
            "ns::Iterator",
            "::ns::Iterator",
            "inner::Iterator",
            "ns::inner::Iterator",
            "y::Iterator",
            "x :: y::Iterator",
            "cg::Iterator",
            "u::Iterator",
            "::Iterator",
            "b::a::ns::Iterator",
        ];
        let usings_texts = [
            "namespace cg = ns::inner;\n",
            "using q::u;\n",
            "using namespace ns;\n",
            "int x;\n",
        ];
        let mut texts = RandomTexts(0x3c6e_f372_fe94_f82b);
        let mut pick = |len: usize| usize::try_from(texts.next()).unwrap_or(0) % len;
        let (mut indexed, mut found) = (0usize, 0usize);
        for _ in 0..DIFFERENTIAL_CASES / 10 {
            let count = pick(20);
            let targets: Vec<Target> = (0..count)
                .map(|_| {
                    let mut target =
                        target(qualified[pick(qualified.len())], files[pick(files.len())]);
                    target.narrowable = pick(12) != 0;
                    target.macro_prefixed = pick(15) == 0;
                    target
                })
                .collect();
            let seeds = Seeds {
                targets: [("Iterator".to_string(), targets)].into(),
                open: OpenNames::default(),
                qualified: std::sync::OnceLock::new(),
            };
            let mut text = String::new();
            for _ in 0..pick(3) {
                text.push_str(usings_texts[pick(usings_texts.len())]);
            }
            let usings = usings_of(&text);
            let lookups = lookups(&[]);
            let written = written[pick(written.len())];
            let scope = ["", "ns", "F"][pick(3)];
            let file = files[pick(files.len())];
            let told = written_until(&seeds, &lookups, &usings, scope, file, written);
            let every = written_until_alone(&seeds, &lookups, &usings, scope, file, written);
            assert_eq!(
                told, every,
                "{written:?} from {scope:?} in {file} past {text:?}: {seeds:?}"
            );
            indexed += usize::from(count > SCOPES_COMPARED && written.contains("::"));
            found += usize::from(every.is_some());
        }
        assert!(
            indexed > DIFFERENTIAL_CASES / 50 && found > DIFFERENTIAL_CASES / 50,
            "{indexed} indexed, {found} found"
        );
    }

    /// The runs of ASCII name bytes in `text` not starting with a digit, as
    /// a reading by ASCII bytes (`[A-Za-z_][A-Za-z0-9_]*`) takes names: what
    /// [`identifiers`] still yields besides each word outside ASCII.
    fn ascii_runs_alone(text: &str) -> Vec<&str> {
        let is_name = |byte: u8| byte == b'_' || byte.is_ascii_alphanumeric();
        let bytes = text.as_bytes();
        let mut runs = Vec::new();
        let mut at = 0usize;
        while at < bytes.len() {
            if !is_name(bytes[at]) {
                at += 1;
                continue;
            }
            let start = at;
            while at < bytes.len() && is_name(bytes[at]) {
                at += 1;
            }
            if !bytes[start].is_ascii_digit() {
                runs.push(&text[start..at]);
            }
        }
        runs
    }

    /// A name outside ASCII is one of a text's identifiers, and the text
    /// mentions it, wherever the resolver reads it as a word (`\b{name}\b`,
    /// Unicode word characters on either side): receiver inference's
    /// declarator pattern and its `writes_word` read a line so. Every ASCII
    /// run a reading by ASCII bytes takes for a name is one too (the
    /// resolver's ASCII readers, as the range-`for` variable's), and none
    /// holds a character that parts words (`·`, a no-break space, a
    /// full-width parenthesis).
    #[test]
    fn a_name_outside_ascii_is_an_identifier_wherever_the_resolver_reads_it_as_a_word() {
        let names = ["Größe", "迭代器", "größeMake", "Éa", "a_é_b", "Slice"];
        let parting = ["·", "\u{a0}", "（", "\u{3000}"];
        let code = [
            "Größe",
            "迭代器",
            "größeMake",
            "Éa",
            "a_é_b",
            "Slice",
            "Gr",
            "e",
            "a",
            "x",
            "_",
            "1",
            "::",
            ".",
            "->",
            "(",
            "·",
            "\u{a0}",
            "（",
            "\u{3000}",
            "é",
            "内",
            "ö",
            "\u{301}",
        ];
        let mut texts = RandomTexts(0x3c6e_f372_fe94_f82b);
        let mut written = 0usize;
        for _ in 0..DIFFERENTIAL_CASES {
            let text = texts.text(&code, &NOISE, 10);
            let all: Vec<&str> = identifiers(&text).collect();
            for run in ascii_runs_alone(&text) {
                assert!(all.contains(&run), "{run:?} of {text:?} in {all:?}");
            }
            for word in &all {
                assert!(
                    !parting.iter().any(|part| word.contains(part)),
                    "{word:?} of {text:?}"
                );
            }
            for name in names {
                if !codegraph_resolve::name_matcher::writes_word(&text, name) {
                    continue;
                }
                written += usize::from(!name.is_ascii());
                assert!(all.contains(&name), "{name:?} in {text:?}: {all:?}");
                assert!(
                    mentions(&text, &[name.to_string()].into()),
                    "{name:?} in {text:?}"
                );
            }
        }
        assert!(written > 10_000, "{written} written");
    }

    /// A word outside ASCII is one identifier, with the ASCII runs in it (a
    /// reading by ASCII bytes takes those), and a character that is no word
    /// character parts two; a run after a digit is none, as in ASCII.
    #[test]
    fn identifiers_outside_ascii_are_words_and_the_ascii_runs_in_them() {
        assert_eq!(
            identifiers("GrößeFoo::Make(迭代器->方法甲, a·b, 1öx)").collect::<Vec<_>>(),
            [
                "GrößeFoo",
                "Gr",
                "eFoo",
                "Make",
                "迭代器",
                "方法甲",
                "a",
                "b",
                "x"
            ]
        );
        assert_eq!(
            identifiers("Table t = 0x1F + Lookup_2;").collect::<Vec<_>>(),
            ["Table", "t", "Lookup_2"]
        );
    }

    /// Receiver inference's declarator pattern reads a type as
    /// `[A-Za-z_][\w:]*` with no left boundary, so in a word that starts
    /// outside ASCII, or with a digit right after a character outside ASCII,
    /// it reads the type from the word's first ASCII letter or `_` on
    /// (`Größe` of `ÖGröße`); the range-`for` type's ASCII pattern reads an
    /// ASCII run past its digits (`b` of `éaé1b`). Each of those is an
    /// identifier, written where [`name_offsets`] finds it; a word starting
    /// with a digit after ASCII (a number, `0x1F`) is still none.
    #[test]
    fn identifiers_read_a_word_from_its_first_ascii_letter_as_the_declarator_does() {
        let samples: [(&str, &[&str]); 8] = [
            ("ÖGröße* f", &["ÖGröße", "Größe", "Gr", "e", "f"]),
            ("内Größe", &["内Größe", "Größe", "Gr", "e"]),
            ("é1Größe", &["é1Größe", "Größe", "Gr", "e"]),
            ("éa_é_b", &["éa_é_b", "a_é_b", "a_", "_b"]),
            ("é1ab x·1cd", &["é1ab", "ab", "x", "cd"]),
            ("éaé1b", &["éaé1b", "aé1b", "a", "b"]),
            ("1öxé ·1éyé", &["x", "yé", "y"]),
            ("0x1F 1ab x1 _1", &["x1", "_1"]),
        ];
        for (text, want) in samples {
            assert_eq!(identifiers(text).collect::<Vec<_>>(), want, "{text:?}");
            for name in want.iter().filter(|name| name.is_ascii()) {
                assert!(
                    name_offsets(text, name).next().is_some(),
                    "{name:?} of {text:?}"
                );
            }
        }
    }

    /// A reference name's words are its whole identifiers, outside ASCII
    /// too; a character that is no word character parts two, and a run
    /// starting with a digit is none.
    #[test]
    fn a_name_s_words_are_its_whole_identifiers() {
        assert_eq!(
            words("GrößeFoo::Make(迭代器->方法甲, a·b, 1öx 0x1F _1 é\u{301}t)").collect::<Vec<_>>(),
            [
                "GrößeFoo",
                "Make",
                "迭代器",
                "方法甲",
                "a",
                "b",
                "_1",
                "é\u{301}t"
            ]
        );
    }

    /// On an ASCII text the words and the identifiers are the names a
    /// reading by ASCII bytes takes, in order, as they were before either
    /// read a character outside ASCII.
    #[test]
    fn on_an_ascii_text_words_and_identifiers_are_its_ascii_names() {
        let code = [
            "Slice", "a", "_", "1", "0x1F", "a1", "::", ".", "->", "(", " ", "\t", "\n", "//", "*/",
        ];
        let mut texts = RandomTexts(0x9b05_688c_2b3e_6c1f);
        for _ in 0..DIFFERENTIAL_CASES {
            let text = texts.text(&code, &[], 16);
            let ascii = ascii_runs_alone(&text);
            assert_eq!(identifiers(&text).collect::<Vec<_>>(), ascii, "{text:?}");
            assert_eq!(words(&text).collect::<Vec<_>>(), ascii, "{text:?}");
        }
    }

    /// A receiver whose name is outside ASCII, or a call of a method whose
    /// name is, reads its declared type as an ASCII one does, and a seed
    /// named outside ASCII is a declared type too.
    #[test]
    fn a_receiver_or_a_method_named_outside_ascii_reads_its_declared_type() {
        let from = FromNode {
            qualified: "ns::F".to_string(),
            is_file: false,
            function_start: None,
        };
        let reads_of = |text: &str, seeds: &Seeds| FileReads {
            receivers: receivers_reading(&[text], seeds),
            usings: Arc::new(Usings::default()),
            headers: Vec::new(),
            loose: Arc::new(Usings::default()),
            ..FileReads::default()
        };
        let changes = |seeds: &Seeds, reads: &FileReads, name: &str| {
            site_may_change(
                seeds,
                &Lookups::default(),
                reads,
                &[],
                "a.cc",
                name,
                EdgeKind::Calls,
                Some(&from),
                1,
            )
        };
        let seeds = open_seeds(&["Iterator"]);
        let reads = reads_of(
            "void F(Iterator* 迭代器, Iterator* größe_it, Iterator* it) {\n}\n",
            &seeds,
        );
        for name in ["迭代器", "größe_it", "it"] {
            assert!(
                reads.receivers.contains_key(name),
                "{name}: {:?}",
                reads.receivers
            );
        }
        for name in [
            "迭代器.Next",
            "größe_it.Next",
            "it.方法甲",
            "it.größeNext",
            "迭代器.方法甲",
        ] {
            assert!(changes(&seeds, &reads, name), "{name}");
        }
        // A method alone has no receiver; a qualifier is none.
        assert!(!changes(&seeds, &reads, "方法甲"));
        assert!(!changes(&seeds, &reads, "迭代器::Next"));
        let seeds = open_seeds(&["GrößeIterator"]);
        let reads = reads_of(
            "void F() {\n  ns::inner::GrößeIterator* it = nullptr;\n}\n",
            &seeds,
        );
        assert!(reads.receivers.contains_key("it"), "{:?}", reads.receivers);
        assert!(changes(&seeds, &reads, "it.Next"));
    }

    /// A name qualified past a seed named outside ASCII, or past a seed by
    /// a member named outside ASCII, and a construction of a seed named
    /// outside ASCII, read the path through the seed as ASCII ones do.
    #[test]
    fn a_name_qualified_past_a_class_named_outside_ascii_reaches_its_targets() {
        let mut foo = target("ns::Foo", "foo.h");
        foo.members = ["größeMake".to_string()].into();
        let seeds = Seeds {
            targets: [
                (
                    "GrößeFoo".to_string(),
                    vec![target("ns::GrößeFoo", "foo.h")],
                ),
                ("Foo".to_string(), vec![foo]),
            ]
            .into(),
            open: OpenNames::default(),
            qualified: std::sync::OnceLock::new(),
        };
        let reads = FileReads {
            usings: Arc::new(Usings::default()),
            loose: Arc::new(Usings::default()),
            ..FileReads::default()
        };
        let from = FromNode {
            qualified: "ns::Walk".to_string(),
            is_file: false,
            function_start: None,
        };
        let changes = |name: &str| {
            site_may_change(
                &seeds,
                &Lookups::default(),
                &reads,
                &[],
                "walk.cc",
                name,
                EdgeKind::Calls,
                Some(&from),
                4,
            )
        };
        assert!(changes("GrößeFoo::Make"));
        assert!(changes("Foo::größeMake"));
        assert!(changes("codegraph:cpp-constructor:GrößeFoo#0"));
        assert!(changes("codegraph:cpp-constructor:ns::GrößeFoo#1"));
        // Past the seed, only a member of the target's reaches it.
        assert!(!changes("Foo::größePrev"));
        assert!(!changes("GrößeFoo::Prev"));
    }

    /// A qualifier outside ASCII before a seed's `::` is read back whole: it
    /// is the first segment a lookup of the writing reads past.
    #[test]
    fn a_qualified_writing_reads_back_a_qualifier_outside_ascii_whole() {
        fn firsts(text: &str) -> Option<BTreeSet<&str>> {
            let offsets: Vec<usize> = name_offsets(text, "Slice").collect();
            qualified_writing(text, &offsets)
        }
        assert_eq!(
            firsts("void W() {\n  Größe::Slice* s;\n}\n"),
            Some(["Größe"].into())
        );
        assert_eq!(firsts("Größ::ns::Slice x;\n"), Some(["Größ"].into()));
        assert_eq!(firsts("内部::Slice x;\n"), Some(["内部"].into()));
        assert!(qualified_writing_may_reach(
            "  Größe::Slice* s;\n",
            "Slice",
            &|first| first == "Größe"
        ));
    }

    /// The path a seed's declaration writes reads its qualifiers outside
    /// ASCII back whole, as the declarator pattern's `[A-Za-z_][\w:]*` reads
    /// them.
    #[test]
    fn a_seed_s_path_reads_back_a_qualifier_outside_ascii_whole() {
        for (line, path) in [
            ("  Größe::Iterator* it;", "Größe::Iterator"),
            ("  ns::内部::Iterator* it;", "ns::内部::Iterator"),
            ("  Größ::Iterator it;", "Größ::Iterator"),
        ] {
            let start = line.find("Iterator").unwrap();
            let end = start + "Iterator".len();
            assert_eq!(contiguous_path(line, start, end), path, "{line:?}");
            assert_eq!(
                written_path(line, start, end, usize::MAX).0,
                Some(vec![path.to_string()]),
                "{line:?}"
            );
        }
    }

    /// A seed qualifying a member named outside ASCII writes the seed
    /// through when that member is one of the targets'.
    #[test]
    fn a_member_named_outside_ascii_past_a_seed_is_read_whole() {
        let through = |text: &str, member: &str| {
            let offsets: Vec<usize> = name_offsets(text, "Foo").collect();
            writes_seed_through(text, "Foo", &[member.to_string()].into(), &offsets)
        };
        assert!(through("void W() { Foo::größeMake(); }", "größeMake"));
        assert!(through("void W() { Foo::方法甲(); }", "方法甲"));
        assert!(!through("void W() { Foo::größeMake(); }", "größe"));
    }

    /// The file-level test reads a qualifier outside ASCII as every reading
    /// of it may: the words, the ASCII runs a range-`for` type's ASCII
    /// pattern reads (`e` of `Größe::Slice`, `a` of `ns::öa::Slice`), and as
    /// any where the declarator pattern reads a first segment starting
    /// outside ASCII from a later character, or not at all.
    #[test]
    fn the_file_level_test_reads_every_reading_of_a_qualifier_outside_ascii() {
        fn firsts(text: &str) -> Option<BTreeSet<&str>> {
            let offsets: Vec<usize> = name_offsets(text, "Slice").collect();
            qualified_firsts(text, &offsets, text.is_ascii())
        }
        assert_eq!(firsts("Größe::Slice x;\n"), Some(["Größe", "e"].into()));
        assert_eq!(firsts("ns::öa::Slice x;\n"), Some(["a", "ns"].into()));
        assert_eq!(firsts("é::Slice x;\n"), None);
        assert_eq!(firsts("内部::Slice x;\n"), None);
        // The declarator reads `ns_é::inner::Slice` from its first ASCII
        // letter on: neither the words (`öns_é`) nor the ASCII runs
        // (`inner`, cut at `é`) read that first segment.
        assert_eq!(firsts("öns_é::inner::Slice x;\n"), None);
        assert_eq!(firsts("ns::Slice x;\n"), Some(["ns"].into()));
    }

    /// A seed's writing qualified outside ASCII gives its receivers each
    /// reading of its path: the words (the declarator pattern, the
    /// extracted references), the ASCII runs (the range-`for` type), and
    /// any where the declarator reads a path starting outside ASCII from a
    /// later character.
    #[test]
    fn a_qualifier_outside_ascii_gives_each_reading_of_its_path() {
        let seeds = Seeds {
            targets: [(
                "Iterator".to_string(),
                vec![target("ns::inner::Iterator", "ns/inner/iter2.h")],
            )]
            .into(),
            open: OpenNames::default(),
            qualified: std::sync::OnceLock::new(),
        };
        let readings = |text: &str, name: &str| {
            let receivers = receivers_reading(&[text], &seeds);
            let given = receivers.get(name).cloned().unwrap_or_default();
            let mut out = Readings::default();
            for given in &given {
                out.add(&given.readings);
            }
            out
        };
        let read = readings("void F() {\n  Größe::Iterator* it = nullptr;\n}\n", "it");
        assert!(!read.any, "{read:?}");
        for path in ["Größe::Iterator", "e::Iterator"] {
            assert!(read.written.contains(path), "{path}: {read:?}");
        }
        let read = readings(
            "void F(const V& xs) {\n  for (Größe::Iterator* x : xs) x->Next();\n}\n",
            "x",
        );
        assert!(read.written.contains("e::Iterator"), "{read:?}");
        let read = readings("void F() {\n  é::Iterator* it = nullptr;\n}\n", "it");
        assert!(read.any, "{read:?}");
        // The declarator's `ns_é::Iterator`, which no other reading spells.
        let read = readings("void F() {\n  öns_é::Iterator* it = nullptr;\n}\n", "it");
        assert!(read.any, "{read:?}");
        let read = readings("void F() {\n  ns::Iterator* it = nullptr;\n}\n", "it");
        assert!(
            !read.any && read.written.contains("ns::Iterator"),
            "{read:?}"
        );
    }
}
