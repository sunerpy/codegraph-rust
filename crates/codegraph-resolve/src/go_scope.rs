//! The parameters and locals a Go function declares, read from its file
//! (upstream #2448's scope reader, W4-GO-03).
//!
//! A call through a parameter or local that takes an import's name — etcd's
//! `jwt, err := newTokenProviderJWT(…)` beside `import ".../jwt/v5"`, a
//! testify suite's `suite` receiver — is a call on that variable, not into the
//! package. Go gives an identifier the innermost block that declares it, from
//! the end of its declaration on: a header's names live in its statement's
//! blocks (`else` included), a `select` case's in its clause, a parameter in
//! its function's body. The file is read once, comments and the contents of
//! strings blanked; where each name is bound is worked out the first time it
//! is asked for.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use regex::Regex;

/// What declares a Go name (upstream `GoDecl['kind']`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeclKind {
    /// A statement's local: `x := …`, `var x T`.
    Local,
    /// An `if` / `for` / `switch` header's.
    Header,
    /// A `select` / `switch` case's.
    Case,
    /// A receiver, parameter or result of the function whose body opens at
    /// `body`.
    Param,
}

/// One declaration of a Go name (upstream `GoDecl`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GoDecl {
    /// Offset of the declared name in the blanked code.
    at: usize,
    kind: DeclKind,
    body: Option<usize>,
    /// The declared type as written, when the declaration writes one.
    pub(crate) declared_type: Option<String>,
    /// The package a `:=` takes its value from: `clocktesting` in `clock :=
    /// clocktesting.NewFakeClock(…)`.
    pub(crate) from: Option<String>,
    /// The function of the file's own package a `:=` takes its value from:
    /// `newStore` in `store := newStore(…)` (upstream #2489).
    pub(crate) callee: Option<String>,
    /// The function a `:=` or a `var` spec that writes no type calls for
    /// its value, of its own package or another, generic or not, and which
    /// of its results the name gets: `GetSlogger` through `global` and 0 for
    /// `log` in `log := global.GetSlogger()` or `var log =
    /// global.GetSlogger()`, `Open` and 1 for `err` in `log, err :=
    /// global.Open()`, `Get` for `log := global.Get[int]()`.
    pub(crate) source_call: Option<GoSourceCall>,
}

/// The function a Go declaration calls for its value (KEEP-RUST: upstream
/// reads none).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GoSourceCall {
    /// The package it is called through, `global` in `global.GetSlogger()`;
    /// `None` for a function of the file's own package.
    pub(crate) qualifier: Option<String>,
    pub(crate) function: String,
    /// Which of its results the name gets, counted from 0.
    pub(crate) result: usize,
}

type Scope = (usize, usize, GoDecl);

/// A Go file's blocks and the names its functions declare (upstream
/// `GoScopeIndex`).
#[derive(Debug)]
pub(crate) struct GoScopeIndex {
    /// The source with CRLF read as LF, comments and string contents blanked,
    /// offsets kept.
    code: String,
    line_starts: Vec<usize>,
    /// Offsets of every `{` and `}`, with the innermost block open after each.
    events: Vec<usize>,
    open: Vec<Option<usize>>,
    close: HashMap<usize, usize>,
    decls: HashMap<String, Vec<GoDecl>>,
    /// Where each declared name is bound, read on demand.
    scopes: Mutex<HashMap<String, Arc<Vec<Scope>>>>,
    /// The offsets of the `case` and `default:` clauses of each block, by
    /// the offset of its `{`, read once on demand.
    clauses: OnceLock<HashMap<usize, Vec<usize>>>,
    /// The type each declaration binds from a type assertion, by its
    /// offset, read on demand.
    asserted: Mutex<HashMap<usize, Option<String>>>,
}

/// Go's type keywords: `chan`, `func`, `interface`, `map`, `struct`.
fn is_type_keyword(word: &str) -> bool {
    matches!(word, "chan" | "func" | "interface" | "map" | "struct")
}

/// What a `:=` can call that is no function of the file's package: a type
/// keyword, a builtin, a conversion to a predeclared type (upstream
/// `GO_PREDECLARED_CALLS`).
fn is_go_predeclared_call(name: &str) -> bool {
    is_type_keyword(name)
        || matches!(
            name,
            "append"
                | "cap"
                | "clear"
                | "close"
                | "complex"
                | "copy"
                | "delete"
                | "imag"
                | "len"
                | "make"
                | "max"
                | "min"
                | "new"
                | "panic"
                | "print"
                | "println"
                | "real"
                | "recover"
                | "any"
                | "bool"
                | "byte"
                | "complex64"
                | "complex128"
                | "error"
                | "float32"
                | "float64"
                | "int"
                | "int8"
                | "int16"
                | "int32"
                | "int64"
                | "rune"
                | "string"
                | "uint"
                | "uint8"
                | "uint16"
                | "uint32"
                | "uint64"
                | "uintptr"
        )
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// `source` as the scope reader reads it: its lines joined with `\n` and
/// blanked by [`blank_go_code`].
pub(crate) fn go_scope_code(source: &str) -> String {
    let joined = source.lines().collect::<Vec<_>>().join("\n");
    blank_go_code(&joined)
}

impl GoScopeIndex {
    /// Read `source` (upstream `readGoScopes(blankGoCode(…))`).
    pub(crate) fn read(source: &str) -> Self {
        Self::from_blanked(go_scope_code(source))
    }

    /// Read `code`, the source's lines joined with `\n` and blanked by
    /// [`blank_go_code`], as [`Self::read`] makes it.
    pub(crate) fn from_blanked(code: String) -> Self {
        read_go_scopes(code)
    }

    /// Whether `self` and `other` read the same code into the same blocks
    /// and declarations; the scopes are worked out from those on demand.
    #[cfg(test)]
    pub(crate) fn same_as(&self, other: &Self) -> bool {
        self.code == other.code
            && self.line_starts == other.line_starts
            && self.events == other.events
            && self.open == other.open
            && self.close == other.close
            && self.decls == other.decls
    }

    /// The parameter or local `name` is at line `line` (1-based), column
    /// `column`, if one is: the innermost scope holding the position
    /// (upstream `goLocalDecl`).
    pub(crate) fn local_decl(&self, name: &str, line: i64, column: i64) -> Option<GoDecl> {
        if !self.decls.contains_key(name) {
            return None;
        }
        let start = usize::try_from(line.checked_sub(1)?)
            .ok()
            .and_then(|index| self.line_starts.get(index).copied())
            .unwrap_or(self.code.len());
        let at = start + usize::try_from(column.max(0)).unwrap_or(0);
        self.scopes_of(name)
            .iter()
            .filter(|(from, to, _)| at > *from && at < *to)
            .max_by_key(|(from, _, _)| *from)
            .map(|(_, _, decl)| decl.clone())
    }

    /// The code the index read ([`go_scope_code`]).
    pub(crate) fn code(&self) -> &str {
        &self.code
    }

    /// Each declared name with its declarations, in no order.
    pub(crate) fn declarations(&self) -> impl Iterator<Item = (&str, &[GoDecl])> {
        self.decls
            .iter()
            .map(|(name, decls)| (name.as_str(), decls.as_slice()))
    }

    /// Where `decl` declares its name: the 1-based line and the column in
    /// that line (upstream `goLocalDeclarationAt`'s `line` and `column`).
    pub(crate) fn position(&self, decl: &GoDecl) -> (i64, i64) {
        // The first line starts at 0, so every offset has a line.
        let line = self.line_starts.partition_point(|&start| start <= decl.at);
        (line as i64, (decl.at - self.line_starts[line - 1]) as i64)
    }

    fn scopes_of(&self, name: &str) -> Arc<Vec<Scope>> {
        if let Some(hit) = self
            .scopes
            .lock()
            .expect("go scopes lock")
            .get(name)
            .cloned()
        {
            return hit;
        }
        let mut scopes: Vec<Scope> = Vec::new();
        for decl in self.decls.get(name).into_iter().flatten() {
            if decl.kind == DeclKind::Param {
                let body = decl.body.unwrap_or(0);
                let end = self.close.get(&body).copied().unwrap_or(self.code.len());
                scopes.push((body, end, decl.clone()));
                continue;
            }
            // Outside every block it is a package-level name, which no import
            // shares.
            let Some(block) = self.block_at(decl.at) else {
                continue;
            };
            if decl.kind == DeclKind::Header {
                for (start, end) in self.header_blocks(decl.at) {
                    scopes.push((start, end, decl.clone()));
                }
                continue;
            }
            let from = statement_end(&self.code, decl.at);
            let mut to = block.1;
            // A `case` clause's names, header or body, end at the next clause
            // of its block (upstream #2597).
            if let Some(next) = self
                .clauses_of(block.0)
                .iter()
                .find(|&&at| at >= from)
                .filter(|&&at| at < to)
            {
                to = *next;
            }
            if from < to {
                scopes.push((from, to, decl.clone()));
            }
        }
        let scopes = Arc::new(scopes);
        self.scopes
            .lock()
            .expect("go scopes lock")
            .insert(name.to_string(), Arc::clone(&scopes));
        scopes
    }

    /// The offsets of the `\n` before each `case` or `default:` clause whose
    /// innermost block opens at `open`, sorted: one pass over the code, the
    /// first time any block is asked for.
    fn clauses_of(&self, open: usize) -> &[usize] {
        let clauses = self.clauses.get_or_init(|| {
            static CLAUSE: OnceLock<Regex> = OnceLock::new();
            let clause = CLAUSE.get_or_init(|| {
                Regex::new(r"\n[ \t]*(?:case\b|default[ \t]*:)").expect("go case clause")
            });
            let mut by_block: HashMap<usize, Vec<usize>> = HashMap::new();
            for found in clause.find_iter(&self.code) {
                if let Some((block, _)) = self.block_at(found.start() + 1) {
                    by_block.entry(block).or_default().push(found.start());
                }
            }
            by_block
        });
        clauses.get(&open).map_or(&[], Vec::as_slice)
    }

    /// The type a declaration binds from a type assertion, as written
    /// (`http.Flusher`, `*Wrapper`, `storage.Store`; upstream
    /// `goAssertedLocalType`, #2478): `f, ok := w.(http.Flusher)`, `wr :=
    /// v.(*Wrapper)`, `var st, _ = v.(storage.Store)`. The asserted value goes
    /// to the first name, and the assertion must be the whole value: not
    /// `x.(T).field`, nor `a, b := x.(T), y`. `None` for a parameter, a type
    /// switch's variable, or a declaration on a line that asserts nothing.
    /// Read once per declaration, along its value's chain.
    pub(crate) fn asserted_type(&self, decl: &GoDecl) -> Option<String> {
        if decl.kind == DeclKind::Param {
            return None;
        }
        if let Some(hit) = self
            .asserted
            .lock()
            .expect("go asserted lock")
            .get(&decl.at)
        {
            return hit.clone();
        }
        let found = self.read_asserted_type(decl.at);
        self.asserted
            .lock()
            .expect("go asserted lock")
            .insert(decl.at, found.clone());
        found
    }

    fn read_asserted_type(&self, at: usize) -> Option<String> {
        let code = &self.code;
        let bytes = code.as_bytes();
        let line_start = code[..at].rfind('\n').map_or(0, |i| i + 1);
        let line_end = code[at..].find('\n').map_or(code.len(), |i| at + i);
        // Most declarations assert nothing; a generated line is no
        // declaration of a human's (upstream reads lines up to 10,000).
        if line_end - line_start > 10_000 || !code[line_start..line_end].contains(".(") {
            return None;
        }
        if code[line_start..at]
            .trim_end_matches([' ', '\t'])
            .ends_with(',')
        {
            return None;
        }
        // `name[ \t]*(?:,[ \t]*name[ \t]*)?:?=(?!=)[ \t]*`
        let ident = |mut i: usize| -> Option<usize> {
            if !bytes
                .get(i)
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
            {
                return None;
            }
            while i < bytes.len() && is_ident_byte(bytes[i]) {
                i += 1;
            }
            Some(i)
        };
        let spaces = |mut i: usize| {
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                i += 1;
            }
            i
        };
        let mut i = spaces(ident(at)?);
        if bytes.get(i) == Some(&b',') {
            i = spaces(ident(spaces(i + 1))?);
        }
        if bytes.get(i) == Some(&b':') {
            i += 1;
        }
        if bytes.get(i) != Some(&b'=') || bytes.get(i + 1) == Some(&b'=') {
            return None;
        }
        let (links, end) = crate::go_calls::go_chain_links_to(code, spaces(i + 1));
        let ends = bytes
            .get(end)
            .is_none_or(|b| matches!(b, b';' | b'\r' | b'\n'));
        match links.last() {
            Some(crate::go_calls::ChainLink::Assert(asserted))
                if links.len() >= 2 && asserted != "type" && ends =>
            {
                Some(asserted.clone())
            }
            _ => None,
        }
    }

    /// The innermost `{…}` holding an offset, as `(open, close)` — `None`
    /// outside every block (upstream `goBlockAt`).
    fn block_at(&self, offset: usize) -> Option<(usize, usize)> {
        let at = self.events.partition_point(|&event| event < offset);
        let open = at.checked_sub(1).and_then(|at| self.open[at])?;
        Some((
            open,
            self.close.get(&open).copied().unwrap_or(self.code.len()),
        ))
    }

    /// The blocks of the `if` / `for` / `switch` statement whose header
    /// declares at `at`: gofmt ends a header's line with its block's `{` (a
    /// composite literal's in the header has more on its line), and an `else`
    /// chain keeps the header's names (upstream `goHeaderBlocks`).
    fn header_blocks(&self, at: usize) -> Vec<(usize, usize)> {
        static ELSE: OnceLock<Regex> = OnceLock::new();
        let else_re = ELSE.get_or_init(|| Regex::new(r"^[ \t]*else\b[ \t]*").expect("go else"));
        let code = self.code.as_bytes();
        let mut blocks = Vec::new();
        let mut depth = 0i64;
        let mut i = at;
        while i < code.len() {
            match code[i] {
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth -= 1,
                b'}' => break,
                b'{' => {
                    let end = self.close.get(&i).copied().unwrap_or(code.len());
                    let rest = slice_at(&self.code, i + 1, 80);
                    let line_end = rest
                        .trim_start_matches([' ', '\t'])
                        .chars()
                        .next()
                        .is_none_or(|c| c == '\n');
                    if depth != 0 || !line_end {
                        i = end + 1;
                        continue;
                    }
                    blocks.push((i, end));
                    let Some(chained) = else_re.find(slice_at(&self.code, end + 1, 40)) else {
                        break;
                    };
                    i = end + chained.end() + 1;
                    depth = 0;
                    continue;
                }
                _ => {}
            }
            i += 1;
        }
        blocks
    }
}

/// At most `len` bytes of `code` from `start`, cut back to a char boundary.
fn slice_at(code: &str, start: usize, len: usize) -> &str {
    if start >= code.len() {
        return "";
    }
    let mut end = (start + len).min(code.len());
    while !code.is_char_boundary(end) {
        end -= 1;
    }
    &code[start..end]
}

/// The offset of the bracket closing the one at `at`, or the end of `code`
/// (upstream `goClosing`).
fn closing(code: &str, at: usize) -> usize {
    let mut depth = 0i64;
    for (i, &byte) in code.as_bytes().iter().enumerate().skip(at) {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
    }
    code.len()
}

/// Where the statement declaring at `at` ends: its line's end, or a `;`,
/// outside brackets (upstream `goStatementEnd`).
fn statement_end(code: &str, at: usize) -> usize {
    let mut depth = 0i64;
    for (i, &byte) in code.as_bytes().iter().enumerate().skip(at) {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth -= 1;
                if depth < 0 {
                    return i;
                }
            }
            b'\n' | b';' if depth == 0 => return i,
            _ => {}
        }
    }
    code.len()
}

fn read_go_scopes(code: String) -> GoScopeIndex {
    let bytes = code.as_bytes();
    let mut line_starts = vec![0];
    line_starts.extend(
        bytes
            .iter()
            .enumerate()
            .filter(|(_, b)| **b == b'\n')
            .map(|(i, _)| i + 1),
    );
    let mut events = Vec::new();
    let mut open = Vec::new();
    let mut close = HashMap::new();
    let mut stack: Vec<usize> = Vec::new();
    for (i, &byte) in bytes.iter().enumerate() {
        match byte {
            b'{' => stack.push(i),
            b'}' => {
                if let Some(at) = stack.pop() {
                    close.insert(at, i);
                }
            }
            _ => continue,
        }
        events.push(i);
        open.push(stack.last().copied());
    }
    let mut decls: HashMap<String, Vec<GoDecl>> = HashMap::new();
    let mut add = |name: &str, decl: GoDecl| {
        if name != "_" {
            decls.entry(name.to_string()).or_default().push(decl);
        }
    };
    short_variable_declarations(&code, &mut add);
    var_and_const_specs(&code, &mut add);
    function_parameters(&code, &mut add);
    GoScopeIndex {
        code,
        line_starts,
        events,
        open,
        close,
        decls,
        scopes: Mutex::new(HashMap::new()),
        clauses: OnceLock::new(),
        asserted: Mutex::new(HashMap::new()),
    }
}

/// `a, b := …`: the identifiers before each `:=`.
fn short_variable_declarations(code: &str, add: &mut impl FnMut(&str, GoDecl)) {
    static HEADER: OnceLock<Regex> = OnceLock::new();
    static CASE: OnceLock<Regex> = OnceLock::new();
    static TYPE: OnceLock<Regex> = OnceLock::new();
    static FROM: OnceLock<Regex> = OnceLock::new();
    let header = HEADER.get_or_init(|| {
        Regex::new(r"^\s*(?:\}\s*else\s+)?(?:if|for|switch)\b").expect("go header")
    });
    let case = CASE.get_or_init(|| Regex::new(r"^\s*case\b").expect("go case"));
    static NEW: OnceLock<Regex> = OnceLock::new();
    static CALL: OnceLock<Regex> = OnceLock::new();
    let type_re = TYPE.get_or_init(|| {
        Regex::new(r"^[ \t]*&?[ \t]*((?:[A-Za-z_]\w*\.)?[A-Za-z_]\w*)[ \t]*\{")
            .expect("go literal type")
    });
    let new_re = NEW.get_or_init(|| {
        Regex::new(r"^[ \t]*new\([ \t]*((?:[A-Za-z_]\w*\.)?[A-Za-z_]\w*)[ \t]*\)")
            .expect("go new type")
    });
    let call_re = CALL.get_or_init(|| {
        Regex::new(r"^[ \t]*([A-Za-z_]\w*)[ \t]*(?:\[(?:[^\[\]\n]|\[[^\[\]\n]*\])*\][ \t]*)?\(")
            .expect("go own call")
    });
    let from_re = FROM.get_or_init(|| {
        Regex::new(r"^[ \t]*&?[ \t]*([A-Za-z_]\w*)\.([A-Za-z_]\w*)[ \t]*([({])")
            .expect("go value from")
    });
    let bytes = code.as_bytes();
    for (i, _) in code.match_indices(":=") {
        let mut names: Vec<(&str, usize)> = Vec::new();
        let mut p = i;
        loop {
            while p > 0 && matches!(bytes[p - 1], b' ' | b'\t') {
                p -= 1;
            }
            let mut s = p;
            while s > 0 && is_ident_byte(bytes[s - 1]) {
                s -= 1;
            }
            if s == p || bytes[s].is_ascii_digit() || (s > 0 && bytes[s - 1] == b'.') {
                break;
            }
            names.push((&code[s..p], s));
            p = s;
            while p > 0 && matches!(bytes[p - 1], b' ' | b'\t') {
                p -= 1;
            }
            if p == 0 || bytes[p - 1] != b',' {
                break;
            }
            p -= 1;
        }
        let Some(&(_, first)) = names.last() else {
            continue;
        };
        let line_start = code[..first].rfind('\n').map_or(0, |at| at + 1);
        let lead = &code[line_start..first];
        let kind = if header.is_match(lead) {
            DeclKind::Header
        } else if case.is_match(lead) {
            DeclKind::Case
        } else {
            DeclKind::Local
        };
        // `x := &pkg.T{…}`, `x := T{…}` and `x := new(T)` write the type
        // they declare; `x := pkg.New(…)` the package its value comes from,
        // `x := newStore(…)` the function of its own package (upstream
        // #2489).
        let rhs = slice_at(code, i + 2, 160);
        let literal = type_re
            .captures(rhs)
            .or_else(|| new_re.captures(rhs))
            .map(|caps| caps[1].to_string());
        let declared_type = literal.filter(|literal| names.len() == 1 && !is_type_keyword(literal));
        let from_caps = from_re.captures(rhs);
        let from = from_caps.as_ref().map(|caps| caps[1].to_string());
        let callee = from
            .is_none()
            .then(|| call_re.captures(rhs).map(|caps| caps[1].to_string()))
            .flatten()
            .filter(|call| !is_go_predeclared_call(call));
        // `pkg.F(` and `pkg.F[T](` call a function of another package,
        // `F(` one of its own; `pkg.T{` is a composite literal.
        let called = source_call_in(rhs);
        // The names were read right to left.
        let count = names.len();
        for (index, (name, at)) in names.into_iter().enumerate() {
            add(
                name,
                GoDecl {
                    at,
                    kind,
                    body: None,
                    declared_type: declared_type.clone(),
                    from: from.clone(),
                    callee: callee.clone(),
                    source_call: called.clone().map(|(qualifier, function)| GoSourceCall {
                        qualifier,
                        function,
                        result: count - 1 - index,
                    }),
                },
            );
        }
    }
}

/// Whether `code`, a Go source as [`GoScopeIndex::read`] reads it (its
/// lines joined and blanked: [`go_scope_code`]), may declare a parameter or
/// local `name` the reader records, read without its scopes: true for every
/// name the reader records, so a `false` says no declaration of the name is
/// in scope anywhere. Each of the reader's declarations writes the name as
/// an identifier, no identifier byte right before or after it, and what
/// follows it, spaces and tabs aside, is no `.` but a variadic `...`: `:=`,
/// `,`, `=`, a type, `)`, a line's end (a name before a `.` is a package or
/// a value used, `bytes.Equal`, and a parameter list's `pkg.T` is a type).
/// An import's path, a comment and a string are blank in `code`.
pub(crate) fn go_text_may_declare(code: &str, name: &str) -> bool {
    let text = code;
    if name.is_empty() || !name.bytes().all(is_ident_byte) {
        return true;
    }
    let bytes = text.as_bytes();
    text.match_indices(name).any(|(at, _)| {
        let end = at + name.len();
        if (at > 0 && is_ident_byte(bytes[at - 1]))
            || bytes.get(end).is_some_and(|b| is_ident_byte(*b))
        {
            return false;
        }
        let after = text[end..].trim_start_matches([' ', '\t']);
        !after.starts_with('.') || after.starts_with("...")
    })
}

/// The words the scope reader's patterns read a name as: each run of
/// `\w`, the class the `[A-Za-z_]\w*` of `source_call_in` continues a
/// name with, of the same regex engine (a letter, a mark, a decimal digit
/// or a connector of any script). A name such a pattern captures, which
/// nothing of that class is written right before or after, is one of them.
pub(crate) fn go_words(text: &str) -> impl Iterator<Item = &str> {
    static WORD: OnceLock<Regex> = OnceLock::new();
    WORD.get_or_init(|| Regex::new(r"\w+").expect("go word"))
        .find_iter(text)
        .map(|found| found.as_str())
}

/// The function a declaration's value `rhs` (what follows its `:=` or `=`)
/// calls, with the package it is called through: `(Some("global"),
/// "GetSlogger")` for `global.GetSlogger()`, `(Some("global"), "Get")` for
/// `global.Get[int]()`, `(None, "newStore")` for `newStore()`. `None` for a
/// composite literal, a builtin or a conversion to a predeclared type, and
/// for anything else.
fn source_call_in(rhs: &str) -> Option<(Option<String>, String)> {
    static QUALIFIED: OnceLock<Regex> = OnceLock::new();
    static OWN: OnceLock<Regex> = OnceLock::new();
    let qualified = QUALIFIED.get_or_init(|| {
        Regex::new(
            r"^[ \t]*&?[ \t]*([A-Za-z_]\w*)\.([A-Za-z_]\w*)[ \t]*(?:\[(?:[^\[\]\n]|\[[^\[\]\n]*\])*\][ \t]*)?\(",
        )
        .expect("go qualified source call")
    });
    let own = OWN.get_or_init(|| {
        Regex::new(r"^[ \t]*([A-Za-z_]\w*)[ \t]*(?:\[(?:[^\[\]\n]|\[[^\[\]\n]*\])*\][ \t]*)?\(")
            .expect("go own source call")
    });
    if let Some(caps) = qualified.captures(rhs) {
        return Some((Some(caps[1].to_string()), caps[2].to_string()));
    }
    own.captures(rhs)
        .map(|caps| caps[1].to_string())
        .filter(|call| !is_go_predeclared_call(call))
        .map(|call| (None, call))
}

/// `var x T`, `var a, b = …`, `const (…)`: names before a type, an `=` or the
/// line's end — in a group, on lines outside the brackets of a value spanning
/// several (`http.MethodHead,` in a `[]string{…}` is no name).
fn var_and_const_specs(code: &str, add: &mut impl FnMut(&str, GoDecl)) {
    static KEYWORD: OnceLock<Regex> = OnceLock::new();
    let keyword = KEYWORD.get_or_init(|| Regex::new(r"\b(?:var|const)\b[ \t]*").expect("go var"));
    let bytes = code.as_bytes();
    for found in keyword.find_iter(code) {
        // `(?<![\w.])`: not a field or a longer word.
        if found.start() > 0
            && (is_ident_byte(bytes[found.start() - 1]) || bytes[found.start() - 1] == b'.')
        {
            continue;
        }
        let start = found.end();
        if bytes.get(start) != Some(&b'(') {
            add_spec(code, start, add);
            continue;
        }
        let end = closing(code, start);
        add_spec(code, start + 1, add);
        let mut depth = 0i64;
        for (i, &byte) in bytes.iter().enumerate().take(end).skip(start + 1) {
            match byte {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth -= 1,
                b'\n' if depth == 0 => add_spec(code, i + 1, add),
                _ => {}
            }
        }
    }
}

/// One spec's names at `at` (upstream `addSpec`): `[ \t]*name(, name)*`
/// followed by a line's end, `=` (not `==`), or a type.
fn add_spec(code: &str, at: usize, add: &mut impl FnMut(&str, GoDecl)) {
    static TYPE: OnceLock<Regex> = OnceLock::new();
    let type_re = TYPE.get_or_init(|| {
        Regex::new(r"^[ \t]+([^\s=;][^=;\n]*?)[ \t]*(?:[=;\n]|$)").expect("go spec type")
    });
    let bytes = code.as_bytes();
    let mut p = at;
    while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    let names_start = p;
    // `name(?:[ \t]*,[ \t]*name)*`
    let mut names: Vec<(&str, usize)> = Vec::new();
    loop {
        let name_start = p;
        if !bytes
            .get(p)
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        {
            break;
        }
        while p < bytes.len() && is_ident_byte(bytes[p]) {
            p += 1;
        }
        names.push((&code[name_start..p], name_start));
        let mut q = p;
        while q < bytes.len() && matches!(bytes[q], b' ' | b'\t') {
            q += 1;
        }
        if bytes.get(q) != Some(&b',') {
            break;
        }
        q += 1;
        while q < bytes.len() && matches!(bytes[q], b' ' | b'\t') {
            q += 1;
        }
        if !bytes
            .get(q)
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        {
            break;
        }
        p = q;
    }
    if names.is_empty() || names_start == p {
        return;
    }
    let end = p;
    // `(?=[ \t]*(?:\n|$|=(?!=))|[ \t]+(?:[*[A-Za-z_(]|<-))`
    let after = &code[end..];
    let spaced = after.trim_start_matches([' ', '\t']);
    let ends = spaced.is_empty()
        || spaced.starts_with('\n')
        || (spaced.starts_with('=') && !spaced.starts_with("=="));
    let typed = after.len() > spaced.len()
        && (spaced.starts_with(['*', '[', '('])
            || spaced.starts_with("<-")
            || spaced
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_'));
    if !(ends || typed) {
        return;
    }
    let declared_type = type_re
        .captures(slice_at(code, end, 160))
        .map(|caps| caps[1].to_string());
    // A spec that writes no type takes it from its value: `var log =
    // global.GetSlogger()` calls the function `:=` would.
    let called = declared_type
        .is_none()
        .then(|| spaced.strip_prefix('='))
        .flatten()
        .filter(|value| !value.starts_with('='))
        .and_then(|value| source_call_in(slice_at(value, 0, 160)));
    for (index, (name, name_at)) in names.into_iter().enumerate() {
        add(
            name,
            GoDecl {
                at: name_at,
                kind: DeclKind::Local,
                body: None,
                declared_type: declared_type.clone(),
                from: None,
                callee: None,
                source_call: called.clone().map(|(qualifier, function)| GoSourceCall {
                    qualifier,
                    function,
                    result: index,
                }),
            },
        );
    }
}

/// Each `func`'s receiver, parameters and results, bound in its body. A
/// `[]func(…)` or `chan func(…)` is a type, whatever brace follows it, and
/// so is a `func(…)` result type after a signature's `)`, a `*` or a
/// `chan<-` (upstream #2597).
fn function_parameters(code: &str, add: &mut impl FnMut(&str, GoDecl)) {
    static FUNC: OnceLock<Regex> = OnceLock::new();
    static FUNC_TYPE: OnceLock<Regex> = OnceLock::new();
    let func = FUNC.get_or_init(|| Regex::new(r"\bfunc\b").expect("go func"));
    let func_type = FUNC_TYPE.get_or_init(|| {
        Regex::new(r"(?:[\]*)]|\bchan(?:[ \t]*<-)?)[ \t]*$").expect("go func type")
    });
    let bytes = code.as_bytes();
    for found in func.find_iter(code) {
        let at = found.start();
        if at > 0 && (is_ident_byte(bytes[at - 1]) || bytes[at - 1] == b'.') {
            continue;
        }
        let mut lead_start = at.saturating_sub(8);
        while !code.is_char_boundary(lead_start) {
            lead_start -= 1;
        }
        if func_type.is_match(&code[lead_start..at]) {
            continue;
        }
        let Some((groups, body)) = signature(code, at + 4) else {
            continue;
        };
        for (from, to) in groups {
            for (name, name_at, declared_type) in param_names(code, from, to) {
                add(
                    name,
                    GoDecl {
                        at: name_at,
                        kind: DeclKind::Param,
                        body: Some(body),
                        declared_type: Some(declared_type),
                        from: None,
                        callee: None,
                        source_call: None,
                    },
                );
            }
        }
    }
}

/// The parameter lists of the `func` whose keyword ends at `at` — receiver,
/// parameters, results — as the offsets inside their parentheses, and the
/// offset of its body's `{`; `None` for a function type, which has no body
/// (upstream `goSignature`).
fn signature(code: &str, at: usize) -> Option<(Vec<(usize, usize)>, usize)> {
    let bytes = code.as_bytes();
    let mut groups: Vec<(usize, usize)> = Vec::new();
    let mut p = at;
    let skip = |p: &mut usize| {
        while *p < bytes.len() && matches!(bytes[*p], b' ' | b'\t') {
            *p += 1;
        }
    };
    let group = |p: &mut usize, groups: &mut Vec<(usize, usize)>| -> bool {
        if bytes.get(*p) != Some(&b'(') {
            return false;
        }
        let end = closing(code, *p);
        groups.push((*p + 1, end));
        *p = end + 1;
        skip(p);
        true
    };
    // `func Name[T any](…)`, `func (r T) Name(…)`, or a literal / type
    // `func(…)`.
    let name = |p: &mut usize| -> bool {
        let start = *p;
        if !bytes
            .get(start)
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        {
            return false;
        }
        let mut q = start;
        while q < bytes.len() && is_ident_byte(bytes[q]) {
            q += 1;
        }
        if is_type_keyword(&code[start..q]) {
            return false;
        }
        while q < bytes.len() && matches!(bytes[q], b' ' | b'\t') {
            q += 1;
        }
        if bytes.get(q) == Some(&b'[') {
            q = closing(code, q) + 1;
        }
        while q < bytes.len() && matches!(bytes[q], b' ' | b'\t') {
            q += 1;
        }
        if bytes.get(q) != Some(&b'(') {
            return false;
        }
        *p = q;
        true
    };
    skip(&mut p);
    if bytes.get(p) != Some(&b'(') {
        if !name(&mut p) || !group(&mut p, &mut groups) {
            return None;
        }
    } else {
        group(&mut p, &mut groups);
        if name(&mut p) && !group(&mut p, &mut groups) {
            return None;
        }
    }
    if bytes.get(p) == Some(&b'(') {
        group(&mut p, &mut groups);
    }
    // A result type up to the body; a function type ends at a `,`, `)`, `}`,
    // `=`, `;` or the line's end instead.
    let mut depth = 0i64;
    while p < bytes.len() {
        match bytes[p] {
            b'(' | b'[' => depth += 1,
            b')' | b']' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
            }
            b'{' => {
                if depth == 0 {
                    // `struct{…}` / `interface{…}` is the result type's own
                    // brace.
                    let mut lead_start = p.saturating_sub(12);
                    while !code.is_char_boundary(lead_start) {
                        lead_start -= 1;
                    }
                    let lead = code[lead_start..p].trim_end();
                    if lead.ends_with("struct") || lead.ends_with("interface") {
                        p = closing(code, p);
                    } else {
                        return Some((groups, p));
                    }
                }
            }
            b'\n' | b',' | b';' | b'=' | b'}' if depth == 0 => return None,
            _ => {}
        }
        p += 1;
    }
    None
}

/// The names a Go parameter list between `from` and `to` declares, with the
/// type each is declared as: `(a, b int, c string)` declares a and b as `int`
/// and c as `string`; `(int, pkg.T)` and `(*T, ...U)` declare none (upstream
/// `goParamNames`).
fn param_names(code: &str, from: usize, to: usize) -> Vec<(&str, usize, String)> {
    let bytes = code.as_bytes();
    let to = to.min(bytes.len());
    let mut parts: Vec<(usize, usize)> = Vec::new();
    let mut depth = 0i64;
    let mut start = from;
    for (i, &byte) in bytes.iter().enumerate().take(to).skip(from) {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => {
                parts.push((start, i));
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push((start, to));
    let mut names: Vec<(&str, usize, String)> = Vec::new();
    let mut grouped: Vec<(&str, usize)> = Vec::new();
    for (s, e) in parts {
        if s > e {
            continue;
        }
        let text = &code[s..e];
        let lead = text.len() - text.trim_start().len();
        let rest = &text[lead..];
        let name_len = rest
            .bytes()
            .position(|b| !is_ident_byte(b))
            .unwrap_or(rest.len());
        if name_len == 0
            || !rest
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        {
            continue;
        }
        let name = &rest[..name_len];
        if is_type_keyword(name) {
            continue;
        }
        let after = &rest[name_len..];
        // `pkg.T` is a type; a variadic `args ...T` is a name.
        let after_trimmed = after.trim_start();
        if after_trimmed.starts_with('.') && !after_trimmed.starts_with("...") {
            continue;
        }
        let at = s + lead;
        if after.trim().is_empty() {
            grouped.push((name, at));
            continue;
        }
        // `a, b int`: the names before a typed one share its type.
        let declared_type = after.trim().to_string();
        for (grouped_name, grouped_at) in grouped.drain(..) {
            names.push((grouped_name, grouped_at, declared_type.clone()));
        }
        names.push((name, at, declared_type));
    }
    // A list with no typed name names no parameters: its lone identifiers
    // are types.
    names
}

/// Go source with its comments and the contents of its strings and runes
/// blanked: offsets and newlines stay, so a match still maps to its line and
/// column (upstream `blankGoCode`).
pub(crate) fn blank_go_code(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = bytes.to_vec();
    let blank = |out: &mut Vec<u8>, from: usize, to: usize| {
        for byte in &mut out[from..to] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    };
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                let end = src[i..].find('\n').map_or(src.len(), |at| i + at);
                blank(&mut out, i, end);
                i = end;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let end = src[i + 2..]
                    .find("*/")
                    .map_or(src.len(), |at| i + 2 + at + 2);
                blank(&mut out, i, end);
                i = end;
            }
            b'`' => {
                let end = src[i + 1..].find('`').map_or(src.len(), |at| i + 1 + at);
                blank(&mut out, i + 1, end);
                i = end + 1;
            }
            quote @ (b'"' | b'\'') => {
                let mut j = i + 1;
                while j < bytes.len() {
                    if bytes[j] == b'\\' {
                        j += 2;
                        continue;
                    }
                    if bytes[j] == quote || bytes[j] == b'\n' {
                        break;
                    }
                    j += 1;
                }
                let j = j.min(bytes.len());
                blank(&mut out, i + 1, j);
                i = j + 1;
            }
            _ => i += 1,
        }
    }
    String::from_utf8(out).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(index: &GoScopeIndex, needle: &str) -> (i64, i64) {
        let offset = index.code.find(needle).expect("needle");
        let line = index.line_starts.partition_point(|&start| start <= offset);
        let column = offset - index.line_starts[line - 1];
        (line as i64, column as i64)
    }

    /// The text test misses no declaration the scope reader records: for
    /// every name it records in these texts, the text may declare it; and
    /// a name written only before a `.` is declared nowhere.
    #[test]
    fn the_text_test_misses_no_declaration_the_scope_reader_records() {
        let texts = [
            "package a\n\nfunc (s *Store) Get(ctx context.Context, keys ...string) (out []byte, err error) {\n\tjwt, err := newJWT(\"k\")\n\tlog /* the logger */, err := global.Open()\n\ta, b := 1, 2; c := a + b; _ = c\n\treturn nil, nil\n}\n",
            "package a\n\nfunc f(bytes...int, x, y int, cb func(n int) error, ch chan<- int) {\n\tfor i, bytes := range x {\n\t\t_ = i\n\t}\n\tswitch v := x.(type) {\n\tcase int:\n\t\t_ = v\n\t}\n\tif err := run(); err != nil {\n\t}\n\tselect {\n\tcase msg := <-ch:\n\t\t_ = msg\n\t}\n}\n",
            "package a\n\nvar (\n\tlog, errs = global.Pair()\n\tpath string\n\tclient  *http.Client\n)\n\nvar context = global.Ctx()\n\nconst limit, size = 3, 4\n\nfunc G[T any, U comparable](x T, u U) T {\n\tvar url *neturl.URL\n\tvar sort, strings = 1, 2\n\tcleanup := func(time int) { bytes := 3; _ = bytes }\n\t_, _, _ = url, sort, strings\n\treturn x\n}\n",
            "package a\n\nfunc h(\n\tctx context.Context,\n\topts ...Option,\n) (n int) {\n\tfmt := newPrinter()\n\tfmt.Print(\"x\")\n\tgo func(errors int) { _ = errors }(1)\n\treturn\n}\n",
        ];
        let mut records = 0;
        for text in texts {
            let index = GoScopeIndex::read(text);
            let code = go_scope_code(text);
            for (name, decls) in index.declarations() {
                records += decls.len();
                assert!(go_text_may_declare(&code, name), "{name} in\n{text}");
            }
        }
        assert!(records >= 40, "{records} records");
        for (text, name) in [
            ("\tif bytes.Equal(a, b) {\n", "bytes"),
            ("\tx := bytes.NewReader(b)\n", "bytes"),
            ("func f(bytes.Buffer, io .Reader) {}\n", "bytes"),
            ("func f(bytes.Buffer, io .Reader) {}\n", "io"),
            ("\tmybytes := 1; bytesx := 2\n", "bytes"),
            // An import's path, a comment and a string declare nothing.
            (
                "import (\n\t\"bytes\"\n)\n\n// bytes is\nvar s = \"bytes\"\n",
                "bytes",
            ),
        ] {
            assert!(
                !go_text_may_declare(&go_scope_code(text), name),
                "{name} in {text}"
            );
            let index = GoScopeIndex::read(text);
            assert!(
                index.declarations().all(|(declared, _)| declared != name),
                "{name} in {text}"
            );
        }
    }

    #[test]
    fn a_name_is_the_local_or_parameter_whose_scope_holds_it() {
        let source = "package auth\n\nimport \"github.com/golang-jwt/jwt/v5\"\n\nfunc TestJWTInfo(t *testing.T) {\n\tjwt, err := newTokenProviderJWT(\"key\")\n\t_ = err\n\tjwt.assign(\"abc\")\n}\n\nfunc TestJWTParse() {\n\tjwt.Parse(\"x\")\n}\n\nfunc (cache *store) Refresh() {\n\tcache.load()\n}\n\nfunc logError(logger logger.Interface, err error) {\n\tlogger.Error(err) // logger.Error here\n}\n";
        let index = GoScopeIndex::read(source);
        let (line, column) = at(&index, "jwt.assign");
        assert!(index.local_decl("jwt", line, column).is_some());
        let (line, column) = at(&index, "jwt.Parse");
        assert!(index.local_decl("jwt", line, column).is_none());
        let (line, column) = at(&index, "cache.load");
        assert!(index.local_decl("cache", line, column).is_some());
        let (line, column) = at(&index, "logger.Error(err)");
        let decl = index.local_decl("logger", line, column).expect("parameter");
        assert_eq!(decl.declared_type.as_deref(), Some("logger.Interface"));
    }

    #[test]
    fn a_header_name_lives_in_its_blocks_and_a_case_name_in_its_clause() {
        let source = "package p\n\nfunc f(ch chan int) {\n\tif cmp := pick(); cmp != nil {\n\t\tcmp.Compare(1, 2)\n\t} else {\n\t\tcmp.Compare(3, 4)\n\t}\n\tcmp.Diff(\"a\", \"b\")\n\tfor _, item := range items() {\n\t\titem.Close()\n\t}\n\titem.Open()\n\tselect {\n\tcase clock := <-ch:\n\t\tclock.Now()\n\tdefault:\n\t\tclock.Later()\n\t}\n\tlocal := clocktesting.NewFakeClock(0)\n\tlocal.Now()\n}\n";
        let index = GoScopeIndex::read(source);
        let (line, column) = at(&index, "cmp.Compare(1, 2)");
        assert!(index.local_decl("cmp", line, column).is_some());
        let (line, column) = at(&index, "cmp.Compare(3, 4)");
        assert!(index.local_decl("cmp", line, column).is_some());
        let (line, column) = at(&index, "cmp.Diff");
        assert!(index.local_decl("cmp", line, column).is_none());
        let (line, column) = at(&index, "item.Close()");
        assert!(index.local_decl("item", line, column).is_some());
        let (line, column) = at(&index, "item.Open()");
        assert!(index.local_decl("item", line, column).is_none());
        let (line, column) = at(&index, "clock.Now()");
        assert!(index.local_decl("clock", line, column).is_some());
        let (line, column) = at(&index, "clock.Later()");
        assert!(index.local_decl("clock", line, column).is_none());
        let (line, column) = at(&index, "local.Now()");
        let decl = index.local_decl("local", line, column).expect("local");
        assert_eq!(decl.from.as_deref(), Some("clocktesting"));
    }

    /// Upstream #2597: a name declared in a case clause's body ends with the
    /// clause, as a header's does, and a parameter list inside a func-typed
    /// result (`func(run int) int`, `*func(…)`, `chan<- func(…)`) declares
    /// none of the function's locals.
    #[test]
    fn a_case_body_name_ends_at_its_clause_and_a_func_result_declares_no_local() {
        let source = "package p\n\nfunc use(x int, ch chan int) int {\n\tswitch x {\n\tcase 1:\n\t\trun := pick()\n\t\trun.First()\n\tcase 2:\n\t\trun.Second()\n\t}\n\tselect {\n\tcase <-ch:\n\t\tsel := pick()\n\t\tsel.Third()\n\tdefault:\n\t\tsel.Fourth()\n\t}\n\treturn 0\n}\n\nfunc a() func(run int) int {\n\trun.Fifth()\n\treturn nil\n}\n\nfunc b() *func(run int) int {\n\trun.Sixth()\n\treturn nil\n}\n\nfunc c() chan<- func(run int) {\n\trun.Seventh()\n\treturn nil\n}\n";
        let index = GoScopeIndex::read(source);
        let (line, column) = at(&index, "run.First()");
        assert!(index.local_decl("run", line, column).is_some());
        for (name, needle) in [
            ("run", "run.Second()"),
            ("sel", "sel.Fourth()"),
            ("run", "run.Fifth()"),
            ("run", "run.Sixth()"),
            ("run", "run.Seventh()"),
        ] {
            let (line, column) = at(&index, needle);
            assert!(index.local_decl(name, line, column).is_none(), "{needle}");
        }
        let (line, column) = at(&index, "sel.Third()");
        assert!(index.local_decl("sel", line, column).is_some());
    }

    /// Upstream #2478: the type a local is asserted to, when the assertion is
    /// its whole value and it is the first name; #2489: the type a literal
    /// or `new` writes and the own-package function a `:=` calls.
    #[test]
    fn a_local_records_what_its_value_asserts_builds_or_calls() {
        let source = "package p\n\nfunc f(v any, w W) {\n\tif f, ok := w.(http.Flusher); ok {\n\t\tf.Flush()\n\t\tok.No()\n\t}\n\twr := v.(*Wrapper)\n\twr.Flush()\n\tvar st, _ = v.(storage.Store)\n\tst.Fetch()\n\tfield := v.(T).field\n\tfield.X()\n\tpair, other := v.(T), w\n\tpair.X()\n\tswitch sw := v.(type) {\n\tcase int:\n\t\tsw.X()\n\t}\n\tq, _ := lookup(\")\").(storage.Store)\n\tq.Fetch()\n\tstore := newStore(1)\n\tstore.Put()\n\tn := len(v)\n\tn.X()\n\tlit := T{}\n\tlit.X()\n\tptr := new(pkg.T)\n\tptr.X()\n\tclock := clocktesting.New()\n\tclock.Now()\n\t_ = other\n}\n";
        let index = GoScopeIndex::read(source);
        let decl = |name: &str, needle: &str| {
            let (line, column) = at(&index, needle);
            index.local_decl(name, line, column).expect(needle)
        };
        let asserted = |name: &str, needle: &str| index.asserted_type(&decl(name, needle));
        assert_eq!(asserted("f", "f.Flush()").as_deref(), Some("http.Flusher"));
        assert_eq!(asserted("ok", "ok.No()"), None);
        assert_eq!(asserted("wr", "wr.Flush()").as_deref(), Some("*Wrapper"));
        assert_eq!(
            asserted("st", "st.Fetch()").as_deref(),
            Some("storage.Store")
        );
        assert_eq!(asserted("field", "field.X()"), None);
        assert_eq!(asserted("pair", "pair.X()"), None);
        assert_eq!(asserted("sw", "sw.X()"), None);
        assert_eq!(asserted("q", "q.Fetch()").as_deref(), Some("storage.Store"));
        assert_eq!(
            decl("store", "store.Put()").callee.as_deref(),
            Some("newStore")
        );
        assert_eq!(decl("n", "n.X()").callee, None);
        assert_eq!(decl("lit", "lit.X()").declared_type.as_deref(), Some("T"));
        assert_eq!(
            decl("ptr", "ptr.X()").declared_type.as_deref(),
            Some("pkg.T")
        );
        let clock = decl("clock", "clock.Now()");
        assert_eq!(clock.from.as_deref(), Some("clocktesting"));
        assert_eq!(clock.callee, None);
    }

    /// The function a `:=` or a `var` spec that writes no type calls for its
    /// value, through its package or not, generic or not, and the result
    /// each name gets; a spec that writes its type, a composite literal, a
    /// builtin call and a comparison none.
    #[test]
    fn a_local_records_the_function_its_value_comes_from() {
        let source = "package p\n\nvar top = global.GetSlogger()\n\nfunc f() {\n\tlog := global.GetSlogger()\n\tlog.A()\n\tvar inside = global.Open()\n\tinside.B()\n\tvar (\n\t\tgrouped, err = global.Pair()\n\t)\n\tgrouped.C()\n\terr.D()\n\tgen := global.Get[int]()\n\tgen.E()\n\tvar own = newLogger()\n\town.F()\n\tvar typed *zap.Logger = global.Open()\n\ttyped.G()\n\tlit := global.T{}\n\tlit.H()\n\tvar n = len(x)\n\tn.I()\n\tvar eq == 1\n\teq.J()\n}\n";
        let index = GoScopeIndex::read(source);
        let call = |name: &str, needle: &str| {
            let (line, column) = at(&index, needle);
            index
                .local_decl(name, line, column)
                .and_then(|decl| decl.source_call)
                .map(|call| (call.qualifier, call.function, call.result))
        };
        let global = |function: &str, result: usize| {
            Some((Some("global".to_string()), function.to_string(), result))
        };
        assert_eq!(call("top", "top"), None);
        assert_eq!(call("log", "log.A()"), global("GetSlogger", 0));
        assert_eq!(call("inside", "inside.B()"), global("Open", 0));
        assert_eq!(call("grouped", "grouped.C()"), global("Pair", 0));
        assert_eq!(call("err", "err.D()"), global("Pair", 1));
        assert_eq!(call("gen", "gen.E()"), global("Get", 0));
        assert_eq!(
            call("own", "own.F()"),
            Some((None, "newLogger".to_string(), 0))
        );
        assert_eq!(call("typed", "typed.G()"), None);
        assert_eq!(call("lit", "lit.H()"), None);
        assert_eq!(call("n", "n.I()"), None);
        assert_eq!(call("eq", "eq.J()"), None);
        // A package-level `var` is no local of the functions after it.
        let (line, column) = at(&index, "log.A()");
        assert!(index.local_decl("top", line, column).is_none());
    }

    #[test]
    fn comments_and_strings_are_blanked_in_place() {
        let code = blank_go_code("a := \"x := 1\" // y := 2\nb := `z\n:= 3`\n");
        assert_eq!(code, "a := \"      \"          \nb := ` \n    `\n");
    }

    #[test]
    fn parameter_lists_name_what_they_declare() {
        let code = "(a, b int, c string, args ...T)";
        let names: Vec<(String, String)> = param_names(code, 1, code.len() - 1)
            .into_iter()
            .map(|(name, _, ty)| (name.to_string(), ty))
            .collect();
        assert_eq!(
            names,
            [
                ("a".into(), "int".into()),
                ("b".into(), "int".into()),
                ("c".into(), "string".into()),
                ("args".into(), "...T".into()),
            ]
        );
        let code = "(int, pkg.T)";
        assert!(param_names(code, 1, code.len() - 1).is_empty());
    }
}
