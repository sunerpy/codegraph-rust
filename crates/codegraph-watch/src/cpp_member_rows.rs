//! The C/C++ member rows of a project's files
//! ([`codegraph_resolve::cpp_member_rows`]): what typing a receiver in one
//! file reads of another file's text.
//!
//! An `auto` local or a chained call reads the return type another file's
//! function declaration writes (upstream #2532, #2556), and a call on a
//! data member or a member chain the member's declaration in its class's own
//! lines, wherever the class is declared (#2533, #2626–#2628, #2731). The
//! text is gone
//! once a file changes on disk, so every full index and migration writes a
//! row per C/C++ file ([`CppMemberRow`]), and a sync compares each changed
//! file's row with its new text. Seeds for the C/C++ member-site lane
//! ([`crate::cpp_dependents`]), which in each unchanged C/C++ file whose
//! text writes one re-resolves the references whose chain, read from the
//! call's column, or whose `auto` locals read it, at their sites (a file
//! whose references the store does not hold goes whole):
//!
//! - **Changed readings:** each name whose entries with a readable return
//!   type came, went, moved to another qualified name or read otherwise,
//!   each name a class's own lines may declare as a member whose lines came,
//!   went or read otherwise, and each method a class's own lines came to
//!   declare or no longer declare; every such name of the file's rows when
//!   its usings changed.
//! - **Mentions:** each name whose entry, in an unchanged file's row or a
//!   changed file's new one, writes a name the other C/C++ lanes saw change
//!   (an alias, a type that came or went, a class whose bases changed or
//!   that derives from one), whose lookup from the declaration may now come
//!   out otherwise; and each member of a class so named, which a lookup of
//!   the class's members, its inherited ones too, walks. An inherited
//!   member is read through a type some text writes, so a base's own name
//!   seeds nothing more.
//!
//! - **What gave a seed** ([`SeedReadings`]): a data member's entries
//!   alone, or anything else. C++ resolution reads a data member only where
//!   a chain or a receiver reads it as an object, so such a seed is followed
//!   there only, never where a reference calls a method or a function of its
//!   name. A rule that comes to read a data member otherwise (a callable
//!   member's call, a method a class's using-declaration brings in) must
//!   seed it as a call.
//!
//! A name that is no identifier (`operator<<`, `~Foo`) seeds its first
//! identifier, which a call spelling it writes. The rows are written last,
//! with the other rows; an index without the C/C++ marker at its version
//! rebuilds them all, and re-resolves every C/C++ file once.
//!
//! Cost: a changed file's row reads each of its functions' first lines and
//! the three above them once, and each class's own lines and the nodes
//! starting in its span once, so a line as often as classes nest around it
//! (counted apart from the lanes' budget, as a row is read before it
//! begins); the seeds compare the rows' entries by name once; the mentions,
//! asked only when another lane saw a change, decode every stored row once
//! and read each entry's return type and lines once.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use anyhow::Result;
use codegraph_core::source_file::{SourceText, read_stored_source};
use codegraph_core::types::{Language, Node};
use codegraph_resolve::cpp_member_rows::{CppMemberRow, ROW_KEY_PREFIX, has_row, row_key};
use codegraph_resolve::{CppIncludeWalk, ResolutionContext};
use codegraph_store::Store;

use crate::cpp_dependents::identifiers;

/// `source`'s row, `None` when it records nothing: a file in neither C nor
/// C++, one with no function and no using, or one that is not text.
pub fn row_of(language: Language, source: &SourceText, nodes: &[Node]) -> Option<CppMemberRow> {
    match source {
        SourceText::Text(text) => row_of_text(language, text, nodes),
        SourceText::Oversize(_) | SourceText::MpegTransportStream | SourceText::Unreadable(_) => {
            None
        }
    }
}

fn row_of_text(language: Language, text: &str, nodes: &[Node]) -> Option<CppMemberRow> {
    if !has_row(language) {
        return None;
    }
    let row = CppMemberRow::of(text, nodes, &member_names);
    (!row.is_empty()).then_some(row)
}

/// Whether `bytes[at..]` starts an ALL-CAPS annotation macro's call
/// (`GUARDED_BY(mu_)`), as the declarator pattern reads past one after a
/// name: the byte past its `)`, then.
fn past_annotation_call(bytes: &[u8], at: usize) -> Option<usize> {
    let first = *bytes.get(at)?;
    if !first.is_ascii_uppercase() {
        return None;
    }
    let mut end = at;
    while end < bytes.len()
        && (bytes[end].is_ascii_uppercase() || bytes[end].is_ascii_digit() || bytes[end] == b'_')
    {
        end += 1;
    }
    if !bytes[at + 1..end].contains(&b'_') {
        return None;
    }
    let mut open = end;
    while open < bytes.len() && bytes[open].is_ascii_whitespace() {
        open += 1;
    }
    if bytes.get(open) != Some(&b'(') {
        return None;
    }
    let close = bytes[open + 1..]
        .iter()
        .position(|&b| b == b')' || b == b'(')?;
    (bytes[open + 1 + close] == b')').then_some(open + close + 2)
}

/// Every name the class line `line` may declare as a data member, as
/// [`codegraph_resolve::cpp_members::data_member_in`] reads one, and more:
/// each identifier the resolver may read ([`identifiers`]), outside
/// parentheses the line or the lines above leave open, outside a template
/// argument list (a `<` right after a name, not one in an initializer), and
/// followed, past white space and annotation calls, by what ends a
/// declarator (`;`, `=`, `,`, `)`, `[`, `{`) or by the line's end. Not one an
/// argument list follows: the resolver reads such a name as a method's. A
/// type written alone on the line above (`line.above`) is read with the
/// line, as the resolver joins it; its names are no members. Linear in the
/// line.
pub(crate) fn member_names(line: &codegraph_resolve::cpp_members::MemberLine) -> Vec<String> {
    let code = line.code.as_str();
    let bytes = code.as_bytes();
    // The parentheses and template argument lists open before each byte.
    let mut parens = vec![0i64; bytes.len() + 1];
    let mut angles = vec![0i64; bytes.len() + 1];
    let (mut paren, mut angle) = (0i64, 0i64);
    let mut initializer = false;
    for (at, &byte) in bytes.iter().enumerate() {
        parens[at] = paren;
        angles[at] = angle;
        if at < line.from {
            continue;
        }
        match byte {
            b'(' => paren += 1,
            b')' => paren -= 1,
            b'=' if paren == 0
                && angle == 0
                && bytes.get(at + 1) != Some(&b'=')
                && !matches!(
                    at.checked_sub(1).map(|b| bytes[b]),
                    Some(b'=' | b'!' | b'<' | b'>')
                ) =>
            {
                initializer = true;
            }
            b',' | b';' if paren == 0 => {
                initializer = false;
                if byte == b';' {
                    angle = 0;
                }
            }
            b'<' if !initializer
                && at.checked_sub(1).is_some_and(|before| {
                    bytes[before] == b'_' || bytes[before].is_ascii_alphanumeric()
                }) =>
            {
                angle += 1;
            }
            b'>' if !initializer && angle > 0 => angle -= 1,
            _ => {}
        }
    }
    parens[bytes.len()] = paren;
    angles[bytes.len()] = angle;
    codegraph_resolve::cpp_member_rows::count_steps(bytes.len());
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for name in identifiers(code) {
        codegraph_resolve::cpp_member_rows::count_steps(1);
        let start = name.as_ptr() as usize - code.as_ptr() as usize;
        let end = start + name.len();
        if start < line.from || line.depth + parens[start] > 0 || angles[start] > 0 {
            continue;
        }
        let mut next = end;
        loop {
            while next < bytes.len() && bytes[next].is_ascii_whitespace() {
                next += 1;
            }
            match past_annotation_call(bytes, next) {
                Some(past) => next = past,
                None => break,
            }
        }
        let ends = match bytes.get(next) {
            None => true,
            Some(byte) => matches!(byte, b';' | b'=' | b',' | b')' | b'[' | b'{'),
        };
        if ends && seen.insert(name) {
            out.push(name.to_string());
        }
    }
    out
}

/// Write the rows of a full index or a migration (any order).
pub fn write_index_rows(store: &Store, rows: &mut [(String, CppMemberRow)]) -> Result<()> {
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    for (path, row) in rows.iter() {
        store.set_project_metadata(&row_key(path), &row.encode())?;
    }
    Ok(())
}

fn read_row(store: &Store, path: &str) -> Result<Option<CppMemberRow>> {
    Ok(store
        .get_project_metadata(&row_key(path))?
        .and_then(|value| CppMemberRow::decode(&value)))
}

/// What one sync recorded of a changed file.
#[derive(Debug, Default)]
struct Change {
    old_row: Option<CppMemberRow>,
    new_row: Option<CppMemberRow>,
}

/// What a sync's changed files held for their rows.
#[derive(Debug, Default)]
pub(crate) struct CppMemberChanges {
    changes: BTreeMap<String, Change>,
}

impl CppMemberChanges {
    /// `path` changed (its old row still in the store) to `new` (its
    /// language, text and nodes), or left the index (`None`).
    pub(crate) fn note(
        &mut self,
        store: &Store,
        path: &str,
        new: Option<(Language, &SourceText, &[Node])>,
    ) -> Result<()> {
        let old_row = read_row(store, path)?;
        let new_row = match new {
            Some((language, source, nodes)) => row_of(language, source, nodes),
            None => None,
        };
        if old_row.is_none() && new_row.is_none() && !self.changes.contains_key(path) {
            return Ok(());
        }
        // A file changed twice in one sync keeps what it held before the
        // first change.
        let change = self
            .changes
            .entry(path.to_string())
            .or_insert_with(|| Change {
                old_row,
                ..Change::default()
            });
        change.new_row = new_row;
        Ok(())
    }
}

/// The name the member-site lane scans for a function named `name`: the
/// name, or for one that is no identifier its first identifier.
fn scan_key(name: &str) -> Option<String> {
    identifiers(name).next().map(str::to_string)
}

/// Each name's `(qualified name, reading)` entries of `row` whose return
/// type is readable, in file order. A function whose return type reads as
/// nothing (`void`, a constructor, `auto`) types no receiver, so it coming,
/// going or changing otherwise moves no reading of another file.
fn entries_by_name(row: Option<&CppMemberRow>) -> BTreeMap<&str, Vec<(&str, &str)>> {
    let mut out: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
    for (name, qualified, reading) in row.map(|row| row.returns.as_slice()).unwrap_or_default() {
        if CppMemberRow::written_return(reading).is_empty() {
            continue;
        }
        out.entry(name.as_str())
            .or_default()
            .push((qualified.as_str(), reading.as_str()));
    }
    out
}

/// Each name's `(class qualified name, reading)` member entries of `row`,
/// in file order.
fn members_by_name(row: Option<&CppMemberRow>) -> BTreeMap<&str, Vec<(&str, &str)>> {
    let mut out: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
    for (name, class, reading) in row.map(|row| row.members.as_slice()).unwrap_or_default() {
        out.entry(name.as_str())
            .or_default()
            .push((class.as_str(), reading.as_str()));
    }
    out
}

/// What gave the member-row seeds, which says where the member-site lane
/// reads them ([`crate::cpp_dependents`]): a data member's entries alone
/// (`data`), or a return type, a method a class declares, a member entry
/// whose lines write a using-declaration, or a namesake class's readings
/// (`calls`). C++ resolution reads a data member's declaration where a
/// chain or a receiver reads the member as an object (the receiver of a
/// call, an object in a member chain, an `auto` local's initializer or a
/// range-`for`'s range, which the lane's locals follow), and through a
/// class's using-declarations; never by the name of the method a call
/// calls, nor as a call itself, which the method nodes and the methods a
/// class declares answer. So a seed only a data member's entries gave is
/// read nowhere a reference calls it.
#[derive(Debug, Default, Clone)]
pub(crate) struct SeedReadings {
    data: HashSet<String>,
    calls: HashSet<String>,
}

impl SeedReadings {
    /// `key` seeded by a member entry read as `reading`.
    fn member(&mut self, key: &str, reading: &str) {
        if !self.data.contains(key) {
            self.data.insert(key.to_string());
        }
        if CppMemberRow::member_lines(reading).contains("using") && !self.calls.contains(key) {
            self.calls.insert(key.to_string());
        }
    }

    /// `key` seeded by anything else.
    pub(crate) fn call(&mut self, key: &str) {
        if !self.calls.contains(key) {
            self.calls.insert(key.to_string());
        }
    }

    /// The seeds only a data member's entries gave.
    pub(crate) fn data_only(&self) -> HashSet<String> {
        self.data.difference(&self.calls).cloned().collect()
    }
}

/// What a sync's C/C++ member rows call for.
#[derive(Debug, Default)]
pub(crate) struct CppMemberRefresh {
    /// Seeds for the C/C++ member-site lane: the changed readings' names,
    /// re-resolved at the sites whose chains or `auto` locals read them.
    pub(crate) names: HashSet<String>,
    /// What gave each of them.
    pub(crate) readings: SeedReadings,
    /// The names of the classes one of whose bases started or stopped
    /// depending on their template parameters, and of those bases
    /// ([`dependent_flips_of`]): each member of a class of one of them, or of
    /// a class it derives from, may now be found or no longer.
    pub(crate) dependent: HashSet<String>,
    /// Rows to write once the sync's resolution is persisted (`None`
    /// deletes).
    rows: BTreeMap<String, Option<CppMemberRow>>,
    /// Whether every row was rebuilt, so the prefix is cleared first.
    rebuilt: bool,
}

impl CppMemberRefresh {
    /// Write the rows. Called after the sync's resolution is persisted.
    pub(crate) fn write_rows(&self, store: &Store) -> Result<()> {
        if self.rebuilt {
            store.delete_project_metadata_with_prefix(ROW_KEY_PREFIX)?;
        }
        for (path, row) in &self.rows {
            let key = row_key(path);
            match row {
                Some(row) if !row.is_empty() => {
                    store.set_project_metadata(&key, &row.encode())?;
                }
                _ if !self.rebuilt => {
                    store.delete_project_metadata(&key)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The names whose entries write one of `changed` or of `written`, in
    /// every unchanged file's stored row and each changed file's new one: a
    /// return type written through an alias that changed, or naming a type
    /// that came or went, whose lookup from the declaration may now come out
    /// otherwise, and each member of a class named as one of `changed` or
    /// of `members_of` (`written` names are matched as written only: a class
    /// that gained a method). A row writing none of the names, read as text,
    /// is not decoded.
    pub(crate) fn mentioning(
        &self,
        store: &Store,
        changes: &CppMemberChanges,
        changed: &HashSet<String>,
        written: &HashSet<String>,
        members_of: &HashSet<String>,
        readings: &mut SeedReadings,
    ) -> Result<HashSet<String>> {
        let mut out = HashSet::new();
        if (changed.is_empty() && written.is_empty() && members_of.is_empty()) || self.rebuilt {
            return Ok(out);
        }
        // A row's text holds every name its entries write, and its classes'.
        let few = changed.len() + written.len() + members_of.len() <= ROW_NAMES_LOOKED_FOR;
        let may_write = |value: &str| {
            !few || changed
                .iter()
                .chain(written)
                .chain(members_of)
                .any(|name| value.contains(name.as_str()))
        };
        let stored = store.project_metadata_with_prefix(ROW_KEY_PREFIX)?;
        let unchanged = stored
            .into_iter()
            .filter(|(key, value)| {
                key.strip_prefix(ROW_KEY_PREFIX)
                    .is_some_and(|path| !changes.changes.contains_key(path))
                    && may_write(value)
            })
            .filter_map(|(_, value)| CppMemberRow::decode(&value));
        let changed_rows = changes
            .changes
            .values()
            .filter_map(|change| change.new_row.clone());
        let writes = |word: &str| changed.contains(word) || written.contains(word);
        for row in unchanged.chain(changed_rows) {
            for (name, _, reading) in &row.returns {
                let returned = CppMemberRow::written_return(reading);
                if identifiers(returned).any(writes)
                    && let Some(key) = scan_key(name)
                {
                    readings.call(&key);
                    out.insert(key);
                }
            }
            // A member whose declaration writes a changed name, or one of a
            // class whose name is a changed one (a class that came or went,
            // or whose bases, or a base's, changed, which an inherited
            // member's lookup walks).
            for (name, class, reading) in &row.members {
                let class_name = class.rsplit("::").next().unwrap_or(class);
                if (changed.contains(class_name)
                    || members_of.contains(class_name)
                    || identifiers(CppMemberRow::member_lines(reading)).any(writes))
                    && let Some(key) = scan_key(name)
                {
                    readings.member(&key, reading);
                    out.insert(key);
                }
            }
        }
        Ok(out)
    }
}

impl CppMemberRefresh {
    /// What a change to a file's includes calls for: of several
    /// declarations of a class (`namesakes`: each class's qualified name
    /// with the files declaring it, before the change or after it, those of
    /// two files or more), a caller's member lookup reads the one its file
    /// includes (upstream #2533 `cppScopeDeclarations`), so a file whose
    /// includes changed, or one whose include spells the name or stem of a
    /// file that came or went (`came_or_went_files`, or a C/C++ row's), may
    /// now include another of them. For each such file, where its moved
    /// includes may lead on either side of the sync, through the edges the
    /// resolver's include walk follows ([`CppIncludeWalk`] over `context`,
    /// the store as the sync leaves it; a dropped include by any file named
    /// as it spelled), less what it reaches on both sides through includes
    /// the walk follows to the same file before and after (past
    /// [`TRIGGERS_APART`] such files, nothing is taken off). A caller whose
    /// file's reach changed reaches the first file whose include moved
    /// along the way the same on both sides, so that file's difference
    /// holds the declaration it gained or lost. For each class of
    /// `namesakes` declared where one leads, the names whose member
    /// readings differ among its declarations (the seeds, into `kinds` as
    /// member entries: the lookup reads a namesake's data member as an
    /// object), and the bases of its declarations when they differ (whose
    /// members the lookup walks). Rows are read only when a file's includes
    /// changed or a file came or went.
    pub(crate) fn included_namesakes<'p>(
        &self,
        store: &Store,
        context: &dyn ResolutionContext,
        changes: &CppMemberChanges,
        came_or_went_files: impl IntoIterator<Item = &'p String>,
        namesakes: &BTreeMap<String, BTreeSet<String>>,
        kinds: &mut SeedReadings,
    ) -> Result<(HashSet<String>, HashSet<String>)> {
        let mut seeds = HashSet::new();
        let mut bases = HashSet::new();
        if self.rebuilt || namesakes.is_empty() {
            return Ok((seeds, bases));
        }
        let includes = |row: Option<&CppMemberRow>| -> Vec<String> {
            row.map(|row| row.includes.clone()).unwrap_or_default()
        };
        let mut triggers: BTreeSet<String> = BTreeSet::new();
        let mut came_or_went: HashSet<String> = HashSet::new();
        for (path, change) in &changes.changes {
            if includes(change.old_row.as_ref()) != includes(change.new_row.as_ref()) {
                triggers.insert(path.clone());
            }
            if change.old_row.is_some() != change.new_row.is_some() {
                let name = file_name(path);
                came_or_went.insert(name.to_string());
                came_or_went.insert(file_stem(name).to_string());
            }
        }
        for path in came_or_went_files {
            let name = file_name(path);
            came_or_went.insert(name.to_string());
            came_or_went.insert(file_stem(name).to_string());
        }
        if triggers.is_empty() && came_or_went.is_empty() {
            return Ok((seeds, bases));
        }
        // Every row as the sync leaves it, the changed files' old ones too.
        let mut rows: BTreeMap<String, Vec<CppMemberRow>> = BTreeMap::new();
        for (key, value) in store.project_metadata_with_prefix(ROW_KEY_PREFIX)? {
            let Some(path) = key.strip_prefix(ROW_KEY_PREFIX) else {
                continue;
            };
            if changes.changes.contains_key(path) {
                continue;
            }
            if let Some(row) = CppMemberRow::decode(&value) {
                rows.insert(path.to_string(), vec![row]);
            }
        }
        for (path, change) in &changes.changes {
            let both: Vec<CppMemberRow> = change
                .new_row
                .iter()
                .chain(change.old_row.iter())
                .cloned()
                .collect();
            rows.insert(path.clone(), both);
        }
        // A file whose include spells a file that came or went.
        if !came_or_went.is_empty() {
            for (path, read) in &rows {
                if read.iter().flat_map(|row| &row.includes).any(|spelled| {
                    let name = file_name(spelled);
                    came_or_went.contains(name) || came_or_went.contains(file_stem(name))
                }) {
                    triggers.insert(path.clone());
                }
            }
        }
        // The files an include may reach, by the name it spells or its stem.
        let mut by_name: HashMap<String, BTreeSet<&str>> = HashMap::new();
        for path in rows
            .keys()
            .map(String::as_str)
            .chain(namesakes.values().flatten().map(String::as_str))
        {
            let name = file_name(path);
            by_name.entry(name.to_string()).or_default().insert(path);
            by_name
                .entry(file_stem(name).to_string())
                .or_default()
                .insert(path);
        }
        // An include whose file may differ across the sync: the file's old
        // and new rows do not both write it, or it spells a file that came or
        // went. The others take the walk to the same file on both sides.
        let moved = |path: &str, spelled: &str| {
            let name = file_name(spelled);
            let writes = |row: &Option<CppMemberRow>| {
                row.as_ref()
                    .is_some_and(|row| row.includes.iter().any(|at| at == spelled))
            };
            came_or_went.contains(name)
                || came_or_went.contains(file_stem(name))
                || changes
                    .changes
                    .get(path)
                    .is_some_and(|change| !(writes(&change.old_row) && writes(&change.new_row)))
        };
        let mut walk = Walked {
            walk: CppIncludeWalk::default(),
            context,
            by_file: HashMap::new(),
        };
        let mut reached = HashSet::new();
        let mut apart = Vec::new();
        for trigger in &triggers {
            // Where the trigger's moved includes lead on either side: what
            // the walk follows them to now, or any file named as one spelled
            // it before; then on through what the walk follows now (a file
            // the walk took elsewhere before is a trigger of its own).
            let mut starts: Vec<String> = walk
                .of(trigger)
                .iter()
                .filter(|(spelled, _)| moved(trigger, spelled))
                .map(|(_, to)| to.clone())
                .collect();
            let old = match changes.changes.get(trigger) {
                Some(change) => change.old_row.as_ref(),
                None => rows.get(trigger).and_then(|read| read.first()),
            };
            for spelled in old.into_iter().flat_map(|row| &row.includes) {
                if moved(trigger, spelled) {
                    let named = by_name.get(file_name(spelled)).into_iter().flatten();
                    starts.extend(named.map(|path| path.to_string()));
                }
            }
            if triggers.len() > TRIGGERS_APART {
                apart.extend(starts);
                continue;
            }
            // Less what it reaches on both sides, through includes the walk
            // follows to the same file before and after.
            let kept = walk
                .of(trigger)
                .iter()
                .filter(|(spelled, _)| !moved(trigger, spelled))
                .map(|(_, to)| to.clone())
                .collect();
            let lower = walk.reach(kept, &|path: &str, spelled: &str| !moved(path, spelled));
            let upper = walk.reach(starts, &|_: &str, _: &str| true);
            reached.extend(upper.into_iter().filter(|path| !lower.contains(path)));
        }
        reached.extend(walk.reach(apart, &|_: &str, _: &str| true));
        // Each namesake class declared where an include may reach: the
        // names its declarations read otherwise.
        for (class, files) in namesakes {
            if !files.iter().any(|file| reached.contains(file.as_str())) {
                continue;
            }
            let mut readings: Vec<BTreeMap<&str, Vec<&str>>> = Vec::new();
            let mut written_bases: Vec<Vec<&(String, bool)>> = Vec::new();
            for file in files {
                for row in rows.get(file).into_iter().flatten() {
                    let mut of: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
                    for (name, owner, reading) in &row.members {
                        if owner == class {
                            of.entry(name.as_str()).or_default().push(reading.as_str());
                        }
                    }
                    readings.push(of);
                    written_bases.push(
                        row.bases
                            .iter()
                            .filter(|(owner, _)| owner == class)
                            .flat_map(|(_, of)| of)
                            .collect(),
                    );
                }
            }
            let names: BTreeSet<&str> = readings.iter().flat_map(|of| of.keys().copied()).collect();
            for name in names {
                let first = readings.first().and_then(|of| of.get(name));
                if readings.iter().any(|of| of.get(name) != first)
                    && let Some(key) = scan_key(name)
                {
                    for reading in readings.iter().filter_map(|of| of.get(name)).flatten() {
                        kinds.member(&key, reading);
                    }
                    seeds.insert(key);
                }
            }
            if written_bases.windows(2).any(|pair| pair[0] != pair[1]) {
                bases.extend(written_bases.iter().flatten().map(|(name, _)| name.clone()));
            }
        }
        Ok((seeds, bases))
    }
}

/// The files the include walk follows each C/C++ file's includes to after
/// the sync ([`CppIncludeWalk`]), read once a file.
struct Walked<'c> {
    walk: CppIncludeWalk,
    context: &'c dyn ResolutionContext,
    by_file: HashMap<String, Vec<(String, String)>>,
}

impl Walked<'_> {
    /// What each include of `path` spells, with the file the walk follows
    /// it to.
    fn of(&mut self, path: &str) -> &[(String, String)] {
        if !self.by_file.contains_key(path) {
            let walked = self.walk.walked_includes(path, self.context);
            self.by_file.insert(path.to_string(), walked);
        }
        &self.by_file[path]
    }

    /// `starts`, and the files the walk reaches from them through the
    /// includes `follow` keeps, by the includer and what the include spells.
    fn reach(
        &mut self,
        starts: Vec<String>,
        follow: &dyn Fn(&str, &str) -> bool,
    ) -> HashSet<String> {
        let mut reached: HashSet<String> = starts.iter().cloned().collect();
        let mut queue = starts;
        while let Some(path) = queue.pop() {
            for (spelled, to) in self.of(&path).to_vec() {
                if follow(&path, &spelled) && reached.insert(to.clone()) {
                    queue.push(to);
                }
            }
        }
        reached
    }
}

/// How many files whose includes changed in one sync
/// [`CppMemberRefresh::included_namesakes`] reads apart; past it, what all
/// their moved includes lead to, with nothing taken off.
const TRIGGERS_APART: usize = 64;

/// The last `/` segment of a path, as an include spells a file.
fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// A file name without its last extension.
fn file_stem(name: &str) -> &str {
    match name.rfind('.') {
        Some(dot) if dot > 0 => &name[..dot],
        _ => name,
    }
}

/// How many names [`CppMemberRefresh::mentioning`] looks for in each row's
/// text before decoding it; past that every row is decoded.
const ROW_NAMES_LOOKED_FOR: usize = 64;

fn read_text(project_root: &Path, path: &str, max_file_size: u64) -> Option<String> {
    match read_stored_source(project_root, path, max_file_size) {
        Ok((_, SourceText::Text(text))) => Some(text),
        _ => None,
    }
}

/// The classes of one changed file, present before and after, one of whose
/// bases started or stopped depending on the class's template parameters,
/// with those bases' names: a bare name in the class's methods is looked up
/// in such a base only when it does not depend on them (upstream #2533
/// `isCppDependentBase`), so the members of the class and of the base may
/// now be found or no longer.
fn dependent_flips_of(change: &Change, flips: &mut HashSet<String>) {
    let bases = |row: Option<&CppMemberRow>| -> BTreeMap<String, Vec<(String, bool)>> {
        row.map(|row| row.bases.iter().cloned().collect())
            .unwrap_or_default()
    };
    let (old, new) = (
        bases(change.old_row.as_ref()),
        bases(change.new_row.as_ref()),
    );
    for (class, old_bases) in &old {
        let Some(new_bases) = new.get(class) else {
            continue;
        };
        let mut flipped = false;
        for (name, dependent) in old_bases.iter().chain(new_bases) {
            let other = if old_bases.contains(&(name.clone(), *dependent)) {
                new_bases
            } else {
                old_bases
            };
            if !other.contains(&(name.clone(), *dependent)) {
                flipped = true;
                flips.insert(name.clone());
            }
        }
        if flipped {
            flips.insert(class.rsplit("::").next().unwrap_or(class).to_string());
        }
    }
}

/// The changed readings' names of one changed file: see the module
/// documentation.
fn seeds_of(change: &Change, seeds: &mut HashSet<String>, readings: &mut SeedReadings) {
    let (old, new) = (change.old_row.as_ref(), change.new_row.as_ref());
    let old_entries = entries_by_name(old);
    let new_entries = entries_by_name(new);
    let usings_changed = old.map(|row| row.usings.as_str()) != new.map(|row| row.usings.as_str());
    for name in old_entries.keys().chain(new_entries.keys()) {
        if (usings_changed || old_entries.get(name) != new_entries.get(name))
            && let Some(key) = scan_key(name)
        {
            readings.call(&key);
            seeds.insert(key);
        }
    }
    let old_members = members_by_name(old);
    let new_members = members_by_name(new);
    for name in old_members.keys().chain(new_members.keys()) {
        if (usings_changed || old_members.get(name) != new_members.get(name))
            && let Some(key) = scan_key(name)
        {
            for (_, reading) in old_members
                .get(name)
                .into_iter()
                .chain(new_members.get(name))
                .flatten()
            {
                readings.member(&key, reading);
            }
            seeds.insert(key);
        }
    }
    // A method a class came to declare, or no longer declares, which a bare
    // call in its methods finds before a function of its name around it. (A
    // class that came or went is a type the other lanes follow.)
    let declared = |row: Option<&CppMemberRow>| -> BTreeMap<String, BTreeSet<String>> {
        let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (class, methods) in row.map(|row| row.declared.as_slice()).unwrap_or_default() {
            out.entry(class.clone())
                .or_default()
                .extend(methods.iter().cloned());
        }
        out
    };
    let (old_declared, new_declared) = (declared(old), declared(new));
    for (class, old_methods) in &old_declared {
        let Some(new_methods) = new_declared.get(class) else {
            continue;
        };
        for name in old_methods.symmetric_difference(new_methods) {
            if let Some(key) = scan_key(name) {
                readings.call(&key);
                seeds.insert(key);
            }
        }
    }
}

/// Read what the rows call for, after every changed file is re-extracted
/// (the store holds the new nodes; the rows are still the old ones). With
/// `bootstrap`, every row is rebuilt from disk instead, and no name is
/// seeded: every C/C++ file re-resolves then.
pub(crate) fn member_refresh(
    store: &Store,
    project_root: &Path,
    max_file_size: u64,
    changes: &CppMemberChanges,
    bootstrap: bool,
) -> Result<CppMemberRefresh> {
    let mut refresh = CppMemberRefresh::default();
    if bootstrap {
        refresh.rebuilt = true;
        for file in store.all_files()? {
            if !has_row(file.language) {
                continue;
            }
            let row = match changes.changes.get(&file.path) {
                Some(change) => change.new_row.clone(),
                None => read_text(project_root, &file.path, max_file_size).and_then(|text| {
                    store
                        .nodes_by_file_path(&file.path)
                        .ok()
                        .and_then(|nodes| row_of_text(file.language, &text, &nodes))
                }),
            };
            refresh.rows.insert(file.path, row);
        }
        return Ok(refresh);
    }
    let mut seeds = HashSet::new();
    for (path, change) in &changes.changes {
        if change.old_row.is_some() || change.new_row.is_some() {
            refresh.rows.insert(path.clone(), change.new_row.clone());
        }
        seeds_of(change, &mut seeds, &mut refresh.readings);
        dependent_flips_of(change, &mut refresh.dependent);
    }
    refresh.names = seeds;
    Ok(refresh)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(returns: &[(&str, &str, &str)], usings: &str) -> CppMemberRow {
        CppMemberRow {
            returns: returns
                .iter()
                .map(|(name, qualified, reading)| {
                    (name.to_string(), qualified.to_string(), reading.to_string())
                })
                .collect(),
            members: Vec::new(),
            usings: usings.to_string(),
            declared: Vec::new(),
            bases: Vec::new(),
            includes: Vec::new(),
        }
    }

    fn line(code: &str, depth: i64) -> codegraph_resolve::cpp_members::MemberLine {
        codegraph_resolve::cpp_members::MemberLine {
            index: 0,
            code: code.to_string(),
            depth,
            from: 0,
            above: None,
        }
    }

    #[test]
    fn a_class_line_s_member_names_are_its_declarators() {
        let names = |code: &str| member_names(&line(code, 0));
        assert_eq!(names("  std::vector<ItemA*> items_;"), ["items_"]);
        assert_eq!(names("  Table *index_, *data_;"), ["index_", "data_"]);
        assert_eq!(names("  int a = 1, b{2};"), ["a", "b"]);
        assert_eq!(
            names("  VersionSet* const versions_ GUARDED_BY(mutex_);"),
            ["versions_"]
        );
        assert_eq!(names("  std::map<Foo, Bar> by_name_;"), ["by_name_"]);
        assert_eq!(names("  Slice keys_[4];"), ["keys_"]);
        assert_eq!(names("  using Base<T>::mutex_;"), ["mutex_"]);
        // A method's name and its parameters are no members.
        assert!(names("  void Put(int k, int v);").is_empty());
        // A comparison in an initializer opens no template (its names before
        // a comma are read too: more than the resolver reads, never less).
        assert_eq!(names("  bool a_ = b<c, d_;"), ["a_", "c", "d_"]);
        // Inside parentheses the lines above leave open.
        assert!(member_names(&line("      int* handles);", 1)).is_empty());
        assert!(member_names(&line("      int* handles,", 1)).is_empty());
        // Names outside ASCII, read as the resolver reads them: the word,
        // and the ASCII run inside it that ends where it ends.
        assert_eq!(names("  größe::GrößeA* stück_;"), ["stück_", "ck_"]);
    }

    /// A class line declaring `n` members, each named once: its names take
    /// steps in proportion to the line.
    #[test]
    fn a_class_line_s_member_names_take_steps_in_proportion_to_it() {
        let steps = |n: usize| {
            let names: Vec<String> = (0..n).map(|i| format!("a{i}_")).collect();
            let code = format!("  int {} GUARDED_BY(mu_);", names.join(", "));
            codegraph_resolve::cpp_member_rows::take_steps();
            assert_eq!(member_names(&line(&code, 0)).len(), n);
            codegraph_resolve::cpp_member_rows::take_steps()
        };
        let (half, whole) = (steps(2000), steps(4000));
        assert!(
            whole <= half * 5 / 2,
            "2000 names read in {half} steps, 4000 in {whole}"
        );
    }

    fn seeds(old: Option<CppMemberRow>, new: Option<CppMemberRow>) -> Vec<String> {
        seeds_read(old, new).0
    }

    /// The seeds of a change, and those only a data member's entries gave.
    fn seeds_read(
        old: Option<CppMemberRow>,
        new: Option<CppMemberRow>,
    ) -> (Vec<String>, Vec<String>) {
        let mut out = HashSet::new();
        let mut readings = SeedReadings::default();
        seeds_of(
            &Change {
                old_row: old,
                new_row: new,
            },
            &mut out,
            &mut readings,
        );
        let mut out: Vec<String> = out.into_iter().collect();
        out.sort();
        let mut data: Vec<String> = readings.data_only().into_iter().collect();
        data.sort();
        (out, data)
    }

    /// A class's using-declaration of a base's member (`using
    /// BaseB::item_;`) is one of its member entries, so the class coming to
    /// write it, or no longer writing it, seeds the member's name, and the
    /// entry seeds it as a call too ([`SeedReadings`]).
    #[test]
    fn a_class_s_using_declaration_of_a_base_member_is_a_member_entry() {
        let text = "namespace ns {\nclass Holder : public BaseA, public BaseB {\n public:\n  using BaseB::item_;\n  void Run();\n};\n}  // namespace ns\n";
        let class = Node {
            id: "class:holder".to_string(),
            kind: codegraph_core::types::NodeKind::Class,
            name: "Holder".to_string(),
            qualified_name: "ns::Holder".to_string(),
            file_path: "h.h".to_string(),
            language: Language::Cpp,
            start_line: 2,
            end_line: 6,
            start_column: 0,
            end_column: 2,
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
        let row = row_of_text(Language::Cpp, text, &[class]).expect("row");
        let entries: Vec<&(String, String, String)> = row
            .members
            .iter()
            .filter(|(name, class, _)| name == "item_" && class == "ns::Holder")
            .collect();
        assert_eq!(entries.len(), 1, "{:?}", row.members);
        assert!(
            CppMemberRow::member_lines(&entries[0].2).contains("using BaseB::item_;"),
            "{:?}",
            entries[0]
        );
        let (seeds, data_only) = seeds_read(None, Some(row));
        assert!(seeds.contains(&"item_".to_string()), "{seeds:?}");
        assert!(!data_only.contains(&"item_".to_string()), "{data_only:?}");
    }

    #[test]
    fn a_seed_only_a_data_member_gave_is_told_from_the_others() {
        let with = |members: &[(&str, &str)], returns: &[(&str, &str, &str)], methods: &[&str]| {
            let mut row = row(returns, "");
            row.members = members
                .iter()
                .map(|(name, reading)| {
                    (
                        name.to_string(),
                        "ns::Holder".to_string(),
                        reading.to_string(),
                    )
                })
                .collect();
            row.declared.push((
                "ns::Holder".to_string(),
                methods.iter().map(|method| (*method).to_string()).collect(),
            ));
            row
        };
        // A member's reading: no template parameter, no using before the
        // class, its line.
        let member = |line: &str| format!("\u{1}0\u{1}{line}");
        // A data member's type: read only where a chain reads it.
        let (old, new) = (
            with(&[("item_", &member("  Alpha* item_;"))], &[], &[]),
            with(&[("item_", &member("  Beta* item_;"))], &[], &[]),
        );
        assert_eq!(
            seeds_read(Some(old), Some(new)),
            (vec!["item_".to_string()], vec!["item_".to_string()])
        );
        // A using-declaration brings it in: read as any seed.
        let (old, new) = (
            with(&[], &[], &[]),
            with(&[("item_", &member("  using BaseB::item_;"))], &[], &[]),
        );
        assert_eq!(
            seeds_read(Some(old), Some(new)),
            (vec!["item_".to_string()], vec![])
        );
        // A member that became a method, and a function of a member's name.
        let (old, new) = (
            with(&[("value", &member("  Alpha* value;"))], &[], &["Run"]),
            with(&[], &[], &["Run", "value"]),
        );
        assert_eq!(
            seeds_read(Some(old), Some(new)),
            (vec!["value".to_string()], vec![])
        );
        let (old, new) = (
            with(
                &[("item_", &member("  Alpha* item_;"))],
                &[("item_", "ns::Maker::item_", "Alpha*")],
                &[],
            ),
            with(
                &[("item_", &member("  Beta* item_;"))],
                &[("item_", "ns::Maker::item_", "Beta*")],
                &[],
            ),
        );
        assert_eq!(
            seeds_read(Some(old), Some(new)),
            (vec!["item_".to_string()], vec![])
        );
    }

    #[test]
    fn a_changed_reading_seeds_its_name_alone() {
        let old = row(
            &[("Make", "ns::Make", "ItemA*"), ("Keep", "ns::Keep", "Foo")],
            "",
        );
        let new = row(
            &[("Make", "ns::Make", "ItemB*"), ("Keep", "ns::Keep", "Foo")],
            "",
        );
        assert_eq!(seeds(Some(old.clone()), Some(new)), ["Make"]);
        assert!(seeds(Some(old.clone()), Some(old.clone())).is_empty());
        // A function that came or went, or moved to another scope.
        let moved = row(
            &[
                ("Make", "other::Make", "ItemA*"),
                ("Keep", "ns::Keep", "Foo"),
            ],
            "",
        );
        assert_eq!(seeds(Some(old.clone()), Some(moved)), ["Make"]);
        assert_eq!(seeds(None, Some(old)), ["Keep", "Make"]);
    }

    #[test]
    fn overloads_compare_in_order_and_names_outside_identifiers_seed_their_first() {
        let a = row(
            &[("Get", "C::Get", "const T*"), ("Get", "C::Get", "T*")],
            "",
        );
        let b = row(
            &[("Get", "C::Get", "T*"), ("Get", "C::Get", "const T*")],
            "",
        );
        assert_eq!(seeds(Some(a), Some(b)), ["Get"]);
        let op = row(&[("operator<<", "ns::operator<<", "Stream&")], "");
        assert_eq!(seeds(None, Some(op)), ["operator"]);
        let non_ascii = row(&[("Größe", "ns::Größe", "Foo*")], "");
        assert_eq!(seeds(None, Some(non_ascii)), ["Größe"]);
    }

    #[test]
    fn a_method_a_class_comes_to_declare_seeds_its_name() {
        let with = |methods: &[&str]| {
            let mut row = row(&[], "");
            row.declared.push((
                "ns::Base".to_string(),
                methods.iter().map(|method| (*method).to_string()).collect(),
            ));
            row
        };
        let (old, new) = (with(&["Run"]), with(&["Run", "Make"]));
        assert_eq!(seeds(Some(old.clone()), Some(new.clone())), ["Make"]);
        assert_eq!(seeds(Some(new.clone()), Some(old)), ["Make"]);
        assert!(seeds(Some(new.clone()), Some(new.clone())).is_empty());
        // A class that came or went seeds none of its methods here.
        assert!(seeds(Some(row(&[], "")), Some(new)).is_empty());
    }

    #[test]
    fn a_base_that_starts_depending_on_the_parameters_flips_the_class_and_the_base() {
        let with = |dependent: bool| {
            let mut row = row(&[], "");
            row.bases
                .push(("ns::D".to_string(), vec![("B".to_string(), dependent)]));
            row
        };
        let flips = |old: CppMemberRow, new: CppMemberRow| {
            let mut out = HashSet::new();
            dependent_flips_of(
                &Change {
                    old_row: Some(old),
                    new_row: Some(new),
                },
                &mut out,
            );
            let mut out: Vec<String> = out.into_iter().collect();
            out.sort();
            out
        };
        assert_eq!(flips(with(true), with(false)), ["B", "D"]);
        assert_eq!(flips(with(false), with(true)), ["B", "D"]);
        assert!(flips(with(true), with(true)).is_empty());
        assert!(flips(row(&[], ""), with(true)).is_empty());
    }

    #[test]
    fn changed_usings_seed_every_name_of_the_file() {
        let old = row(&[("Make", "ns::Make", "Item*")], "Directive  ns");
        let new = row(&[("Make", "ns::Make", "Item*")], "Directive  other");
        assert_eq!(seeds(Some(old), Some(new)), ["Make"]);
    }
}
