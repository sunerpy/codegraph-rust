//! Upstream's unit cases for the C, Objective-C and C++ pre-parse of a macro
//! alone on its line (#2691, #2709), Foundation's enum macros (#2694), a
//! macro that is a C function's return type (#2773), a damaged C `#if` group
//! (`cbd9817f`) and a C macro in statement position (#1346, #3172), read
//! through each language's whole pre-parse, so each case also shows the
//! other passes leave its text alone. Every rewrite keeps the text's length,
//! each line's length and each line's UTF-16 length.

use crate::spec::LanguageSpec as _;

use super::c::C_SPEC;
use super::cpp::CPP_SPEC;
use super::objc::OBJC_SPEC;

fn c(source: &str) -> String {
    let out = C_SPEC.pre_parse(source, "src/t.c");
    assert_offsets_kept(source, &out);
    out
}

fn objc(source: &str) -> String {
    let out = OBJC_SPEC.pre_parse(source, "src/T.h");
    assert_offsets_kept(source, &out);
    out
}

fn cpp(source: &str, path: &str) -> String {
    let out = CPP_SPEC.pre_parse(source, path);
    assert_offsets_kept(source, &out);
    out
}

fn lines(text: &[&str]) -> String {
    text.join("\n")
}

fn crlf(text: &str) -> String {
    text.replace('\n', "\r\n")
}

/// `out` has `source`'s length and the same line breaks at the same
/// offsets, and every character of `out` other than a blank starts where a
/// character of `source` starts, at the same UTF-16 column of its line:
/// every node keeps its line and column.
#[track_caller]
fn assert_offsets_kept(source: &str, out: &str) {
    assert_eq!(out.len(), source.len(), "{source:?}\n{out:?}");
    let breaks = |text: &str| {
        text.bytes()
            .enumerate()
            .filter(|&(_, byte)| matches!(byte, b'\n' | b'\r'))
            .collect::<Vec<_>>()
    };
    assert_eq!(breaks(out), breaks(source), "{source:?}\n{out:?}");
    // The UTF-16 column of each character start, by byte offset.
    let columns = |text: &str| {
        let mut columns = vec![None; text.len()];
        let mut column = 0usize;
        for (at, ch) in text.char_indices() {
            columns[at] = Some(column);
            column = if ch == '\n' {
                0
            } else {
                column + ch.len_utf16()
            };
        }
        columns
    };
    let (was, now) = (columns(source), columns(out));
    for (at, ch) in out.char_indices() {
        if !matches!(ch, ' ' | '\t' | '\r' | '\n') {
            assert_eq!(now[at], was[at], "byte {at} of {source:?}\n{out:?}");
        }
    }
}

fn parses_with_errors(language: tree_sitter::Language, source: &str) -> bool {
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&language).expect("grammar");
    parser
        .parse(source, None)
        .expect("a tree")
        .root_node()
        .has_error()
}

fn c_parses_clean(source: &str) -> bool {
    !parses_with_errors(tree_sitter_c::LANGUAGE.into(), source)
}

fn count(text: &str, needle: &str) -> usize {
    text.matches(needle).count()
}

// ---------------------------------------------------------------------------
// A macro alone on its line (upstream c-include-lone-macros, #2709)
// ---------------------------------------------------------------------------

#[test]
fn a_c_lone_macro_below_an_include_is_blanked_unless_the_directive_goes_on() {
    let blanked = |source: &str, name: &str| !c(source).contains(name);
    assert!(blanked(
        &lines(&[
            "#include <glib/gtypes.h>",
            "",
            "G_BEGIN_DECLS",
            "",
            "typedef struct _GBytes GBytes;",
            "",
        ]),
        "G_BEGIN_DECLS"
    ));
    assert!(blanked(
        &lines(&[
            "#include <type_traits>",
            "FMT_BEGIN_NAMESPACE",
            "class buffer;",
            ""
        ])
        .replace('\n', "\r\n"),
        "FMT_BEGIN_NAMESPACE"
    ));
    assert!(!blanked(
        &lines(&["#define G_BEGIN_DECLS \\", "  G_EXTERN_BEGIN", "int x;", ""]),
        "G_EXTERN_BEGIN"
    ));
}

/// C++'s lone-macro rule keeps its reading of a directive that ends in an
/// operator as going on into the macro below it; there the macro opens a
/// declaration, which the C++ pre-parse blanks by its own rule (#2449), as
/// before. A macro below any other line is a lone macro, as before.
#[test]
fn cpp_reads_a_lone_macro_below_an_include_as_before() {
    let include = lines(&[
        "#include <glib/gtypes.h>",
        "",
        "G_BEGIN_DECLS",
        "",
        "typedef struct _GBytes GBytes;",
        "",
    ]);
    assert_eq!(
        super::cpp_preparse::blank_lone_macro_lines(&include),
        include
    );
    assert_eq!(
        cpp(&include, "glib/garray.hpp"),
        include.replace("G_BEGIN_DECLS", &blank("G_BEGIN_DECLS"))
    );
    let fmt = lines(&["int x;", "FMT_BEGIN_NAMESPACE", "", "class buffer;", ""]);
    assert_eq!(
        super::cpp_preparse::blank_lone_macro_lines(&fmt),
        fmt.replace("FMT_BEGIN_NAMESPACE", &blank("FMT_BEGIN_NAMESPACE"))
    );
}

// ---------------------------------------------------------------------------
// Objective-C (upstream objc-lone-macro-lines, #2691)
// ---------------------------------------------------------------------------

#[test]
fn an_objc_lone_macro_is_blanked_in_place_and_stays_as_a_methods_whole_body() {
    let source = lines(&[
        "#import <Foundation/Foundation.h>",
        "NS_ASSUME_NONNULL_BEGIN",
        "@implementation SDImageCache",
        "- (void)clear",
        "{",
        "\tOF_UNRECOGNIZED_SELECTOR",
        "}",
        "OF_SINGLETON_METHODS",
        "@end",
        "NS_ASSUME_NONNULL_END",
        "",
    ]);
    for source in [source.clone(), crlf(&source)] {
        let out = objc(&source);
        for gone in [
            "NS_ASSUME_NONNULL_BEGIN",
            "NS_ASSUME_NONNULL_END",
            "OF_SINGLETON_METHODS",
        ] {
            assert!(!out.contains(gone), "{gone}: {out:?}");
        }
        assert!(out.contains("\tOF_UNRECOGNIZED_SELECTOR"), "{out:?}");
    }
}

#[test]
fn an_objc_header_under_lone_macros_parses_without_errors() {
    let header = lines(&[
        "#import <Foundation/Foundation.h>",
        "",
        "NS_ASSUME_NONNULL_BEGIN",
        "",
        "typedef struct {",
        "    int width;",
        "} SDImageSize;",
        "",
        "OF_SUBCLASSING_RESTRICTED",
        "@interface SDImageCache : NSObject <NSCacheDelegate>",
        "{",
        "    int _count;",
        "}",
        "@property (nonatomic) int limit;",
        "- (void)clear;",
        "@end",
        "",
        "NS_ASSUME_NONNULL_END",
        "",
    ]);
    for header in [header.clone(), crlf(&header)] {
        assert!(parses_with_errors(
            tree_sitter_objc::LANGUAGE.into(),
            &header
        ));
        let out = objc(&header);
        assert!(
            !parses_with_errors(tree_sitter_objc::LANGUAGE.into(), &out),
            "{out:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Foundation's enum macros (upstream foundation-enum-macros, #2694)
// ---------------------------------------------------------------------------

#[test]
fn a_foundation_enum_macro_is_rewritten_in_place_and_its_define_is_left_alone() {
    let source = lines(&[
        "#define NS_ENUM(_type, _name) enum _name : _type _name; enum _name : _type",
        "// typedef NS_ENUM(NSInteger, InAComment) {",
        "typedef NS_ENUM(NSInteger, SDImageCacheType) {",
        "    SDImageCacheTypeNone,",
        "};",
        "",
    ]);
    let want = [
        "#define NS_ENUM(_type, _name) enum _name : _type _name; enum _name : _type",
        "// typedef NS_ENUM(NSInteger, InAComment) {",
        "        enum               SDImageCacheType  {",
        "    SDImageCacheTypeNone,",
        "};",
        "",
    ];
    for eol in ["\n", "\r\n"] {
        let source = source.replace('\n', eol);
        let out = objc(&source);
        assert_eq!(out.split(eol).collect::<Vec<_>>(), want, "{out:?}");
    }
}

#[test]
fn foundation_enum_macros_are_rewritten_in_c_and_cpp_headers() {
    let c_header = lines(&[
        "#include <CoreFoundation/CoreFoundation.h>",
        "",
        "typedef CF_ENUM(CFIndex, KSCrashMonitorType) {",
        "    KSCrashMonitorTypeNone = 0,",
        "    KSCrashMonitorTypeSignal = 1,",
        "} CF_SWIFT_NAME(CrashMonitorType);",
        "",
    ]);
    let out = c(&c_header);
    assert_eq!(
        out.split('\n').nth(2),
        Some("        enum             KSCrashMonitorType  {")
    );
    let cpp_header = lines(&[
        "#include <memory>",
        "",
        "namespace facebook { class Report {}; }",
        "",
        "typedef NS_ENUM(NSInteger, RCTSchedulerMode) {",
        "    RCTSchedulerModeSync,",
        "};",
        "",
    ]);
    let out = cpp(&cpp_header, "src/RCTScheduler.h");
    assert_eq!(
        out.split('\n').nth(4),
        Some("        enum               RCTSchedulerMode  {")
    );
}

// ---------------------------------------------------------------------------
// A macro that is a C function's return type (upstream c-macro-return-types,
// #2773)
// ---------------------------------------------------------------------------

fn blank(text: &str) -> String {
    text.chars()
        .map(|c| if c == '\n' || c == '\r' { c } else { ' ' })
        .collect()
}

#[test]
fn a_c_return_type_macro_stays_and_markup_is_blanked() {
    for kept in [
        "CJSON_PUBLIC(char *) cJSON_Print(const cJSON *item)\n{\n}\n",
        "GIT_EXTERN(int) git_blob_dup(git_blob **out, git_blob *source);\n",
        "GIT_INLINE(void) git_free(void *p)\n{\n}\n",
    ] {
        assert_eq!(c(kept), kept);
    }
    // Markup: not a type, a declaration with its own type, the type on the
    // line above, a statement in a body.
    assert_eq!(
        c("ATTR_FORMAT(1, 2)\nvoid log_line(const char *fmt, ...);\n"),
        format!(
            "{}\nvoid log_line(const char *fmt, ...);\n",
            blank("ATTR_FORMAT(1, 2)")
        )
    );
    assert_eq!(
        c("ATTR(cold) void die(void);\n"),
        format!("{} void die(void);\n", blank("ATTR(cold)"))
    );
    assert_eq!(
        c(
            "size_t JEMALLOC_NOTHROW\nJEMALLOC_ATTR(pure)\nje_sallocx(const void *ptr, int flags) {\n}\n"
        ),
        format!(
            "size_t JEMALLOC_NOTHROW\n{}\nje_sallocx(const void *ptr, int flags) {{\n}}\n",
            blank("JEMALLOC_ATTR(pure)")
        )
    );
    assert_eq!(
        c("void f(void) {\n    FOREACH(node) visit(node);\n}\n"),
        format!(
            "void f(void) {{\n    {} visit(node);\n}}\n",
            blank("FOREACH(node)")
        )
    );
    // C++ gets no exemption.
    assert_eq!(
        cpp("GIT_EXTERN(int) git_blob_dup(void);\n", "src/git.h"),
        format!("{} git_blob_dup(void);\n", blank("GIT_EXTERN(int)"))
    );
}

// ---------------------------------------------------------------------------
// A damaged C `#if` group (upstream extraction.test.ts, cbd9817f)
// ---------------------------------------------------------------------------

#[test]
fn a_damaged_if_group_opens_one_branch_kept_only_when_they_do_not_balance() {
    let src = [
        "void f(int id)",
        "{",
        "    if (id == 1) {",
        "        a(id);",
        "    }",
        "#if defined(USE_V) || \\",
        "    defined(USE_W)",
        "    else if (id == 2) { // \"{\" in a comment",
        "        b(id);",
        "    }",
        "#else",
        "    else if (id == 3) {",
        "        c(id);",
        "    }",
        "#endif",
        "#ifdef USE_X",
        "    d(id);",
        "#else",
        "    e(id);",
        "#endif",
        "}",
        "#if 0",
        "void dead(void) {",
        "#else",
        "void live(void) {",
        "#endif",
        "}",
    ];
    let out = c(&lines(&src));
    let got: Vec<&str> = out.split('\n').collect();
    assert_eq!(got.len(), src.len());
    // The `else`-led group's branches each balance, so both stay, read in a
    // row; only its directive lines, continuation included, become spaces.
    assert_eq!(got[5], " ".repeat(src[5].len()));
    assert_eq!(got[6], " ".repeat(src[6].len()));
    assert_eq!(got[7], "    else if (id == 2) { // \"{\" in a comment");
    assert_eq!(got[8], "        b(id);");
    assert_eq!(got[10], "     ");
    assert_eq!(got[11], "    else if (id == 3) {");
    assert_eq!(got[12], "        c(id);");
    assert_eq!(got[14], "      ");
    // A balanced group is untouched, directives included.
    assert_eq!(got[15], "#ifdef USE_X");
    assert_eq!(got[16], "    d(id);");
    assert_eq!(got[18], "    e(id);");
    assert_eq!(got[19], "#endif");
    // `#if 0` keeps the live branch instead.
    assert!(!out.contains("dead"), "{out:?}");
    assert_eq!(got[24], "void live(void) {");
    // `#if 1` is live as written: its first branch stays, not its `#else`.
    let on = c(&lines(&[
        "void g(int id) {",
        "  if (id) { a(); }",
        "#if 1",
        "  else if (id == 2) { live(); }",
        "#else",
        "  else if (id == 3) { dead(); }",
        "#endif",
        "}",
    ]));
    assert!(on.contains("else if (id == 2) { live(); }"), "{on:?}");
    assert!(!on.contains("dead"), "{on:?}");
    // Arms that close the block above and open their own balance too: under
    // a flag, both builds' arms stay.
    let arms_src = [
        "void f(int a) {",
        "  if (a == 1) {",
        "    one();",
        "#if ENABLE_X",
        "  } else if (a == 2) {",
        "    two();",
        "#else",
        "  } else if (a == 3) {",
        "    three();",
        "#endif",
        "  }",
        "}",
    ];
    let arms = c(&lines(&arms_src));
    let arms: Vec<&str> = arms.split('\n').collect();
    assert_eq!(arms[3], " ".repeat("#if ENABLE_X".len()));
    assert_eq!(arms[5], "    two();");
    assert_eq!(arms[8], "    three();");
    // A brace inside a block comment is not code (Lua's loadlib.c banner).
    let lua = lines(&[
        "#if defined(LUA_DL_DLOPEN)",
        "static void *ll_load (const char *path) { return dlopen(path); }",
        "#elif defined(LUA_DL_DLL)",
        "/*",
        "** {======================================================",
        "** This is an implementation of loadlib for Windows",
        "** =======================================================",
        "*/",
        "static void *ll_load (const char *path) { return LoadLibraryA(path); }",
        "/* }====================================================== */",
        "#else",
        "static void *ll_load (const char *path) { return NULL; }",
        "#endif",
    ]);
    assert_eq!(c(&lua), lua);
    // A `\` ending a line inside a block comment still continues the
    // `#define` (jemalloc's tsd.h).
    let guarded = lines(&[
        "#ifndef GUARD_H",
        "#define GUARD_H",
        "#define O(n)\t\t\t\t\\",
        "static int n##_get(void) {\t\t\\",
        "\t/*\t\t\t\t\t\\",
        "\t * a comment inside the body\t\\",
        "\t */\t\t\t\t\t\\",
        "\treturn 0;\t\t\t\t\\",
        "}",
        "O(a)",
        "#endif",
    ]);
    assert_eq!(c(&guarded), guarded);
    let plain = "int g(void) {\n#define X 1\n    return X;\n}\n";
    assert_eq!(c(plain), plain);
}

#[test]
fn two_function_heads_keep_the_else_head_and_fragments_keep_their_only_branch() {
    // jq's main.c: `umain` for WIN32, `main` otherwise.
    let heads = lines(&[
        "#ifdef WIN32",
        "int umain(int argc, char* argv[]) {",
        "#else /*}*/",
        "int main(int argc, char* argv[]) {",
        "#endif",
        "  return run(argc, argv);",
        "}",
    ]);
    let out = c(&heads);
    let h: Vec<&str> = out.split('\n').collect();
    assert_eq!(
        h[1],
        " ".repeat("int umain(int argc, char* argv[]) {".len())
    );
    assert_eq!(h[3], "int main(int argc, char* argv[]) {");
    assert_eq!(h[0], "            ");
    // `#ifndef` is the inverse: its first branch is the default build.
    let inv = heads.replace("#ifdef WIN32", "#ifndef POSIX");
    assert_eq!(
        c(&inv).split('\n').nth(1),
        Some("int umain(int argc, char* argv[]) {")
    );
    // A directive right under the kept branch's own is a line of that branch.
    let with_includes = [
        "#if defined(FEATURE) && \\",
        "    defined(OTHER)",
        "#include \"feature.h\"",
        "int f(int x) {",
        "#else",
        "#include \"plain.h\"",
        "int g(int x) {",
        "#endif",
        "  return x;",
        "}",
    ];
    let out = c(&lines(&with_includes));
    let inc: Vec<&str> = out.split('\n').collect();
    assert_eq!(inc[1], " ".repeat(with_includes[1].len()));
    assert_eq!(inc[2], " ".repeat(with_includes[2].len()));
    assert_eq!(inc[5], "#include \"plain.h\"");
    assert_eq!(inc[6], "int g(int x) {");
    // A branch that is a fragment of an `if (…)` condition, or that opens
    // with `} else if`: directives blanked, the only branch kept.
    let frag = [
        "int check(op_t *h1, op_t *h4)",
        "{",
        "  if ((h1 == NULL)",
        "#if defined(STM32G474xx)",
        "      || (h4 == NULL)",
        "#endif",
        "     )",
        "  {",
        "    return 1;",
        "  }",
        "  if (",
        "#if !defined(USE_FLASH)",
        "      isEmpty(h1) ||",
        "#endif",
        "      strncasecmp(h1, \"rom\", 3) == 0) {",
        "    reboot(1);",
        "#if defined(USE_FLASH)",
        "  } else if (isEmpty(h1)) {",
        "    reboot(2);",
        "#endif",
        "  } else {",
        "    reboot(0);",
        "  }",
        "  return 0;",
        "}",
    ];
    let out = c(&lines(&frag));
    let f: Vec<&str> = out.split('\n').collect();
    assert_eq!(f[3], " ".repeat("#if defined(STM32G474xx)".len()));
    assert_eq!(f[4], "      || (h4 == NULL)");
    assert_eq!(f[5], "      ");
    assert_eq!(f[12], "      isEmpty(h1) ||");
    assert_eq!(f[17], "  } else if (isEmpty(h1)) {");
    assert_eq!(f[16], " ".repeat("#if defined(USE_FLASH)".len()));
}

// ---------------------------------------------------------------------------
// A C macro in statement position (upstream c-statement-macro-names, #3172,
// and extraction.test.ts, #1346)
// ---------------------------------------------------------------------------

#[test]
fn an_iterator_macro_keeps_its_name_and_its_block() {
    let src = lines(&[
        "static void walk(struct list *head) {",
        "\tlist_for_each_entry(pos, head, member) {",
        "\t\tuse(pos);",
        "\t}",
        "}",
        "",
    ]);
    let out = c(&src);
    assert!(out.contains("list_for_each_entry;"), "{out:?}");
    assert!(!out.contains("head, member"), "{out:?}");
    assert!(out.contains("use(pos);"), "{out:?}");
    for untouched in [
        // A real call statement ends with `;`.
        lines(&["void f(void) {", "\tdo_thing(a, b);", "}", ""]),
        // A column-0 `name(args) {` is an implicit-int function definition.
        lines(&["main(argc, argv)", "{", "\treturn 0;", "}", ""]),
        // Control-flow keywords are never macros.
        lines(&[
            "void g(int x) {",
            "\twhile (x) {",
            "\t\tx--;",
            "\t}",
            "}",
            "",
        ]),
        // A wrapped real call ends in `;`, a wrapped condition is keyword-led.
        "void f(void) {\n\tdo_thing(a,\n\t\t b);\n}\n".to_string(),
        "void g(int a) {\n\tif (check(a,\n\t\t  a)) {\n\t\tuse(a);\n\t}\n}\n".to_string(),
    ] {
        assert_eq!(c(&untouched), untouched);
    }
    let wrapped = lines(&[
        "static void walk(void *head) {",
        "\thlist_for_each_entry_rcu(p, head, hlist,",
        "\t\t\t\t lockdep_is_held(&kprobe_mutex)) {",
        "\t\tuse(p);",
        "\t}",
        "}",
        "",
    ]);
    let out = c(&wrapped);
    assert!(out.contains("hlist_for_each_entry_rcu;"), "{out:?}");
    assert!(!out.contains("lockdep_is_held"), "{out:?}");
    assert!(out.contains("use(p);"), "{out:?}");
}

#[test]
fn a_statement_macro_keeps_its_name_where_a_statement_stands() {
    let run = lines(&[
        "#define check_len(c) ((void)0)",
        "int h(int len) {",
        "    check_len(len != 0)",
        "    check_len(len != 1)",
        "    {",
        "        return len;",
        "    }",
        "}",
        "",
    ]);
    assert_eq!(count(&c(&run), "check_len;"), 2);
    let over_lines = lines(&[
        "#define EACH(a, b) for (;;)",
        "void f(int x, void *head) {",
        "    EACH(x,",
        "         head) {",
        "        x--;",
        "    }",
        "}",
        "void g(int x) {",
        "    if (x) {",
        "        EACH(x, 0) {",
        "            x--;",
        "        }",
        "    } else",
        "        EACH(x, 1) {",
        "            x++;",
        "        }",
        "    do",
        "        EACH(x, 2) {",
        "            x++;",
        "        }",
        "    while (x);",
        "out:",
        "    EACH(x, 3) {",
        "        x++;",
        "    }",
        "}",
        "",
    ]);
    let out = c(&over_lines);
    assert_eq!(count(&out, "EACH;"), 3, "{out:?}");
    assert!(c_parses_clean(&out), "{out:?}");
    let blocks = lines(&[
        "#define EACH(a) for (;;)",
        "int g(int x) {",
        "    if (x) {",
        "        x--;",
        "    } else {",
        "        EACH(x) {",
        "            x--;",
        "        }",
        "    }",
        "    do {",
        "        EACH(x) {",
        "            x--;",
        "        }",
        "    } while (x);",
        "    switch (x) {",
        "    case 1:",
        "        EACH(x) {",
        "            x--;",
        "        }",
        "        break;",
        "    }",
        "    return ({",
        "        EACH(x) {",
        "            x--;",
        "        }",
        "        x;",
        "    });",
        "}",
        "",
    ]);
    let out = c(&blocks);
    assert_eq!(count(&out, "EACH;"), 4, "{out:?}");
    assert!(c_parses_clean(&out), "{out:?}");
    // As the body of a control statement, whose `else` or `while` comes
    // after it, the call goes whole.
    let bodies = lines(&[
        "void g(int x) {",
        "    if (x)",
        "        EACH(x, 0) {",
        "            x--;",
        "        }",
        "    else",
        "        EACH(x, 1) {",
        "            x++;",
        "        }",
        "    do",
        "        EACH(x, 2) {",
        "            x++;",
        "        }",
        "    while (x);",
        "}",
        "",
    ]);
    let out = c(&bodies);
    assert!(!out.contains("EACH"), "{out:?}");
    assert!(c_parses_clean(&out), "{out:?}");
    // A branch of `#if` that leaves a brace open reads as no statement,
    // without losing the rest of the file.
    let open_branch = lines(&[
        "void f(int a) {",
        "#ifdef X",
        "    if (a) {",
        "#else",
        "    if (!a) {",
        "#endif",
        "        a--;",
        "    }",
        "}",
        "void g(int a) {",
        "    EACH(a) {",
        "        a--;",
        "    }",
        "}",
        "",
    ]);
    assert!(c(&open_branch).contains("    EACH;   {"));
}

#[test]
fn a_statement_macro_goes_whole_where_no_statement_can_stand() {
    for source in [
        lines(&[
            "static const int table[] = {",
            "    entry(a)",
            "    entry(b)",
            "    last",
            "};",
            "",
        ]),
        lines(&["struct s {", "    members(a)", "    int x;", "};", ""]),
        lines(&["enum e {", "    values(a)", "    last", "};", ""]),
        lines(&[
            "void f(void) {",
            "    int t[] = {",
            "        entry(a)",
            "        entry(b)",
            "        last",
            "    };",
            "    (void)t;",
            "}",
            "",
        ]),
        lines(&[
            "void f(void) {",
            "    OUTER(",
            "        inner(a)",
            "        inner(b)",
            "        last",
            "    );",
            "}",
            "",
        ]),
        lines(&[
            "int f(int a, int b) {",
            "    return a +",
            "        tail(a)",
            "        b;",
            "}",
            "",
        ]),
    ] {
        let out = c(&source);
        for kept in ["entry;", "members;", "values;", "inner;", "tail;"] {
            assert!(!out.contains(kept), "{kept}: {out:?}");
        }
        assert!(c_parses_clean(&out), "{out:?}");
    }
}

/// Upstream's case writes `ASSERT(2)` before `g();`, which the whole C
/// pre-parse blanks first as markup before a declaration; a lowercase macro
/// shows the statement rule.
#[test]
fn a_statement_macro_keeps_every_line_and_column_and_a_crlf_line_end() {
    let source = "void f(void) {\r\n    EACH(1) {\r\n    }\r\n    check(2)\r\n    g();\r\n}\r\n";
    assert_eq!(
        c(source),
        "void f(void) {\r\n    EACH;   {\r\n    }\r\n    check;  \r\n    g();\r\n}\r\n"
    );
}

// ---------------------------------------------------------------------------
// The whole pre-parse: offsets, line ends, text that is not ASCII
// ---------------------------------------------------------------------------

const C_EVERY_SHAPE: &str = "#include <glib/gtypes.h>\n\nG_BEGIN_DECLS\n\ntypedef CF_ENUM(int, Mode) {\n  ModeA,\n};\n\nATTR_FORMAT(1, 2)\nvoid log_line(const char *fmt, ...);\n\nvoid f(int id) {\n  if (id) {\n    a();\n  }\n#ifdef X\n  else if (id == 2) {\n    b();\n  }\n#endif\n  ATOMIC_BLOCK(PRIO) {\n    c();\n  }\n}\n\nG_END_DECLS\n";

#[test]
fn the_c_pre_parse_keeps_every_offset_through_the_whole_pipeline() {
    for source in [C_EVERY_SHAPE.to_string(), crlf(C_EVERY_SHAPE)] {
        let out = c(&source);
        for gone in [
            "G_BEGIN_DECLS",
            "G_END_DECLS",
            "CF_ENUM",
            "ATTR_FORMAT",
            "#ifdef X",
            "#endif",
            "ATOMIC_BLOCK(PRIO)",
        ] {
            assert!(!out.contains(gone), "{gone}: {out:?}");
        }
        assert!(out.contains("ATOMIC_BLOCK;"), "{out:?}");
        assert!(c_parses_clean(&out), "{out:?}");
    }
    // A line ended by `\r` alone breaks no line for the line rules: the text
    // is one line, and only its offsets are checked.
    c(&C_EVERY_SHAPE.replace('\n', "\r"));
}

#[test]
fn the_objc_pre_parse_keeps_every_offset_through_the_whole_pipeline() {
    let source = "#import <Foundation/Foundation.h>\nNS_ASSUME_NONNULL_BEGIN\ntypedef NS_OPTIONS(NSUInteger, Opts) {\n  OptsA = 1 << 0,\n};\nOF_SUBCLASSING_RESTRICTED\n@interface Foo : NSObject\n@end\nNS_ASSUME_NONNULL_END\n";
    for source in [source.to_string(), crlf(source)] {
        let out = objc(&source);
        for gone in [
            "NS_ASSUME_NONNULL_BEGIN",
            "NS_OPTIONS",
            "OF_SUBCLASSING_RESTRICTED",
            "NS_ASSUME_NONNULL_END",
        ] {
            assert!(!out.contains(gone), "{gone}: {out:?}");
        }
        assert!(
            !parses_with_errors(tree_sitter_objc::LANGUAGE.into(), &out),
            "{out:?}"
        );
    }
    objc(&source.replace('\n', "\r"));
}

/// A rewrite that would turn a character other than ASCII before code on
/// its line into spaces is not made: the spaces would move that code's
/// UTF-16 column.
#[test]
fn a_rewrite_that_would_move_a_utf16_column_is_not_made() {
    for source in [
        "void f(void) {\n    TEST_CONTEXT(\"Créer\") {\n        use();\n    }\n}\n",
        "typedef NS_ENUM(NSInteger /* é */, Mode) {\n  ModeA,\n};\n",
        "ATTR(\"é\") void die(void);\n",
    ] {
        assert_eq!(c(source), source);
    }
    // Spaces in place of a whole line, or of the text after which the line
    // holds no code, move no column.
    let tail = "void f(void) {\n    TEST(\"é\")\n    {\n        use();\n    }\n}\n";
    assert!(c(tail).contains("    TEST;"), "{:?}", c(tail));
}

// ---------------------------------------------------------------------------
// What the new rules leave alone
// ---------------------------------------------------------------------------

#[test]
fn macros_mid_statement_in_expressions_comments_and_strings_stay() {
    for source in [
        "int x = FOO_BAR(a) + 1;\n",
        "void f(void) {\n    if (CHECK_FLAG(x)) {\n        run();\n    }\n}\n",
        "int y = a\n    | SOME_FLAG\n    | OTHER;\n",
        "/* G_BEGIN_DECLS */\nint z;\n",
        "const char *s = \"typedef NS_ENUM(NSInteger, Name) {\";\n",
        "// list_for_each_entry(pos, head, member) {\nint w;\n",
        "#if X\nint a;\n#else\nint b;\n#endif\n",
    ] {
        assert_eq!(c(source), source, "{source:?}");
    }
}

/// A `.cu` file reads by the C++ rules: the CUDA corpus's
/// `DEFINE_FLASH_FORWARD_KERNEL(my_kernel, int n) {` stays as written.
#[test]
fn a_cuda_kernel_macro_reads_by_the_cpp_rules() {
    let kernel = "DEFINE_FLASH_FORWARD_KERNEL(my_kernel, int n) {\n    int i = n;\n}\n";
    assert_eq!(cpp(kernel, "kernel.cu"), kernel);
}
