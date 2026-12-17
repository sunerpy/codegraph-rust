//! C++ receiver typing from what a declaration writes.
//!
//! A range-based `for` declares its variable with the type it writes
//! (upstream `b8b3eb97` #2439), or, over `auto` elements, with the element
//! type of the range it iterates (`01ab45d0` #2492). A `->` call on a
//! `std::unique_ptr`, `std::shared_ptr` or `std::optional` is a call on the
//! type it holds (`c0f45c7d` #2440). A call on a pointer, value or reference
//! the calling function or its class declares reaches the class C++ name
//! lookup finds for the declared type, not a namesake (`fc0da38f` #2493),
//! and a class that surely lacks the method gets no edge (`85201e95` #2530).
//!
//! The tests are the upstream test files' versions at v1.6.4 (`461a5d87`).
//! The cases of one upstream file share one project where their files don't
//! collide, since each project is one `codegraph init`.

use super::support::{Graph, Indexed, Project};

pub(super) type Files<'a> = &'a [(&'a str, &'a str)];

/// Index the union of `sets` as one project.
#[track_caller]
pub(super) fn index(sets: &[Files<'_>]) -> Indexed {
    let mut project = Project::new();
    for set in sets {
        for (path, source) in *set {
            project = project.file(path, source);
        }
    }
    project.index()
}

/// The ids of the functions and methods named `qualified`.
#[track_caller]
pub(super) fn callable_ids<'g>(graph: &'g Graph, qualified: &str) -> Vec<&'g str> {
    let ids: Vec<&str> = graph
        .nodes
        .iter()
        .filter(|node| {
            node.qualified_name == qualified && matches!(node.kind.as_str(), "method" | "function")
        })
        .map(|node| node.id.as_str())
        .collect();
    assert!(!ids.is_empty(), "no function or method {qualified}");
    ids
}

/// How a callee is written in an expectation, after the upstream tests'
/// helpers.
#[derive(Clone, Copy)]
pub(super) enum Shape {
    /// `qualified`.
    Name,
    /// `qualified @confidence`.
    Confidence,
    /// `qualified resolvedBy@confidence`.
    ResolvedAt,
    /// `qualified @confidence resolvedBy`.
    ConfidenceBy,
    /// `qualified:startLine @confidence`, for the calls made on one line.
    LineAt(i64),
}

/// The `calls` callees of `caller`, one per edge, written as `shape`, sorted.
pub(super) fn callees_shaped(graph: &Graph, caller: &str, shape: Shape) -> Vec<String> {
    let ids = callable_ids(graph, caller);
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "calls" && ids.contains(&edge.source.as_str()))
        .filter(|edge| match shape {
            Shape::LineAt(line) => edge.line == Some(line),
            _ => true,
        })
        .filter_map(|edge| {
            let target = graph.node(&edge.target)?;
            let at = edge
                .confidence()
                .map_or_else(|| "?".to_string(), |c| c.to_string());
            let by = edge.resolved_by().unwrap_or("?");
            let name = &target.qualified_name;
            Some(match shape {
                Shape::Name => name.clone(),
                Shape::Confidence => format!("{name} @{at}"),
                Shape::ResolvedAt => format!("{name} {by}@{at}"),
                Shape::ConfidenceBy => format!("{name} @{at} {by}"),
                Shape::LineAt(_) => format!("{name}:{} @{at}", target.start_line),
            })
        })
        .collect();
    out.sort();
    out
}

/// The `calls` callees of `caller`, one per edge, as `qualified` or, with
/// `confidence`, `qualified @confidence` (upstream `calls`), sorted.
fn callees(graph: &Graph, caller: &str, confidence: bool) -> Vec<String> {
    callees_shaped(
        graph,
        caller,
        if confidence {
            Shape::Confidence
        } else {
            Shape::Name
        },
    )
}

/// Collects every expectation of a project that does not hold, so one run
/// reports them all.
pub(super) struct Expect<'g> {
    pub(super) graph: &'g Graph,
    failures: Vec<String>,
}

impl<'g> Expect<'g> {
    pub(super) fn new(indexed: &'g Indexed) -> Self {
        Self {
            graph: indexed.graph(),
            failures: Vec::new(),
        }
    }

    pub(super) fn same(&mut self, what: &str, actual: Vec<String>, expected: &[&str]) {
        if actual != expected {
            self.failures.push(format!(
                "{what}\n    expected {expected:?}\n    actual   {actual:?}"
            ));
        }
    }

    /// `caller`'s callees written as `shape`.
    pub(super) fn shaped(&mut self, caller: &str, shape: Shape, expected: &[&str]) {
        let actual = callees_shaped(self.graph, caller, shape);
        self.same(caller, actual, expected);
    }

    /// `caller`'s callees (upstream `calls` without confidence).
    pub(super) fn calls(&mut self, caller: &str, expected: &[&str]) {
        self.shaped(caller, Shape::Name, expected);
    }

    /// `caller`'s callees with the confidence of each edge.
    pub(super) fn typed(&mut self, caller: &str, expected: &[&str]) {
        self.shaped(caller, Shape::Confidence, expected);
    }

    #[track_caller]
    pub(super) fn done(self) {
        assert!(
            self.failures.is_empty(),
            "{} expectation(s) failed:\n{}\n{}",
            self.failures.len(),
            self.failures.join("\n"),
            self.graph.edge_list()
        );
    }
}

// ----- a range-based for declares its loop variable (#2439) -----------------

/// protocolbuffers/protobuf's conformance runner, trimmed; `FlagParser` is a
/// decoy `SetVerbose`.
const CONFORMANCE: Files<'static> = &[
    (
        "conformance/suite.h",
        r#"#include <string>
namespace google {
namespace protobuf {
class ConformanceTestRunner {
 public:
  virtual ~ConformanceTestRunner() = default;
};
class ConformanceTestSuite {
 public:
  void SetVerbose(bool verbose) { verbose_ = verbose; }
  std::string GetFailureListFlagName() { return failure_list_flag_name_; }
  bool RunSuite(ConformanceTestRunner* runner, std::string* output,
                const std::string& filename);
 private:
  bool verbose_ = false;
  std::string failure_list_flag_name_;
};
class FlagParser {
 public:
  void SetVerbose(bool verbose) {}
};
}  // namespace protobuf
}  // namespace google
"#,
    ),
    (
        "conformance/suite.cc",
        r#"#include "conformance/suite.h"
namespace google {
namespace protobuf {
bool ConformanceTestSuite::RunSuite(ConformanceTestRunner* runner, std::string* output,
                                    const std::string& filename) {
  return true;
}
}  // namespace protobuf
}  // namespace google
"#,
    ),
    (
        "conformance/runner.cc",
        r#"#include <cstring>
#include <vector>
#include "conformance/suite.h"
namespace google {
namespace protobuf {
int ForkPipeRunnerMain(int argc, char* argv[], const std::vector<ConformanceTestSuite*>& suites) {
  bool verbose = false;
  for (ConformanceTestSuite *suite : suites) {
    std::string failure_list_filename;
    for (int arg = 1; arg < argc; ++arg) {
      if (strcmp(argv[arg], suite->GetFailureListFlagName().c_str()) == 0) {
        failure_list_filename = argv[arg];
      }
    }
    suite->SetVerbose(verbose);
    std::string output;
    ConformanceTestRunner* runner = nullptr;
    verbose = verbose && suite->RunSuite(runner, &output,
                                         failure_list_filename);
  }
  return 0;
}
}  // namespace protobuf
}  // namespace google
"#,
    ),
];

/// Two `Start`s no receiver name below points at, and a class whose member is
/// named like a loop variable.
const GARAGE: Files<'static> = &[
    (
        "garage/vehicle.h",
        r#"#include <vector>
namespace garage {
class Engine {
 public:
  void Start();
  int Torque() const;
};
class Car {
 public:
  void Start();
};
namespace parts {
class Part {
 public:
  void Fit();
};
void Install();
}  // namespace parts
}  // namespace garage
"#,
    ),
    (
        "garage/vehicle.cc",
        r#"#include "garage/vehicle.h"
namespace garage {
void Engine::Start() {}
int Engine::Torque() const { return 0; }
void Car::Start() {}
void parts::Part::Fit() {}
}  // namespace garage
"#,
    ),
    (
        "garage/garage.h",
        r#"#include "garage/vehicle.h"
namespace garage {
class Garage {
 public:
  void Inspect(const std::vector<Engine*>& engines);
  void Service();
 private:
  Car* car;
};
}  // namespace garage
"#,
    ),
    (
        "garage/garage.cc",
        r#"#include "garage/garage.h"
namespace garage {
void Garage::Inspect(const std::vector<Engine*>& engines) {
  for (Engine* car : engines) car->Start();
}
void Garage::Service() {
  car->Start();
}
}  // namespace garage
"#,
    ),
];

/// The other files of `cpp-range-for-receiver`'s cases, none of which share a
/// path.
const GARAGE_CASES: Files<'static> = &[
    (
        "garage/fleet.cc",
        r#"#include "garage/vehicle.h"
namespace garage {
void Drive(Car* engine, const std::vector<Engine*>& engines) {
  for (Engine* engine : engines) {
    engine->Start();
  }
  engine->Start();
}
void Wash(Car* engine, const std::vector<Engine*>& engines) {
  for (Engine* engine : engines) engine->Start();
  engine->Start();
}
}  // namespace garage
"#,
    ),
    (
        "garage/shop.cc",
        r#"#include "garage/vehicle.h"
namespace garage {
void ByReference(std::vector<Engine>& engines) {
  for (Engine& e : engines) e.Start();
}
void ByConstReference(const std::vector<Engine>& engines) {
  for (const Engine& e : engines) {
    if (e.Torque() > 0) {}
  }
}
void StarOnName(const std::vector<Engine*>& engines) {
  for (Engine *e : engines)
    e->Start();
}
void Qualified(const std::vector<parts::Part*>& list) {
  for (::garage::parts::Part* p : list) p->Fit();
}
void SplitHeader(const std::vector<Engine*>& engines) {
  for (Engine* first_engine_in_the_list :
       engines) {
    first_engine_in_the_list->Start();
  }
}
}  // namespace garage
"#,
    ),
    (
        "garage/braces.cc",
        r#"#include "garage/vehicle.h"
namespace garage {
void Braces(const std::vector<Engine*>& engines) {
  for (Engine* e : engines) {
    // A comment's } is not the loop's.
    const char* close = "}";
    /* nor is } this one
       } or this */
    char brace = '}';
    e->Start();
  }
}
}  // namespace garage
"#,
    ),
    (
        "garage/nested.cc",
        r#"#include "garage/vehicle.h"
namespace garage {
void Nested(const std::vector<parts::Part*>& list) {
  for (parts::Part* p : list) {
    for (int i = 0; i < 2; ++i) {
      if (i) { p->Fit(); }
    }
  }
}
}  // namespace garage
"#,
    ),
    (
        "garage/notes.cc",
        r#"#include <string>
#include "garage/vehicle.h"
namespace garage {
void Commented(Car* car) {
  // for (Engine* car : engines) {
  car->Start();
}
void Inline(Car* car) {
  /* for (Engine* car : engines) { */ car->Start();
}
std::string Template(Car* car) {
  std::string code = "for (Engine* car : engines) {";
  car->Start();
  return code + "}";
}
}  // namespace garage
"#,
    ),
    (
        "garage/lot.h",
        r#"#include "garage/vehicle.h"
namespace garage {
struct Slot {
  unsigned car : 1;
};
class Lot {
 public:
  void Park();
 private:
  Car* car;
};
}  // namespace garage
"#,
    ),
    (
        "garage/lot.cc",
        r#"#include "garage/lot.h"
namespace garage {
void Lot::Park() {
  car->Start();
}
}  // namespace garage
"#,
    ),
    (
        "garage/bay.h",
        r#"#include "garage/vehicle.h"
namespace garage {
class Bay {
 public:
  void Open();
  void Fit(const std::vector<parts::Part*>& list);
 private:
  Car* parts;
};
}  // namespace garage
"#,
    ),
    (
        "garage/bay.cc",
        r#"#include "garage/bay.h"
namespace garage {
void parts::Install() {}
void Bay::Open() {
  parts->Start();
}
void Bay::Fit(const std::vector<parts::Part*>& list) {
  for (parts::Part* part : list) parts->Start();
}
}  // namespace garage
"#,
    ),
];

/// Upstream `cpp-range-for-receiver`: a guess can still land on the right
/// method by a shared word, so the typed path's confidence is checked too.
#[test]
fn pr2439_a_range_for_declares_its_loop_variable() {
    let project = index(&[CONFORMANCE, GARAGE, GARAGE_CASES]);
    let mut expect = Expect::new(&project);
    // Reproduction: the guess by the receiver's name lands on the same
    // methods (0.65 / 0.7); the loop's declared type makes them certain.
    expect.typed(
        "google::protobuf::ForkPipeRunnerMain",
        &[
            "google::protobuf::ConformanceTestSuite::GetFailureListFlagName @0.9",
            "google::protobuf::ConformanceTestSuite::RunSuite @0.9",
            "google::protobuf::ConformanceTestSuite::SetVerbose @0.9",
        ],
    );
    // A loop variable that hides a member is the element: reading on past the
    // loop reached the member `Car* car;` in the header.
    expect.typed("garage::Garage::Inspect", &["garage::Engine::Start @0.9"]);
    // After the loop, and in another function, a same-named receiver is not
    // the loop's variable; a loop without braces ends with its one statement.
    expect.typed(
        "garage::Drive",
        &["garage::Car::Start @0.9", "garage::Engine::Start @0.9"],
    );
    expect.typed(
        "garage::Wash",
        &["garage::Car::Start @0.9", "garage::Engine::Start @0.9"],
    );
    // Garage::Service's `car` is the member, though Inspect's loop above it
    // names one `car`.
    expect.typed("garage::Garage::Service", &["garage::Car::Start @0.9"]);
    // References, pointers, qualified and global-scope types, and a header
    // split over lines.
    expect.typed("garage::ByReference", &["garage::Engine::Start @0.9"]);
    expect.typed("garage::ByConstReference", &["garage::Engine::Torque @0.9"]);
    expect.typed("garage::StarOnName", &["garage::Engine::Start @0.9"]);
    expect.typed("garage::Qualified", &["garage::parts::Part::Fit @0.9"]);
    expect.typed("garage::SplitHeader", &["garage::Engine::Start @0.9"]);
    // A brace in a comment or a string literal does not end the loop.
    expect.typed("garage::Braces", &["garage::Engine::Start @0.9"]);
    // A nested loop's call is inside the outer loop's body.
    expect.typed("garage::Nested", &["garage::parts::Part::Fit @0.9"]);
    // A `for` in a comment or a string literal declares no loop variable.
    expect.typed("garage::Commented", &["garage::Car::Start @0.9"]);
    expect.typed("garage::Inline", &["garage::Car::Start @0.9"]);
    expect.typed("garage::Template", &["garage::Car::Start @0.9"]);
    // A bit-field declares none: the member `Car* car;`, not Slot's
    // `unsigned car : 1;` above it.
    expect.typed("garage::Lot::Park", &["garage::Car::Start @0.9"]);
    // Nor a name followed by the scope operator: `void parts::Install()`
    // declares no `parts`, and `parts::Part` declares the loop's `part`; the
    // receiver `parts` is the member.
    expect.typed("garage::Bay::Open", &["garage::Car::Start @0.9"]);
    expect.typed("garage::Bay::Fit", &["garage::Car::Start @0.9"]);
    expect.done();
}

/// The audit's probe (rocksdb's `log::Writer` loop): `w->file()` in the loop
/// went unresolved, and a guess reached `BlobLogWriter::file`.
#[test]
fn pr2439_a_loop_over_pointers_calls_the_element_class() {
    let project = index(&[&[
        (
            "writer.h",
            "class Writer { public: void file() {} };\nclass BlobLogWriter { public: void file() {} };\n",
        ),
        (
            "use.cc",
            "#include \"writer.h\"\n#include <vector>\nvoid Run(std::vector<Writer*>& ws) {\n  for (Writer* w : ws) w->file();\n}\n",
        ),
    ]]);
    let mut expect = Expect::new(&project);
    expect.typed("Run", &["Writer::file @0.9"]);
    expect.done();
}

// ----- a `->` call on a smart pointer or optional reaches what it holds -----
// ----- (#2440, #2530) -------------------------------------------------------

/// rocksdb's iterator family, trimmed: the public Iterator, a nested
/// namesake, and an implementation a guess reaches.
const HELD_ROCKSDB: Files<'static> = &[
    (
        "include/rocksdb/iterator_base.h",
        r#"namespace rocksdb {
class IteratorBase {
 public:
  virtual ~IteratorBase() {}
  virtual bool Valid() const = 0;
  virtual void Next() = 0;
};
}  // namespace rocksdb
"#,
    ),
    (
        "include/rocksdb/iterator.h",
        r#"#include "include/rocksdb/iterator_base.h"
namespace rocksdb {
class Iterator : public IteratorBase {
 public:
  virtual int value() const = 0;
};
}  // namespace rocksdb
"#,
    ),
    (
        "include/rocksdb/memtablerep.h",
        r#"namespace rocksdb {
class MemTableRep {
 public:
  class Iterator {
   public:
    virtual bool Valid() const = 0;
    virtual void Next() = 0;
  };
};
}  // namespace rocksdb
"#,
    ),
    (
        "db/arena_wrapped_db_iter.h",
        r#"#include "include/rocksdb/iterator.h"
namespace rocksdb {
class ArenaWrappedDBIter : public Iterator {
 public:
  bool Valid() const override { return true; }
  void Next() override {}
  int value() const override { return 0; }
};
}  // namespace rocksdb
"#,
    ),
    (
        "include/rocksdb/db.h",
        r#"#include "include/rocksdb/iterator.h"
namespace rocksdb {
class DB {
 public:
  virtual int Get(int key) = 0;
  virtual Iterator* NewIterator() = 0;
};
class DBGetBatch {
 public:
  int Get(int key) { return key; }
};
}  // namespace rocksdb
"#,
    ),
];

/// Upstream `cpp-smart-pointer-receiver`'s reproduction: `std::unique_ptr<
/// Iterator> iter; iter->Valid()` is the Iterator the scope sees, not a
/// namesake. (Its `db/db_impl.cc` is another case's path too.)
#[test]
fn pr2440_a_unique_ptr_calls_the_class_it_holds() {
    let project = index(&[
        HELD_ROCKSDB,
        &[(
            "db/db_impl.cc",
            r#"#include <memory>
#include "include/rocksdb/db.h"
#include "db/arena_wrapped_db_iter.h"
namespace rocksdb {
int CountKeys(DB* db) {
  std::unique_ptr<Iterator> iter(db->NewIterator());
  int n = 0;
  for (; iter->Valid(); iter->Next()) n += iter->value();
  return n;
}
}  // namespace rocksdb
"#,
        )],
    ]);
    let mut expect = Expect::new(&project);
    // `Valid` and `Next` are IteratorBase's, which Iterator derives from.
    expect.calls(
        "rocksdb::CountKeys",
        &[
            "rocksdb::DB::NewIterator",
            "rocksdb::Iterator::value",
            "rocksdb::IteratorBase::Next",
            "rocksdb::IteratorBase::Valid",
        ],
    );
    expect.done();
}

/// The other rocksdb cases of `cpp-smart-pointer-receiver`.
const HELD_CASES: Files<'static> = &[
    // Classes the receivers' names point a guess at.
    (
        "table/table_db.h",
        r#"namespace rocksdb {
class TableDB {
 public:
  int Get(int key) { return key; }
};
class CuckooTableDB {
 public:
  int Get(int key) { return key; }
};
}  // namespace rocksdb
"#,
    ),
    (
        "db/db_impl.h",
        r#"#include <memory>
#include "include/rocksdb/db.h"
namespace rocksdb {
class DBImpl {
 public:
  int Lookup(int key);
 private:
  std::shared_ptr<DB> table_db_;
};
}  // namespace rocksdb
"#,
    ),
    (
        "db/db_impl.cc",
        r#"#include <optional>
#include "db/db_impl.h"
#include "table/table_db.h"
namespace rocksdb {
int DBImpl::Lookup(int key) {
  return table_db_->Get(key);
}
int Probe(const std::shared_ptr<DB>& cuckoo_db) {
  std::optional<DBGetBatch> batch;
  return cuckoo_db->Get(1) + batch->Get(2);
}
}  // namespace rocksdb
"#,
    ),
    (
        "memtable/skiplistrep.cc",
        r#"#include <memory>
#include "include/rocksdb/iterator.h"
#include "include/rocksdb/memtablerep.h"
namespace rocksdb {
class SkipListRep : public MemTableRep {
 public:
  bool Check();
 private:
  std::unique_ptr<Iterator> iter_;
};
bool SkipListRep::Check() { return iter_->Valid(); }
}  // namespace rocksdb
"#,
    ),
    (
        "table/internal_iterator.h",
        r#"namespace rocksdb {
template <class TValue>
class InternalIteratorBase {
 public:
  virtual void SeekToFirst() = 0;
};
using InternalIterator = InternalIteratorBase<int>;
class MergingIterator : public InternalIterator {
 public:
  void SeekToFirst() override {}
};
}  // namespace rocksdb
"#,
    ),
    (
        "table/scan.cc",
        r#"#include <memory>
#include "table/internal_iterator.h"
namespace rocksdb {
void ScanTable(InternalIterator* raw) {
  std::unique_ptr<InternalIterator> it(raw);
  it->SeekToFirst();
}
class EventListener {
 public:
  void OnFlushCompleted() {}
};
void Notify() {
  class FlushListener {
   public:
    void OnFlushCompleted() {}
  };
  std::shared_ptr<FlushListener> listener;
  listener->OnFlushCompleted();
}
}  // namespace rocksdb
"#,
    ),
    (
        "tools/dump.cc",
        r#"#include <memory>
#include "include/rocksdb/db.h"
#include "include/rocksdb/memtablerep.h"
using namespace rocksdb;
int Dump(DB* db) {
  std::unique_ptr<Iterator> it(db->NewIterator());
  return it->Valid() ? 1 : 0;
}
"#,
    ),
    (
        "table/block.h",
        r#"namespace rocksdb {
class Block {
 public:
  unsigned size() const { return 0; }
  int front() const { return 0; }
};
}  // namespace rocksdb
"#,
    ),
    (
        "db_stress_tool/stress.cc",
        r#"#include <deque>
#include <memory>
#include <vector>
#include "db/arena_wrapped_db_iter.h"
#include "table/block.h"
namespace rocksdb {
template <class IterType>
void TestIterate(IterType* raw) {
  std::unique_ptr<IterType> iter(raw);
  iter->Next();
}
using BlockList = std::vector<int>;
class BlockBasedTableIterator {
 public:
  int First();
 private:
  std::unique_ptr<std::deque<int>> block_handles_;
  std::shared_ptr<BlockList> block_list_;
};
int BlockBasedTableIterator::First() {
  return block_handles_->front() + static_cast<int>(block_list_->size());
}
}  // namespace rocksdb
"#,
    ),
    (
        "db/compaction.cc",
        r#"#include <memory>
#include "include/rocksdb/db.h"
#include "db/arena_wrapped_db_iter.h"
namespace rocksdb {
class CompactionIterator {
 public:
  void Release() {}
};
void Compact(DB* raw) {
  std::unique_ptr<DB> db(raw);
  db->Release();
}
}  // namespace rocksdb
"#,
    ),
    (
        "cache/cache.h",
        r#"namespace rocksdb {
class Cache {
 public:
  void reset() {}
};
}  // namespace rocksdb
"#,
    ),
    (
        "db/version_set.cc",
        r#"#include <memory>
#include "include/rocksdb/iterator.h"
#include "cache/cache.h"
namespace rocksdb {
void Drop(std::unique_ptr<Iterator>* iter_cache) {
  iter_cache->reset();
}
}  // namespace rocksdb
"#,
    ),
];

/// Upstream `cpp-smart-pointer-receiver`'s rocksdb cases.
#[test]
fn pr2440_a_holder_reaches_the_class_cxx_lookup_finds() {
    let project = index(&[HELD_ROCKSDB, HELD_CASES]);
    let mut expect = Expect::new(&project);
    // `std::shared_ptr`, `std::optional`, a parameter, and a member the class
    // declares in its header.
    expect.calls("rocksdb::DBImpl::Lookup", &["rocksdb::DB::Get"]);
    expect.calls(
        "rocksdb::Probe",
        &["rocksdb::DB::Get", "rocksdb::DBGetBatch::Get"],
    );
    // A nested class is found first from inside the class that declares it:
    // MemTableRep's own `Iterator`, which SkipListRep inherits, hides
    // rocksdb::Iterator.
    expect.calls(
        "rocksdb::SkipListRep::Check",
        &["rocksdb::MemTableRep::Iterator::Valid"],
    );
    // A held type named through an alias, a `using namespace`, and a class
    // local to the function.
    expect.calls(
        "rocksdb::ScanTable",
        &["rocksdb::InternalIteratorBase::SeekToFirst"],
    );
    expect.calls(
        "rocksdb::Notify",
        &["rocksdb::Notify::FlushListener::OnFlushCompleted"],
    );
    expect.calls(
        "Dump",
        &["rocksdb::DB::NewIterator", "rocksdb::IteratorBase::Valid"],
    );
    // A template parameter, a library type, and an alias of one hold no
    // class of the project's: not ArenaWrappedDBIter::Next, Block::front or
    // Block::size.
    expect.calls("rocksdb::TestIterate", &[]);
    expect.calls("rocksdb::BlockBasedTableIterator::First", &[]);
    // A class that has no such method, nor does any class it derives from.
    expect.calls("rocksdb::Compact", &[]);
    // `->` through a raw pointer to a smart pointer is the smart pointer's
    // own member.
    expect.calls("rocksdb::Drop", &[]);
    expect.done();
}

/// Upstream `cpp-smart-pointer-receiver`'s cases without rocksdb: what
/// keeps the call as it was.
#[test]
fn pr2530_a_held_class_that_may_declare_the_method_keeps_the_call() {
    let project = index(&[&[
        // protocolbuffers/protobuf's tests hold generated messages, which
        // derive from Message.
        (
            "src/google/protobuf/message.h",
            r#"namespace google {
namespace protobuf {
class Message {
 public:
  unsigned SpaceUsedLong() const { return 0; }
};
}  // namespace protobuf
}  // namespace google
"#,
        ),
        (
            "src/google/protobuf/extension_set_unittest.cc",
            r#"#include <memory>
#include "src/google/protobuf/message.h"
namespace google {
namespace protobuf {
unsigned SpaceUsed() {
  std::unique_ptr<unittest::TestAllExtensions> message;
  return message->SpaceUsedLong();
}
}  // namespace protobuf
}  // namespace google
"#,
        ),
        // facebook/rocksdb's order-maintenance tree has members only a
        // specialization declares.
        (
            "util/omt.h",
            r#"#include <memory>
namespace toku {
template <typename omtdata_t, bool marks>
class omt_node {
 public:
  void clear_stolen_bits() {}
};
template <typename omtdata_t>
class omt_node<omtdata_t, true> {
 public:
  bool get_marked() const { return false; }
};
bool HasMarks() {
  std::unique_ptr<omt_node<int, true>> node;
  return node->get_marked();
}
}  // namespace toku
"#,
        ),
        // A class template whose specialization may declare what the call
        // names, and a plain class that lacks it (not upstream's).
        (
            "util/cursor.h",
            "#include <memory>\nnamespace toku {\ntemplate <typename T>\nclass Cursor {\n public:\n  void Reset() {}\n};\nclass Seeker {\n public:\n  void Seek() {}\n};\nvoid Probe() {\n  std::unique_ptr<Cursor<int>> seeker;\n  seeker->Seek();\n}\nclass Plain {\n public:\n  void Reset() {}\n};\nvoid Lacking() {\n  std::unique_ptr<Plain> seeker;\n  seeker->Seek();\n}\n}  // namespace toku\n",
        ),
        // protobuf's FlatAllocator derives from a `decltype(…)` that names
        // FlatAllocatorImpl.
        (
            "src/google/protobuf/descriptor.cc",
            r#"#include <memory>
namespace google {
namespace protobuf {
namespace internal {
template <typename... T>
class FlatAllocatorImpl {
 public:
  void PlanArray(int array_size) {}
};
template <typename... T>
FlatAllocatorImpl<T...> ApplyTypeList(int);
class FlatAllocator : public decltype(ApplyTypeList<char, int>(0)) {};
}  // namespace internal
void PlanAllocationSize(std::unique_ptr<internal::FlatAllocator>& allocator) {
  allocator->PlanArray(1);
}
}  // namespace protobuf
}  // namespace google
"#,
        ),
    ]]);
    let graph = project.graph();
    let mut expect = Expect::new(&project);
    // A type the project does not declare, such as a generated message.
    expect.calls(
        "google::protobuf::SpaceUsed",
        &["google::protobuf::Message::SpaceUsedLong"],
    );
    // A class template's specialization may declare a member the template
    // doesn't. Upstream's specialization is a class named `omt_node`, whose
    // `get_marked` the call reaches; here a partial specialization is
    // indexed unnamed (`toku::<anonymous>`), and the call stays unresolved,
    // as it was.
    let marks = callable_ids(graph, "toku::HasMarks");
    let names: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "calls" && marks.contains(&edge.source.as_str()))
        .filter_map(|edge| graph.node(&edge.target))
        .map(|node| node.name.clone())
        .collect();
    expect.same("toku::HasMarks (names)", names, &[]);
    // So the call through a class template that lacks the method goes on to
    // the guess by the receiver's name, as it did.
    expect.calls("toku::Probe", &["toku::Seeker::Seek"]);
    // A class that is no template, has every base linked and lacks the
    // method calls none: not the class the receiver's name points at.
    expect.calls("toku::Lacking", &[]);
    // A held class with a base the index does not link, which may declare
    // the method. (The receiver is `allocator`, not upstream's `alloc`: the
    // guess the call goes on to reads a receiver word the class's name holds
    // whole, and `alloc` stays unresolved, as it was.)
    expect.calls(
        "google::protobuf::PlanAllocationSize",
        &["google::protobuf::internal::FlatAllocatorImpl::PlanArray"],
    );
    expect.done();
}

/// The audit's probe: `std::unique_ptr<Iterator> iter; iter->Next();
/// iter->Valid();` reached `ArenaWrappedDBIter`'s by the method's name.
#[test]
fn pr2440_a_holder_reaches_the_base_of_the_class_it_holds() {
    let project = index(&[&[
        (
            "iter.h",
            "class IteratorBase { public: virtual bool Valid() const { return true; } };\nclass Iterator : public IteratorBase { public: virtual void Next() {} };\nclass ArenaWrappedDBIter : public Iterator { public: void Next() override {} bool Valid() const override { return false; } };\n",
        ),
        (
            "scan.cc",
            "#include \"iter.h\"\n#include <memory>\nvoid Scan() {\n  std::unique_ptr<Iterator> iter;\n  iter->Next();\n  iter->Valid();\n}\n",
        ),
    ]]);
    let mut expect = Expect::new(&project);
    expect.typed("Scan", &["Iterator::Next @0.9", "IteratorBase::Valid @0.9"]);
    expect.done();
}

// ----- an `auto` range-for has the element type of its range (#2492) --------

/// facebook/rocksdb's column families, trimmed. `ColumnFamilyHandle` has
/// methods of the same names; `DBImpl` is declared in db_impl.h and its
/// methods are defined in db_impl_write.cc, so the scan's same-stem header
/// never reads `versions_`.
const AUTO_ROCKSDB: Files<'static> = &[
    (
        "util/autovector.h",
        r#"#include <cstddef>
namespace rocksdb {
template <class T, size_t kSize = 8>
class autovector {
 public:
  size_t size() const { return 0; }
  bool empty() const { return true; }
};
}  // namespace rocksdb
"#,
    ),
    (
        "db/column_family.h",
        r#"#include <cstdint>
namespace rocksdb {
class ColumnFamilyData {
 public:
  bool IsDropped() const;
  void Ref();
  uint32_t GetID() const;
};
class ColumnFamilySet {
 public:
  class iterator {
   public:
    explicit iterator(ColumnFamilyData* cfd) : current_(cfd) {}
    iterator& operator++() { current_ = nullptr; return *this; }
    bool operator!=(const iterator& other) const { return current_ != other.current_; }
    ColumnFamilyData* operator*() { return current_; }
   private:
    ColumnFamilyData* current_;
  };
  iterator begin() { return iterator(head_); }
  iterator end() { return iterator(nullptr); }
 private:
  ColumnFamilyData* head_ = nullptr;
};
class ColumnFamilyHandle {
 public:
  bool IsDropped() const;
  void Ref();
  uint32_t GetID() const;
};
}  // namespace rocksdb
"#,
    ),
    (
        "db/column_family.cc",
        r#"#include "db/column_family.h"
namespace rocksdb {
bool ColumnFamilyData::IsDropped() const { return false; }
void ColumnFamilyData::Ref() {}
uint32_t ColumnFamilyData::GetID() const { return 0; }
bool ColumnFamilyHandle::IsDropped() const { return false; }
void ColumnFamilyHandle::Ref() {}
uint32_t ColumnFamilyHandle::GetID() const { return 0; }
}  // namespace rocksdb
"#,
    ),
    (
        "db/version_set.h",
        r#"#include <memory>
#include "db/column_family.h"
namespace rocksdb {
class VersionSet {
 public:
  ColumnFamilySet* GetColumnFamilySet() { return column_family_set_.get(); }
 private:
  std::unique_ptr<ColumnFamilySet> column_family_set_;
};
}  // namespace rocksdb
"#,
    ),
    (
        "db/db_impl.h",
        r#"#include <memory>
#include "util/autovector.h"
#include "db/version_set.h"
namespace rocksdb {
class DBImpl {
 public:
  void AssignAtomicFlushSeq(const autovector<ColumnFamilyData*>& cfds);
  void ScheduleFlushes();
 private:
  std::unique_ptr<VersionSet> versions_;
};
}  // namespace rocksdb
"#,
    ),
    (
        "db/db_impl_write.cc",
        r#"#include "db/db_impl.h"
namespace rocksdb {
void UseHandle(ColumnFamilyHandle* cfd) {
  cfd->Ref();
}
void DBImpl::AssignAtomicFlushSeq(const autovector<ColumnFamilyData*>& cfds) {
  for (auto cfd : cfds) {
    cfd->GetID();
  }
}
void DBImpl::ScheduleFlushes() {
  for (auto cfd : *versions_->GetColumnFamilySet()) {
    if (!cfd->IsDropped()) cfd->Ref();
  }
}
}  // namespace rocksdb
"#,
    ),
];

/// protocolbuffers/protobuf's descriptors, trimmed; `upb` has a
/// `FieldDefPtr` with the same accessors.
const AUTO_PROTOBUF: Files<'static> = &[
    (
        "src/google/protobuf/descriptor.h",
        r#"#include <string>
namespace google {
namespace protobuf {
class FieldDescriptor {
 public:
  int number() const;
  const std::string& full_name() const;
};
class Descriptor {
 public:
  int field_count() const;
};
}  // namespace protobuf
}  // namespace google
"#,
    ),
    (
        "src/google/protobuf/descriptor.cc",
        r#"#include "google/protobuf/descriptor.h"
namespace google {
namespace protobuf {
int FieldDescriptor::number() const { return 0; }
const std::string& FieldDescriptor::full_name() const { static std::string s; return s; }
int Descriptor::field_count() const { return 0; }
}  // namespace protobuf
}  // namespace google
"#,
    ),
    (
        "upb/reflection/def.hpp",
        r#"namespace upb {
class FieldDefPtr {
 public:
  int number() const { return 0; }
  const char* full_name() const { return ""; }
};
}  // namespace upb
"#,
    ),
    (
        "src/google/protobuf/compiler/cpp/field_layout.h",
        r#"#include <vector>
#include "absl/types/span.h"
#include "google/protobuf/descriptor.h"
namespace google {
namespace protobuf {
namespace compiler {
namespace cpp {
std::vector<const FieldDescriptor*> FieldNumberOrder(const Descriptor* descriptor);
class FieldLayout {
 public:
  absl::Span<const FieldDescriptor* const absl_nonnull> optimized_order() const { return {}; }
};
}  // namespace cpp
}  // namespace compiler
}  // namespace protobuf
}  // namespace google
"#,
    ),
    (
        "src/google/protobuf/compiler/cpp/message.cc",
        r#"#include "google/protobuf/compiler/cpp/field_layout.h"
namespace google {
namespace protobuf {
namespace compiler {
namespace cpp {
std::vector<const FieldDescriptor*> FieldNumberOrder(const Descriptor* descriptor) {
  return {};
}
int Numbers(const Descriptor* descriptor) {
  int sum = 0;
  for (const auto* field : FieldNumberOrder(descriptor)) {
    sum += field->number();
  }
  return sum;
}
void Names(const FieldLayout& layout) {
  for (const auto* field : layout.optimized_order()) {
    field->full_name();
  }
}
}  // namespace cpp
}  // namespace compiler
}  // namespace protobuf
}  // namespace google
"#,
    ),
];

/// The other files of `cpp-auto-range-for-receiver`'s cases, none of which
/// share a path.
const AUTO_CASES: Files<'static> = &[
    (
        "db/blob_file_meta.h",
        r#"#include <cstdint>
namespace rocksdb {
class BlobFileMetaData {
 public:
  uint64_t GetBlobFileNumber() const { return 0; }
};
class BlobFileAddition {
 public:
  uint64_t GetBlobFileNumber() const { return 0; }
};
}  // namespace rocksdb
"#,
    ),
    (
        "db/version_storage.h",
        r#"#include <memory>
#include <vector>
#include "db/blob_file_meta.h"
namespace rocksdb {
class VersionStorageInfo {
 public:
  using BlobFiles = std::vector<std::shared_ptr<BlobFileMetaData>>;
  const BlobFiles& GetBlobFiles() const { return blob_files_; }
 private:
  BlobFiles blob_files_;
};
}  // namespace rocksdb
"#,
    ),
    (
        "db/db_filesnapshot.cc",
        r#"#include "db/version_storage.h"
namespace rocksdb {
uint64_t Largest(const VersionStorageInfo* vstorage) {
  uint64_t largest = 0;
  const auto& blob_files = vstorage->GetBlobFiles();
  for (const auto& meta : blob_files) {
    largest = meta->GetBlobFileNumber();
  }
  return largest;
}
}  // namespace rocksdb
"#,
    ),
    (
        "db/compaction/subcompaction_state.h",
        r#"namespace rocksdb {
class Output {
 public:
  void Finish() {}
};
class SubcompactionState {
 public:
  void RemoveLastEmptyOutput() {}
  Output outputs[2];
};
class FlushJob {
 public:
  void RemoveLastEmptyOutput() {}
};
}  // namespace rocksdb
"#,
    ),
    (
        "db/compaction/compaction_state.h",
        r#"#include <vector>
#include "db/compaction/subcompaction_state.h"
namespace rocksdb {
class CompactionState {
 public:
  std::vector<SubcompactionState> sub_compact_states;
};
}  // namespace rocksdb
"#,
    ),
    (
        "db/compaction/compaction_job.h",
        r#"#include "db/compaction/compaction_state.h"
namespace rocksdb {
class CompactionJob {
 public:
  void RemoveEmptyOutputs();
 private:
  CompactionState* compact_;
};
}  // namespace rocksdb
"#,
    ),
    (
        "db/compaction/compaction_job.cc",
        r#"#include "db/compaction/compaction_job.h"
namespace rocksdb {
void CompactionJob::RemoveEmptyOutputs() {
  for (auto& state : compact_->sub_compact_states) {
    state.RemoveLastEmptyOutput();
  }
}
void Finish(const std::vector<CompactionState*>& compactions) {
  for (const auto* compaction : compactions) {
    for (auto& state : compaction->sub_compact_states) {
      state.RemoveLastEmptyOutput();
    }
  }
}
}  // namespace rocksdb
"#,
    ),
    // The rocksdb `Slice` and its namesakes the element cases share.
    (
        "util/slice.h",
        r#"#include <cstddef>
namespace rocksdb {
class Slice {
 public:
  size_t size() const { return 0; }
  const char* c_str() const { return ""; }
};
class TableReader {
 public:
  bool Valid() const { return true; }
  void reset() {}
};
class TruncatedRangeDelIterator {
 public:
  bool Valid() const { return true; }
};
}  // namespace rocksdb
"#,
    ),
    (
        "db/names.cc",
        r#"#include <string>
#include <thread>
#include <vector>
#include "util/slice.h"
namespace rocksdb {
size_t Total(const std::vector<std::string>& files) {
  size_t total = 0;
  for (const auto& file : files) {
    total += file.size();
  }
  return total;
}
}  // namespace rocksdb
"#,
    ),
    (
        "db/range_del_aggregator.h",
        r#"#include <memory>
#include <vector>
#include "util/slice.h"
namespace rocksdb {
class RangeDelAggregator {
 public:
  bool IsRangeOverlapped();
  void Reset();
 private:
  std::vector<std::unique_ptr<TruncatedRangeDelIterator>> iters_;
};
}  // namespace rocksdb
"#,
    ),
    (
        "db/range_del_aggregator.cc",
        r#"#include "db/range_del_aggregator.h"
namespace rocksdb {
bool RangeDelAggregator::IsRangeOverlapped() {
  for (auto& iter : iters_) {
    if (iter->Valid()) return true;
  }
  return false;
}
void RangeDelAggregator::Reset() {
  for (auto& iter : iters_) iter.reset();
}
}  // namespace rocksdb
"#,
    ),
    (
        "db/each.h",
        r#"#include <vector>
#include "util/slice.h"
namespace rocksdb {
template <class T>
bool AllValid(const std::vector<T*>& items) {
  for (auto* item : items) {
    if (!item->Valid()) return false;
  }
  return true;
}
}  // namespace rocksdb
"#,
    ),
];

/// Upstream `cpp-auto-range-for-receiver`. A guess can still land on the
/// right method by a shared word, so the typed path's confidence is checked.
#[test]
fn pr2492_an_auto_loop_variable_has_its_range_element_type() {
    let project = index(&[AUTO_ROCKSDB, AUTO_PROTOBUF, AUTO_CASES]);
    let graph = project.graph();
    let mut expect = Expect::new(&project);
    // Reproduction: rocksdb's `for (auto cfd : cfds)` over an autovector
    // parameter. The scan went past the loop to UseHandle's
    // `ColumnFamilyHandle* cfd`.
    expect.typed(
        "rocksdb::DBImpl::AssignAtomicFlushSeq",
        &["rocksdb::ColumnFamilyData::GetID @0.9"],
    );
    expect.typed(
        "rocksdb::UseHandle",
        &["rocksdb::ColumnFamilyHandle::Ref @0.9"],
    );
    // A project class iterated through its begin(), reached from a member
    // another header declares: `versions_` is DBImpl's
    // `std::unique_ptr<VersionSet>`; GetColumnFamilySet() returns a
    // `ColumnFamilySet*`, whose iterator's `operator*` returns a
    // `ColumnFamilyData*`. (The range's own call is left out: no receiver
    // scan reads db_impl.h from db_impl_write.cc.)
    let flushes: Vec<String> = callees(graph, "rocksdb::DBImpl::ScheduleFlushes", true)
        .into_iter()
        .filter(|callee| !callee.starts_with("rocksdb::VersionSet::"))
        .collect();
    expect.same(
        "rocksdb::DBImpl::ScheduleFlushes",
        flushes,
        &[
            "rocksdb::ColumnFamilyData::IsDropped @0.9",
            "rocksdb::ColumnFamilyData::Ref @0.9",
        ],
    );
    // A call whose declaration writes its return type, and a nullability
    // annotation in an element.
    expect.typed(
        "google::protobuf::compiler::cpp::Numbers",
        &[
            "google::protobuf::FieldDescriptor::number @0.9",
            "google::protobuf::compiler::cpp::FieldNumberOrder @0.9",
        ],
    );
    expect.typed(
        "google::protobuf::compiler::cpp::Names",
        &[
            "google::protobuf::FieldDescriptor::full_name @0.9",
            "google::protobuf::compiler::cpp::FieldLayout::optimized_order @0.9",
        ],
    );
    // An `auto` local's initializer, an alias with template arguments, and a
    // smart pointer element: `->` on the `std::shared_ptr<BlobFileMetaData>`
    // element reaches the type it holds.
    expect.typed(
        "rocksdb::Largest",
        &[
            "rocksdb::BlobFileMetaData::GetBlobFileNumber @0.9",
            "rocksdb::VersionStorageInfo::GetBlobFiles @0.9",
        ],
    );
    // A data member of another object, and loops inside loops.
    expect.typed(
        "rocksdb::CompactionJob::RemoveEmptyOutputs",
        &["rocksdb::SubcompactionState::RemoveLastEmptyOutput @0.9"],
    );
    expect.typed(
        "rocksdb::Finish",
        &["rocksdb::SubcompactionState::RemoveLastEmptyOutput @0.9"],
    );
    // A standard-library element's own member links to nothing: the guess
    // took `Slice::size` by the method's name.
    expect.typed("rocksdb::Total", &[]);
    // A smart pointer element: `->` reaches the type it holds, `.` the
    // holder's own member (`std::unique_ptr::reset`, not TableReader's).
    expect.typed(
        "rocksdb::RangeDelAggregator::IsRangeOverlapped",
        &["rocksdb::TruncatedRangeDelIterator::Valid @0.9"],
    );
    expect.typed("rocksdb::RangeDelAggregator::Reset", &[]);
    // An element a template argument decides is not read: T is whatever the
    // caller iterates, so no typed edge, as before.
    let all_valid: Vec<String> = callees(graph, "rocksdb::AllValid", true)
        .into_iter()
        .filter(|callee| callee.ends_with("@0.9"))
        .collect();
    expect.same("rocksdb::AllValid (typed)", all_valid, &[]);
    expect.done();
}

// ----- a declared type names the class C++ lookup finds (#2493, #2530) ------

/// rocksdb's iterator family, trimmed: the public Iterator, which inherits
/// its cursor methods, and a nested namesake that declares them.
const DECLARED_ROCKSDB: Files<'static> = &[
    (
        "include/rocksdb/iterator_base.h",
        r#"namespace rocksdb {
class IteratorBase {
 public:
  virtual ~IteratorBase() {}
  virtual bool Valid() const = 0;
  virtual void Next() = 0;
};
}  // namespace rocksdb
"#,
    ),
    (
        "include/rocksdb/iterator.h",
        r#"#include "include/rocksdb/iterator_base.h"
namespace rocksdb {
class Iterator : public IteratorBase {
 public:
  virtual int value() const = 0;
};
}  // namespace rocksdb
"#,
    ),
    (
        "include/rocksdb/memtablerep.h",
        r#"namespace rocksdb {
class MemTableRep {
 public:
  class Iterator {
   public:
    virtual bool Valid() const = 0;
    virtual void Next() = 0;
  };
};
}  // namespace rocksdb
"#,
    ),
    (
        "include/rocksdb/db.h",
        r#"#include "include/rocksdb/iterator.h"
namespace rocksdb {
class DB {
 public:
  virtual Iterator* NewIterator() = 0;
};
}  // namespace rocksdb
"#,
    ),
];

/// The rocksdb cases of `cpp-declared-type-receiver`, none of which share a
/// path.
const DECLARED_CASES: Files<'static> = &[
    (
        "db/db_impl.cc",
        r#"#include "include/rocksdb/db.h"
#include "include/rocksdb/memtablerep.h"
namespace rocksdb {
int CountKeys(DB* db) {
  Iterator* iter = db->NewIterator();
  int n = 0;
  for (; iter->Valid(); iter->Next()) n += iter->value();
  delete iter;
  return n;
}
}  // namespace rocksdb
"#,
    ),
    (
        "util/bit_fields.h",
        r#"namespace rocksdb {
class BitFields {
 public:
  int Get() const { return 0; }
};
class ConcurrentTest {
 public:
  struct State {
    int Get() const { return 1; }
  };
};
}  // namespace rocksdb
"#,
    ),
    (
        "db/compaction_job.h",
        r#"#include "include/rocksdb/iterator.h"
namespace rocksdb {
class CompactionJob {
 public:
  bool Advance();
 private:
  Iterator* input_;
};
}  // namespace rocksdb
"#,
    ),
    (
        "db/compaction_job.cc",
        r#"#include "db/compaction_job.h"
#include "include/rocksdb/memtablerep.h"
#include "util/bit_fields.h"
namespace rocksdb {
struct State : public BitFields {};
bool IsValid(const Iterator& it) {
  return it.Valid();
}
int Slot() {
  State state;
  return state.Get();
}
bool CompactionJob::Advance() {
  input_->Next();
  return input_->Valid();
}
}  // namespace rocksdb
"#,
    ),
    (
        "memtable/skiplistrep.cc",
        r#"#include "include/rocksdb/iterator.h"
#include "include/rocksdb/memtablerep.h"
namespace rocksdb {
class SkipListRep : public MemTableRep {
 public:
  bool Check();
 private:
  Iterator* iter_;
};
bool SkipListRep::Check() { return iter_->Valid(); }
}  // namespace rocksdb
"#,
    ),
    // rocksdb's `MultiScanException& ex; ex.what()` reached the Java
    // bindings' `KVException::what`.
    (
        "java/rocksjni/kv_helper.h",
        r#"namespace rocksdb {
class KVException {
 public:
  const char* what() const { return ""; }
};
}  // namespace rocksdb
"#,
    ),
    (
        "include/rocksdb/multi_scan.h",
        r#"#include <stdexcept>
namespace rocksdb {
class MultiScanException : public std::runtime_error {
 public:
  explicit MultiScanException(const char* message) : std::runtime_error(message) {}
};
}  // namespace rocksdb
"#,
    ),
    (
        "tools/db_bench_tool.cc",
        r#"#include "include/rocksdb/multi_scan.h"
namespace rocksdb {
const char* Describe(const MultiScanException& ex) {
  return ex.what();
}
}  // namespace rocksdb
"#,
    ),
    // rocksdb's multi-CF iterator takes its heap type as a template
    // parameter named like the class it is used with; version_set.cc
    // defines its file pickers, then includes the header whose code uses
    // them.
    (
        "util/heap.h",
        r#"namespace rocksdb {
class BinaryHeap {
 public:
  void push(int v) {}
};
}  // namespace rocksdb
"#,
    ),
    (
        "db/multi_cf_iterator_impl.h",
        r#"#include "util/heap.h"
namespace rocksdb {
template <typename BinaryHeap>
class MultiCfIteratorImpl {
 public:
  void Reset(BinaryHeap& heap) { heap.push(1); }
};
}  // namespace rocksdb
"#,
    ),
    (
        "db/version_set.cc",
        r#"namespace rocksdb {
class FilePicker {
 public:
  int GetNextFile() { return 0; }
};
}  // namespace rocksdb
#include "db/version_set_sync_and_async.h"
"#,
    ),
    (
        "db/version_set_sync_and_async.h",
        r#"namespace rocksdb {
int NextFile() {
  FilePicker fp;
  return fp.GetNextFile();
}
}  // namespace rocksdb
"#,
    ),
    // Reading back from the call reaches an earlier function's local of
    // the same name, not the global the call uses, so its type is no
    // evidence.
    (
        "db/table_cursor.h",
        r#"#include "include/rocksdb/memtablerep.h"
namespace rocksdb {
extern MemTableRep::Iterator* iter;
}  // namespace rocksdb
"#,
    ),
    (
        "db/db_iter.cc",
        r#"#include "include/rocksdb/iterator.h"
#include "db/table_cursor.h"
namespace rocksdb {
void Prepare() {
  Iterator* iter = nullptr;
}
bool Step() {
  return iter->Valid();
}
}  // namespace rocksdb
"#,
    ),
];

/// Upstream `cpp-declared-type-receiver`'s rocksdb cases.
#[test]
fn pr2493_a_declared_type_reaches_the_class_cxx_lookup_finds() {
    let project = index(&[DECLARED_ROCKSDB, DECLARED_CASES]);
    let mut expect = Expect::new(&project);
    // Reproduction: `Iterator* iter; iter->Valid()` is the Iterator the scope
    // sees: `Valid` and `Next` are IteratorBase's, which Iterator derives
    // from, not MemTableRep::Iterator's.
    expect.calls(
        "rocksdb::CountKeys",
        &[
            "rocksdb::DB::NewIterator",
            "rocksdb::Iterator::value",
            "rocksdb::IteratorBase::Next",
            "rocksdb::IteratorBase::Valid",
        ],
    );
    // A reference parameter, a value, and a member the class declares in
    // its header; not ConcurrentTest::State::Get, the one class named State
    // that declares Get.
    expect.calls("rocksdb::IsValid", &["rocksdb::IteratorBase::Valid"]);
    expect.calls("rocksdb::Slot", &["rocksdb::BitFields::Get"]);
    expect.calls(
        "rocksdb::CompactionJob::Advance",
        &[
            "rocksdb::IteratorBase::Next",
            "rocksdb::IteratorBase::Valid",
        ],
    );
    // A nested class is found first from inside a class that inherits it:
    // MemTableRep's own `Iterator`, which SkipListRep inherits, hides
    // rocksdb::Iterator.
    expect.calls(
        "rocksdb::SkipListRep::Check",
        &["rocksdb::MemTableRep::Iterator::Valid"],
    );
    // A class with no such method gets no guess: a method the class only
    // inherits from a library type.
    expect.calls("rocksdb::Describe", &[]);
    // What keeps the call as it was: a template parameter, a class another
    // source file defines, and a declaration read from outside the calling
    // function and its class.
    expect.calls(
        "rocksdb::MultiCfIteratorImpl::Reset",
        &["rocksdb::BinaryHeap::push"],
    );
    expect.calls("rocksdb::NextFile", &["rocksdb::FilePicker::GetNextFile"]);
    expect.calls("rocksdb::Step", &["rocksdb::MemTableRep::Iterator::Valid"]);
    expect.done();
}

/// Upstream `cpp-declared-type-receiver`: a `using` in the namespace around
/// the call comes before a global class of that name. protobuf's upb
/// generator writes `using google::protobuf::Descriptor;` inside `namespace
/// upb::generator`, and its PHP extension declares a C struct `Descriptor`
/// in a header.
#[test]
fn pr2493_a_using_comes_before_a_global_namesake() {
    let project = index(&[&[
        (
            "php/ext/google/protobuf/def.h",
            r#"typedef struct Descriptor {
  int index;
} Descriptor;
"#,
        ),
        (
            "src/google/protobuf/descriptor.h",
            r#"namespace google {
namespace protobuf {
class Descriptor {
 public:
  int FindFieldByNumber(int number) const { return number; }
};
}  // namespace protobuf
}  // namespace google
"#,
        ),
        (
            "upb_generator/common/cpp_to_upb_def.cc",
            r#"#include "src/google/protobuf/descriptor.h"
namespace upb {
namespace generator {
using google::protobuf::Descriptor;
int FindField(const Descriptor* message, int number) {
  return message->FindFieldByNumber(number);
}
}  // namespace generator
}  // namespace upb
"#,
        ),
    ]]);
    let mut expect = Expect::new(&project);
    expect.calls(
        "upb::generator::FindField",
        &["google::protobuf::Descriptor::FindFieldByNumber"],
    );
    expect.done();
}

/// Upstream `cpp-declared-type-receiver`: a class with a base the index does
/// not link, which may declare the method. protobuf's FlatAllocator derives
/// from a `decltype(…)` that names FlatAllocatorImpl. (The receiver is
/// `allocator`, not upstream's `alloc`: the guess the call goes on to reads a
/// receiver word the class's name holds whole, and `alloc` stays unresolved,
/// as it was.)
#[test]
fn pr2530_a_declared_class_with_an_unlinked_base_keeps_the_call() {
    let project = index(&[&[(
        "src/google/protobuf/descriptor.cc",
        r#"namespace google {
namespace protobuf {
namespace internal {
template <typename... T>
class FlatAllocatorImpl {
 public:
  void PlanArray(int array_size) {}
};
template <typename... T>
FlatAllocatorImpl<T...> ApplyTypeList(int);
class FlatAllocator : public decltype(ApplyTypeList<char, int>(0)) {};
}  // namespace internal
void PlanAllocationSize(internal::FlatAllocator& allocator) {
  allocator.PlanArray(1);
}
}  // namespace protobuf
}  // namespace google
"#,
    )]]);
    let mut expect = Expect::new(&project);
    expect.calls(
        "google::protobuf::PlanAllocationSize",
        &["google::protobuf::internal::FlatAllocatorImpl::PlanArray"],
    );
    expect.done();
}

// ----- what C++ lookup leaves alone ------------------------------------------

/// Two namespaces each declare an `Iterator`, and a third class of that name
/// is nested in a class: a declared `ns1::Iterator*` is ns1's, whichever file
/// lists first.
fn two_iterators(first: &str, second: &str) -> Indexed {
    let one = format!("{first}/iterator.h");
    let two = format!("{second}/iterator.h");
    let scan = format!(
        "#include \"{first}/iterator.h\"\n#include \"{second}/iterator.h\"\nnamespace app {{\nvoid Scan(ns1::Iterator* it, ns2::Iterator* other) {{\n  it->Next();\n  other->Next();\n}}\n}}  // namespace app\n"
    );
    let mut project = Project::new()
        .file(
            &one,
            "namespace ns1 {\nclass Iterator {\n public:\n  void Next() {}\n};\n}  // namespace ns1\n",
        )
        .file(
            &two,
            "namespace ns2 {\nclass Iterator {\n public:\n  void Next() {}\n};\n}  // namespace ns2\n",
        )
        .file(
            "table/table.h",
            "namespace table {\nclass Table {\n public:\n  class Iterator {\n   public:\n    void Next() {}\n  };\n};\n}  // namespace table\n",
        );
    project = project.file("app/scan.cc", &scan);
    project.index()
}

/// A namesake in another namespace never takes a declared receiver's call,
/// in either order of the directories that declare them.
#[test]
fn a_declared_type_in_one_of_two_namespaces_reaches_its_own_class() {
    for (first, second) in [("a", "z"), ("z", "a")] {
        let project = two_iterators(first, second);
        let mut expect = Expect::new(&project);
        expect.typed(
            "app::Scan",
            &["ns1::Iterator::Next @0.9", "ns2::Iterator::Next @0.9"],
        );
        expect.done();
    }
}

/// A template parameter's pointer and a smart pointer holding a library type
/// call no project method, though the project has one of that name.
#[test]
fn a_template_parameter_or_a_held_library_type_calls_no_project_method() {
    let project = index(&[&[
        (
            "util/visitor.h",
            "namespace util {\nclass Visitor {\n public:\n  void Accept() {}\n};\nclass Slice {\n public:\n  unsigned size() const { return 0; }\n};\n}  // namespace util\n",
        ),
        (
            "util/use.cc",
            "#include <memory>\n#include <string>\n#include \"util/visitor.h\"\nnamespace util {\ntemplate <class T>\nvoid Visit(T* x) {\n  x->Accept();\n}\nunsigned Length() {\n  std::unique_ptr<std::string> s;\n  return s->size();\n}\n}  // namespace util\n",
        ),
    ]]);
    let mut expect = Expect::new(&project);
    expect.calls("util::Visit", &[]);
    expect.calls("util::Length", &[]);
    expect.done();
}

/// A class that lacks the method, with a base the index doesn't link, may
/// inherit it: the call goes on as it did, and the typed path adds no edge
/// to the namesake that only shares the method's name.
#[test]
fn a_class_with_an_unlinked_base_gets_no_typed_edge_to_a_namesake() {
    let project = index(&[&[
        (
            "app/holder.h",
            "namespace app {\nclass Impl {\n public:\n  void Run() {}\n};\nImpl Make();\nclass Holder : public decltype(Make()) {};\nclass Unrelated {\n public:\n  void Run() {}\n};\n}  // namespace app\n",
        ),
        (
            "app/use.cc",
            "#include <memory>\n#include \"app/holder.h\"\nnamespace app {\nvoid Raw(Holder* holder) {\n  holder->Run();\n}\nvoid Held(std::unique_ptr<Holder> holder) {\n  holder->Run();\n}\n}  // namespace app\n",
        ),
    ]]);
    let graph = project.graph();
    let mut expect = Expect::new(&project);
    for caller in ["app::Raw", "app::Held"] {
        let typed: Vec<String> = callees(graph, caller, true)
            .into_iter()
            .filter(|callee| callee.starts_with("app::Unrelated::") && callee.ends_with("@0.9"))
            .collect();
        expect.same(caller, typed, &[]);
    }
    expect.done();
}
