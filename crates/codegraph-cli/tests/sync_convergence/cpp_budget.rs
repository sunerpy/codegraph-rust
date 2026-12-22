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
//! the chain.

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
const INNER_ITERATOR: &str = "namespace ns {\nnamespace inner {\nclass Iterator {\n public:\n  void Next() {}\n};\n}  // namespace inner\n}  // namespace ns\n";
const INNER_ALIAS: &str = "#include \"glob.h\"\nnamespace ns {\nnamespace inner {\ntypedef Iterator It;\n}  // namespace inner\n}  // namespace ns\n";
const WALK_THROUGH_THE_ALIAS: &str =
    "#include \"alias.h\"\nvoid Walk() {\n  ns::inner::It* it = nullptr;\n  it->Next();\n}\n";
const BOX_HEADER: &str = "#include \"alias.h\"\nclass Box {\n public:\n  void Walk();\n\n private:\n  ns::inner::It* it_;\n};\n";
const BOX_SOURCE: &str = "#include \"walk.h\"\nvoid Box::Walk() {\n  it_->Next();\n}\n";

/// That the CLI driver's last sync passed its lanes' budget, in the lane
/// `lane` (1: the files, 2: the sites) when given.
fn expect_budget_passed(name: &str, syncs: &LastSyncs<'_>, lane: Option<u32>) {
    let line = syncs
        .cli_stderr
        .lines()
        .rfind(|line| line.contains("C/C++ lanes' work budget"))
        .unwrap_or_else(|| {
            panic!(
                "[{name}] the sync logs no lanes' budget\n--- stderr\n{}",
                syncs.cli_stderr
            )
        });
    assert!(
        line.contains("spent=true"),
        "[{name}] the lanes stayed within their budget: {line}"
    );
    if let Some(lane) = lane {
        assert!(
            line.contains(&format!("spent_in={lane}")),
            "[{name}] the budget ran out in another lane: {line}"
        );
    }
}

/// A class comes into `ns::inner` while a header's chain gains its methods,
/// and an unchanged `walk.cc` (with `walk_header` as `walk.h`) reaches it
/// through `It`, an alias another header writes in `ns::inner`: `caller`'s
/// call reaches the class's `Next`, no longer the global `Iterator`'s.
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
        .edge_after(caller, "calls", "method ns::inner::Iterator::Next")
        .no_edge_after(caller, "calls", "method Iterator::Next")
}

/// [`through_the_alias_gains`] the other way: the class goes, as the chain
/// gains its methods.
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
        .edge_before(caller, "calls", "method ns::inner::Iterator::Next")
        .no_edge_before(caller, "calls", "method Iterator::Next")
        .edge_after(caller, "calls", "method Iterator::Next")
}

#[test]
fn past_the_budget_a_file_writing_an_alias_of_a_class_that_comes_goes_whole() {
    let name = "past_the_budget_a_file_writing_an_alias_of_a_class_that_comes_goes_whole";
    let case = through_the_alias_gains(None, "function Walk");
    run_case_observing(name, &case, DEBUG_LANES, |syncs| {
        expect_budget_passed(name, syncs, Some(1));
    });
}

#[test]
fn past_the_budget_a_file_writing_an_alias_of_a_class_that_goes_goes_whole() {
    let name = "past_the_budget_a_file_writing_an_alias_of_a_class_that_goes_goes_whole";
    let case = through_the_alias_loses(None, "function Walk");
    run_case_observing(name, &case, DEBUG_LANES, |syncs| {
        expect_budget_passed(name, syncs, Some(1));
    });
}

#[test]
fn past_the_budget_a_source_whose_header_writes_an_alias_of_a_class_that_comes_goes_whole() {
    let name =
        "past_the_budget_a_source_whose_header_writes_an_alias_of_a_class_that_comes_goes_whole";
    let case = through_the_alias_gains(Some(BOX_HEADER), "method Box::Walk");
    run_case_observing(name, &case, DEBUG_LANES, |syncs| {
        expect_budget_passed(name, syncs, Some(1));
    });
}

#[test]
fn past_the_budget_a_source_whose_header_writes_an_alias_of_a_class_that_goes_goes_whole() {
    let name =
        "past_the_budget_a_source_whose_header_writes_an_alias_of_a_class_that_goes_goes_whole";
    let case = through_the_alias_loses(Some(BOX_HEADER), "method Box::Walk");
    run_case_observing(name, &case, DEBUG_LANES, |syncs| {
        expect_budget_passed(name, syncs, Some(1));
    });
}

const LISTS: &str = "namespace leveldb {\ntemplate <typename Key>\nclass SkipList {\n public:\n  void Insert(const Key& key) {}\n};\ntemplate <typename Key>\nclass OtherList {\n public:\n  void Insert(const Key& key) {}\n};\n}  // namespace leveldb\n";
const MEMTABLE_ON_SKIPLIST: &str = "#include \"db/lists.h\"\nnamespace leveldb {\nclass MemTable {\n public:\n  void Add(const char* buf);\n private:\n  typedef SkipList<const char*> Table;\n  Table table_;\n};\n}  // namespace leveldb\n";
const MEMTABLE_ON_OTHERLIST: &str = "#include \"db/lists.h\"\nnamespace leveldb {\nclass MemTable {\n public:\n  void Add(const char* buf);\n private:\n  typedef OtherList<const char*> Table;\n  Table table_;\n};\n}  // namespace leveldb\n";
const MEMTABLE_SOURCE: &str = "#include \"db/memtable.h\"\nnamespace leveldb {\nvoid MemTable::Add(const char* buf) {\n  table_.Insert(buf);\n}\n}  // namespace leveldb\n";
const ADD: &str = "method leveldb::MemTable::Add @db/memtable.cc";

/// An alias of a header retargets from `from` to `to` (`was`, `now` the
/// methods the unchanged source's call reaches) while another header's
/// chain gains its methods.
fn alias_retargets(
    from: &'static str,
    to: &'static str,
    was: &'static str,
    now: &'static str,
) -> Case {
    Case::new(Change::ReexportEdit, &[Language::Cpp])
        .file("db/lists.h", LISTS)
        .file("db/memtable.h", from)
        .file("db/memtable.cc", MEMTABLE_SOURCE)
        .file("g.h", CHAIN_BEFORE.as_str())
        .write("db/memtable.h", to)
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
        MEMTABLE_ON_SKIPLIST,
        MEMTABLE_ON_OTHERLIST,
        "method leveldb::SkipList::Insert",
        "method leveldb::OtherList::Insert",
    );
    run_case_observing(name, &case, DEBUG_LANES, |syncs| {
        expect_budget_passed(name, syncs, Some(1));
    });
}

#[test]
fn past_the_budget_a_file_naming_an_alias_retargeted_back_goes_whole() {
    let name = "past_the_budget_a_file_naming_an_alias_retargeted_back_goes_whole";
    let case = alias_retargets(
        MEMTABLE_ON_OTHERLIST,
        MEMTABLE_ON_SKIPLIST,
        "method leveldb::OtherList::Insert",
        "method leveldb::SkipList::Insert",
    );
    run_case_observing(name, &case, DEBUG_LANES, |syncs| {
        expect_budget_passed(name, syncs, Some(1));
    });
}

/// 250 segments: the scopes a site's lookups read, each once.
fn deep(segment: &str) -> String {
    vec![segment; 250].join("::")
}

static DEEP_CLASS: LazyLock<String> = LazyLock::new(|| {
    format!(
        "namespace {} {{\nclass T {{ public: void Next() {{}} }};\n}}\n",
        deep("a")
    )
});

/// A walker of `functions` functions in a namespace of 250 segments, each
/// declaring a `T*` and calling it.
fn deep_walker(functions: usize) -> String {
    let mut text = format!("#include \"deep.h\"\nnamespace {} {{\n", deep("q"));
    for at in 0..functions {
        text.push_str(&format!(
            "void W{at:06}() {{ T* it = nullptr; it->Next(); }}\n"
        ));
    }
    text.push_str("}\n");
    text
}

static DEEP_WALKER_SMALL: LazyLock<String> = LazyLock::new(|| deep_walker(400));
static DEEP_WALKER_LARGE: LazyLock<String> = LazyLock::new(|| deep_walker(1400));
static DEEP_CALLER: LazyLock<String> = LazyLock::new(|| format!("function {}::W000000", deep("q")));
static DEEP_NEXT: LazyLock<String> = LazyLock::new(|| format!("method {}::T::Next", deep("a")));

/// A class `T` comes 250 namespaces deep, and a walker 250 namespaces deep
/// elsewhere calls through `T*` in each of its functions: each site's
/// lookups read the scopes around it, so the lanes pass their budget while
/// telling the walker's sites, which then go whole with the file.
#[test]
fn past_the_budget_in_the_site_lane_its_files_go_whole_as_a_class_comes() {
    let name = "past_the_budget_in_the_site_lane_its_files_go_whole_as_a_class_comes";
    let case = Case::new(Change::AddCompetitor, &[Language::Cpp])
        .file("deep.h", "// none yet\n")
        .file("walk.cc", DEEP_WALKER_SMALL.as_str())
        .write("deep.h", DEEP_CLASS.as_str())
        .edge_after(DEEP_CALLER.as_str(), "calls", DEEP_NEXT.as_str());
    run_case_observing(name, &case, DEBUG_LANES, |syncs| {
        expect_budget_passed(name, syncs, Some(2));
    });
}

/// [`past_the_budget_in_the_site_lane_its_files_go_whole_as_a_class_comes`]
/// the other way, over a larger walker: the class goes.
#[test]
fn past_the_budget_in_the_site_lane_its_files_go_whole_as_a_class_goes() {
    let name = "past_the_budget_in_the_site_lane_its_files_go_whole_as_a_class_goes";
    let case = Case::new(Change::AddCompetitor, &[Language::Cpp])
        .file("deep.h", DEEP_CLASS.as_str())
        .file("walk.cc", DEEP_WALKER_LARGE.as_str())
        .write("deep.h", "// none yet\n")
        .edge_before(DEEP_CALLER.as_str(), "calls", DEEP_NEXT.as_str());
    run_case_observing(name, &case, DEBUG_LANES, |syncs| {
        expect_budget_passed(name, syncs, Some(2));
    });
}
