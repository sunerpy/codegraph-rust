//! Where a C++ file's code is written: its namespace blocks, class bodies
//! and blocks, read from its braces, as a bare call's using-declarations are
//! read by the scope they are written in (upstream #2532's using reading;
//! C++ [namespace.udecl]: a using-declaration declares its name in the
//! block or namespace it is written in, after it).
//!
//! Each line is read as code (literals and comments blanked,
//! [`crate::cpp_receivers::cpp_literals_blanked`]); a preprocessor line, and
//! the lines a `\` splices onto it, are no code. What opens a pair of braces
//! is read from the code since the last `;`, `{` or `}`: `namespace a::b`,
//! a class head (`class`, `struct`, `union` or `enum` before any argument
//! list, or before a base clause's `:`), `extern "C"`; anything else (a
//! function body, a statement's block, an initializer) is a block. A file
//! whose braces do not pair (an `#if`'s branches each opening a body) tells
//! no scope: [`CppScopes::paired`] is false. Linear in the text.

use crate::source_facts::SourceFacts;

/// What a pair of braces opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CppScopeKind {
    /// `namespace a::b {`, its path as written with its white space
    /// dropped; `None` for an unnamed or inline namespace, which this
    /// reading does not place.
    Namespace(Option<String>),
    /// A class, struct, union or enum body.
    Class,
    /// `extern "C" {`, which opens no scope.
    Extern,
    /// A function body, a statement's block, an initializer list.
    Block,
}

#[derive(Debug, Clone)]
struct Scope {
    kind: CppScopeKind,
    parent: Option<usize>,
    /// The `{`'s and the `}`'s `(0-based line, byte)`.
    open: (usize, usize),
    close: (usize, usize),
}

/// A file's brace scopes, in the order they open.
#[derive(Debug, Default)]
pub(crate) struct CppScopes {
    scopes: Vec<Scope>,
    paired: bool,
}

/// A place in a file's code: `(0-based line, byte)`.
pub(crate) type CppPlace = (usize, usize);

impl CppScopes {
    /// The scopes of the C++ file `facts` reads.
    pub(crate) fn read(facts: &SourceFacts) -> Self {
        let non_code = facts.cpp_non_code();
        let mut scopes: Vec<Scope> = Vec::new();
        let mut open: Vec<usize> = Vec::new();
        let mut head = String::new();
        let mut paired = true;
        let mut spliced = false;
        for index in 0..facts.line_count() {
            let raw = facts.line(index);
            // A preprocessor line, and the lines a `\` splices onto it.
            let directive = spliced || raw.trim_start().starts_with('#');
            spliced = directive && raw.trim_end().ends_with('\\');
            if directive {
                continue;
            }
            let blanked = crate::cpp_receivers::cpp_literals_blanked(raw, index, &non_code);
            let Some(code) = crate::name_matcher::cpp_code_of(&blanked) else {
                continue;
            };
            let mut kept = 0usize;
            for (at, byte) in code.bytes().enumerate() {
                match byte {
                    b'{' => {
                        head.push_str(&code[kept..at]);
                        kept = at + 1;
                        scopes.push(Scope {
                            kind: kind_of(&head),
                            parent: open.last().copied(),
                            open: (index, at),
                            close: (usize::MAX, usize::MAX),
                        });
                        open.push(scopes.len() - 1);
                        head.clear();
                    }
                    b'}' => {
                        kept = at + 1;
                        head.clear();
                        match open.pop() {
                            Some(scope) => scopes[scope].close = (index, at),
                            None => paired = false,
                        }
                    }
                    b';' => {
                        kept = at + 1;
                        head.clear();
                    }
                    _ => {}
                }
            }
            head.push_str(&code[kept..]);
            head.push(' ');
        }
        if !open.is_empty() {
            paired = false;
        }
        Self { scopes, paired }
    }

    /// Whether the file's braces pair, so that its scopes are told.
    pub(crate) fn paired(&self) -> bool {
        self.paired
    }

    /// The innermost scope holding `place`, `None` for the file's own.
    pub(crate) fn innermost(&self, place: CppPlace) -> Option<usize> {
        let after = self.scopes.partition_point(|scope| scope.open < place);
        let mut at = after.checked_sub(1);
        while let Some(scope) = at {
            if self.scopes[scope].close > place {
                return Some(scope);
            }
            at = self.scopes[scope].parent;
        }
        None
    }

    /// `scope` and the scopes around it, innermost first.
    pub(crate) fn around(&self, scope: Option<usize>) -> Vec<usize> {
        let mut out = Vec::new();
        let mut at = scope;
        while let Some(scope) = at {
            out.push(scope);
            at = self.scopes[scope].parent;
        }
        out
    }

    pub(crate) fn kind(&self, scope: usize) -> &CppScopeKind {
        &self.scopes[scope].kind
    }

    /// The path of the namespaces around `scope`, outermost first
    /// (`ns::a`, empty at file scope); `None` when one of them is unnamed or
    /// inline.
    pub(crate) fn namespace_path(&self, scope: Option<usize>) -> Option<String> {
        let mut parts: Vec<&str> = Vec::new();
        for at in self.around(scope).into_iter().rev() {
            match &self.scopes[at].kind {
                CppScopeKind::Namespace(Some(path)) => parts.push(path),
                CppScopeKind::Namespace(None) => return None,
                CppScopeKind::Class | CppScopeKind::Extern | CppScopeKind::Block => {}
            }
        }
        Some(parts.join("::"))
    }
}

/// What the code `head`, written since the last `;`, `{` or `}`, opens with
/// the `{` after it.
fn kind_of(head: &str) -> CppScopeKind {
    let words: Vec<(usize, &str)> = words_at(head).collect();
    if let Some(&(at, _)) = words.iter().rev().find(|(_, word)| *word == "namespace") {
        if words.iter().any(|(_, word)| *word == "inline") {
            return CppScopeKind::Namespace(None);
        }
        let path: String = head[at + "namespace".len()..].split_whitespace().collect();
        let named = !path.is_empty()
            && path.split("::").all(|part| {
                let bytes = part.as_bytes();
                !bytes.is_empty()
                    && (bytes[0] == b'_' || bytes[0].is_ascii_alphabetic())
                    && bytes
                        .iter()
                        .all(|&byte| byte == b'_' || byte.is_ascii_alphanumeric())
            });
        return CppScopeKind::Namespace(named.then_some(path));
    }
    let paren = head.find('(');
    if words.first().is_some_and(|(_, word)| *word == "extern") && paren.is_none() {
        return CppScopeKind::Extern;
    }
    if let Some(&(at, _)) = words
        .iter()
        .find(|(_, word)| matches!(*word, "class" | "struct" | "union" | "enum"))
    {
        // A class head, or one whose base clause an argument list follows
        // (`: Base<decltype(x)>`); a class key after an argument list's
        // `(` is a parameter's (`void f(struct node* n)`).
        let class_head = match paren {
            None => true,
            Some(paren) if paren > at => head.as_bytes()[at..paren]
                .windows(3)
                .any(|three| three[1] == b':' && three[0] != b':' && three[2] != b':'),
            Some(_) => false,
        };
        if class_head {
            return CppScopeKind::Class;
        }
    }
    CppScopeKind::Block
}

/// Each ASCII word of `text` with the byte it starts at.
fn words_at(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let bytes = text.as_bytes();
    let mut at = 0usize;
    std::iter::from_fn(move || {
        while at < bytes.len() && !(bytes[at] == b'_' || bytes[at].is_ascii_alphanumeric()) {
            at += 1;
        }
        if at >= bytes.len() {
            return None;
        }
        let start = at;
        while at < bytes.len() && (bytes[at] == b'_' || bytes[at].is_ascii_alphanumeric()) {
            at += 1;
        }
        Some((start, &text[start..at]))
    })
}

/// The places the word `word` is written on the 0-based line `index` of the
/// file `facts` reads, as code.
pub(crate) fn word_places(facts: &SourceFacts, index: usize, word: &str) -> Vec<CppPlace> {
    if index >= facts.line_count() {
        return Vec::new();
    }
    let non_code = facts.cpp_non_code();
    let blanked = crate::cpp_receivers::cpp_literals_blanked(facts.line(index), index, &non_code);
    let Some(code) = crate::name_matcher::cpp_code_of(&blanked) else {
        return Vec::new();
    };
    words_at(&code)
        .filter(|(_, found)| *found == word)
        .map(|(at, _)| (index, at))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn scopes(text: &str) -> (SourceFacts, CppScopes) {
        let facts = SourceFacts::new(Arc::from(text));
        let scopes = CppScopes::read(&facts);
        (facts, scopes)
    }

    #[test]
    fn braces_open_namespaces_classes_and_blocks() {
        let text = "namespace ns {\nnamespace a::b {\nclass Holder : public Base<(1)> {\n  void Run() {\n    { int x; }\n  }\n};\n}\nextern \"C\" {\nint f(void);\n}\nnamespace {\nint g() { return 0; }\n}\ninline namespace v1 {}\nstruct node* make(void) {\n  return 0;\n}\nenum class E : int { A };\n}\n";
        let (_, read) = scopes(text);
        assert!(read.paired());
        let kinds: Vec<&CppScopeKind> = (0..read.scopes.len()).map(|at| read.kind(at)).collect();
        assert_eq!(
            kinds,
            [
                &CppScopeKind::Namespace(Some("ns".to_string())),
                &CppScopeKind::Namespace(Some("a::b".to_string())),
                &CppScopeKind::Class,
                &CppScopeKind::Block,
                &CppScopeKind::Block,
                &CppScopeKind::Extern,
                &CppScopeKind::Namespace(None),
                &CppScopeKind::Block,
                &CppScopeKind::Namespace(None),
                &CppScopeKind::Block,
                &CppScopeKind::Class,
            ]
        );
        // `int x;` in the inner block, under `ns::a::b`.
        let at = read.innermost((4, 8));
        assert_eq!(at, Some(4));
        assert_eq!(read.namespace_path(at).as_deref(), Some("ns::a::b"));
        assert_eq!(read.around(at), [4, 3, 2, 1, 0]);
        // `int f(void);` in `extern "C"`: the namespace around it.
        assert_eq!(
            read.namespace_path(read.innermost((9, 0))).as_deref(),
            Some("ns")
        );
        // In the unnamed namespace, no path.
        assert_eq!(read.namespace_path(read.innermost((12, 0))), None);
        // A class key in a parameter list is no class head.
        let (_, read) =
            scopes("void f(struct node* n) {\n}\nint g(const union u& v) { return 0; }\n");
        assert_eq!(read.kind(0), &CppScopeKind::Block);
        assert_eq!(read.kind(1), &CppScopeKind::Block);
        // At file scope.
        let (_, read) = scopes("int a;\nnamespace x {\n}\nint b;\n");
        assert_eq!(read.innermost((3, 0)), None);
        assert_eq!(read.namespace_path(None).as_deref(), Some(""));
    }

    #[test]
    fn literals_comments_and_preprocessor_lines_open_nothing() {
        let (_, read) = scopes(
            "#define OPEN {\\\n  {\nconst char* s = \"{\"; // {\n/* { */ char c = '}';\nnamespace ns {\n}\n",
        );
        assert!(read.paired());
        assert_eq!(read.scopes.len(), 1);
        // The branches of an `#if` each opening a body: no pairing.
        let (_, read) = scopes("#if defined(ONE)\nvoid F(int) {\n#else\nvoid F() {\n#endif\n}\n");
        assert!(!read.paired());
    }

    #[test]
    fn a_word_is_placed_on_its_line_as_code() {
        let (facts, _) = scopes("  using a::f; // using b::f;\nint using_x = \"using\";\n");
        assert_eq!(word_places(&facts, 0, "using"), [(0, 2)]);
        assert!(word_places(&facts, 1, "using").is_empty());
    }
}
