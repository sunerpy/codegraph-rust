//! The C/C++ lanes' work budget: a sync whose lanes would do more work
//! than their budget allows for what they read stops telling a change's
//! references apart and re-resolves whole every C/C++ file the change may
//! reach. Each case makes the lanes pass their budget, so the sync goes
//! that way, and both drivers must still leave a fresh index: the files a
//! touched alias names (the names lane), a file writing only an alias of a
//! class that came or went (what the declared-type lane's closure joins), a
//! source whose same-stem header does, and the files whose sites the lane
//! was telling when the budget ran out. The CLI driver's sync logs its
//! lanes' budget at debug level on stderr, read to see that it was passed.
//!
//! Most cases pass the budget by a header in the same edit whose chain of
//! classes each gains its own method: each class's closure is the rest of
//! the chain. The site lane's pass it by a walker deep in namespaces.
//!
//! The lanes stop at their memory watermark as they do at their budget: the
//! last cases set it at nothing, for the CLI driver's process and on the
//! thread the watch driver's syncs run on, so the lanes stop at their first
//! reading of the memory, well within their budget.

use std::sync::LazyLock;

use codegraph_core::types::Language;

use super::{Case, Change, LastSyncs, run_case_observing};

/// The CLI driver's sync logs its lanes' work budget.
const DEBUG_LANES: &[(&str, &str)] = &[("RUST_LOG", "codegraph_watch::sync=debug")];

/// The classes of the chain each gaining a method.
const CHAIN: usize = 250;

fn chain(methods: bool) -> String {
    let method = |at: usize| {
        if methods {
            format!(" void M{at:06}() {{}}")
        } else {
            String::new()
        }
    };
    let mut text = format!(
        "namespace g {{\nstruct C000000 {{ void N();{} }};\n",
        method(0)
    );
    for at in 1..CHAIN {
        text.push_str(&format!(
            "struct C{at:06} : C{:06} {{ void N();{} }};\n",
            at - 1,
            method(at)
        ));
    }
    text.push_str("}  // namespace g\n");
    text
}

static CHAIN_BEFORE: LazyLock<String> = LazyLock::new(|| chain(false));
static CHAIN_AFTER: LazyLock<String> = LazyLock::new(|| chain(true));

/// Calls of `Iterator` and `Next` past the sync's retry by a name's tail.
static NOISE: LazyLock<String> = LazyLock::new(|| {
    let mut text = String::from("def noise():\n");
    for index in 0..600 {
        text.push_str(&format!("    o{index}.Iterator()\n    p{index}.Next()\n"));
    }
    text
});

const GLOBAL_ITERATOR: &str = "class Iterator {\n public:\n  void Next() {}\n};\n";
/// A class of the walker's type's name in `ns::inner` that lacks its method.
const INNER_ITERATOR: &str = "namespace ns {\nnamespace inner {\nclass Iterator {\n public:\n  void Prev() {}\n};\n}  // namespace inner\n}  // namespace ns\n";
const INNER_ALIAS: &str = "#include \"glob.h\"\nnamespace ns {\nnamespace inner {\ntypedef Iterator It;\n}  // namespace inner\n}  // namespace ns\n";
const WALK_THROUGH_THE_ALIAS: &str =
    "#include \"alias.h\"\nvoid Walk() {\n  ns::inner::It* it = nullptr;\n  it->Next();\n}\n";
const BOX_HEADER: &str = "#include \"alias.h\"\nclass Box {\n public:\n  void Walk();\n\n private:\n  ns::inner::It* it_;\n};\n";
const BOX_SOURCE: &str = "#include \"walk.h\"\nvoid Box::Walk() {\n  it_->Next();\n}\n";

/// `text` without its terminal colours (`ESC [ … m`), which the log's
/// fields are written in.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for c in chars.by_ref() {
                if c == 'm' {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// That the CLI driver's last sync passed its lanes' budget, in the lane
/// `lane` (1: the files and sites the lanes tell, 2: the sites of the
/// declared-type lane's files).
fn expect_budget_passed(name: &str, syncs: &LastSyncs<'_>, lane: u32) {
    let stderr = plain(syncs.cli_stderr);
    let line = stderr
        .lines()
        .rfind(|line| line.contains("C/C++ lanes' work budget"))
        .unwrap_or_else(|| panic!("[{name}] the sync logs no lanes' budget\n--- stderr\n{stderr}"));
    assert!(
        line.contains("spent=true"),
        "[{name}] the lanes stayed within their budget: {line}"
    );
    assert!(
        line.contains(&format!("spent_in={lane}")),
        "[{name}] the budget ran out in another lane: {line}"
    );
}

/// A class comes into `ns::inner` while a header's chain gains its methods,
/// and an unchanged `walk.cc` (with `walk_header` as `walk.h`) reaches it
/// through `It`, an alias another header writes in `ns::inner`: the class
/// lacks the `Next` `caller` calls, so the call reaches the global
/// `Iterator`'s no more. No node of the call's name comes and its edge
/// points into no changed file, so only the lanes reach it.
fn through_the_alias_gains(walk_header: Option<&'static str>, caller: &'static str) -> Case {
    let mut case = Case::new(Change::AddCompetitor, &[Language::Cpp, Language::Python])
        .file("glob.h", GLOBAL_ITERATOR)
        .file("alias.h", INNER_ALIAS)
        .file("noise.py", NOISE.as_str())
        .file("g.h", CHAIN_BEFORE.as_str());
    case = match walk_header {
        Some(header) => case.file("walk.h", header).file("walk.cc", BOX_SOURCE),
        None => case.file("walk.cc", WALK_THROUGH_THE_ALIAS),
    };
    case.write("ns/inner/iter2.h", INNER_ITERATOR)
        .write("g.h", CHAIN_AFTER.as_str())
        .edge_before(caller, "calls", "method Iterator::Next")
        .no_edge_after(caller, "calls", "method Iterator::Next")
}

/// [`through_the_alias_gains`] the other way: the class goes, as the chain
/// gains its methods, and the call reaches the global `Iterator`'s `Next`.
fn through_the_alias_loses(walk_header: Option<&'static str>, caller: &'static str) -> Case {
    let mut case = Case::new(Change::AddCompetitor, &[Language::Cpp, Language::Python])
        .file("glob.h", GLOBAL_ITERATOR)
        .file("alias.h", INNER_ALIAS)
        .file("noise.py", NOISE.as_str())
        .file("g.h", CHAIN_BEFORE.as_str())
        .file("ns/inner/iter2.h", INNER_ITERATOR);
    case = match walk_header {
        Some(header) => case.file("walk.h", header).file("walk.cc", BOX_SOURCE),
        None => case.file("walk.cc", WALK_THROUGH_THE_ALIAS),
    };
    case.remove("ns/inner/iter2.h")
        .write("g.h", CHAIN_AFTER.as_str())
        .no_edge_before(caller, "calls", "method Iterator::Next")
        .edge_after(caller, "calls", "method Iterator::Next")
}

#[test]
fn past_the_budget_a_file_writing_an_alias_of_a_class_that_comes_goes_whole() {
    let name = "past_the_budget_a_file_writing_an_alias_of_a_class_that_comes_goes_whole";
    let case = through_the_alias_gains(None, "function Walk");
    run_case_observing(name, &case, DEBUG_LANES, |syncs| {
        expect_budget_passed(name, syncs, 1);
    });
}

#[test]
fn past_the_budget_a_file_writing_an_alias_of_a_class_that_goes_goes_whole() {
    let name = "past_the_budget_a_file_writing_an_alias_of_a_class_that_goes_goes_whole";
    let case = through_the_alias_loses(None, "function Walk");
    run_case_observing(name, &case, DEBUG_LANES, |syncs| {
        expect_budget_passed(name, syncs, 1);
    });
}

#[test]
fn past_the_budget_a_source_whose_header_writes_an_alias_of_a_class_that_comes_goes_whole() {
    let name =
        "past_the_budget_a_source_whose_header_writes_an_alias_of_a_class_that_comes_goes_whole";
    let case = through_the_alias_gains(Some(BOX_HEADER), "method Box::Walk");
    run_case_observing(name, &case, DEBUG_LANES, |syncs| {
        expect_budget_passed(name, syncs, 1);
    });
}

#[test]
fn past_the_budget_a_source_whose_header_writes_an_alias_of_a_class_that_goes_goes_whole() {
    let name =
        "past_the_budget_a_source_whose_header_writes_an_alias_of_a_class_that_goes_goes_whole";
    let case = through_the_alias_loses(Some(BOX_HEADER), "method Box::Walk");
    run_case_observing(name, &case, DEBUG_LANES, |syncs| {
        expect_budget_passed(name, syncs, 1);
    });
}

const LISTS: &str = "namespace leveldb {\ntemplate <typename Key>\nclass SkipList {\n public:\n  void Insert(const Key& key) {}\n};\ntemplate <typename Key>\nclass OtherList {\n public:\n  void Insert(const Key& key) {}\n};\n}  // namespace leveldb\n";
const TABLE_ON_SKIPLIST: &str = "#include \"db/lists.h\"\nnamespace leveldb {\ntypedef SkipList<const char*> Table;\n}  // namespace leveldb\n";
const TABLE_ON_OTHERLIST: &str = "#include \"db/lists.h\"\nnamespace leveldb {\ntypedef OtherList<const char*> Table;\n}  // namespace leveldb\n";
const TABLE_USE: &str = "#include \"db/aliases.h\"\nnamespace leveldb {\nvoid Add(const char* buf) {\n  Table table;\n  table.Insert(buf);\n}\n}  // namespace leveldb\n";
const ADD: &str = "function leveldb::Add";

/// An alias of a header retargets from `from` to `to` (`was`, `now` the
/// methods the call of an unchanged source, which the header is no
/// same-stem header of, reaches) while another header's chain gains its
/// methods.
fn alias_retargets(
    from: &'static str,
    to: &'static str,
    was: &'static str,
    now: &'static str,
) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Cpp])
        .file("db/lists.h", LISTS)
        .file("db/aliases.h", from)
        .file("db/use.cc", TABLE_USE)
        .file("g.h", CHAIN_BEFORE.as_str())
        .write("db/aliases.h", to)
        .write("g.h", CHAIN_AFTER.as_str())
        .edge_before(ADD, "calls", was)
        .no_edge_before(ADD, "calls", now)
        .edge_after(ADD, "calls", now)
        .no_edge_after(ADD, "calls", was)
}

#[test]
fn past_the_budget_a_file_naming_a_retargeted_alias_goes_whole() {
    let name = "past_the_budget_a_file_naming_a_retargeted_alias_goes_whole";
    let case = alias_retargets(
        TABLE_ON_SKIPLIST,
        TABLE_ON_OTHERLIST,
        "method leveldb::SkipList::Insert",
        "method leveldb::OtherList::Insert",
    );
    run_case_observing(name, &case, DEBUG_LANES, |syncs| {
        expect_budget_passed(name, syncs, 1);
    });
}

#[test]
fn past_the_budget_a_file_naming_an_alias_retargeted_back_goes_whole() {
    let name = "past_the_budget_a_file_naming_an_alias_retargeted_back_goes_whole";
    let case = alias_retargets(
        TABLE_ON_OTHERLIST,
        TABLE_ON_SKIPLIST,
        "method leveldb::OtherList::Insert",
        "method leveldb::SkipList::Insert",
    );
    run_case_observing(name, &case, DEBUG_LANES, |syncs| {
        expect_budget_passed(name, syncs, 1);
    });
}

/// A walker 250 namespaces deep in `q` calling through `T*` in each of its
/// 1200 functions: the global `T` answers its calls, none while `q::T` is
/// there. Each site's lookups read the 250 scopes around it.
static DEEP_WALKER: LazyLock<String> = LazyLock::new(|| {
    let mut text = format!(
        "#include \"glob.h\"\n#include \"near.h\"\nnamespace {} {{\n",
        vec!["q"; 250].join("::")
    );
    for at in 0..1200 {
        text.push_str(&format!("void a{at}(){{T*b;b->Next();}}\n"));
    }
    text.push_str("}\n");
    text
});
static DEEP_CALLER: LazyLock<String> =
    LazyLock::new(|| format!("function {}::a0", vec!["q"; 250].join("::")));
const GLOBAL_T: &str = "class T { public: void Next() {} };\n";
/// A class nearer the walker than the global `T`, lacking its method.
const NEAR_T: &str = "namespace q {\nclass T { public: void Prev() {} };\n}  // namespace q\n";

/// Calls of `T` and `Next` past the sync's retry by a name's tail.
static T_NOISE: LazyLock<String> = LazyLock::new(|| {
    let mut text = String::from("def noise():\n");
    for index in 0..600 {
        text.push_str(&format!("    o{index}.T()\n    p{index}.Next()\n"));
    }
    text
});

/// `q::T` comes, nearer the walker than the global `T` and lacking its
/// `Next`: the lanes pass their budget telling the walker's sites, which
/// then go whole with the file, and the calls reach the global `T`'s `Next`
/// no more. No node of the calls' name comes and their edges point into no
/// changed file, so only the lanes reach them.
#[test]
fn past_the_budget_in_the_site_lane_its_files_go_whole_as_a_class_comes() {
    let name = "past_the_budget_in_the_site_lane_its_files_go_whole_as_a_class_comes";
    let case = Case::new(Change::AddCompetitor, &[Language::Cpp, Language::Python])
        .file("glob.h", GLOBAL_T)
        .file("near.h", "// none yet\n")
        .file("walk.cc", DEEP_WALKER.as_str())
        .file("noise.py", T_NOISE.as_str())
        .write("near.h", NEAR_T)
        .edge_before(DEEP_CALLER.as_str(), "calls", "method T::Next")
        .no_edge_after(DEEP_CALLER.as_str(), "calls", "method T::Next");
    run_case_observing(name, &case, DEBUG_LANES, |syncs| {
        expect_budget_passed(name, syncs, 2);
    });
}

/// [`past_the_budget_in_the_site_lane_its_files_go_whole_as_a_class_comes`]
/// the other way: `q::T` goes, and each call reaches the global `T::Next`.
#[test]
fn past_the_budget_in_the_site_lane_its_files_go_whole_as_a_class_goes() {
    let name = "past_the_budget_in_the_site_lane_its_files_go_whole_as_a_class_goes";
    let case = Case::new(Change::AddCompetitor, &[Language::Cpp, Language::Python])
        .file("glob.h", GLOBAL_T)
        .file("near.h", NEAR_T)
        .file("walk.cc", DEEP_WALKER.as_str())
        .file("noise.py", T_NOISE.as_str())
        .write("near.h", "// none now\n")
        .no_edge_before(DEEP_CALLER.as_str(), "calls", "method T::Next")
        .edge_after(DEEP_CALLER.as_str(), "calls", "method T::Next");
    run_case_observing(name, &case, DEBUG_LANES, |syncs| {
        expect_budget_passed(name, syncs, 2);
    });
}

/// The CLI driver's sync logs its lanes' budget, with their memory watermark
/// at nothing: the lanes stop at their first reading of the memory.
const PAST_THE_WATERMARK: &[(&str, &str)] = &[
    ("RUST_LOG", "codegraph_watch::sync=debug"),
    ("CODEGRAPH_TEST_CPP_LANE_WATERMARK", "0"),
];

/// The watch driver's lanes' memory watermark at nothing on this thread, the
/// one its syncs run on, for as long as it lives.
struct WatermarkAtNothing;

impl WatermarkAtNothing {
    fn set() -> Self {
        codegraph_watch::cpp_lane_hooks::set_memory_watermark(Some(0));
        Self
    }
}

impl Drop for WatermarkAtNothing {
    fn drop(&mut self) {
        codegraph_watch::cpp_lane_hooks::set_memory_watermark(None);
    }
}

/// That both drivers' last syncs stopped their lanes at the memory
/// watermark, in the lane telling the files and sites.
fn expect_watermark_passed(name: &str, syncs: &LastSyncs<'_>) {
    let stderr = plain(syncs.cli_stderr);
    let line = stderr
        .lines()
        .rfind(|line| line.contains("C/C++ lanes' work budget"))
        .unwrap_or_else(|| panic!("[{name}] the sync logs no lanes' budget\n--- stderr\n{stderr}"));
    for field in ["spent=true", "spent_in=1", "by_memory=true"] {
        assert!(
            line.contains(field),
            "[{name}] the CLI driver's lanes did not stop at the watermark ({field}): {line}"
        );
    }
    assert_eq!(
        codegraph_watch::cpp_lane_hooks::last_stopped_at_the_watermark(),
        Some(true),
        "[{name}] the watch driver's lanes did not stop at the watermark"
    );
}

/// A class comes into `ns::inner` (or goes) whose lack of the `Next` the
/// unchanged `walk.cc` calls it reaches through `It`, an alias another
/// header writes there, with no chain gaining methods: within their budget,
/// only the lanes' watermark stops them.
fn through_the_alias(comes: bool) -> Case {
    let case = Case::new(Change::AddCompetitor, &[Language::Cpp, Language::Python])
        .file("glob.h", GLOBAL_ITERATOR)
        .file("alias.h", INNER_ALIAS)
        .file("noise.py", NOISE.as_str())
        .file("walk.cc", WALK_THROUGH_THE_ALIAS);
    if comes {
        case.write("ns/inner/iter2.h", INNER_ITERATOR)
            .edge_before("function Walk", "calls", "method Iterator::Next")
            .no_edge_after("function Walk", "calls", "method Iterator::Next")
    } else {
        case.file("ns/inner/iter2.h", INNER_ITERATOR)
            .remove("ns/inner/iter2.h")
            .no_edge_before("function Walk", "calls", "method Iterator::Next")
            .edge_after("function Walk", "calls", "method Iterator::Next")
    }
}

#[test]
fn past_the_memory_watermark_a_file_writing_an_alias_of_a_class_that_comes_goes_whole() {
    let name = "past_the_memory_watermark_a_file_writing_an_alias_of_a_class_that_comes_goes_whole";
    let _watermark = WatermarkAtNothing::set();
    run_case_observing(
        name,
        &through_the_alias(true),
        PAST_THE_WATERMARK,
        |syncs| {
            expect_watermark_passed(name, syncs);
        },
    );
}

#[test]
fn past_the_memory_watermark_a_file_writing_an_alias_of_a_class_that_goes_goes_whole() {
    let name = "past_the_memory_watermark_a_file_writing_an_alias_of_a_class_that_goes_goes_whole";
    let _watermark = WatermarkAtNothing::set();
    run_case_observing(
        name,
        &through_the_alias(false),
        PAST_THE_WATERMARK,
        |syncs| {
            expect_watermark_passed(name, syncs);
        },
    );
}
