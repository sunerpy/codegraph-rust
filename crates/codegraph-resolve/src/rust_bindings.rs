//! A Rust file's local bindings, read from its text (upstream
//! `rust-scopes.ts`, the part #3014 reads): every parameter of a function or
//! a closure, `let`, `if let` / `while let`, `let … else`, `for` and
//! match-arm binding, and where it is visible.
//!
//! A reader, not a parser. Comments and the contents of strings and
//! characters are blanked first ([`crate::rust_modules::blank_rust_code`],
//! offsets and newlines kept), brackets are paired, and each form is read
//! from its keyword. A name a pattern may bind is bound, so that it hides the
//! declarations around it.

use std::collections::HashMap;

/// What binds a local.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BindingKind {
    Param,
    Closure,
    Let,
    Cond,
    For,
    Arm,
}

/// One local binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RustBinding {
    /// Offset of the bound name.
    pub(crate) at: usize,
    pub(crate) kind: BindingKind,
    /// Where the name is visible: from `from` up to, not including, `to`.
    pub(crate) from: usize,
    pub(crate) to: usize,
    /// A `let`'s value, when its pattern is the name alone and it writes no
    /// type.
    pub(crate) init: Option<String>,
}

/// A function with a body: the span its parameters are bound in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RustFn {
    /// From its parameter list's `(` to its body's `}`.
    pub(crate) from: usize,
    pub(crate) to: usize,
    /// Its parameter list's `)`, and its body's `{`.
    pub(crate) params_end: usize,
    pub(crate) body: usize,
}

/// A Rust file read for its bindings. What it keeps is what the lookups
/// read; the blanked text and the pairing of every bracket are dropped once
/// the bindings are read ([`ScopeText`]).
#[derive(Debug)]
pub(crate) struct RustScopes {
    /// The length of the file's text.
    len: usize,
    fns: Vec<RustFn>,
    /// Each `{` that closes, with the `}` closing it, by offset. Offsets
    /// are kept as `u32`: an indexed file is at most 16 MiB, and a longer
    /// text is read for nothing.
    brace_close: Vec<(u32, u32)>,
    /// Offsets of every `{` and `}`, with the innermost block open after
    /// each ([`NO_BLOCK`] for none).
    events: Vec<u32>,
    open_after: Vec<u32>,
    bindings: HashMap<String, Vec<RustBinding>>,
}

/// No block is open after a brace.
const NO_BLOCK: u32 = u32::MAX;

/// The text a Rust file's bindings are read from: blanked, with its
/// brackets paired. Held only while [`RustScopes::read`] reads them.
#[derive(Debug)]
struct ScopeText {
    code: String,
    fns: Vec<RustFn>,
    /// Each `(`, `[` and `{` → the bracket closing it.
    close: HashMap<usize, usize>,
    /// Offsets of every `{` and `}`, with the innermost block open after
    /// each (`None` for none).
    events: Vec<usize>,
    open_after: Vec<Option<usize>>,
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

fn ident_at(code: &[u8], at: usize) -> Option<&str> {
    let first = *code.get(at)?;
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    let mut end = at + 1;
    while end < code.len() && (code[end].is_ascii_alphanumeric() || code[end] == b'_') {
        end += 1;
    }
    std::str::from_utf8(&code[at..end]).ok()
}

fn skip_space(code: &[u8], mut at: usize) -> usize {
    while at < code.len() && matches!(code[at], b' ' | b'\n' | b'\r' | b'\t' | 0x0b | 0x0c) {
        at += 1;
    }
    at
}

fn word_at(code: &[u8], at: usize, word: &str) -> bool {
    code.get(at..at + word.len()) == Some(word.as_bytes())
        && (at == 0 || !is_ident_byte(code[at - 1]))
        && !code.get(at + word.len()).is_some_and(|b| is_ident_byte(*b))
}

/// The offset of the `>` closing the `<` at `at`, or `None`. `->` and `=>`
/// close nothing.
fn angle_close(code: &[u8], at: usize) -> Option<usize> {
    let mut depth = 0usize;
    for index in at..code.len() {
        match code[index] {
            b'<' => depth += 1,
            b'>' if index > 0 && code[index - 1] != b'-' && code[index - 1] != b'=' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(index);
                }
            }
            b';' | b'{' | b'}' => return None,
            _ => {}
        }
    }
    None
}

fn pair_brackets(code: &[u8]) -> HashMap<usize, usize> {
    let mut close = HashMap::new();
    let mut stack: Vec<usize> = Vec::new();
    for (index, byte) in code.iter().enumerate() {
        match byte {
            b'(' | b'[' | b'{' => stack.push(index),
            b')' | b']' | b'}' => {
                let want = match byte {
                    b')' => b'(',
                    b']' => b'[',
                    _ => b'{',
                };
                // A stray closer (a macro's unbalanced tokens) closes nothing.
                if let Some(open) = stack.pop_if(|open| code[*open] == want) {
                    close.insert(open, index);
                }
            }
            _ => {}
        }
    }
    close
}

impl RustScopes {
    /// Read `source` for its functions, blocks and bindings.
    pub(crate) fn read(source: &str) -> Self {
        if u32::try_from(source.len()).is_err() {
            return Self {
                len: source.len(),
                fns: Vec::new(),
                brace_close: Vec::new(),
                events: Vec::new(),
                open_after: Vec::new(),
                bindings: HashMap::new(),
            };
        }
        let text = ScopeText::read(source);
        let mut bindings = text.read_bindings();
        for list in bindings.values_mut() {
            list.shrink_to_fit();
        }
        bindings.shrink_to_fit();
        let bytes = text.code.as_bytes();
        // Every offset is below the text's length, which fits a `u32`.
        let offset = |at: usize| at as u32;
        let mut brace_close: Vec<(u32, u32)> = text
            .close
            .iter()
            .filter(|(open, _)| bytes[**open] == b'{')
            .map(|(open, close)| (offset(*open), offset(*close)))
            .collect();
        brace_close.sort_unstable();
        let events = text.events.iter().map(|at| offset(*at)).collect();
        let open_after = text
            .open_after
            .iter()
            .map(|open| open.map_or(NO_BLOCK, offset))
            .collect();
        let mut fns = text.fns;
        fns.shrink_to_fit();
        Self {
            len: text.code.len(),
            fns,
            brace_close,
            events,
            open_after,
            bindings,
        }
    }

    /// The innermost `{…}` holding `offset`, as `(open, close)`.
    pub(crate) fn inner_block_at(&self, offset: usize) -> Option<(usize, usize)> {
        let index = self
            .events
            .partition_point(|event| (*event as usize) < offset);
        let open = index
            .checked_sub(1)
            .map(|at| self.open_after[at])
            .filter(|open| *open != NO_BLOCK)?;
        let close = self
            .brace_close
            .binary_search_by_key(&open, |(open, _)| *open)
            .map_or(self.len, |at| self.brace_close[at].1 as usize);
        Some((open as usize, close))
    }

    /// The innermost function with a body around `offset`.
    pub(crate) fn fn_at(&self, offset: usize) -> Option<RustFn> {
        self.fns
            .iter()
            .filter(|f| offset >= f.from && offset <= f.to)
            .max_by_key(|f| f.from)
            .copied()
    }

    /// The binding of `name` in scope at `offset`: the innermost, latest
    /// one.
    pub(crate) fn binding_at(&self, name: &str, offset: usize) -> Option<&RustBinding> {
        self.bindings
            .get(name)?
            .iter()
            .filter(|binding| offset >= binding.from && offset < binding.to)
            .max_by_key(|binding| binding.at)
    }
}

impl ScopeText {
    /// Read `source` for its functions and brackets.
    fn read(source: &str) -> Self {
        let code = crate::rust_modules::blank_rust_code(source);
        let bytes = code.as_bytes();
        let n = bytes.len();
        let close = pair_brackets(bytes);
        let mut fns = Vec::new();
        let mut search = 0;
        while let Some(found) = code[search..].find("fn") {
            let at = search + found;
            search = at + 2;
            if !word_at(bytes, at, "fn") {
                continue;
            }
            let mut p = skip_space(bytes, at + 2);
            let Some(name) = ident_at(bytes, p) else {
                continue;
            };
            p = skip_space(bytes, p + name.len());
            if bytes.get(p) == Some(&b'<') {
                let Some(end) = angle_close(bytes, p) else {
                    continue;
                };
                p = skip_space(bytes, end + 1);
            }
            if bytes.get(p) != Some(&b'(') {
                continue;
            }
            let Some(&params_end) = close.get(&p) else {
                continue;
            };
            // The body: the first `{` past the return type and `where`
            // clause; a `;` first is a declaration, which binds nothing.
            let mut body = None;
            let mut q = params_end + 1;
            while q < n {
                match bytes[q] {
                    b'{' => {
                        body = Some(q);
                        break;
                    }
                    b';' | b'}' => break,
                    b'(' | b'[' => {
                        q = close.get(&q).copied().unwrap_or(n);
                    }
                    _ => {}
                }
                q += 1;
            }
            let Some(body) = body else {
                continue;
            };
            fns.push(RustFn {
                from: p,
                to: close.get(&body).copied().unwrap_or(n),
                params_end,
                body,
            });
        }
        let mut events = Vec::new();
        let mut open_after = Vec::new();
        let mut stack: Vec<usize> = Vec::new();
        for (index, byte) in bytes.iter().enumerate() {
            match byte {
                b'{' => stack.push(index),
                b'}' => {
                    stack.pop();
                }
                _ => continue,
            }
            events.push(index);
            open_after.push(stack.last().copied());
        }
        Self {
            code,
            fns,
            close,
            events,
            open_after,
        }
    }

    /// The innermost `{…}` holding `offset`, as `(open, close)`.
    fn inner_block_at(&self, offset: usize) -> Option<(usize, usize)> {
        let index = self.events.partition_point(|event| *event < offset);
        let open = index.checked_sub(1).and_then(|at| self.open_after[at])?;
        Some((
            open,
            self.close.get(&open).copied().unwrap_or(self.code.len()),
        ))
    }

    fn walk_top(
        &self,
        from: usize,
        to: usize,
        angles: bool,
        mut stop: impl FnMut(usize) -> bool,
    ) -> usize {
        let code = self.code.as_bytes();
        let mut depth = 0usize;
        let mut index = from;
        while index < to {
            let c = code[index];
            if depth == 0 && stop(index) {
                return index;
            }
            if matches!(c, b'(' | b'[' | b'{') {
                match self.close.get(&index) {
                    Some(&end) if end < to => {
                        index = end + 1;
                        continue;
                    }
                    _ => return to,
                }
            }
            if angles && c == b'<' {
                depth += 1;
            } else if angles
                && c == b'>'
                && index > 0
                && code[index - 1] != b'-'
                && code[index - 1] != b'='
                && depth > 0
            {
                depth -= 1;
            }
            index += 1;
        }
        to
    }

    fn split_top(&self, from: usize, to: usize, angles: bool) -> Vec<(usize, usize)> {
        let code = self.code.as_bytes();
        let mut parts = Vec::new();
        let mut start = from;
        loop {
            let comma = self.walk_top(start, to, angles, |i| code[i] == b',');
            if comma >= to {
                break;
            }
            parts.push((start, comma));
            start = comma + 1;
        }
        // A span that starts past its end (a pattern's path read on past the
        // pattern into a bracket) has no part.
        if self
            .code
            .get(start..to)
            .is_some_and(|rest| !rest.trim().is_empty())
        {
            parts.push((start, to));
        }
        parts
    }

    /// A top-level `:` that is no part of a `::`.
    fn top_colon(&self, from: usize, to: usize) -> Option<usize> {
        let code = self.code.as_bytes();
        let at = self.walk_top(from, to, true, |i| {
            code[i] == b':' && code.get(i + 1) != Some(&b':') && (i == 0 || code[i - 1] != b':')
        });
        (at < to).then_some(at)
    }

    fn read_bindings(&self) -> HashMap<String, Vec<RustBinding>> {
        let mut reader = BindingReader {
            scopes: self,
            out: HashMap::new(),
        };
        reader.read();
        reader.out
    }
}

/// Words a pattern writes that bind nothing.
const PATTERN_WORDS: [&str; 10] = [
    "ref", "mut", "box", "true", "false", "self", "Self", "crate", "super", "_",
];

fn is_binding_name(id: &str) -> bool {
    id.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !PATTERN_WORDS.contains(&id)
}

/// `^\s*(?:ref\s+)?(?:mut\s+)?([A-Za-z_]\w*)\s*$`: the name a pattern that
/// is a name alone binds, with its offset in `text`.
fn simple_pattern(text: &str, allow_ref: bool) -> Option<(&str, usize)> {
    let mut rest = text.trim_start();
    let strip = |word: &str, rest: &mut &str| {
        if let Some(after) = rest.strip_prefix(word)
            && after.starts_with(char::is_whitespace)
        {
            *rest = after.trim_start();
        }
    };
    if allow_ref {
        strip("ref", &mut rest);
    }
    strip("mut", &mut rest);
    let name = rest.trim_end();
    let valid = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    valid.then(|| (name, text.rfind(name).unwrap_or(0)))
}

struct BindingReader<'s> {
    scopes: &'s ScopeText,
    out: HashMap<String, Vec<RustBinding>>,
}

impl BindingReader<'_> {
    fn code(&self) -> &[u8] {
        self.scopes.code.as_bytes()
    }

    fn add(&mut self, name: &str, binding: RustBinding) {
        self.out.entry(name.to_string()).or_default().push(binding);
    }

    /// The segments of a path at `at` and the offset after it.
    fn read_path(&self, at: usize) -> (Vec<String>, usize) {
        let code = self.code();
        let mut segments = Vec::new();
        let mut p = at;
        while let Some(id) = ident_at(code, p) {
            segments.push(id.to_string());
            p += id.len();
            let mut q = skip_space(code, p);
            if code.get(q..q + 2) != Some(b"::") {
                break;
            }
            q = skip_space(code, q + 2);
            if code.get(q) == Some(&b'<') {
                let Some(end) = angle_close(code, q) else {
                    break;
                };
                p = end + 1;
                q = skip_space(code, p);
                if code.get(q..q + 2) != Some(b"::") {
                    break;
                }
                q = skip_space(code, q + 2);
            }
            p = q;
        }
        (segments, p)
    }

    /// The names a pattern between `from` and `to` binds.
    fn walk_pattern(&self, from: usize, to: usize, emit: &mut Vec<(String, usize)>) {
        let code = self.code();
        let mut p = from;
        while p < to {
            let c = code[p];
            if c == b'(' || c == b'[' {
                let end = self.scopes.close.get(&p).copied().unwrap_or(to).min(to);
                for (a, b) in self.scopes.split_top(p + 1, end, false) {
                    self.walk_pattern(a, b, emit);
                }
                p = end + 1;
                continue;
            }
            if !(c.is_ascii_alphabetic() || c == b'_') || (p > 0 && is_ident_byte(code[p - 1])) {
                p += 1;
                continue;
            }
            let (segments, end) = self.read_path(p);
            if segments.is_empty() {
                p += 1;
                continue;
            }
            let after = skip_space(code, end);
            if code.get(after) == Some(&b'(') {
                let close = self.scopes.close.get(&after).copied().unwrap_or(to).min(to);
                for (a, b) in self.scopes.split_top(after + 1, close, false) {
                    self.walk_pattern(a, b, emit);
                }
                p = close + 1;
                continue;
            }
            if code.get(after) == Some(&b'{') {
                let close = self.scopes.close.get(&after).copied().unwrap_or(to).min(to);
                for (a, b) in self.scopes.split_top(after + 1, close, false) {
                    if let Some(colon) = self.scopes.top_colon(a, b) {
                        let field = self.scopes.code[a..colon].trim();
                        if !field.is_empty() && field.bytes().all(is_ident_byte) {
                            self.walk_pattern(colon + 1, b, emit);
                        }
                        continue;
                    }
                    let text = &self.scopes.code[a..b];
                    if let Some((name, at)) = simple_pattern(text, true)
                        && is_binding_name(name)
                    {
                        emit.push((name.to_string(), a + at));
                    }
                }
                p = close + 1;
                continue;
            }
            if segments.len() == 1 && is_binding_name(&segments[0]) {
                emit.push((segments[0].clone(), p));
            }
            // `name @ pattern`: the subpattern binds in its own right.
            p = if code.get(after) == Some(&b'@') {
                after + 1
            } else {
                end
            };
        }
    }

    fn bind_pattern(&mut self, from: usize, to: usize, kind: BindingKind, scope: (usize, usize)) {
        let mut emit = Vec::new();
        self.walk_pattern(from, to, &mut emit);
        for (name, at) in emit {
            self.add(
                &name,
                RustBinding {
                    at,
                    kind,
                    from: scope.0,
                    to: scope.1,
                    init: None,
                },
            );
        }
    }

    /// A parameter `pattern: Type`, or a closure's `pattern`.
    fn param(&mut self, from: usize, to: usize, kind: BindingKind, scope: (usize, usize)) {
        let colon = self.scopes.top_colon(from, to);
        let pattern_end = colon.unwrap_or(to);
        let pattern = &self.scopes.code[from..pattern_end];
        if let Some((name, at)) = simple_pattern(pattern, false) {
            if is_binding_name(name) {
                let name = name.to_string();
                self.add(
                    &name,
                    RustBinding {
                        at: from + at,
                        kind,
                        from: scope.0,
                        to: scope.1,
                        init: None,
                    },
                );
            }
            return;
        }
        self.bind_pattern(from, pattern_end, kind, scope);
    }

    /// Whether a `|` at `at` opens a closure's parameter list: it stands
    /// where an expression starts.
    fn opens_closure(&self, at: usize) -> bool {
        let code = self.code();
        let mut k = at;
        while k > 0 && code[k - 1].is_ascii_whitespace() {
            k -= 1;
        }
        if k == 0 {
            return true;
        }
        let k = k - 1;
        let c = code[k];
        if c == b':' {
            return k == 0 || code[k - 1] != b':';
        }
        if b"([{,=;".contains(&c) {
            return true;
        }
        if c == b'>' {
            return k > 0 && code[k - 1] == b'=';
        }
        let mut start = k + 1;
        while start > 0 && (code[start - 1].is_ascii_alphanumeric() || code[start - 1] == b'_') {
            start -= 1;
        }
        matches!(
            &self.scopes.code[start..=k],
            "move" | "return" | "async" | "static"
        )
    }

    fn expression_end(&self, from: usize) -> usize {
        let code = self.code();
        let mut index = from;
        while index < code.len() {
            match code[index] {
                b'(' | b'[' | b'{' => match self.scopes.close.get(&index) {
                    Some(&end) => index = end,
                    None => return code.len(),
                },
                b',' | b';' | b')' | b']' | b'}' => return index,
                _ => {}
            }
            index += 1;
        }
        code.len()
    }

    fn block_at(&self, offset: usize) -> Option<(usize, usize)> {
        self.scopes.inner_block_at(offset)
    }

    fn read(&mut self) {
        let n = self.code().len();
        for f in self.scopes.fns.clone() {
            for (a, b) in self.scopes.split_top(f.from + 1, f.params_end, true) {
                self.param(a, b, BindingKind::Param, (f.body, f.to));
            }
        }
        self.read_closures(n);
        self.read_lets(n);
        self.read_fors(n);
        self.read_matches(n);
    }

    fn read_closures(&mut self, n: usize) {
        let mut index = 0;
        while index < n {
            if self.code()[index] != b'|' {
                index += 1;
                continue;
            }
            // `||` — no parameters, or an `or` — and `|=`.
            if self.code().get(index + 1) == Some(&b'|') {
                index += 2;
                continue;
            }
            if self.code().get(index + 1) == Some(&b'=') || !self.opens_closure(index) {
                index += 1;
                continue;
            }
            let mut end = None;
            let mut depth: i64 = 0;
            let mut j = index + 1;
            while j < n && j < index + 2000 {
                let c = self.code()[j];
                if matches!(c, b'(' | b'[' | b'{') {
                    match self.scopes.close.get(&j) {
                        Some(&e) => {
                            j = e + 1;
                            continue;
                        }
                        None => break,
                    }
                }
                if c == b'<' {
                    depth += 1;
                } else if c == b'>' && self.code()[j - 1] != b'-' && self.code()[j - 1] != b'=' {
                    depth -= 1;
                } else if c == b'|' && depth <= 0 {
                    end = Some(j);
                    break;
                } else if matches!(c, b';' | b')' | b']' | b'}') {
                    break;
                }
                j += 1;
            }
            let Some(end) = end else {
                index += 1;
                continue;
            };
            let b = skip_space(self.code(), end + 1);
            let body_end = if self.code().get(b..b + 2) == Some(b"->") {
                match self.scopes.code[b..].find('{') {
                    Some(brace) => self.scopes.close.get(&(b + brace)).copied().unwrap_or(n),
                    None => n,
                }
            } else if self.code().get(b) == Some(&b'{') {
                self.scopes.close.get(&b).copied().unwrap_or(n)
            } else {
                self.expression_end(b)
            };
            for (s, e) in self.scopes.split_top(index + 1, end, true) {
                self.param(s, e, BindingKind::Closure, (end + 1, body_end));
            }
            // The body is read on: closures nest.
            index = end + 1;
        }
    }

    fn read_lets(&mut self, n: usize) {
        let mut search = 0;
        while let Some(found) = self.scopes.code[search..].find("let") {
            let at = search + found;
            search = at + 3;
            if !word_at(self.code(), at, "let") {
                continue;
            }
            // The 16 bytes before the `let`, from the char they start inside.
            let code = &self.scopes.code;
            let before = code[code.floor_char_boundary(at.saturating_sub(16))..at].trim_end();
            let cond = before.ends_with("&&")
                || ["if", "while"].iter().any(|word| {
                    before.strip_suffix(word).is_some_and(|rest| {
                        !rest.as_bytes().last().is_some_and(|b| is_ident_byte(*b))
                    })
                });
            let pat_from = at + 3;
            let code = self.code();
            let pat_end = self.scopes.walk_top(pat_from, n, false, |i| {
                let c = code[i];
                if c == b';' || c == b'}' {
                    return true;
                }
                if c == b':' {
                    return code.get(i + 1) != Some(&b':') && code[i - 1] != b':';
                }
                c == b'='
                    && code.get(i + 1) != Some(&b'=')
                    && code.get(i + 1) != Some(&b'>')
                    && !b"=!<>".contains(&code[i - 1])
            });
            if pat_end >= n {
                continue;
            }
            let mut has_type = false;
            let mut eq = (code[pat_end] == b'=').then_some(pat_end);
            if code[pat_end] == b':' {
                let type_end = self.scopes.walk_top(pat_end + 1, n, true, |i| {
                    code[i] == b';'
                        || code[i] == b'}'
                        || (code[i] == b'='
                            && code.get(i + 1) != Some(&b'=')
                            && code.get(i + 1) != Some(&b'>')
                            && !b"=!<>".contains(&code[i - 1]))
                });
                if type_end >= n {
                    continue;
                }
                has_type = true;
                if code[type_end] == b'=' {
                    eq = Some(type_end);
                }
            }
            let pattern_text = self.scopes.code[pat_from..pat_end].to_string();
            if cond {
                let Some(eq) = eq else {
                    continue;
                };
                let value_end = self.scopes.walk_top(eq + 1, n, false, |i| {
                    code[i] == b'{'
                        || code[i] == b';'
                        || (code[i] == b'&' && code.get(i + 1) == Some(&b'&'))
                });
                let open = if code.get(value_end) == Some(&b'{') {
                    value_end
                } else {
                    self.scopes
                        .walk_top(value_end, n, false, |i| code[i] == b'{' || code[i] == b';')
                };
                if code.get(open) != Some(&b'{') {
                    continue;
                }
                let close = self.scopes.close.get(&open).copied().unwrap_or(n);
                self.bind_pattern(pat_from, pat_end, BindingKind::Cond, (value_end, close));
                continue;
            }
            // A statement: up to its `;`, past a `let … else { … }`'s block.
            let (init_end, stmt_end) = if let Some(eq) = eq {
                let stop = self.scopes.walk_top(eq + 1, n, false, |i| {
                    code[i] == b';'
                        || code[i] == b'}'
                        || (code[i] == b'e'
                            && word_at(code, i, "else")
                            && !self.scopes.code
                                [self.scopes.code.floor_char_boundary(i.saturating_sub(64))..i]
                                .trim_end()
                                .ends_with('}'))
                });
                if code.get(stop) == Some(&b'e') {
                    let open = skip_space(code, stop + 4);
                    let else_end = if code.get(open) == Some(&b'{') {
                        self.scopes.close.get(&open).copied().unwrap_or(n)
                    } else {
                        n
                    };
                    let semi = skip_space(code, else_end + 1);
                    (
                        stop,
                        if code.get(semi) == Some(&b';') {
                            semi
                        } else {
                            else_end
                        },
                    )
                } else {
                    (stop, stop)
                }
            } else {
                let stop = self
                    .scopes
                    .walk_top(pat_end, n, false, |i| code[i] == b';' || code[i] == b'}');
                (n, stop)
            };
            let Some(block) = self.block_at(at) else {
                continue;
            };
            let scope = (stmt_end + 1, block.1);
            let init = eq.map(|eq| self.scopes.code[eq + 1..init_end.min(n)].trim().to_string());
            if let Some((name, offset)) = simple_pattern(&pattern_text, true) {
                if is_binding_name(name) {
                    let name = name.to_string();
                    self.add(
                        &name,
                        RustBinding {
                            at: pat_from + offset,
                            kind: BindingKind::Let,
                            from: scope.0,
                            to: scope.1,
                            init: if has_type { None } else { init },
                        },
                    );
                }
                continue;
            }
            self.bind_pattern(pat_from, pat_end, BindingKind::Let, scope);
        }
    }

    fn read_fors(&mut self, n: usize) {
        let mut search = 0;
        while let Some(found) = self.scopes.code[search..].find("for") {
            let at = search + found;
            search = at + 3;
            if !word_at(self.code(), at, "for") {
                continue;
            }
            let code = self.code();
            let p = skip_space(code, at + 3);
            // `for<'a>` binds lifetimes; `impl Trait for Type {` no names.
            if code.get(p) == Some(&b'<') {
                continue;
            }
            let in_at = self.scopes.walk_top(p, n, false, |i| {
                code[i] == b'{' || code[i] == b';' || code[i] == b'=' || word_at(code, i, "in")
            });
            if !word_at(code, in_at, "in") {
                continue;
            }
            let open = self
                .scopes
                .walk_top(in_at + 2, n, false, |i| code[i] == b'{' || code[i] == b';');
            if code.get(open) != Some(&b'{') {
                continue;
            }
            let close = self.scopes.close.get(&open).copied().unwrap_or(n);
            self.bind_pattern(p, in_at, BindingKind::For, (open, close));
        }
    }

    fn read_matches(&mut self, n: usize) {
        let mut search = 0;
        while let Some(found) = self.scopes.code[search..].find("match") {
            let at = search + found;
            search = at + 5;
            if !word_at(self.code(), at, "match") {
                continue;
            }
            let code = self.code();
            let from = at + 5;
            let open = self.scopes.walk_top(from, n, false, |i| {
                code[i] == b'{' || code[i] == b';' || code[i] == b'}'
            });
            if code.get(open) != Some(&b'{') || self.scopes.code[from..open].trim().is_empty() {
                continue;
            }
            let end = self.scopes.close.get(&open).copied().unwrap_or(n);
            let mut arm_start = open + 1;
            let mut p = open + 1;
            let mut arms = Vec::new();
            while p < end {
                let c = code[p];
                if matches!(c, b'(' | b'[' | b'{') {
                    p = self.scopes.close.get(&p).copied().unwrap_or(end) + 1;
                    continue;
                }
                if c != b'=' || code.get(p + 1) != Some(&b'>') {
                    p += 1;
                    continue;
                }
                // The pattern, without its guard; the guard sees what it binds.
                let guard = self
                    .scopes
                    .walk_top(arm_start, p, false, |i| word_at(code, i, "if"));
                let mut q = skip_space(code, p + 2);
                let arm_end;
                if code.get(q) == Some(&b'{') {
                    arm_end = self.scopes.close.get(&q).copied().unwrap_or(end);
                    q = skip_space(code, arm_end + 1);
                    if code.get(q) == Some(&b',') {
                        q += 1;
                    } else {
                        q = arm_end + 1;
                    }
                } else {
                    arm_end = self.scopes.walk_top(q, end, false, |i| code[i] == b',');
                    q = arm_end + 1;
                }
                arms.push((arm_start, guard, arm_end));
                arm_start = q;
                p = q;
            }
            for (start, guard, arm_end) in arms {
                self.bind_pattern(start, guard, BindingKind::Arm, (guard, arm_end));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bound_at(src: &str, name: &str, marker: &str) -> Option<BindingKind> {
        let scopes = RustScopes::read(src);
        let offset = src.find(marker).expect("marker");
        scopes.binding_at(name, offset).map(|binding| binding.kind)
    }

    #[test]
    fn parameters_lets_closures_and_patterns_bind_where_rust_sees_them() {
        let src = "fn root(take: fn()) { take(); }\n\
                   fn closure() { let _ = |take: fn()| take(); }\n\
                   fn lets() { take(); let take = || {}; take(); }\n\
                   fn cond(v: Option<fn()>) { if let Some(take) = v { take(); } take(); }\n\
                   fn arm(v: Option<u8>) { match v { Some(take) => take, None => 0 }; }\n\
                   fn looped(v: Vec<u8>) { for (i, take) in v { take; } }\n\
                   fn tuple((take, _): (fn(), i32)) { take(); }\n\
                   fn label(callback: fn(take: i32)) { take(); }\n";
        let at = |marker: &str| {
            let scopes = RustScopes::read(src);
            let offset = src.find(marker).expect("marker");
            scopes
                .binding_at("take", offset)
                .map(|binding| binding.kind)
        };
        assert_eq!(at("take(); }\nfn closure"), Some(BindingKind::Param));
        assert_eq!(at("take(); }\nfn lets"), Some(BindingKind::Closure));
        assert_eq!(at("take(); let take"), None);
        assert_eq!(at("take(); }\nfn cond"), Some(BindingKind::Let));
        assert_eq!(at("take(); } take(); }\nfn arm"), Some(BindingKind::Cond));
        assert_eq!(at("take(); }\nfn arm"), None);
        assert_eq!(at("take, None"), Some(BindingKind::Arm));
        assert_eq!(at("take; } }"), Some(BindingKind::For));
        assert_eq!(at("take(); }\nfn label"), Some(BindingKind::Param));
        // A name in a parameter's function type binds nothing.
        let scopes = RustScopes::read(src);
        let last = src.rfind("take(); }").expect("the last call");
        assert_eq!(scopes.binding_at("take", last), None);
    }

    #[test]
    fn a_let_records_the_value_it_holds_when_untyped() {
        let src = "fn f() { let take = crate::other::take; take(); let typed: fn() = g; }\n";
        let scopes = RustScopes::read(src);
        let at = src.find("take(); let typed").unwrap();
        let binding = scopes.binding_at("take", at).unwrap();
        assert_eq!(binding.init.as_deref(), Some("crate::other::take"));
        let end = src.len() - 3;
        assert_eq!(scopes.binding_at("typed", end).unwrap().init, None);
    }

    #[test]
    fn strings_and_comments_bind_nothing() {
        let src = "fn f() { let s = \"let take = 1;\"; // let take = 2;\n take(); }\n";
        assert_eq!(bound_at(src, "take", "take(); }"), None);
    }

    /// The tables kept once the bindings are read answer as the text they
    /// were read from does, at every offset: an unclosed brace, a stray
    /// closer and a brace in a string included.
    #[test]
    fn the_kept_tables_answer_as_the_text_they_were_read_from() {
        let src = "fn a(x: u8) { let y = { x }; if y > 0 { b(\"}{\") } }\n\
                   fn b(s: &str) ) { match s { _ => {} } }\n\
                   mod m { fn c() { let open = 1;\n";
        let text = ScopeText::read(src);
        let scopes = RustScopes::read(src);
        for offset in 0..=src.len() + 1 {
            assert_eq!(
                scopes.inner_block_at(offset),
                text.inner_block_at(offset),
                "inner block at {offset}"
            );
        }
        let kept: Vec<RustFn> = scopes.fns.clone();
        assert_eq!(kept, text.fns, "the functions");
        assert_eq!(scopes.bindings, text.read_bindings(), "the bindings");
    }

    /// The look-backs before a `let` (16 bytes) and an `else` (64 bytes)
    /// read whole chars: a non-ASCII name the window would start inside is
    /// read with it, and the binding is read as with an ASCII name.
    #[test]
    fn a_look_back_across_a_non_ascii_name_reads_whole_chars() {
        let src = format!(
            "pub fn \u{e9}() {{}}\npub fn g() {{ \u{e9}();{}let x = 1; x(); }}\n",
            " ".repeat(12)
        );
        let at = src.find("let").unwrap();
        assert!(!src.is_char_boundary(at - 16), "{src:?}");
        assert_eq!(bound_at(&src, "x", "x(); }"), Some(BindingKind::Let));
        let src = format!(
            "pub fn \u{e9}(o: Option<u8>) -> Option<u8> {{ o }}\n\
             pub fn g(o: Option<u8>) {{ let Some(v) = \u{e9}(o){}else {{ return; }}; v; }}\n",
            " ".repeat(60)
        );
        let at = src.find("else").unwrap();
        assert!(!src.is_char_boundary(at - 64), "{src:?}");
        assert_eq!(bound_at(&src, "v", "v; }"), Some(BindingKind::Let));
    }

    /// A pattern whose path reads on past the pattern's end (`a::` before a
    /// `for`'s `in` or an arm's `if`) binds nothing from the brackets after
    /// that end.
    #[test]
    fn a_path_read_past_its_pattern_binds_nothing_after_it() {
        for src in [
            "fn f(v: u8) { for a::in(v) { } }",
            "fn f(v: u8) { for a:: in (v) { } }",
        ] {
            let read = std::panic::catch_unwind(|| bound_at(src, "v", "v) {"));
            assert_eq!(read.ok(), Some(Some(BindingKind::Param)), "{src:?}");
        }
        for (src, marker) in [
            (
                "fn f(v: u8) { match v { a:: if (b) => 1, _ => 2 } }",
                "b) =>",
            ),
            (
                "fn f(v: u8) { match v { a:: if {b} => 1, _ => 2 } }",
                "b} =>",
            ),
        ] {
            let read = std::panic::catch_unwind(|| bound_at(src, "b", marker));
            assert_eq!(read.ok(), Some(None), "{src:?}");
        }
    }

    #[test]
    fn a_nested_fn_and_its_block_are_found() {
        let src = "fn outer(take: fn()) { fn inner() { take(); } }\n";
        let scopes = RustScopes::read(src);
        let at = src.find("take(); }").unwrap();
        let inner = scopes.fn_at(at).unwrap();
        assert_eq!(&src[inner.from..inner.from + 2], "()");
        let block = scopes.inner_block_at(at).unwrap();
        assert_eq!(&src[block.0..block.0 + 1], "{");
    }
}
