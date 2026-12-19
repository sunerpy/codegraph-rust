//! A declaration-only C++ `.h` (upstream #3401 `findCppDeclarationSyntax`):
//! free function prototypes and `extern` variables, with no `class`,
//! `namespace` or `template <…>` for the ordinary C++ check to see, that use
//! syntax only C++ has. Such a header went to the C grammar, whose error
//! recovery dropped every symbol.
//!
//! Three shapes, read from a code-only view of the whole file
//! ([`declaration_view`]):
//! - a reference to const (`const qstring &name`);
//! - a declaration at a statement start whose type is a template
//!   instantiation (`extern CComPtr<IDiaDataSource> g_p;`);
//! - a function head at a statement start whose top-level parameters hold a
//!   reference spaced like one (`T& p`, `T &p`), a default argument
//!   (`T p = v`) or a template type. The head is held to what a C declaration
//!   looks like, so a call or an expression can't stand in for one: it
//!   carries a type besides specifiers and qualifiers, no statement keyword
//!   is among its words, and its name is neither a keyword (`if`, `sizeof`,
//!   `__attribute__`) nor an ALL-CAPS macro (`static DEFINE_SPINLOCK(x);`).
//!
//! An Objective-C header (an `#import`, or an `@` anywhere in its code) is
//! left alone: its generics and block parameters share these shapes. The
//! patterns are upstream's, read as JavaScript reads them: `\w` and `\b` are
//! ASCII, and each negative lookahead after a `&` or an `=` is written as the
//! class it stands for, consumed, since only whether a shape is there and
//! where it starts matter.

use std::sync::OnceLock;

use regex::Regex;

/// A name.
const ID: &str = r"[A-Za-z_][[:word:]]*";
/// A possibly scoped name: `qstring`, `std::string`. Written without spaces
/// or a leading `::`, as upstream writes it.
const QID: &str = r"[A-Za-z_][[:word:]]*(?:::[A-Za-z_][[:word:]]*)*";
/// A template argument list of type-like tokens, nested one level:
/// `<IDiaDataSource>`, `<std::string, int>`, `<std::vector<int>>`. No
/// operators but `*`, so a comparison chain (`a < b && c > d`) is not one.
const TEMPLATE_ARGS: &str = r"<[[:word:]\s:*,]*(?:<[[:word:]\s:*,]*>[[:word:]\s:*,]*)*>";
/// Where a declaration can begin: the start of the code, or after the `;`,
/// `{` or `}` that ends what came before.
const STATEMENT_START: &str = r"(?:^|[;{}])\s*";

/// Words of a statement, never of a declaration's type.
const STATEMENT_KEYWORDS: &[&str] = &[
    "return", "else", "if", "while", "for", "switch", "do", "case", "default", "goto", "break",
    "continue", "sizeof", "asm", "__asm", "__asm__",
];
/// Specifiers and qualifiers: a function head needs a type besides these, so
/// a function-like macro declaring something
/// (`static DECLARE_BITMAP(map, 1 << N);`) is not one.
const DECL_SPECIFIERS: &[&str] = &[
    "extern",
    "static",
    "inline",
    "__inline",
    "__inline__",
    "const",
    "volatile",
    "register",
    "typedef",
    "restrict",
    "__restrict",
    "__extension__",
    "thread_local",
    "_Thread_local",
    "__thread",
    "constexpr",
];
/// Names that a `(` follows without being a function's: keywords, operators
/// and builtins.
const NOT_FUNCTION_NAMES: &[&str] = &[
    "if",
    "while",
    "for",
    "switch",
    "return",
    "sizeof",
    "typeof",
    "__typeof",
    "__typeof__",
    "typeof_unqual",
    "_Alignof",
    "alignof",
    "__alignof__",
    "_Alignas",
    "alignas",
    "_Atomic",
    "_Generic",
    "_Static_assert",
    "static_assert",
    "__attribute",
    "__attribute__",
    "__declspec",
    "asm",
    "__asm",
    "__asm__",
    "volatile",
    "__volatile__",
    "decltype",
    "noexcept",
    "throw",
    "defined",
    "__builtin_offsetof",
    "__builtin_va_arg",
];

fn regex(cell: &'static OnceLock<Regex>, pattern: impl FnOnce() -> String) -> &'static Regex {
    cell.get_or_init(|| Regex::new(&pattern()).expect("C++ declaration regex"))
}

/// A code-only view of a header: each comment and string or character
/// literal becomes one space, and preprocessor directives, continuation lines
/// included, are dropped, so prose, a format string or a macro body
/// (`#define REF(T) T &`) never reads as a declaration. One left-to-right
/// pass over comments and literals, so a `//` in a string or a quote in a
/// comment can't open the other. A backslash continues a line before `\n` or
/// `\r\n`.
fn declaration_view(source: &str) -> String {
    static NOISE: OnceLock<Regex> = OnceLock::new();
    static DIRECTIVE: OnceLock<Regex> = OnceLock::new();
    let noise = regex(&NOISE, || {
        r#"/\*(?s:.)*?\*/|//[^\n]*|"(?:[^"\\\n]|\\(?:\r\n|(?s:.)))*"|'(?:[^'\\\n]|\\(?:\r\n|(?s:.)))*'"#
            .to_string()
    });
    let directive = regex(&DIRECTIVE, || {
        r"(?mR)^[ \t]*#(?:[^\\\n]|\\(?:\r\n|(?s:.)))*".to_string()
    });
    let view = noise.replace_all(source, " ");
    directive.replace_all(&view, "").into_owned()
}

/// What a parameter list holds at its top level, outside nested parentheses
/// and brackets, so an array bound (`int a[N & M]`), an attribute or a
/// function pointer's own parameters drop out. `open` is the byte offset of
/// the list's `(`. `None` when the list doesn't close within 4,000 UTF-16
/// code units, runs into a `;`, `{` or `}`, or holds none of `&`, `=` and
/// `<`.
fn top_level_parameters(code: &str, open: usize) -> Option<String> {
    static GROUP: OnceLock<Regex> = OnceLock::new();
    let mut depth = 0usize;
    let mut nested = false;
    let mut close = None;
    let mut units = 1;
    for (offset, ch) in code[open + 1..].char_indices() {
        if units >= 4000 {
            break;
        }
        match ch {
            ';' | '{' | '}' => return None,
            '(' | '[' => {
                depth += 1;
                nested = true;
            }
            ')' | ']' if depth == 0 => {
                if ch != ')' {
                    return None;
                }
                close = Some(open + 1 + offset);
                break;
            }
            ')' | ']' => depth -= 1,
            _ => {}
        }
        units += ch.len_utf16();
    }
    let mut params = code[open + 1..close?].to_string();
    if !params.contains(['&', '=', '<']) {
        return None;
    }
    let group = regex(&GROUP, || r"\([^()\[\]]*\)|\[[^()\[\]]*\]".to_string());
    // Innermost groups first, until none is left.
    while nested && params.contains(['(', '[']) {
        let flat = group.replace_all(&params, " ").into_owned();
        if flat == params {
            return None;
        }
        params = flat;
    }
    Some(params)
}

/// Whether a function's top-level parameters use syntax only C++ has: a
/// reference spaced the way references are and bitwise `&` isn't
/// (`bstr_t& path`, `UInt64 &resPos`, `T*&`, unnamed `Foo&`), a default
/// argument (`int depth = 0`) or a template-instantiated type
/// (`qvector<qstring>* paths`). A C parameter is a declaration, specifiers
/// and a declarator, so none of these can appear in one.
fn has_cpp_parameter_syntax(params: &str) -> bool {
    static REFERENCE: OnceLock<Regex> = OnceLock::new();
    static DEFAULT_ARGUMENT: OnceLock<Regex> = OnceLock::new();
    static TEMPLATE_PARAMETER: OnceLock<Regex> = OnceLock::new();
    let reference = regex(&REFERENCE, || {
        r"[[:word:]>*]&(?:[\s,]|$)|[[:word:]>*]\s+&[A-Za-z_]|[[:word:]>*]\s*&\s*(?:,|$)".to_string()
    });
    let default_argument = regex(&DEFAULT_ARGUMENT, || {
        format!(r"(?:^|,)\s*(?:{QID}(?:{TEMPLATE_ARGS})?[\s*&]+)+{ID}\s*=(?:[^=]|$)")
    });
    let template_parameter = regex(&TEMPLATE_PARAMETER, || {
        format!(
            r"(?:^|,)\s*(?:(?:const|volatile|struct|class|typename|enum)\s+)*{QID}{TEMPLATE_ARGS}"
        )
    });
    reference.is_match(params)
        || default_argument.is_match(params)
        || template_parameter.is_match(params)
}

/// Whether `name` is an ALL-CAPS macro name (`DEFINE_SPINLOCK`, `_FOO`).
fn is_macro_name(name: &str) -> bool {
    let name = name.trim_start_matches('_');
    let mut chars = name.chars();
    chars.next().is_some_and(|first| first.is_ascii_uppercase())
        && chars.all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_')
}

/// The declaration that makes the `.h` source a declaration-only C++ header,
/// or `None` (upstream `findCppDeclarationSyntax`, whose answers it returns).
pub(crate) fn find_cpp_declaration_syntax(source: &str) -> Option<String> {
    static IMPORT: OnceLock<Regex> = OnceLock::new();
    static CONST_REF: OnceLock<Regex> = OnceLock::new();
    static TEMPLATE_DECLARATION: OnceLock<Regex> = OnceLock::new();
    static FUNCTION_HEAD: OnceLock<Regex> = OnceLock::new();
    static TEMPLATE_IN_TYPE: OnceLock<Regex> = OnceLock::new();
    static WORD: OnceLock<Regex> = OnceLock::new();

    if regex(&IMPORT, || r"(?mR)^[ \t]*#[ \t]*import(?-u:\b)".to_string()).is_match(source) {
        return None;
    }
    let code = declaration_view(source);
    if code.contains('@') {
        return None;
    }

    // `const T &` / `T const &`: in C, `const` is followed by a type and then
    // a declarator, never by `&`.
    let const_ref = regex(&CONST_REF, || {
        format!(
            r"(?-u:\b)const\s+(?:(?:unsigned|signed|short|long|struct|union|enum|class|typename)\s+)*{QID}(?:{TEMPLATE_ARGS})?(?:\s*\*)*\s*&(?:[^&=]|$)|(?-u:\b)const\s*&(?:[^&=]|$)"
        )
    });
    if let Some(found) = const_ref.find(&code) {
        let text = found.as_str();
        let reference = text.rfind('&').unwrap_or(text.len() - 1);
        return Some(text[..=reference].trim().to_string());
    }
    // A declaration whose type is a template instantiation: the `<` touches
    // its name, and a declarator name follows the `>`.
    let template_declaration = regex(&TEMPLATE_DECLARATION, || {
        format!(
            r"{STATEMENT_START}(?:(?:extern|static|inline|const|volatile|typedef|constexpr|thread_local|mutable)\s+)*{QID}{TEMPLATE_ARGS}[\s*&]*(?:const(?-u:\b)[\s*&]*)?{ID}\s*[;=(\[{{]"
        )
    });
    if let Some(found) = template_declaration.find(&code) {
        return Some(strip_statement_start(found.as_str()).trim().to_string());
    }

    // The head of a function declaration or definition: return-type tokens,
    // then the declarator name and its `(`.
    let function_head = regex(&FUNCTION_HEAD, || {
        format!(r"{STATEMENT_START}((?:{QID}(?:{TEMPLATE_ARGS})?[\s*&]+){{1,8}})({ID})\s*\(")
    });
    let template_in_type = regex(&TEMPLATE_IN_TYPE, || {
        r"<[^<>]*(?:<[^<>]*>[^<>]*)*>".to_string()
    });
    let word = regex(&WORD, || ID.to_string());
    for head in function_head.captures_iter(&code) {
        let name = &head[2];
        if NOT_FUNCTION_NAMES.contains(&name) || is_macro_name(name) {
            continue;
        }
        let type_tokens = template_in_type.replace_all(&head[1], " ");
        let words: Vec<&str> = word.find_iter(&type_tokens).map(|w| w.as_str()).collect();
        if words.iter().any(|w| STATEMENT_KEYWORDS.contains(w))
            || words.iter().all(|w| DECL_SPECIFIERS.contains(w))
        {
            continue;
        }
        let whole = head.get(0).expect("whole match");
        let Some(params) = top_level_parameters(&code, whole.end() - 1) else {
            continue;
        };
        if has_cpp_parameter_syntax(&params) {
            return Some(format!(
                "{}{params})",
                strip_statement_start(whole.as_str()).trim()
            ));
        }
    }
    None
}

/// `text` without the `;`, `{` or `}` a statement-start match begins with.
fn strip_statement_start(text: &str) -> &str {
    text.strip_prefix([';', '{', '}']).unwrap_or(text)
}

#[cfg(test)]
mod tests {
    use super::find_cpp_declaration_syntax;

    const PDB_DIA_SESSION: &str = "#pragma once\n\nextern CComPtr<IDiaDataSource> g_pDiaDataSource;\nextern CComPtr<IDiaSession> g_pDiaSession;\nextern bool g_dia_available;\n\nbool init_dia_session();\nqstring get_dia_type_declaration(IDiaSymbol* type, int depth = 0);\n";
    const PROGRAM: &str = "#pragma once\n\nHRESULT GetMaxVersionVsInstallationPath(bstr_t& bstrVsInstallationPath, ULONGLONG& ullVersion, qvector<qstring>* installation_paths = nullptr);\n";
    const OLD_PDB: &str = "// helper functions provided by the new pdb plugin\nbool apply_name(ea_t ea, const qstring &name, int maybe_func);\nvoid load_vc_til(void);\n";

    /// Upstream #3401 ("reads the issue headers as C++", what decides each
    /// one): a template declaration, a function head's parameters, and a
    /// reference to const, each found before the shapes after it.
    #[test]
    fn the_declaration_that_decides_each_issue_header() {
        assert_eq!(
            find_cpp_declaration_syntax(PDB_DIA_SESSION).as_deref(),
            Some("extern CComPtr<IDiaDataSource> g_pDiaDataSource;")
        );
        assert_eq!(
            find_cpp_declaration_syntax(PROGRAM).as_deref(),
            Some(
                "HRESULT GetMaxVersionVsInstallationPath(bstr_t& bstrVsInstallationPath, ULONGLONG& ullVersion, qvector<qstring>* installation_paths = nullptr)"
            )
        );
        assert_eq!(
            find_cpp_declaration_syntax(OLD_PDB).as_deref(),
            Some("const qstring &")
        );
        assert_eq!(
            find_cpp_declaration_syntax(&OLD_PDB.replace('\n', "\r\n")).as_deref(),
            Some("const qstring &")
        );
    }

    /// Each parameter shape decides a head on its own, and a reference to
    /// const decides a header with no parameter list that holds one.
    #[test]
    fn each_shape_decides_on_its_own() {
        for (source, decides) in [
            ("const std::string &name(void);\n", "const std::string &"),
            (
                "HRESULT GetPath(bstr_t& path);\n",
                "HRESULT GetPath(bstr_t& path)",
            ),
            (
                "bool ReadAt(IInStream *stream, UInt64 &pos);\n",
                "bool ReadAt(IInStream *stream, UInt64 &pos)",
            ),
            (
                "qstring describe(IDiaSymbol* type, int depth = 0);\n",
                "qstring describe(IDiaSymbol* type, int depth = 0)",
            ),
            (
                "void collect(qvector<qstring>* paths);\n",
                "void collect(qvector<qstring>* paths)",
            ),
            (
                "typedef std::map<std::string, int> name_map;\n",
                "typedef std::map<std::string, int> name_map;",
            ),
        ] {
            assert_eq!(
                find_cpp_declaration_syntax(source).as_deref(),
                Some(decides),
                "{source}"
            );
        }
    }

    /// The function head's guards: a statement keyword among its words, a
    /// type of specifiers alone, a keyword or an ALL-CAPS macro as its name,
    /// and a list that runs into a `;` or a nested group alone.
    #[test]
    fn a_call_or_an_expression_is_no_function_head() {
        for source in [
            "void f(void) { return g(a & b); }\n",
            "static inline int g(int x, int y) { return f(x &y); }\n",
            "static inline int g(int x) { if mi_unlikely(x &y) { return 1; } return 0; }\n",
            "static DECLARE_BITMAP(map, 1 << 8);\n",
            "unsigned long DECLARE_MASK(flags, x &y);\n",
            "static f(int x = 0);\n",
            "int __attribute__((x = 1));\n",
            "int typeof(a &b);\n",
            "int f(int a[N & M]);\n",
            "int f(int a[N &M]);\n",
            "typedef void (*handler)(int sig, void *ctx);\n",
            "int f(int a, void (*cb)(int, int x = 0));\n",
            "#import <Foundation/Foundation.h>\nbool f(int &x);\n",
            "bool f(int &x);\nNSString *s = @\"x\";\n",
        ] {
            assert_eq!(find_cpp_declaration_syntax(source), None, "{source}");
        }
    }
}
