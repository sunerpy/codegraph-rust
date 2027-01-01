//! A Python class's base list as its head writes it (upstream
//! `pythonBaseList`, `27c904b0`, `bea5e205`): from the `class` line to the
//! `)` that closes the list, which black and ruff put lines below when they
//! wrap a long list one base per line, past a PEP 695 type parameter list
//! between the name and the list (`class Repo[T: (int, str)](Base[T]):`).
//! Comments are left out and strings blanked, so a parenthesis or bracket in
//! either neither opens nor closes anything.
//!
//! The class-head reading of a walk from a class name
//! ([`crate::class_heads`], and the sync's `class_heads` rows through it),
//! the bases a call through an instance reads ([`crate::member_value`],
//! [`crate::python_globals`]) all read a class's bases here, once per class
//! and pass.
//!
//! Cost: one pass over the class's text from its name to the list's `)`,
//! at most [`HEAD_BUDGET`] bytes of it and never past the class's last line;
//! a head that runs past the budget reads as no list (as a class without
//! one). Each class of a file is read once per file's facts, so a file's
//! heads cost at most the budget per class, and for heads that close their
//! list, the bytes of the heads themselves.

use std::sync::Arc;

use codegraph_core::types::Node;

use crate::source_facts::SourceFacts;

/// How many bytes of a class's source, from its name on, its base list is
/// read over at most. A head longer than this (a list of hundreds of bases,
/// or a `(` never closed) reads as none.
pub(crate) const HEAD_BUDGET: usize = 16 * 1024;

/// One base a class's list names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PythonBase {
    /// The name as written, a dotted one whole (`models.Base`), without
    /// white space.
    pub(crate) written: String,
}

impl PythonBase {
    /// The name's last segment (`Base` of `models.Base`).
    pub(crate) fn last(&self) -> &str {
        self.written.rsplit('.').next().unwrap_or(&self.written)
    }
}

/// A class's base list as read from its file: the bases it names, in its
/// order.
#[derive(Debug, Default)]
pub(crate) struct BaseList {
    pub(crate) bases: Vec<PythonBase>,
}

/// The base list of `class`, read from its own file's `facts` once.
pub(crate) fn base_list(facts: &SourceFacts, class: &Node) -> Arc<BaseList> {
    let Some(first) = usize::try_from(class.start_line)
        .ok()
        .and_then(|line| line.checked_sub(1))
    else {
        return Arc::default();
    };
    let count = facts.line_count();
    if first >= count {
        return Arc::default();
    }
    let last = usize::try_from(class.end_line.max(class.start_line))
        .unwrap_or(0)
        .saturating_sub(1)
        .min(count - 1);
    facts.python_base_list(&format!("{first}:{last}"), |facts| BaseList {
        bases: scan(|index| facts.line(index), first, last, HEAD_BUDGET)
            .text
            .map(|list| bases_in(&list))
            .unwrap_or_default(),
    })
}

/// The bases a list's text (as [`scan`] gives it) names: each item at its
/// top level that is a name, dotted or not (`Base`, `models.Base`), or one
/// subscripted once (`Base[User]`, `Pair[str, dict[str, int]]`: a type
/// argument is no base, upstream `cd04b21a`). A base a class's factory
/// builds, `BaseManager.from_queryset(QuerySet)` (a call of a dotted name),
/// names the factory's class, `BaseManager`, and each positional argument
/// that is a name of that kind, `QuerySet`: Django's factory subclasses
/// the one and copies the other's methods on (upstream `e043efbc`). A base
/// a plain function's call builds, `with_metaclass(Meta, Base)`, names its
/// positional name arguments the same way, and not the function. A keyword
/// (`metaclass=Meta`) or starred argument, a subscript of a subscript
/// (`Base[int][str]`), a call's result subscripted, called or read further,
/// any other expression names none, and nor does `object`.
fn bases_in(list: &str) -> Vec<PythonBase> {
    let mut bases = Vec::new();
    for item in top_level_items(list) {
        if let Some(base) = base_of(item) {
            bases.push(base);
        } else if let Some(factory) = factory_bases(item) {
            bases.extend(factory);
        }
    }
    bases.retain(|base| base.last() != "object");
    bases
}

/// The class and the arguments of the factory call `item` is, if it is a
/// call of a name and nothing more: a dotted name's receiver (`X` of
/// `X.f(A, …)`), and each positional argument that is a name (`A`, also of
/// a plain `f(A, …)`, whose function names no class).
fn factory_bases(item: &str) -> Option<Vec<PythonBase>> {
    let (written, rest) = dotted_name(item)?;
    let inner = rest.strip_prefix('(')?;
    let after = after_group(inner)?;
    if !after.trim().is_empty() {
        return None;
    }
    let arguments = &inner[..inner.len() - after.len() - 1];
    let mut bases: Vec<PythonBase> = written
        .rsplit_once('.')
        .map(|(receiver, _)| PythonBase {
            written: receiver.to_string(),
        })
        .into_iter()
        .collect();
    bases.extend(top_level_items(arguments).into_iter().filter_map(base_of));
    Some(bases)
}

/// `list` split at its top-level commas.
fn top_level_items(list: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (at, ch) in list.char_indices() {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                items.push(&list[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    items.push(&list[start..]);
    items
}

/// The base one item of a list names, if it is a name, dotted or not,
/// subscripted at most once.
fn base_of(item: &str) -> Option<PythonBase> {
    let (written, rest) = dotted_name(item)?;
    let rest = match rest.strip_prefix('[') {
        Some(inner) => after_group(inner)?,
        None => rest,
    };
    rest.trim().is_empty().then_some(PythonBase { written })
}

/// The dotted name `text` starts with (white space around its dots left
/// out), and the text after it; `None` when it starts with no identifier
/// or with a keyword (`None`, `lambda`, `not`, …).
fn dotted_name(text: &str) -> Option<(String, &str)> {
    let mut written = String::new();
    let mut rest = text.trim_start();
    loop {
        let len = identifier_len(rest);
        if len == 0 || (written.is_empty() && is_keyword(&rest[..len])) {
            return None;
        }
        written.push_str(&rest[..len]);
        rest = rest[len..].trim_start();
        match rest.strip_prefix('.') {
            Some(after) => {
                written.push('.');
                rest = after.trim_start();
            }
            None => return Some((written, rest)),
        }
    }
}

/// The length of the identifier `text` starts with, 0 for none.
fn identifier_len(text: &str) -> usize {
    let mut chars = text.char_indices();
    match chars.next() {
        Some((_, first)) if first.is_alphabetic() || first == '_' => chars
            .find(|&(_, ch)| !is_word(ch))
            .map_or(text.len(), |(at, _)| at),
        _ => 0,
    }
}

/// Whether `word` is a Python keyword, which names no class.
fn is_keyword(word: &str) -> bool {
    matches!(
        word,
        "False"
            | "None"
            | "True"
            | "and"
            | "as"
            | "assert"
            | "async"
            | "await"
            | "break"
            | "class"
            | "continue"
            | "def"
            | "del"
            | "elif"
            | "else"
            | "except"
            | "finally"
            | "for"
            | "from"
            | "global"
            | "if"
            | "import"
            | "in"
            | "is"
            | "lambda"
            | "nonlocal"
            | "not"
            | "or"
            | "pass"
            | "raise"
            | "return"
            | "try"
            | "while"
            | "with"
            | "yield"
    )
}

/// The text after the bracket that closes a group whose opening bracket
/// came just before `inner`; `None` when it never closes.
fn after_group(inner: &str) -> Option<&str> {
    let mut depth = 1usize;
    for (at, ch) in inner.char_indices() {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&inner[at + 1..]);
                }
            }
            _ => {}
        }
    }
    None
}

/// What [`scan`] read: the list, and how many bytes it looked at.
#[derive(Debug)]
struct Scan {
    text: Option<String>,
    /// Read by the tests' bound on the bytes a head costs.
    #[cfg_attr(not(test), allow(dead_code))]
    visited: usize,
}

fn is_word(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Whether `prefix` is a Python string prefix (`r`, `b`, `f`, `rb`, …).
fn is_string_prefix(prefix: &str) -> bool {
    matches!(
        prefix.to_ascii_lowercase().as_str(),
        "r" | "u" | "b" | "f" | "t" | "br" | "rb" | "fr" | "rf" | "tr" | "rt"
    )
}

/// Whether the two bytes of `rest` at `at` are both `quote`, an ASCII
/// quote: the quote just before them then opens or closes a triple-quoted
/// string. Bytes are compared, so an empty string (`""`) is no triple
/// quote, and a step over the two lands after two ASCII bytes, never
/// inside a character of several bytes.
fn doubled_quote(rest: &str, at: usize, quote: char) -> bool {
    u8::try_from(quote).is_ok_and(|quote| rest.as_bytes()[at..].starts_with(&[quote, quote]))
}

/// Read the base list of the class whose `class` line is `first`, over the
/// lines `first..=last` that `line` gives, looking at no more than `budget`
/// bytes: upstream `pythonBaseList`, with strings blanked and a backslash
/// continuation read as white space.
fn scan<'t>(line: impl Fn(usize) -> &'t str, first: usize, last: usize, budget: usize) -> Scan {
    let mut visited = 0usize;
    let none = |visited: usize| Scan {
        text: None,
        visited,
    };
    // `^\s*class\s+\w+` on the class line.
    let head = line(first);
    let Some(after) = head.trim_start().strip_prefix("class") else {
        return none(head.len());
    };
    let name = after.trim_start();
    if name.len() == after.len() {
        return none(head.len());
    }
    let name_len = name
        .char_indices()
        .find(|&(_, ch)| !is_word(ch))
        .map_or(name.len(), |(at, _)| at);
    if name_len == 0 {
        return none(head.len());
    }
    let mut text = String::new();
    // The type parameter brackets open before the list, and the list's
    // parentheses open in it.
    let mut params = 0usize;
    let mut depth = 0usize;
    // The quote of the string being read, and whether it is triple.
    let mut quote: Option<(char, bool)> = None;
    for index in first..=last {
        let full = line(index);
        let rest = if index == first {
            visited += full.len() - name.len() + name_len;
            &name[name_len..]
        } else {
            full
        };
        let mut continued = false;
        let mut at = 0usize;
        while at < rest.len() {
            let Some(ch) = rest[at..].chars().next() else {
                break;
            };
            at += ch.len_utf8();
            visited += ch.len_utf8();
            if visited > budget {
                return none(visited);
            }
            if let Some((open, triple)) = quote {
                if ch == '\\' {
                    match rest[at..].chars().next() {
                        Some(next) => {
                            at += next.len_utf8();
                            visited += next.len_utf8();
                        }
                        None => continued = true,
                    }
                } else if ch == open {
                    if !triple {
                        quote = None;
                    } else if doubled_quote(rest, at, open) {
                        at += 2;
                        visited += 2;
                        quote = None;
                    }
                }
                continue;
            }
            match ch {
                '#' => break,
                '"' | '\'' => {
                    let triple = doubled_quote(rest, at, ch);
                    if triple {
                        at += 2;
                        visited += 2;
                    }
                    quote = Some((ch, triple));
                    if depth > 0 {
                        let word = text
                            .char_indices()
                            .rev()
                            .take_while(|&(_, c)| is_word(c))
                            .last()
                            .map_or(text.len(), |(start, _)| start);
                        if is_string_prefix(&text[word..]) {
                            text.truncate(word);
                        }
                        text.push_str("\"\"");
                    }
                    continue;
                }
                _ => {}
            }
            if depth == 0 {
                match ch {
                    '[' => params += 1,
                    ']' => params = params.saturating_sub(1),
                    '(' if params == 0 => depth = 1,
                    '\\' => {}
                    // Anything else after the name and its parameters, such
                    // as `:`, means no base list.
                    _ if params == 0 && !ch.is_whitespace() => return none(visited),
                    _ => {}
                }
                continue;
            }
            if ch == '(' {
                depth += 1;
            } else if ch == ')' {
                depth -= 1;
                if depth == 0 {
                    return Scan {
                        text: Some(text),
                        visited,
                    };
                }
            } else if ch == '\\' && at == rest.len() {
                // A backslash that ends the line joins it to the next: white
                // space, as the line's end below.
                continue;
            }
            text.push(ch);
        }
        // A string in single quotes ends with its line unless a backslash
        // carries it on.
        if matches!(quote, Some((_, false))) && !continued {
            quote = None;
        }
        if depth > 0 {
            text.push(' ');
        }
        visited += 1;
        if visited > budget {
            return none(visited);
        }
    }
    none(visited)
}

#[cfg(test)]
mod tests {
    use super::{HEAD_BUDGET, bases_in, scan};

    fn written(list: &str) -> Vec<String> {
        bases_in(list)
            .into_iter()
            .map(|base| base.written)
            .collect()
    }

    /// Each top-level item that is a name, dotted or not, subscripted at
    /// most once, names a base; its type arguments, a keyword or starred
    /// argument, a subscript of a subscript, a call's result subscripted,
    /// a keyword and `object` name none, and a call names its positional
    /// name arguments only.
    #[test]
    fn a_list_names_each_base_without_its_type_arguments() {
        assert_eq!(written("Base, Mixin"), ["Base", "Mixin"]);
        assert_eq!(written("Base[User], Mixin"), ["Base", "Mixin"]);
        assert_eq!(written("Pair[str, dict[str, User]]"), ["Pair"]);
        assert_eq!(written(" models . Base [int] "), ["models.Base"]);
        assert_eq!(written("Base[\"\"]"), ["Base"]);
        assert_eq!(written("Base, metaclass=Meta"), ["Base"]);
        assert_eq!(written("*bases, **options"), Vec::<String>::new());
        assert_eq!(written("Base[int][str]"), Vec::<String>::new());
        assert_eq!(written("make()[0], make(), make(Base)"), ["Base"]);
        assert_eq!(written("object, None, (Base), 1"), Vec::<String>::new());
        assert_eq!(written("Bäse, _Private"), ["Bäse", "_Private"]);
    }

    /// A base a dotted name's call builds names the call's receiver and
    /// each positional argument that is a name, subscripted at most once;
    /// a plain name's call names those arguments and not the function; a
    /// call of a call, or one followed by more, names none.
    #[test]
    fn a_factory_base_names_its_class_and_arguments() {
        assert_eq!(
            written("BaseManager.from_queryset(QuerySet)"),
            ["BaseManager", "QuerySet"]
        );
        assert_eq!(
            written("models.Manager.from_queryset(sets.QuerySet[int], f(x), name=\"\"), Mixin"),
            ["models.Manager", "sets.QuerySet", "Mixin"]
        );
        assert_eq!(
            written("six.with_metaclass(Meta, Base)"),
            ["six", "Meta", "Base"]
        );
        assert_eq!(written("X.f()"), ["X"]);
        assert_eq!(
            written("X.f(A)(B), X.f(A)[0], X.f(A).g"),
            Vec::<String>::new()
        );
        assert_eq!(written("X.f(Y.g(A))"), ["X"]);
        assert_eq!(written("with_metaclass(Meta, Base)"), ["Meta", "Base"]);
        assert_eq!(
            written("make_base(Base[int], key=Other, *rest, \"x\"), Mixin"),
            ["Base", "Mixin"]
        );
        assert_eq!(
            written("f(A)(B), f(A)[0], f(A).g, f(g(A)), f()"),
            Vec::<String>::new()
        );
    }

    /// The list `scan` reads from `text`'s first line, its white space
    /// collapsed.
    fn read(text: &str) -> Option<String> {
        let lines: Vec<&str> = text.lines().collect();
        scan(|index| lines[index], 0, lines.len() - 1, HEAD_BUDGET)
            .text
            .map(|list| list.split_whitespace().collect::<Vec<_>>().join(" "))
    }

    /// The list from the class line to its closing parenthesis, over lines,
    /// past a PEP 695 parameter list, with comments out and strings blank,
    /// a string prefix with its string, an empty string no triple quote, a
    /// backslash continuation white space.
    #[test]
    fn a_base_list_is_read_to_its_closing_parenthesis() {
        assert_eq!(read("class A(B, C):\n    pass\n").as_deref(), Some("B, C"));
        assert_eq!(
            read("class A(\n    B,  # (no\n    C[\"x)\"],\n):\n").as_deref(),
            Some("B, C[\"\"],")
        );
        assert_eq!(
            read("class A[T: (int, str), *Ts](B[T]):\n").as_deref(),
            Some("B[T]")
        );
        assert_eq!(
            read("class A[\n    K,\n](\n    B,\n):\n").as_deref(),
            Some("B,")
        );
        assert_eq!(
            read("class A(B['''a )\n b ('''], f(x)):\n").as_deref(),
            Some("B[\"\" ], f(x)")
        );
        assert_eq!(read("class A \\\n    (B):\n").as_deref(), Some("B"));
        // A backslash that ends a line in the list joins the next one.
        assert_eq!(
            read("class A(Mixin, \\\n        Base):\n").as_deref(),
            Some("Mixin, Base")
        );
        assert_eq!(read("class A(\\\n    B):\n").as_deref(), Some("B"));
        assert_eq!(read("class A(rb\"(\", B):\n").as_deref(), Some("\"\", B"));
        assert_eq!(read("class A(B, 'x\\\n)'):\n").as_deref(), Some("B, \"\""));
        assert_eq!(read("class A:\n    x = (1)\n"), None);
        assert_eq!(read("class A[T]:\n    x = (1)\n"), None);
        assert_eq!(read("    def f(self):\n"), None);
        assert_eq!(read("class A(B\n    pass\n"), None);
        // An empty string, `""` or `''`, opens no triple-quoted one, and a
        // character of several bytes after quotes is read whole, in a
        // string or in a comment past one.
        assert_eq!(read("class A(B, x=\"\"):\n").as_deref(), Some("B, x=\"\""));
        assert_eq!(
            read("class A(B, sep=''):\n").as_deref(),
            Some("B, sep=\"\"")
        );
        assert_eq!(
            read("class A(Base[Literal[\"\"]]):\n").as_deref(),
            Some("Base[Literal[\"\"]]")
        );
        assert_eq!(
            read("class A(B, x=''''''):\n").as_deref(),
            Some("B, x=\"\"")
        );
        assert_eq!(
            read("class A(B, label=\"\"):  # 默认为\"\"，表示不限制\n    note = ''  # 空''，\n")
                .as_deref(),
            Some("B, label=\"\"")
        );
        assert_eq!(
            read("class A(B, doc=\"\"\"说明\"\"中文\"\"\", sep='', x=\"中\"):\n").as_deref(),
            Some("B, doc=\"\", sep=\"\", x=\"\"")
        );
        assert_eq!(
            read("class A(B, x=\"\",\n    # 注释\"\"，''，\n    C):\n").as_deref(),
            Some("B, x=\"\", C")
        );
    }

    /// The scan steps over whole characters whatever a head holds: every
    /// list of up to five pieces, quotes, a backslash, a comment, brackets,
    /// a comma, a line end and a character of three bytes, is read without
    /// a step into the middle of one.
    #[test]
    fn a_scan_steps_over_whole_characters() {
        const PIECES: [&str; 11] = ["\"", "'", "\\", "#", "中", "(", ")", "[", "]", ",", "\n"];
        let mut lists = vec![String::new()];
        let mut scanned = 0usize;
        for _ in 0..5 {
            let mut longer = Vec::with_capacity(lists.len() * PIECES.len());
            for list in &lists {
                for piece in PIECES {
                    longer.push(format!("{list}{piece}"));
                }
            }
            for list in &longer {
                let text = format!("class A(B, {list}\n");
                let lines: Vec<&str> = text.lines().collect();
                let _ = scan(|index| lines[index], 0, lines.len() - 1, HEAD_BUDGET);
                scanned += 1;
            }
            lists = longer;
        }
        assert_eq!(scanned, 11 + 121 + 1331 + 14_641 + 161_051);
    }

    /// A head is read over at most the budget: a list never closed, or one
    /// past the budget, reads as none, after looking at about the budget's
    /// bytes, whatever the class's length; a head within it is read over
    /// its own bytes.
    #[test]
    fn a_head_is_read_over_the_budget_at_most() {
        let read = |text: &str| {
            let lines: Vec<&str> = text.lines().collect();
            scan(|index| lines[index], 0, lines.len() - 1, HEAD_BUDGET)
        };
        let mut open = String::from("class A(B,\n");
        for index in 0..100_000 {
            open.push_str(&format!("    x{index} = ({index}\n"));
        }
        let scanned = read(&open);
        assert_eq!(scanned.text, None);
        assert!(scanned.visited <= HEAD_BUDGET + 16, "{}", scanned.visited);

        let mut wide = String::from("class A(\n");
        for index in 0..10_000 {
            wide.push_str(&format!("    Base{index},\n"));
        }
        wide.push_str("):\n    pass\n");
        let scanned = read(&wide);
        assert_eq!(scanned.text, None);
        assert!(scanned.visited <= HEAD_BUDGET + 16, "{}", scanned.visited);

        // Lines with nothing on them count toward the budget too.
        let mut blank = String::from("class A(B,\n");
        blank.push_str(&"\n".repeat(100_000));
        blank.push_str("):\n");
        let scanned = read(&blank);
        assert_eq!(scanned.text, None);
        assert!(scanned.visited <= HEAD_BUDGET + 16, "{}", scanned.visited);

        let head = "class A(\n    Base,\n    Mixin,\n):\n";
        let mut file = String::from(head);
        for index in 0..1000 {
            file.push_str(&format!(
                "    def m{index}(self):\n        return ({index})\n"
            ));
        }
        let scanned = read(&file);
        assert!(scanned.text.is_some());
        assert!(scanned.visited <= head.len(), "{}", scanned.visited);
    }
}
