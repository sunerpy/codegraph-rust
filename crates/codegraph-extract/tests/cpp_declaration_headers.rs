//! A declaration-only C++ `.h` (upstream #3401, `cpp-declaration-only-headers.test.ts`
//! at `461a5d87`): free function prototypes and `extern` variables, with no
//! `class`, `namespace` or `template <…>` block, that use syntax only C++
//! has — a template type, a reference parameter, a default argument — are
//! C++. Each shape is held to a declaration's form, so the C that shares
//! their characters (a comparison, a bitwise `&`, an address-of, an
//! initializer, a macro body, a comment or a string) stays C, and an
//! Objective-C header is left to its own check.

use codegraph_core::types::{Language, NodeKind};
use codegraph_extract::engine::{PARSE_COLLAPSE_WARNING, detect_language_for_source};
use codegraph_extract::{ExtensionOverrides, extract_source};

const PDB_DIA_SESSION: &str = "#pragma once\n\nextern CComPtr<IDiaDataSource> g_pDiaDataSource;\nextern CComPtr<IDiaSession> g_pDiaSession;\nextern bool g_dia_available;\n\nbool init_dia_session();\nqstring get_dia_type_declaration(IDiaSymbol* type, int depth = 0);\n";
const PROGRAM: &str = "#pragma once\n\nHRESULT GetMaxVersionVsInstallationPath(bstr_t& bstrVsInstallationPath, ULONGLONG& ullVersion, qvector<qstring>* installation_paths = nullptr);\n";
const OLD_PDB: &str = "// helper functions provided by the new pdb plugin\nbool apply_name(ea_t ea, const qstring &name, int maybe_func);\nvoid load_vc_til(void);\n";

fn crlf(source: &str) -> String {
    source.replace('\n', "\r\n")
}

fn language(name: &str, source: &str) -> Language {
    detect_language_for_source(name, source, &ExtensionOverrides::default())
}

#[test]
fn the_issue_headers_are_cpp_with_lf_or_crlf_line_endings() {
    for (name, source) in [
        ("PdbDiaSession.h", PDB_DIA_SESSION),
        ("Program.h", PROGRAM),
        ("oldpdb.h", OLD_PDB),
    ] {
        assert_eq!(language(name, source), Language::Cpp, "{name}");
        assert_eq!(
            language(name, &crlf(source)),
            Language::Cpp,
            "{name} (CRLF)"
        );
    }
}

#[test]
fn each_construct_is_seen_on_its_own() {
    for (name, source) in [
        // A template-instantiated type in a declaration.
        ("a.h", "extern CComPtr<IDiaDataSource> g_pDiaDataSource;\n"),
        ("b.h", "typedef std::map<std::string, int> name_map;\n"),
        ("c.h", "void collect(qvector<qstring>* paths);\n"),
        // A reference parameter, spaced either way, or a reference to const.
        ("d.h", "HRESULT GetPath(bstr_t& path);\n"),
        ("e.h", "bool ReadAt(IInStream *stream, UInt64 &pos);\n"),
        ("f.h", "bool apply_name(ea_t ea, const qstring &name);\n"),
        // A default argument.
        (
            "g.h",
            "qstring describe(IDiaSymbol* type, int depth = 0);\n",
        ),
        ("h.h", "void PatchClear(const char* module = nullptr);\n"),
        // In an inline definition, behind a multi-line comment and a string.
        (
            "i.h",
            "/* Reads a whole file.\n   Returns \"\" on failure. */\nstatic qstring read_all(const char* name, size_t& size, const char* mode = \"rb\")\n{\n  return qstring();\n}\n",
        ),
    ] {
        assert_eq!(language(name, source), Language::Cpp, "{name}: {source}");
    }
    // Past the first 8 KB, behind a long C-compatible preamble.
    let preamble = format!(
        "#ifndef BIG_H\n#define BIG_H\n{}",
        "int value_0(int x);\n".repeat(500)
    );
    assert!(preamble.len() > 8192);
    assert_eq!(
        language(
            "big.h",
            &format!("{preamble}bool ReadAt(UInt64 &pos);\n#endif\n")
        ),
        Language::Cpp
    );
}

#[test]
fn c_headers_stay_c() {
    for (name, source) in [
        // `<` in a macro and in a comparison,
        (
            "lt.h",
            "#define MIN(a, b) ((a) < (b) ? (a) : (b))\nstatic inline int in_range(int a, int lo, int hi) { return lo < a && a < hi; }\nstatic inline int both(int a, int b) { if (a<b && b>0) return a; return b; }\n",
        ),
        // `&` in an expression, a macro and an address-of,
        (
            "amp.h",
            "#define REF(T) T &\n#define HAS(flags, x) ((flags) & (x))\nstatic inline int masked(int flags) { return check(flags & MASK, &flags); }\nint *addr = &counter;\n",
        ),
        // `=` in a C initializer and a C99 for loop,
        (
            "eq.h",
            "int x = 0;\nstatic const char *names[] = { \"a\", \"b\" };\nstatic inline void each(int n) { for (int i = 0, j = n; i < j; i++) step(i, j); }\n",
        ),
        // comments and string literals that mention C++,
        (
            "text.h",
            "/* const std::string &name; int f(int &x = 0); */\n// extern CComPtr<IFoo> g_p;\nstatic const char *usage = \"HRESULT f(bstr_t& p, int depth = 0);\";\nint parse(const char *s);\n",
        ),
        // a macro body spanning lines,
        (
            "macro.h",
            "#define DECLARE_GETTER(T, name) \\\n  T& get_##name(T& out, int depth = 0)\nint plain(int a);\n",
        ),
        // file-scope macros that declare things, and an array bound,
        (
            "decl.h",
            "static DECLARE_BITMAP(map, 1 << 8);\nstatic DEFINE_RATELIMIT_STATE(rs, 5 * HZ, 10);\nvoid fill(int a[N & M], size_t n);\n",
        ),
        // statements that look like heads: `if mi_unlikely(…)`, a statement macro with no `;`,
        (
            "stmt.h",
            "static inline void* next(void* p) {\n  if mi_unlikely(p != NULL && q) { return p; }\n  Py_BEGIN_ALLOW_THREADS\n  return load(&self->hash);\n}\n",
        ),
        // a bit-field, a ternary, a function pointer and a cast,
        (
            "misc.h",
            "struct S { unsigned a : 3; };\ntypedef void (*handler)(int sig, void *ctx);\nstatic inline long len(const char *s) { return s ? (long)strlen(s) : 0; }\nstatic inline const char *ptr(void) { return (const char *)&buf; }\n",
        ),
        // and the existing controls.
        (
            "cfoo.h",
            "#ifndef CFOO_H\nstruct Point { int x; int y; };\nvoid f(struct Point p);\nextern int counter;\n#endif\n",
        ),
    ] {
        assert_eq!(language(name, source), Language::C, "{name}");
        assert_eq!(language(name, &crlf(source)), Language::C, "{name} (CRLF)");
    }
}

#[test]
fn objective_c_is_left_to_its_own_check() {
    // Lightweight generics and block parameters share these shapes; an
    // Objective-C header stays Objective-C, and one the Objective-C check
    // does not see (no `@interface` in its head) is not dragged to C++.
    assert_eq!(
        language(
            "Foo.h",
            "@interface Foo : NSObject\n@property NSArray<NSString *> *names;\n- (void)load:(NSDictionary<NSString *, id> *)options;\n@end\n"
        ),
        Language::ObjC
    );
    assert_eq!(
        language(
            "Blocks.h",
            "#import <Foundation/Foundation.h>\ntypedef void (^Done)(NSArray<NSString *> *items, NSError *error);\n"
        ),
        Language::C
    );
    assert_eq!(
        language(
            "Keys.h",
            "extern NSArray<NSString *> *const kKeys;\nstatic NSString *const kName = @\"name\";\n"
        ),
        Language::C
    );
}

fn collapsed(errors: &[String]) -> Vec<&String> {
    errors
        .iter()
        .filter(|error| error.contains(PARSE_COLLAPSE_WARNING))
        .collect()
}

#[test]
fn the_issue_headers_parse_cleanly_and_keep_their_extern_variables() {
    let result = extract_source("src/PdbDiaSession.h", PDB_DIA_SESSION, None);
    let variables: Vec<String> = result
        .nodes
        .iter()
        .filter(|node| node.kind == NodeKind::Variable)
        .map(|node| format!("{} {}", node.language.as_str(), node.name))
        .collect();
    assert_eq!(
        variables,
        [
            "cpp g_pDiaDataSource",
            "cpp g_pDiaSession",
            "cpp g_dia_available"
        ]
    );
    assert!(collapsed(&result.errors).is_empty(), "{:?}", result.errors);
    for (path, source) in [("src/Program.h", PROGRAM), ("src/oldpdb.h", OLD_PDB)] {
        let result = extract_source(path, source, None);
        assert!(
            collapsed(&result.errors).is_empty(),
            "{path}: {:?}",
            result.errors
        );
        let file = result
            .nodes
            .iter()
            .find(|node| node.kind == NodeKind::File)
            .expect("a file node");
        assert_eq!(file.language, Language::Cpp, "{path}");
    }
}

#[test]
fn an_inline_function_the_c_grammar_lost_is_kept() {
    let source = "static qstring GetFileContext(const char* pszFileName, size_t& nFileSize, const char* pszMode = \"rb\")\n{\n  FILE* f = qfopen(pszFileName, pszMode);\n  return qstring(f, nFileSize);\n}\n";
    let result = extract_source("src/misc.h", source, None);
    let declared: Vec<String> = result
        .nodes
        .iter()
        .filter(|node| node.kind != NodeKind::File)
        .map(|node| format!("{} {}", node.kind.as_str(), node.name))
        .collect();
    assert_eq!(declared, ["function GetFileContext"]);
}
