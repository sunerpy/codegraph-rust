//! C and Objective-C text the parser cannot read as written, indexed after a
//! pre-parse that keeps every offset (upstream `c-include-lone-macros`,
//! `c-macro-return-types`, `c-statement-macro-names`,
//! `objc-lone-macro-lines`, `foundation-enum-macros` and the damaged `#if`
//! group case of `extraction.test.ts`, v1.6.4): a macro alone on its line,
//! GLib's `G_BEGIN_DECLS` under an `#include <…>` and Objective-C's
//! `NS_ASSUME_NONNULL_BEGIN` above an `@interface`; Foundation's
//! `NS_ENUM`, `NS_OPTIONS` and `CF_ENUM`; a macro that is a C function's
//! return type; a C `#if` group whose branches are no whole statements; and
//! a C macro written before a block, whose name a function still uses.

use super::support::{Graph, NodeRow, Project};

/// `kind qualified_name` of every symbol of `file` (file and import nodes
/// aside), by line.
fn symbols(graph: &Graph, file: &str) -> Vec<String> {
    let mut nodes: Vec<&NodeRow> = graph
        .nodes
        .iter()
        .filter(|node| node.file_path == file && !matches!(node.kind.as_str(), "file" | "import"))
        .collect();
    nodes.sort_by(|a, b| (a.start_line, &a.qualified_name).cmp(&(b.start_line, &b.qualified_name)));
    nodes
        .iter()
        .map(|node| format!("{} {}", node.kind, node.qualified_name))
        .collect()
}

/// The one node `selector` matches.
#[track_caller]
fn one<'g>(graph: &'g Graph, selector: &str) -> &'g NodeRow {
    let found = graph.nodes_matching(selector);
    assert_eq!(found.len(), 1, "{selector}\n{}", graph.report());
    found[0]
}

/// `name@file` of every node a `calls` edge from `source` reaches, sorted.
fn callees(graph: &Graph, source: &str) -> Vec<String> {
    let from = &one(graph, source).id;
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| &edge.source == from && edge.kind == "calls")
        .filter_map(|edge| graph.node(&edge.target))
        .map(|target| format!("{}@{}", target.name, target.file_path))
        .collect();
    out.sort();
    out
}

/// The names of the nodes of `file` a `references` edge from `source`
/// reaches, sorted: the macros a function uses, by the value references
/// extraction writes.
fn references(graph: &Graph, source: &str) -> Vec<String> {
    let from = &one(graph, source).id;
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| &edge.source == from && edge.kind == "references")
        .filter_map(|edge| graph.node(&edge.target))
        .map(|target| target.name.clone())
        .collect();
    out.sort();
    out
}

/// The functions of `file` named after a token no function has: `if`, or a
/// parenthesized list.
#[track_caller]
fn assert_no_phantom_functions(graph: &Graph, file: &str) {
    let phantoms: Vec<String> = graph
        .nodes
        .iter()
        .filter(|node| node.file_path == file && node.kind == "function")
        .filter(|node| node.name == "if" || node.name.starts_with('('))
        .map(|node| {
            format!(
                "{} @{}:{}",
                node.qualified_name, node.file_path, node.start_line
            )
        })
        .collect();
    assert!(phantoms.is_empty(), "{phantoms:?}\n{}", graph.report());
}

fn lines(text: &[&str]) -> String {
    let mut out = text.join("\n");
    out.push('\n');
    out
}

fn crlf(text: &str) -> String {
    text.replace('\n', "\r\n")
}

/// The 1-based line of `text` that contains `needle` (or is exactly it,
/// with `exact`); exactly one must.
#[track_caller]
fn line_of(text: &str, needle: &str, exact: bool) -> i64 {
    let at: Vec<usize> = text
        .lines()
        .enumerate()
        .filter(|(_, line)| {
            if exact {
                *line == needle
            } else {
                line.contains(needle)
            }
        })
        .map(|(index, _)| index + 1)
        .collect();
    assert_eq!(at.len(), 1, "{needle:?} is on {} lines", at.len());
    at[0] as i64
}

const GLIB_HEADER: &[&str] = &[
    "#include <glib/gtypes.h>",
    "",
    "G_BEGIN_DECLS",
    "",
    "typedef struct _GBytes GBytes;",
    "typedef struct _GArray GArray;",
    "",
    "struct _GArray",
    "{",
    "  gchar *data;",
    "  guint len;",
    "};",
    "",
    "G_END_DECLS",
];

/// GLib's first declaration below `G_BEGIN_DECLS` under an `#include <…>`
/// is indexed, with LF and CRLF line ends: a directive ends at its own line.
#[test]
fn a_header_keeps_its_first_declaration_below_a_lone_macro() {
    let header = lines(GLIB_HEADER);
    let graph = Project::named("c-include-lone-macros")
        .file("glib/garray.h", &header)
        .file("glib/crlf/garray.h", &crlf(&header))
        .index();
    let graph = graph.graph();
    for file in ["glib/garray.h", "glib/crlf/garray.h"] {
        assert_eq!(
            symbols(graph, file),
            ["type_alias GBytes", "type_alias GArray", "struct _GArray"],
            "{file}\n{}",
            graph.report()
        );
    }
}

/// The issue's reproduction, then shapes around it (upstream #2773).
const LIB_C: &[&str] = &[
    "#define EXPORT(type) type",
    "#define ATTR_FORMAT(a, b)",
    "#define ATTR(x)",
    "#define REDIS_NO_SANITIZE(s)",
    "",
    "EXPORT(char *) make_name(int id)",
    "{",
    "    return id > 0 ? \"named\" : \"anonymous\";",
    "}",
    "",
    "EXPORT(int) version(void)",
    "{",
    "    return 3;",
    "}",
    "",
    "/* GNU style: the name on its own line. */",
    "EXPORT(const char *)",
    "label_for(int id)",
    "{",
    "    return id ? \"x\" : \"y\";",
    "}",
    "",
    "EXPORT(int) checked_sum(int a, int b) __attribute__((warn_unused_result));",
    "EXPORT(int) checked_sum(int a, int b)",
    "{",
    "    return a + b;",
    "}",
    "",
    "ATTR_FORMAT(1, 2)",
    "void log_line(const char *fmt, ...)",
    "{",
    "}",
    "",
    "REDIS_NO_SANITIZE(\"bounds\")",
    "int key_slot(const char *key)",
    "{",
    "    return key[0];",
    "}",
    "",
    "unsigned long",
    "ATTR(pure)",
    "usable_size(const void *ptr)",
    "{",
    "    return ptr != 0;",
    "}",
    "",
    "int caller(void)",
    "{",
    "    log_line(\"%d\", version());",
    "    return make_name(1) != 0 && usable_size(0) && label_for(2) && checked_sum(1, 2) && key_slot(\"k\");",
    "}",
];

/// libgit2's header shape: prototypes after a lone macro line and after a
/// doc comment.
const API_H: &[&str] = &[
    "#ifndef API_H",
    "#define API_H",
    "#define GIT_EXTERN(type) extern type",
    "#define GIT_BEGIN_DECL",
    "GIT_BEGIN_DECL",
    "",
    "GIT_EXTERN(int) git_blob_dup(int **out, int *source);",
    "",
    "/** Looks the name up. */",
    "GIT_EXTERN(const char *) git_name(int id);",
    "#endif",
];

const API_C: &[&str] = &[
    "#include \"api.h\"",
    "int git_blob_dup(int **out, int *source) { *out = source; return 0; }",
    "const char *git_name(int id) { return id ? \"a\" : \"b\"; }",
    "int use_api(void) { int *p = 0; return git_blob_dup(&p, 0) + (git_name(1) != 0); }",
];

/// A C function whose return type is a macro call is indexed on its line,
/// and its callers reach it; markup above a definition is still blanked; a
/// header prototype declares its function and is no call from the header.
#[test]
fn a_c_function_whose_return_type_is_a_macro_call_is_indexed() {
    let lib = lines(LIB_C);
    let indexed = Project::named("c-macro-return-types")
        .file("lib.c", &lib)
        .file("api.h", &lines(API_H))
        .file("api.c", &lines(API_C))
        .index();
    let graph = indexed.graph();
    let mut functions: Vec<String> = graph
        .nodes
        .iter()
        .filter(|node| node.file_path == "lib.c" && node.kind == "function")
        .map(|node| format!("{}@{}", node.name, node.start_line))
        .collect();
    functions.sort();
    let mut want = vec![
        format!("caller@{}", line_of(&lib, "int caller(void)", false)),
        format!(
            "checked_sum@{}",
            line_of(&lib, "EXPORT(int) checked_sum(int a, int b)", true)
        ),
        format!("key_slot@{}", line_of(&lib, "int key_slot(", false)),
        format!("label_for@{}", line_of(&lib, "EXPORT(const char *)", false)),
        format!("log_line@{}", line_of(&lib, "void log_line(", false)),
        format!("make_name@{}", line_of(&lib, "make_name(int id)", false)),
        format!("usable_size@{}", line_of(&lib, "unsigned long", false)),
        format!(
            "version@{}",
            line_of(&lib, "EXPORT(int) version(void)", false)
        ),
    ];
    want.sort();
    assert_eq!(functions, want, "{}", graph.report());
    assert_eq!(
        callees(graph, "function caller"),
        [
            "checked_sum@lib.c",
            "key_slot@lib.c",
            "label_for@lib.c",
            "log_line@lib.c",
            "make_name@lib.c",
            "usable_size@lib.c",
            "version@lib.c",
        ],
        "{}",
        graph.report()
    );
    // Markup is no call from the file either.
    for markup in ["ATTR_FORMAT", "REDIS_NO_SANITIZE"] {
        assert!(
            graph
                .unresolved_matching("file:lib.c", "calls", markup)
                .is_empty(),
            "{markup}\n{}",
            graph.report()
        );
    }
    let header = one(graph, "file:api.h");
    assert!(
        graph
            .edges
            .iter()
            .all(|edge| !(edge.source == header.id && edge.kind == "calls")),
        "{}",
        graph.report()
    );
    assert_eq!(
        callees(graph, "function use_api"),
        ["git_blob_dup@api.c", "git_name@api.c"],
        "{}",
        graph.report()
    );
}

/// A C macro used as a statement, with a block or the next statement where
/// its `;` would be, is still used by the function that writes it; where no
/// statement can stand it is gone whole; and the shapes that read as K&R
/// functions named after the macro's arguments are gone.
#[test]
fn a_c_statement_macro_is_still_used_by_its_function() {
    let indexed = Project::named("c-statement-macro-names")
        .file(
            "c1.c",
            &lines(&[
                "#define TEST_CONTEXT(context) printf(\"%s\", context);",
                "int use(const char *s);",
                "int mstrTest(void) {",
                "    TEST_CONTEXT(\"Create simple short mstr\") {",
                "        use(\"foo\");",
                "    }",
                "    return 0;",
                "}",
            ]),
        )
        .file(
            "c2.c",
            &lines(&[
                "#define XXH_ASSERT(c) ((void)0)",
                "int h(int len) {",
                "    int a = len;",
                "    XXH_ASSERT(a != 0)",
                "    {   int b = a;",
                "        return b;",
                "    }",
                "}",
            ]),
        )
        .file(
            "c3.c",
            &lines(&[
                "#define check_len(c) ((void)0)",
                "int h3(int len) {",
                "    check_len(len != 0)",
                "    check_len(len != 1)",
                "    {",
                "        return len;",
                "    }",
                "}",
            ]),
        )
        .file(
            "c4.c",
            &lines(&[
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
            ]),
        )
        .file(
            "c5.c",
            &lines(&[
                "#define EACH(a) for (;;)",
                "int g5(int x) {",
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
            ]),
        )
        .file(
            "c6.c",
            &lines(&[
                "void f6(int a) {",
                "#ifdef X",
                "    if (a) {",
                "#else",
                "    if (!a) {",
                "#endif",
                "        a--;",
                "    }",
                "}",
                "void g6(int a) {",
                "    EACH(a) {",
                "        a--;",
                "    }",
                "}",
            ]),
        )
        .file(
            "table.c",
            &lines(&[
                "static const int table[] = {",
                "    entry(a)",
                "    entry(b)",
                "    last",
                "};",
            ]),
        )
        .file(
            "init.c",
            &lines(&[
                "void f7(void) {",
                "    int t[] = {",
                "        entry(a)",
                "        entry(b)",
                "        last",
                "    };",
                "    (void)t;",
                "}",
            ]),
        )
        .file(
            "outer.c",
            &lines(&[
                "void f8(void) {",
                "    OUTER(",
                "        inner(a)",
                "        inner(b)",
                "        last",
                "    );",
                "}",
            ]),
        )
        .file(
            "tail.c",
            &lines(&[
                "int f9(int a, int b) {",
                "    return a +",
                "        tail(a)",
                "        b;",
                "}",
            ]),
        )
        .index();
    let graph = indexed.graph();
    assert_eq!(references(graph, "function mstrTest"), ["TEST_CONTEXT"]);
    graph.assert_unresolved("function mstrTest", "calls", "use");
    assert_eq!(references(graph, "function h"), ["XXH_ASSERT"]);
    assert_eq!(references(graph, "function h3"), ["check_len"]);
    assert_eq!(references(graph, "function f @c4.c"), ["EACH"]);
    assert_eq!(references(graph, "function g @c4.c"), ["EACH"]);
    assert_eq!(references(graph, "function g5"), ["EACH"]);
    for file in ["c1.c", "c2.c", "c3.c", "c4.c", "c5.c", "c6.c"] {
        assert_no_phantom_functions(graph, file);
    }
    one(graph, "function f6");
    one(graph, "function g6");
    // Where no statement can stand, no call is left of the macro.
    for name in ["entry", "inner", "tail"] {
        assert!(
            graph
                .unresolved
                .iter()
                .all(|reference| reference.reference_name != name),
            "{name}\n{}",
            graph.report()
        );
    }
}

const SD_HEADER: &[&str] = &[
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
];

/// An Objective-C macro alone on its line no longer swallows the `typedef`
/// or the `@interface` below it, with LF and CRLF line ends; a message to
/// `super` from a class an attribute macro opens reaches its superclass.
#[test]
fn an_objc_lone_macro_no_longer_hides_the_declaration_below_it() {
    let header = lines(SD_HEADER);
    let indexed = Project::named("objc-lone-macro-lines")
        .file("src/SDImageCache.h", &header)
        .file("src/crlf/SDImageCache.h", &crlf(&header))
        .file(
            "src/KSInstallation.h",
            &lines(&[
                "#import <Foundation/Foundation.h>",
                "",
                "NS_ASSUME_NONNULL_BEGIN",
                "",
                "@interface KSInstallation : NSObject",
                "- (BOOL)validate;",
                "@end",
                "",
                "NS_ASSUME_NONNULL_END",
            ]),
        )
        .file(
            "src/KSInstallation.m",
            &lines(&[
                "#import \"KSInstallation.h\"",
                "",
                "@implementation KSInstallation",
                "- (BOOL)validate",
                "{",
                "\treturn YES;",
                "}",
                "@end",
            ]),
        )
        .file(
            "src/KSStandardInstallation.h",
            &lines(&[
                "#import <Foundation/Foundation.h>",
                "#import \"KSInstallation.h\"",
                "",
                "NS_ASSUME_NONNULL_BEGIN",
                "",
                "NS_SWIFT_NAME(StandardInstallation)",
                "@interface KSStandardInstallation : KSInstallation",
                "@end",
                "",
                "NS_ASSUME_NONNULL_END",
            ]),
        )
        .file(
            "src/KSStandardInstallation.m",
            &lines(&[
                "#import \"KSStandardInstallation.h\"",
                "",
                "@implementation KSStandardInstallation",
                "- (BOOL)validate",
                "{",
                "\treturn [super validate];",
                "}",
                "@end",
            ]),
        )
        .index();
    let graph = indexed.graph();
    for file in ["src/SDImageCache.h", "src/crlf/SDImageCache.h"] {
        assert_eq!(
            symbols(graph, file),
            [
                "struct SDImageSize",
                "class SDImageCache",
                "property SDImageCache::limit"
            ],
            "{file}\n{}",
            graph.report()
        );
        let selector = format!("class SDImageCache @{file}");
        graph.assert_unresolved(&selector, "extends", "NSObject");
        graph.assert_unresolved(&selector, "implements", "NSCacheDelegate");
    }
    one(graph, "class KSInstallation @src/KSInstallation.h");
    let mut classes: Vec<&str> = graph
        .nodes_named("class", "KSStandardInstallation")
        .iter()
        .map(|node| node.file_path.as_str())
        .collect();
    classes.sort();
    assert_eq!(
        classes,
        [
            "src/KSStandardInstallation.h",
            "src/KSStandardInstallation.m"
        ],
        "{}",
        graph.report()
    );
    assert_eq!(
        callees(graph, "method KSStandardInstallation::validate"),
        ["validate@src/KSInstallation.m"],
        "{}",
        graph.report()
    );
}

const SD_DEFINES: &[&str] = &[
    "#import <Foundation/Foundation.h>",
    "",
    "/// Where an image came from.",
    "typedef NS_ENUM(NSInteger, SDImageCacheType) {",
    "    SDImageCacheTypeNone,",
    "    SDImageCacheTypeDisk,",
    "};",
    "",
    "typedef NS_OPTIONS(NSUInteger, SDWebImageOptions) {",
    "    SDWebImageRetryFailed = 1 << 0,",
    "};",
    "",
    "typedef NS_ERROR_ENUM(SDWebImageErrorDomain, SDWebImageError) {",
    "    SDWebImageErrorInvalidURL = 1000,",
    "};",
    "",
    "typedef NS_ENUM(NSInteger, SDForwardDeclared);",
    "",
    "@interface SDImageCache : NSObject",
    "@end",
];

const KS_MONITOR: &[&str] = &[
    "#include <CoreFoundation/CoreFoundation.h>",
    "",
    "typedef CF_ENUM(CFIndex, KSCrashMonitorType) {",
    "    KSCrashMonitorTypeNone = 0,",
    "    KSCrashMonitorTypeSignal = 1,",
    "} CF_SWIFT_NAME(CrashMonitorType);",
];

const RCT_SCHEDULER: &[&str] = &[
    "#include <memory>",
    "",
    "namespace facebook { class Report {}; }",
    "",
    "typedef NS_ENUM(NSInteger, RCTSchedulerMode) {",
    "    RCTSchedulerModeSync,",
    "};",
];

/// Foundation's enum macros declare enums and their values in Objective-C,
/// C and C++ headers, with LF and CRLF line ends.
#[test]
fn foundation_enum_macros_declare_enums_and_their_values() {
    let mut project = Project::named("foundation-enum-macros");
    for (dir, eol) in [("lf", "\n"), ("crlf", "\r\n")] {
        let text = |lines_of: &[&str]| lines(lines_of).replace('\n', eol);
        project = project
            .file(&format!("{dir}/SDImageCacheDefine.h"), &text(SD_DEFINES))
            .file(&format!("{dir}/KSCrashMonitorType.h"), &text(KS_MONITOR))
            .file(&format!("{dir}/RCTScheduler.hpp"), &text(RCT_SCHEDULER));
    }
    let indexed = project.index();
    let graph = indexed.graph();
    for dir in ["lf", "crlf"] {
        let objc = format!("{dir}/SDImageCacheDefine.h");
        assert_eq!(
            symbols(graph, &objc),
            [
                "enum SDImageCacheType",
                "enum_member SDImageCacheType::SDImageCacheTypeNone",
                "enum_member SDImageCacheType::SDImageCacheTypeDisk",
                "enum SDWebImageOptions",
                "enum_member SDWebImageOptions::SDWebImageRetryFailed",
                "enum SDWebImageError",
                "enum_member SDWebImageError::SDWebImageErrorInvalidURL",
                "class SDImageCache",
            ],
            "{objc}\n{}",
            graph.report()
        );
        assert_eq!(
            one(graph, &format!("enum SDImageCacheType @{objc}"))
                .docstring
                .as_deref(),
            Some("Where an image came from."),
            "{}",
            graph.report()
        );
        assert_eq!(
            symbols(graph, &format!("{dir}/KSCrashMonitorType.h")),
            [
                "enum KSCrashMonitorType",
                "enum_member KSCrashMonitorType::KSCrashMonitorTypeNone",
                "enum_member KSCrashMonitorType::KSCrashMonitorTypeSignal",
            ],
            "{}",
            graph.report()
        );
        assert_eq!(
            symbols(graph, &format!("{dir}/RCTScheduler.hpp")),
            [
                "class facebook::Report",
                "enum RCTSchedulerMode",
                "enum_member RCTSchedulerMode::RCTSchedulerModeSync",
            ],
            "{}",
            graph.report()
        );
    }
}

/// A C `#if` group whose branch begins with `else`, and a block macro in
/// capitals, no longer turn into functions named `if` or after the macro's
/// arguments (upstream `extraction.test.ts`, `cbd9817f`); with the unit
/// cases' sources indexed as files, each call stays in the function that
/// makes it.
#[test]
fn a_damaged_if_group_no_longer_files_the_rest_under_a_phantom_function() {
    let indexed = Project::named("c-damaged-if-groups")
        .file(
            "current.c",
            &lines(&[
                "void currentMeterRead(int id, meter_t *meter)",
                "{",
                "    if (id == 1) {",
                "        adcRead(meter);",
                "    }",
                "#ifdef USE_VIRTUAL",
                "    else if (id == 2) {",
                "        virtualRead(meter);",
                "    }",
                "#endif",
                "    else {",
                "        resetMeter(meter);",
                "    }",
                "}",
                "",
                "static bool markBusy(void)",
                "{",
                "    ATOMIC_BLOCK(NVIC_PRIO_MAX) {",
                "        busy = true;",
                "    }",
                "    return true;",
                "}",
                "",
                "int after(void)",
                "{",
                "    return 1;",
                "}",
            ]),
        )
        .file(
            "groups.c",
            &lines(&[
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
                "}",
                "#if 0",
                "void dead(void) {",
                "#else",
                "void live(void) {",
                "#endif",
                "}",
            ]),
        )
        .file(
            "frag.c",
            &lines(&[
                "int check(op_t *h1, op_t *h4)",
                "{",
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
                "",
                "int tail_fn(void) { return 2; }",
            ]),
        )
        .file(
            "heads.c",
            &lines(&[
                "#ifdef WIN32",
                "int umain(int argc, char* argv[]) {",
                "#else /*}*/",
                "int main(int argc, char* argv[]) {",
                "#endif",
                "  return run(argc, argv);",
                "}",
            ]),
        )
        .index();
    let graph = indexed.graph();
    let mut functions: Vec<&str> = graph
        .nodes
        .iter()
        .filter(|node| node.file_path == "current.c" && node.kind == "function")
        .map(|node| node.name.as_str())
        .collect();
    functions.sort();
    assert_eq!(
        functions,
        ["after", "currentMeterRead", "markBusy"],
        "{}",
        graph.report()
    );
    assert_eq!(one(graph, "function currentMeterRead").end_line, 14);
    let busy = one(graph, "function markBusy");
    assert_eq!(
        (busy.qualified_name.as_str(), busy.end_line),
        ("markBusy", 22)
    );
    let after = one(graph, "function after");
    assert_eq!(
        (after.qualified_name.as_str(), after.start_line),
        ("after", 24)
    );
    for (from, call) in [
        ("function currentMeterRead", "virtualRead"),
        ("function f", "b"),
        ("function f", "c"),
        ("function check", "reboot"),
    ] {
        graph.assert_unresolved(from, "calls", call);
    }
    for file in ["current.c", "groups.c", "frag.c", "heads.c"] {
        assert_no_phantom_functions(graph, file);
    }
    one(graph, "function live");
    one(graph, "function main");
    one(graph, "function tail_fn");
    assert!(
        graph.nodes_named("function", "dead").is_empty(),
        "{}",
        graph.report()
    );
    assert!(
        graph.nodes_named("function", "umain").is_empty(),
        "{}",
        graph.report()
    );
}

/// The Objective-C header of the B plan's research probe (`objc1`): a
/// protocol and a class below `NS_ASSUME_NONNULL_BEGIN`, and an `NS_ENUM`.
#[test]
fn an_objc_header_under_nonnull_macros_keeps_its_protocol_class_and_enum() {
    let indexed = Project::named("objc-nonnull-header")
        .file(
            "Foo.h",
            &lines(&[
                "#import <Foundation/Foundation.h>",
                "NS_ASSUME_NONNULL_BEGIN",
                "@protocol Runnable",
                "- (void)run;",
                "@end",
                "@interface Foo : NSObject <Runnable>",
                "@end",
                "NS_ASSUME_NONNULL_END",
                "typedef NS_ENUM(NSInteger, CacheType) {",
                "  CacheTypeNone,",
                "  CacheTypeDisk",
                "};",
            ]),
        )
        .file(
            "Foo.m",
            &lines(&[
                "#import \"Foo.h\"",
                "@implementation Foo",
                "- (void)run {}",
                "@end",
            ]),
        )
        .index();
    let graph = indexed.graph();
    assert_eq!(
        symbols(graph, "Foo.h"),
        [
            "protocol Runnable",
            "class Foo",
            "enum CacheType",
            "enum_member CacheType::CacheTypeNone",
            "enum_member CacheType::CacheTypeDisk",
        ],
        "{}",
        graph.report()
    );
    graph.assert_edge("class Foo @Foo.h", "implements", "protocol Runnable", None);
}
