//! C++ calls on data members: of the calling method's class wherever it is
//! declared, and reached through member chains.
//!
//! A receiver the calling function does not declare is looked up as a data
//! member of the function's class, wherever the class is declared, then of
//! the classes it derives from, not through a base that depends on the
//! template's parameters; a gtest `TEST_F` body's class derives from its
//! fixture (upstream `df3ce972` #2533). A call on a member chain (`a.b.m()`,
//! `a->b->m()`, `this->p_.m()`), which this port's extractor records by its
//! last member (`b.m`), is read where it is written and typed member by
//! member: a library type's member calls none of the project's methods
//! (`6e884d7b` #2626), a project class's member its class's method
//! (`e8ec7fd8` #2627), an inherited member too (`e2b0cf5e` #2628), and an
//! anonymous union's or struct's members are the enclosing class's
//! (`5994edb3` #2731).
//!
//! The tests are the upstream test files' versions at v1.6.4 (`461a5d87`):
//! `cpp-member-receiver` (10), `cpp-member-chain-outside-calls` (6),
//! `cpp-member-chain-project-calls` (6), `cpp-member-chain-base-members`
//! (5) and `cpp-anonymous-union-members` (5), then this port's fixtures from
//! the audit's probes and its negatives.

use super::cpp_receivers::{Expect, Files, Shape, callees_shaped, index};
use super::support::Graph;

/// `caller`'s callees as `qualified @confidence`, those whose text holds
/// `needle`.
fn typed_holding(expect: &mut Expect<'_>, caller: &str, needle: &str, expected: &[&str]) {
    let actual: Vec<String> = callees_shaped(expect.graph, caller, Shape::Confidence)
        .into_iter()
        .filter(|callee| callee.contains(needle))
        .collect();
    expect.same(&format!("{caller} holding {needle}"), actual, expected);
}

/// `caller`'s callees as `qualified @confidence`, which must not hold
/// `unwanted`.
fn typed_lacking(expect: &mut Expect<'_>, caller: &str, unwanted: &str) {
    let actual = callees_shaped(expect.graph, caller, Shape::Confidence);
    if actual.iter().any(|callee| callee == unwanted) {
        expect.same(&format!("{caller} without {unwanted}"), actual, &[]);
    }
}

/// The ids of the functions and methods whose name (not qualified) is
/// `name` (upstream's `n.name === name`).
fn named_ids<'g>(graph: &'g Graph, name: &str) -> Vec<&'g str> {
    graph
        .nodes
        .iter()
        .filter(|node| node.name == name && matches!(node.kind.as_str(), "method" | "function"))
        .map(|node| node.id.as_str())
        .collect()
}

/// The `calls` callees of the functions and methods named `name`, as
/// `qualified` (`qualified:startLine` with `with_line`), sorted.
fn calls_named(graph: &Graph, name: &str, with_line: bool) -> Vec<String> {
    let ids = named_ids(graph, name);
    assert!(!ids.is_empty(), "no function or method named {name}");
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "calls" && ids.contains(&edge.source.as_str()))
        .filter_map(|edge| graph.node(&edge.target))
        .map(|target| {
            if with_line {
                format!("{}:{}", target.qualified_name, target.start_line)
            } else {
                target.qualified_name.clone()
            }
        })
        .collect();
    out.sort();
    out
}

fn expect_named(expect: &mut Expect<'_>, name: &str, expected: &[&str]) {
    let actual = calls_named(expect.graph, name, false);
    expect.same(name, actual, expected);
}

/// rocksdb's DBImpl, trimmed: declared in db_impl.h, its methods defined in
/// other files.
const ROCKSDB: Files<'static> = &[
    (
        "db/version_set.h",
        r#"namespace rocksdb {
class ColumnFamilySet {
 public:
  int NumberOfColumnFamilies() const { return 0; }
};
class VersionSet {
 public:
  ColumnFamilySet* GetColumnFamilySet() { return nullptr; }
  void SetLastSequence(int s) {}
};
class ColumnFamilyHandleImpl {
 public:
  ColumnFamilySet* GetColumnFamilySet() { return nullptr; }
  void SetLastSequence(int s) {}
};
class Statistics {
 public:
  bool load() const { return false; }
};
}  // namespace rocksdb
"#,
    ),
    (
        "monitoring/instrumented_mutex.h",
        r#"namespace rocksdb {
class InstrumentedMutex {
 public:
  void Lock() {}
  void Unlock() {}
};
namespace port {
class Mutex {
 public:
  void Lock() {}
  void Unlock() {}
};
}  // namespace port
}  // namespace rocksdb
"#,
    ),
];

const DB_IMPL_H: &str = r#"#include <atomic>
#include <memory>
#include "db/version_set.h"
#include "monitoring/instrumented_mutex.h"
namespace rocksdb {
class DBImpl {
 public:
  void WriteImpl();
  void FlushMemTable();
 protected:
  std::unique_ptr<VersionSet> versions_;
  InstrumentedMutex mutex_;
  std::atomic<bool> shutting_down_;
};
}  // namespace rocksdb
"#;

/// Upstream `cpp-member-receiver`: a data member of the calling method's
/// class.
mod callers_members {
    use super::*;

    #[test]
    fn reproduction_one_the_class_declares_in_another_header() {
        let project = index(&[
            ROCKSDB,
            &[
                ("db/db_impl/db_impl.h", DB_IMPL_H),
                (
                    "db/db_impl/db_impl_write.cc",
                    r#"#include "db/db_impl/db_impl.h"
namespace rocksdb {
// Another function's local of the name, which the method does not see.
void UnlockStale(port::Mutex* mutex_) { mutex_->Unlock(); }
void DBImpl::WriteImpl() {
  mutex_.Lock();
  versions_->SetLastSequence(1);
  versions_->GetColumnFamilySet()->NumberOfColumnFamilies();
  if (shutting_down_.load()) return;
  mutex_.Unlock();
}
}  // namespace rocksdb
"#,
                ),
            ],
        ]);
        let mut expect = Expect::new(&project);
        // A `std::atomic<bool>` member calls no method of the project's.
        expect.typed(
            "rocksdb::DBImpl::WriteImpl",
            &[
                "rocksdb::ColumnFamilySet::NumberOfColumnFamilies @0.85",
                "rocksdb::InstrumentedMutex::Lock @0.9",
                "rocksdb::InstrumentedMutex::Unlock @0.9",
                "rocksdb::VersionSet::GetColumnFamilySet @0.9",
                "rocksdb::VersionSet::SetLastSequence @0.9",
            ],
        );
        expect.done();
    }

    #[test]
    fn one_declared_below_the_inline_method_that_uses_it_and_one_a_base_class_declares() {
        let project = index(&[
            ROCKSDB,
            &[
                ("db/db_impl/db_impl.h", DB_IMPL_H),
                (
                    "db/memtable_list.h",
                    r#"namespace rocksdb {
class MemTableListVersion {
 public:
  int NumNotFlushed() const { return 0; }
};
class MemTable {
 public:
  int NumNotFlushed() const { return 1; }
};
class MemTableList {
 public:
  bool IsFlushPending() const { return current_->NumNotFlushed() > 0; }
  // A line that starts with a dereference is code, not a comment.
  int Pick(const int* first) const {
    return Choose(0,
                  *first);
  }
 private:
  int Choose(int a, int b) const { return a + b; }
  /*
  MemTable* current_;
  */
  MemTableListVersion* current_;
};
}  // namespace rocksdb
"#,
                ),
                (
                    "db/db_impl/db_impl_secondary.h",
                    r#"#include "db/db_impl/db_impl.h"
namespace rocksdb {
class DBImplSecondary : public DBImpl {
 public:
  void TryCatchUpWithPrimary();
};
}  // namespace rocksdb
"#,
                ),
                (
                    "db/db_impl/db_impl_secondary.cc",
                    r#"#include "db/db_impl/db_impl_secondary.h"
namespace rocksdb {
void DBImplSecondary::TryCatchUpWithPrimary() {
  versions_->SetLastSequence(2);
}
}  // namespace rocksdb
"#,
                ),
            ],
        ]);
        let mut expect = Expect::new(&project);
        expect.typed(
            "rocksdb::MemTableList::IsFlushPending",
            &["rocksdb::MemTableListVersion::NumNotFlushed @0.9"],
        );
        expect.typed(
            "rocksdb::DBImplSecondary::TryCatchUpWithPrimary",
            &["rocksdb::VersionSet::SetLastSequence @0.9"],
        );
        expect.done();
    }

    #[test]
    fn a_gtest_test_f_body_s_fixture_member() {
        let project = index(&[&[
            (
                "include/rocksdb/iterator.h",
                r#"namespace rocksdb {
class IteratorBase {
 public:
  virtual void SeekToFirst() = 0;
};
class Iterator : public IteratorBase {};
class MemTableRep {
 public:
  class Iterator {
   public:
    virtual void SeekToFirst() = 0;
  };
};
class DB {
 public:
  virtual Iterator* NewIterator() = 0;
};
}  // namespace rocksdb
"#,
            ),
            (
                "db/db_test_util.h",
                r#"#include "include/rocksdb/iterator.h"
namespace rocksdb {
class DBTestBase {
 protected:
  DB* db_;
};
}  // namespace rocksdb
"#,
            ),
            (
                "db/db_iterator_test.cc",
                r#"#include "db/db_test_util.h"
namespace rocksdb {
class DBIteratorTest : public DBTestBase {};
TEST_F(DBIteratorTest, IterSeekToFirst) {
  auto iter = db_->NewIterator();
  iter->SeekToFirst();
}
}  // namespace rocksdb
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed(
            "rocksdb::TEST_F",
            &[
                "rocksdb::DB::NewIterator @0.9",
                "rocksdb::IteratorBase::SeekToFirst @0.9",
            ],
        );
        expect.done();
    }

    #[test]
    fn a_member_of_the_class_itself_not_one_of_a_class_nested_in_it() {
        // rocksdb's `MultiScan::MultiScanIterator` has a `scan_opts_` of its own.
        let project = index(&[&[
            (
                "table/multi_scan.h",
                r#"namespace rocksdb {
class ScanOptions {
 public:
  int size() const { return 0; }
};
class ScanRanges {
 public:
  int size() const { return 1; }
};
class MultiScan {
 public:
  class MultiScanIterator {
   private:
    ScanRanges* scan_opts_;
  };
  int Count() const;
 private:
  ScanOptions* scan_opts_;
};
}  // namespace rocksdb
"#,
            ),
            (
                "table/multi_scan.cc",
                r#"#include "table/multi_scan.h"
namespace rocksdb {
int MultiScan::Count() const { return scan_opts_->size(); }
}  // namespace rocksdb
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed(
            "rocksdb::MultiScan::Count",
            &["rocksdb::ScanOptions::size @0.9"],
        );
        expect.done();
    }

    #[test]
    fn the_declaration_in_the_caller_s_own_translation_unit_of_classes_that_share_a_name() {
        // google/leveldb's memenv.cc and fault_injection_test.cc each declare a `FileState`.
        let project = index(&[&[
            (
                "include/leveldb/slice.h",
                r#"namespace leveldb {
class Slice {
 public:
  int size() const { return 0; }
};
class Block {
 public:
  int size() const { return 1; }
};
}  // namespace leveldb
"#,
            ),
            (
                "helpers/memenv/memenv.cc",
                r#"#include "include/leveldb/slice.h"
namespace leveldb {
class FileState {
 public:
  int Size() const;
 private:
  Slice* blocks_;
};
int FileState::Size() const { return blocks_->size(); }
}  // namespace leveldb
"#,
            ),
            (
                "db/fault_injection_test.cc",
                r#"#include "include/leveldb/slice.h"
namespace leveldb {
class FileState {
 public:
  int Size() const;
 private:
  Block* blocks_;
};
int FileState::Size() const { return blocks_->size(); }
}  // namespace leveldb
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        let graph = expect.graph;
        let mut by_file: Vec<String> = graph
            .nodes
            .iter()
            .filter(|node| {
                node.kind == "method" && node.qualified_name == "leveldb::FileState::Size"
            })
            .map(|node| {
                let callees: Vec<String> = graph
                    .edges
                    .iter()
                    .filter(|edge| edge.kind == "calls" && edge.source == node.id)
                    .filter_map(|edge| graph.node(&edge.target))
                    .map(|target| target.qualified_name.clone())
                    .collect();
                format!("{} {callees:?}", node.file_path)
            })
            .collect();
        by_file.sort();
        expect.same(
            "FileState::Size by file",
            by_file,
            &[
                r#"db/fault_injection_test.cc ["leveldb::Block::size"]"#,
                r#"helpers/memenv/memenv.cc ["leveldb::Slice::size"]"#,
            ],
        );
        expect.done();
    }

    #[test]
    fn not_a_base_that_depends_on_the_template_s_parameters_where_a_bare_name_is_not_looked_up() {
        let project = index(&[
            ROCKSDB,
            &[
                ("db/db_impl/db_impl.h", DB_IMPL_H),
                (
                    "util/heap_test.cc",
                    r#"#include "db/db_impl/db_impl.h"
namespace rocksdb {
template <typename T>
class Holder {
 protected:
  InstrumentedMutex mutex_;
};
port::Mutex mutex_;
template <typename T>
class Guard : public Holder<T> {
 public:
  void Enter() { mutex_.Lock(); }
};
}  // namespace rocksdb
"#,
                ),
            ],
        ]);
        let mut expect = Expect::new(&project);
        // C++ finds the namespace's `mutex_` here: `this->mutex_` would name the base's.
        typed_lacking(
            &mut expect,
            "rocksdb::Guard::Enter",
            "rocksdb::InstrumentedMutex::Lock @0.9",
        );
        expect.done();
    }
}

/// Upstream `cpp-member-receiver`: what keeps the call as it was.
mod members_kept_as_before {
    use super::*;

    #[test]
    fn a_local_of_the_name_that_the_scan_cannot_read() {
        let project = index(&[
            ROCKSDB,
            &[
                ("db/db_impl/db_impl.h", DB_IMPL_H),
                (
                    "db/db_impl/db_impl_compaction_flush.cc",
                    r#"#include "db/db_impl/db_impl.h"
namespace rocksdb {
void DBImpl::FlushMemTable() {
  auto mutex_ = GetFlushMutex();
  mutex_->Lock();
}
}  // namespace rocksdb
"#,
                ),
            ],
        ]);
        let mut expect = Expect::new(&project);
        // `mutex_` here is the local, not the member.
        typed_lacking(
            &mut expect,
            "rocksdb::DBImpl::FlushMemTable",
            "rocksdb::InstrumentedMutex::Lock @0.9",
        );
        expect.done();
    }

    #[test]
    fn a_parameter_of_a_method_the_class_declares_which_is_no_member() {
        // rocksdb's DB declares `CreateColumnFamilies(const std::vector<…>&
        // column_families, …)`. (The function declares no local of the names:
        // one the scan reads would decide first.)
        let project = index(&[
            ROCKSDB,
            &[
                (
                    "db/db_impl/db_impl.h",
                    r#"#include <atomic>
#include <memory>
#include "db/version_set.h"
#include "monitoring/instrumented_mutex.h"
namespace rocksdb {
class DBImpl {
 public:
  void WriteImpl();
  void FlushMemTable();
  void CreateColumnFamilies(std::vector<int>* column_families,
                            int* handles);
  int CountColumnFamilies();
  ColumnFamilySet* stats() const;
 protected:
  std::unique_ptr<VersionSet> versions_;
  InstrumentedMutex mutex_;
  std::atomic<bool> shutting_down_;
};
}  // namespace rocksdb
"#,
                ),
                (
                    "db/db_impl/db_impl_write.cc",
                    r#"#include "db/db_impl/db_impl.h"
namespace rocksdb {
int DBImpl::CountColumnFamilies() {
  if (stats->load()) return 0;
  return column_families->NumberOfColumnFamilies();
}
}  // namespace rocksdb
"#,
                ),
            ],
        ]);
        let mut expect = Expect::new(&project);
        typed_holding(
            &mut expect,
            "rocksdb::DBImpl::CountColumnFamilies",
            "NumberOfColumnFamilies",
            &["rocksdb::ColumnFamilySet::NumberOfColumnFamilies @0.7"],
        );
        // Nor is a method the class declares (`stats()`) a member of its
        // name. Upstream then guesses `Statistics::load` by the method's name
        // (0.7); a receiver nothing types binds a candidate here only when it
        // shares a word with the owner (KNOWN_DIFFS "Receiver words"), which
        // `stats` does not.
        typed_holding(
            &mut expect,
            "rocksdb::DBImpl::CountColumnFamilies",
            "load",
            &[],
        );
        expect.done();
    }

    #[test]
    fn a_member_of_a_template_parameter_s_type() {
        // rocksdb's `ComparatorWithU64TsImpl<TComparator>` holds a `TComparator cmp_without_ts_`.
        let project = index(&[&[(
            "util/comparator.cc",
            r#"namespace rocksdb {
class Comparator {
 public:
  int timestamp_size() const { return 0; }
};
template <typename TComparator>
class ComparatorWithU64TsImpl {
 public:
  int Check() const { return cmp_without_ts_.timestamp_size(); }
 private:
  TComparator cmp_without_ts_;
};
// rocksdb's clock cache test reaches its shard through a dependent alias.
class ClockCacheShard {
 public:
  void Insert(int key) {}
};
template <class ClockCache>
class ClockCacheTest {
 public:
  using Shard = typename ClockCache::Shard;
  void Insert(int key) { shard_->Insert(key); }
 private:
  Shard* shard_ = nullptr;
};
}  // namespace rocksdb
"#,
        )]]);
        let mut expect = Expect::new(&project);
        // Upstream guesses `Comparator::timestamp_size` by the method's name
        // (0.7); `cmp_without_ts_` shares no word with the owner, so this
        // port takes none (KNOWN_DIFFS "Receiver words").
        expect.typed("rocksdb::ComparatorWithU64TsImpl::Check", &[]);
        expect.typed(
            "rocksdb::ClockCacheTest::Insert",
            &["rocksdb::ClockCacheShard::Insert @0.65"],
        );
        expect.done();
    }

    #[test]
    fn a_member_a_base_class_template_declares_through_an_alias_of_its_parameter() {
        // protobuf's MapIteratorBase<kIsMutable> holds a `MapFieldBase* map_` through
        // `using MapFieldBase = std::conditional_t<kIsMutable, internal::MapFieldBase, …>`.
        let project = index(&[&[
            (
                "src/google/protobuf/map_field.h",
                r#"#include <type_traits>
namespace google {
namespace protobuf {
namespace internal {
class MapFieldBase {
 public:
  void SetMapDirty() {}
};
}  // namespace internal
template <bool kIsMutable>
class MapIteratorBase {
 protected:
  using MapFieldBase = std::conditional_t<kIsMutable, internal::MapFieldBase, const internal::MapFieldBase>;
  MapFieldBase* map_;
};
class MapIterator : public MapIteratorBase<true> {
 public:
  void MutableValueRef() { map_->SetMapDirty(); }
};
}  // namespace protobuf
}  // namespace google
"#,
            ),
            (
                "src/google/protobuf/map_field.cc",
                "#include \"src/google/protobuf/map_field.h\"\n",
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed(
            "google::protobuf::MapIterator::MutableValueRef",
            &["google::protobuf::internal::MapFieldBase::SetMapDirty @0.9"],
        );
        expect.done();
    }
}

/// Upstream `cpp-member-chain-outside-calls`: a call on a member chain of a
/// type from outside the project.
mod chains_outside {
    use super::*;

    const FILES: Files<'static> = &[
        (
            "src/types.h",
            r#"namespace rocksdb {
template <class T, int kSize = 8>
class autovector {
 public:
  void emplace_back(T v) {}
  void clear() {}
  int size() const { return 0; }
};
class BlobContents {
 public:
  int size() const { return 0; }
};
}  // namespace rocksdb
namespace proto {
class Option {
 public:
  bool has_value() const { return false; }
};
}  // namespace proto
namespace util {
class Status {
 public:
  bool ok() const { return true; }
};
}  // namespace util
class FilePtr {
 public:
  void reset() {}
};
class Engine {
 public:
  void Run() {}
};
"#,
        ),
        (
            "src/use.cc",
            r#"#include <memory>
#include <optional>
#include <string>
#include <vector>
#include "absl/status/status.h"
#include "src/types.h"
struct Options {
  std::vector<int> cf_paths;
  std::string name;
};
struct Rep {
  std::string db_id;
};
struct Props {
  Rep rep;
};
struct State {
  std::optional<int> child_pid;
  std::shared_ptr<Engine> engine;
  Engine plain;
  absl::Status status;
};
void Library(Options& options) { options.cf_paths.emplace_back(1); options.name.size(); }
void TwoHops(Props* props) { props->rep.db_id.size(); }
void Optional(State* state) { state->child_pid.has_value(); }
void HolderOwn(State& state) { state.engine.reset(); }
void OutsideQualified(State& state) { state.status.ok(); }
void HolderArrow(State& state) { state.engine->Run(); }
void ProjectMember(State& state) { state.plain.Run(); }
class Cache {
 public:
  void Touch() { this->keys_.clear(); this->engine_->Run(); }
 private:
  std::vector<int> keys_;
  Engine* engine_;
};
template <class T>
struct Box {
  std::vector<T> items;
  std::unique_ptr<T> owner;
};
template <class T>
void Drain(Box<T>& box) { box.items.clear(); box.owner.reset(); }
"#,
        ),
    ];

    #[test]
    fn a_member_chain_of_a_type_from_outside_the_project_calls_none_of_its_methods() {
        let project = index(&[FILES]);
        let mut expect = Expect::new(&project);
        // A library container's or string's method reached through a member.
        expect_named(&mut expect, "Library", &[]);
        expect_named(&mut expect, "TwoHops", &[]);
        // An optional's method, and a smart pointer's own through `.`.
        expect_named(&mut expect, "Optional", &[]);
        expect_named(&mut expect, "HolderOwn", &[]);
        // A type under a namespace the project declares nothing in.
        expect_named(&mut expect, "OutsideQualified", &[]);
        // `->` on a smart pointer, and a member of a project class's type,
        // still call the project's.
        expect_named(&mut expect, "HolderArrow", &["Engine::Run"]);
        expect_named(&mut expect, "ProjectMember", &["Engine::Run"]);
        // A chain through `this`.
        expect_named(&mut expect, "Touch", &["Engine::Run"]);
        // A library template of a template parameter's type is still the library's.
        expect_named(&mut expect, "Drain", &[]);
        expect.done();
    }
}

/// Upstream `cpp-member-chain-project-calls`: a call on a member chain of a
/// project class.
mod chains_project {
    use super::*;

    const FILES: Files<'static> = &[
        (
            "src/types.h",
            r#"class ArenaWrappedDBIter {
 public:
  void Next() {}
};
class Random {
 public:
  unsigned Next() { return 0; }
};
class ClippingIterator {
 public:
  int user_key() const { return 1; }
};
class InternalKey {
 public:
  int user_key() const { return 0; }
};
class InMemoryEnv {
 public:
  void NewWritableFile() {}
};
class Env {
 public:
  virtual void NewWritableFile() {}
};
class Other {
 public:
  void Shared() {}
};
class Base {
 public:
  void Shared() {}
};
class Derived : public Base {};
class Free {
 public:
  void Missing() {}
};
class Lacking {
 public:
  void Something() {}
};
class Cache {
 public:
  void Put(int k, int v) {}
};
class Table {
 public:
  void Put(int k) {}
  void Put(int k, int v) {}
};
class Random64 {
 public:
  unsigned Next() { return 1; }
};
"#,
        ),
        // Two files each declare a `SharedState` of their own, with members of the same name.
        (
            "src/a_shared.h",
            r#"#include "src/types.h"
struct SharedState {
  Random rand;
};
"#,
        ),
        (
            "src/bench.cc",
            r#"#include "src/types.h"
struct SharedState {
  Random64 rand;
};
void Bench(SharedState* shared) { shared->rand.Next(); }
"#,
        ),
        (
            "src/use.cc",
            r#"#include "src/types.h"
struct ThreadState {
  Random rnd;
};
struct FileMeta {
  InternalKey smallest;
};
struct Options {
  Env* env;
};
struct Holder {
  Derived d;
  Lacking l;
  Table table;
};
struct Outer {
  ThreadState inner;
};
void Rand(ThreadState* thread) { thread->rnd.Next(); }
void Key(FileMeta& meta) { meta.smallest.user_key(); }
void EnvCall(Options& options) { options.env->NewWritableFile(); }
void TwoHops(Outer* o) { o->inner.rnd.Next(); }
void Inherited(Holder& h) { h.d.Shared(); }
void Lacks(Holder& h) { h.l.Missing(); }
void Overload(Holder& h) { h.table.Put(1, 2); }
class Worker {
 public:
  void Next() {}
  void Step() { this->state_.rnd.Next(); }
 private:
  ThreadState state_;
};
"#,
        ),
    ];

    #[test]
    fn a_member_chain_of_a_project_class_calls_its_class_s_method() {
        let project = index(&[FILES]);
        let mut expect = Expect::new(&project);
        // The method of the member's class, not a namesake's.
        expect_named(&mut expect, "Rand", &["Random::Next"]);
        expect_named(&mut expect, "Key", &["InternalKey::user_key"]);
        expect_named(&mut expect, "EnvCall", &["Env::NewWritableFile"]);
        // Through two members.
        expect_named(&mut expect, "TwoHops", &["Random::Next"]);
        // A method the member's class inherits, and none when the class lacks it.
        expect_named(&mut expect, "Inherited", &["Base::Shared"]);
        expect_named(&mut expect, "Lacks", &[]);
        // Of the class's overloads, the one the arguments fit.
        let overload = calls_named(expect.graph, "Overload", true);
        expect.same("Overload", overload, &["Table::Put:49"]);
        // A chain through `this` is no call on the calling method's own class.
        expect_named(&mut expect, "Step", &["Random::Next"]);
        // A member of the file's own class, not of another file's class of that name.
        expect_named(&mut expect, "Bench", &["Random64::Next"]);
        expect.done();
    }
}

/// Upstream `cpp-member-chain-base-members`: a call on a member chain
/// through an inherited member.
mod chains_inherited {
    use super::*;

    const FILES: Files<'static> = &[
        (
            "src/types.h",
            r#"class ArenaStats {
 public:
  long getTickerCount(int t) const { return 0; }
};
class Statistics {
 public:
  virtual long getTickerCount(int t) const { return 1; }
};
class BlockNamesake {
 public:
  const char* Name() const { return "block"; }
};
class TableFactory {
 public:
  virtual const char* Name() const { return "table"; }
};
class MemTableNamesake {
 public:
  void CreateMemTableRep() {}
};
class MemTableRepFactory {
 public:
  virtual void CreateMemTableRep() {}
};
class FilePtr {
 public:
  void reset() {}
};
class Other {
 public:
  void Flush() {}
};
class Inner {
 public:
  void Flush() {}
};
"#,
        ),
        (
            "src/options.h",
            r#"#include <memory>
#include "src/types.h"
struct DBOptions {
  Statistics* statistics = nullptr;
};
struct AdvancedColumnFamilyOptions {
  MemTableRepFactory* memtable_factory = nullptr;
};
struct ColumnFamilyOptions : public AdvancedColumnFamilyOptions {
  std::shared_ptr<TableFactory> table_factory;
};
struct Options : public DBOptions, public ColumnFamilyOptions {};
struct Shadowing : public DBOptions {
  Inner statistics;
};
"#,
        ),
        (
            "src/use.cc",
            r#"#include "src/options.h"
void Stats(Options& options) { options.statistics->getTickerCount(0); }
void Table(Options* options) { options->table_factory->Name(); }
void Memtable(const Options& opts) { opts.memtable_factory->CreateMemTableRep(); }
void HolderOwn(Options& options) { options.table_factory.reset(); }
void Shadowed(Shadowing& s) { s.statistics.Flush(); }
struct Holder {
  Options opts;
};
void Deep(Holder* h) { h->opts.statistics->getTickerCount(1); }
"#,
        ),
    ];

    #[test]
    fn a_member_chain_through_an_inherited_member_reaches_its_class() {
        let project = index(&[FILES]);
        let mut expect = Expect::new(&project);
        // A member the object's class inherits from either base.
        expect_named(&mut expect, "Stats", &["Statistics::getTickerCount"]);
        expect_named(&mut expect, "Table", &["TableFactory::Name"]);
        // A member inherited through two levels.
        expect_named(
            &mut expect,
            "Memtable",
            &["MemTableRepFactory::CreateMemTableRep"],
        );
        // An inherited library member's own method calls none of the project's.
        expect_named(&mut expect, "HolderOwn", &[]);
        // The class's own member before a base's of the same name.
        expect_named(&mut expect, "Shadowed", &["Inner::Flush"]);
        // An inherited member further down a chain.
        expect_named(&mut expect, "Deep", &["Statistics::getTickerCount"]);
        expect.done();
    }
}

/// Upstream `cpp-anonymous-union-members`: a call through a member of an
/// anonymous union.
mod anonymous_unions {
    use super::*;

    const FILES: Files<'static> = &[
        (
            "src/arenastring.h",
            r#"namespace google {
namespace protobuf {
class StringNamesake {
 public:
  void ClearToEmpty() {}
};
class Arena {
 public:
  static void Destroy() {}
};
class SizeNamesake {
 public:
  int Get() const { return 0; }
};
namespace internal {
class ArenaStringPtr {
 public:
  void ClearToEmpty() {}
  void Destroy() {}
};
class CachedSize {
 public:
  int Get() const { return 1; }
};
}  // namespace internal
}  // namespace protobuf
}  // namespace google
"#,
        ),
        (
            "src/any.pb.h",
            r#"#include "src/arenastring.h"
namespace google {
namespace protobuf {
class Any final {
 public:
  void clear_type_url();
  int GetCachedSize() const { return _impl_._cached_size_.Get(); }
  static void SharedDtor(Any& this_);
 private:
  struct Impl_ {
    ::google::protobuf::internal::ArenaStringPtr type_url_;
    ::google::protobuf::internal::CachedSize _cached_size_;
  };
  union { Impl_ _impl_; };
};
inline void Any::clear_type_url() { _impl_.type_url_.ClearToEmpty(); }
}  // namespace protobuf
}  // namespace google
"#,
        ),
        (
            "src/any.pb.cc",
            r#"#include "src/any.pb.h"
namespace google {
namespace protobuf {
void Any::SharedDtor(Any& this_) { this_._impl_.type_url_.Destroy(); }
}  // namespace protobuf
}  // namespace google
"#,
        ),
        (
            "src/value.h",
            r#"class Inner {
 public:
  void Flush() {}
};
class Other {
 public:
  void Flush() {}
};
class string_value {
 public:
  const char* data() const { return ""; }
};
class StrNamesake {
 public:
  const char* data() const { return ""; }
};
class value {
 public:
  union {
    int int_value;
    string_value text;
  };
};
struct Arg {
  value value_;
  const char* Data() { return value_.text.data(); }
};
struct Tagged {
  union { Inner a; } u;
  Other a;
};
void UseTagged(Tagged& t) { t.a.Flush(); }
struct Outer {
  struct Named { Inner b; } named;
  Other b;
};
void UseOuter(Outer& o) { o.b.Flush(); }
struct Box {
  template <typename T> struct Helper { Other h; };
  template <typename T> struct Helper<T*> {
    Inner h;
  };
  Other h;
};
void UseBox(Box& b) { b.h.Flush(); }
"#,
        ),
    ];

    #[test]
    fn a_member_of_an_anonymous_union_is_the_enclosing_class_s() {
        let project = index(&[FILES]);
        let mut expect = Expect::new(&project);
        // A method defined outside its class reaches the class's union member.
        expect.calls(
            "google::protobuf::Any::clear_type_url",
            &["google::protobuf::internal::ArenaStringPtr::ClearToEmpty"],
        );
        // A method inside the class reaches a union member declared below it.
        expect.calls(
            "google::protobuf::Any::GetCachedSize",
            &["google::protobuf::internal::CachedSize::Get"],
        );
        // A chain through an object's union member.
        expect.calls(
            "google::protobuf::Any::SharedDtor",
            &["google::protobuf::internal::ArenaStringPtr::Destroy"],
        );
        // A union member of a class-typed member of the caller's class.
        expect.calls("Arg::Data", &["string_value::data"]);
        // A union with a declarator, a named nested struct or a
        // specialization keeps its members to itself.
        expect.calls("UseTagged", &["Other::Flush"]);
        expect.calls("UseOuter", &["Other::Flush"]);
        expect.calls("UseBox", &["Other::Flush"]);
        expect.done();
    }
}

/// The audit's probes (v0.55.1 and v0.56.2 reruns): a member declared in a
/// header of another stem.
mod audit_probes {
    use super::*;

    #[test]
    fn a12_a_member_declared_in_the_class_s_header_types_a_call_in_another_file() {
        let project = index(&[&[
            (
                "db_impl.h",
                r#"class VersionSet { public: void* GetColumnFamilySet() { return nullptr; } };
class Other { public: void* GetColumnFamilySet() { return nullptr; } };
class DBImpl {
 public:
  void Write();
  VersionSet* versions_;
};
"#,
            ),
            (
                "db_impl_write.cc",
                r#"#include "db_impl.h"
void DBImpl::Write() {
  versions_->GetColumnFamilySet();
}
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed("DBImpl::Write", &["VersionSet::GetColumnFamilySet @0.9"]);
        expect.done();
    }

    #[test]
    fn a20b_a_member_s_qualified_type_is_its_class_not_a_nested_namesake() {
        let project = index(&[&[
            (
                "desc.h",
                r#"namespace google {
class Descriptor {
 public:
  class ExtensionRange {
   public:
    const void* file() const { return nullptr; }
  };
  const void* file() const { return nullptr; }
};
}
"#,
            ),
            (
                "holder.h",
                r#"#include "desc.h"
class Holder {
 public:
  void Use();
  google::Descriptor* descriptor;
};
"#,
            ),
            (
                "use.cc",
                r#"#include "holder.h"
void Holder::Use() {
  descriptor->file();
}
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed("Holder::Use", &["google::Descriptor::file @0.9"]);
        expect.done();
    }
}

/// This port's negatives.
mod negatives {
    use super::*;

    #[test]
    fn a_member_type_the_lookup_cannot_place_among_namesakes_gives_no_edge() {
        // The member's `Iter` comes through a using in another header,
        // which the lookup from the class does not read: of two classes of
        // that name, which one is meant is not told. One of its name alone
        // is still the one.
        let project = index(&[&[
            (
                "libs.h",
                "namespace lib {\nclass Iter {\n public:\n  void Next() {}\n};\n}  // namespace lib\nnamespace lib2 {\nclass Iter {\n public:\n  void Next() {}\n};\n}  // namespace lib2\nnamespace solo {\nclass Walker {\n public:\n  void Step() {}\n};\n}  // namespace solo\n",
            ),
            (
                "aliases.h",
                "#include \"libs.h\"\nnamespace app {\nusing lib2::Iter;\nusing solo::Walker;\n}  // namespace app\n",
            ),
            (
                "holder.h",
                "#include \"aliases.h\"\nnamespace app {\nclass Holder {\n public:\n  void Run();\n  void Walk();\n private:\n  Iter* item_;\n  Walker* walker_;\n};\n}  // namespace app\n",
            ),
            (
                "run.cc",
                "#include \"holder.h\"\nnamespace app {\nvoid Holder::Run() {\n  item_->Next();\n}\nvoid Holder::Walk() {\n  walker_->Step();\n}\n}  // namespace app\n",
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed("app::Holder::Run", &[]);
        expect.typed("app::Holder::Walk", &["solo::Walker::Step @0.9"]);
        expect.done();
    }

    #[test]
    fn a_member_each_preprocessor_branch_declares_with_another_type_gives_no_edge() {
        // A class declares a name twice only in the branches of an `#if`,
        // of which a build reads one, and which one is not told: no edge;
        // branches agreeing on the type type the call.
        let project = index(&[&[
            (
                "ab.h",
                "namespace ns {\nclass Alpha {\n public:\n  void Touch() {}\n};\nclass Beta {\n public:\n  void Touch() {}\n};\n}  // namespace ns\n",
            ),
            (
                "two.h",
                "#include \"ab.h\"\nnamespace ns {\nclass Two {\n public:\n  void Run();\n#if defined(USE_BETA)\n  Beta* item_;\n#else\n  Alpha* item_;\n#endif\n};\n}  // namespace ns\n",
            ),
            (
                "same.h",
                "#include \"ab.h\"\nnamespace ns {\nclass Same {\n public:\n  void Run();\n#if defined(FAST)\n  Alpha* item_;\n#else\n  Alpha* item_;\n#endif\n};\n}  // namespace ns\n",
            ),
            (
                "run.cc",
                "#include \"two.h\"\n#include \"same.h\"\nnamespace ns {\nvoid Two::Run() {\n  item_->Touch();\n}\nvoid Same::Run() {\n  item_->Touch();\n}\n}  // namespace ns\n",
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed("ns::Two::Run", &[]);
        expect.typed("ns::Same::Run", &["ns::Alpha::Touch @0.9"]);
        expect.done();
    }

    #[test]
    fn namesake_classes_inheriting_a_member_of_different_types_give_no_edge() {
        // Two `Holder`s, each in a header the caller's file does not
        // include, derive from bases declaring an `item_` of different
        // types: which one the method belongs to is not told, as when the
        // two declare it themselves.
        let project = index(&[&[
            (
                "ab.h",
                "namespace ns {\nclass Alpha {\n public:\n  void Touch() {}\n};\nclass Beta {\n public:\n  void Touch() {}\n};\n}  // namespace ns\n",
            ),
            (
                "a/holder.h",
                "#include \"ab.h\"\nnamespace ns {\nclass BaseA {\n protected:\n  Alpha* item_;\n};\nclass Holder : public BaseA {\n public:\n  void Run();\n};\n}  // namespace ns\n",
            ),
            (
                "b/holder.h",
                "#include \"ab.h\"\nnamespace ns {\nclass BaseB {\n protected:\n  Beta* item_;\n};\nclass Holder : public BaseB {\n public:\n  void Run();\n};\n}  // namespace ns\n",
            ),
            (
                "impl.cc",
                "namespace ns {\nvoid Holder::Run() {\n  item_->Touch();\n}\n}  // namespace ns\n",
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed("ns::Holder::Run", &[]);
        expect.done();
    }

    #[test]
    fn two_namesake_classes_with_a_namesake_member_of_different_types_give_no_edge() {
        // The caller's file includes both headers, which each declare a
        // `State` with an `engine_` of its own type: which one the method
        // belongs to is not told.
        let project = index(&[&[
            (
                "types.h",
                r#"class Diesel {
 public:
  void Start() {}
};
class Petrol {
 public:
  void Start() {}
};
"#,
            ),
            (
                "a.h",
                "#include \"types.h\"\nstruct State {\n  void Go();\n  Diesel* engine_;\n};\n",
            ),
            (
                "b.h",
                "#include \"types.h\"\nstruct State {\n  void Go();\n  Petrol* engine_;\n};\n",
            ),
            (
                "go.cc",
                "#include \"a.h\"\n#include \"b.h\"\nvoid State::Go() {\n  engine_->Start();\n}\n",
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed("State::Go", &[]);
        expect.done();
    }

    #[test]
    fn a_member_of_a_template_parameter_s_type_gives_no_typed_edge() {
        let project = index(&[&[(
            "box.h",
            r#"class Widget {
 public:
  void Draw() {}
};
template <typename T>
class Box {
 public:
  void Paint() { held_->Draw(); }
 private:
  T* held_;
};
"#,
        )]]);
        let mut expect = Expect::new(&project);
        let typed: Vec<String> = callees_shaped(expect.graph, "Box::Paint", Shape::Confidence)
            .into_iter()
            .filter(|callee| callee.ends_with("@0.9"))
            .collect();
        expect.same("Box::Paint at 0.9", typed, &[]);
        expect.done();
    }

    #[test]
    fn a_library_container_member_s_method_is_none_of_the_project_s() {
        // The audit's A 44 shape: rocksdb's `std::vector<DbPath>` member.
        let project = index(&[&[
            (
                "util/autovector.h",
                r#"namespace rocksdb {
template <class T>
class autovector {
 public:
  void emplace_back(T v) {}
};
struct DbPath {};
struct DBOptions {
  std::vector<DbPath> db_paths;
};
}  // namespace rocksdb
"#,
            ),
            (
                "db/open.cc",
                r#"#include <vector>
#include "util/autovector.h"
namespace rocksdb {
void Add(DBOptions& options) { options.db_paths.emplace_back(DbPath()); }
}  // namespace rocksdb
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        typed_holding(&mut expect, "rocksdb::Add", "emplace_back", &[]);
        expect.done();
    }

    #[test]
    fn a_member_chain_of_a_library_type_calls_no_namesake_sharing_the_member_s_word() {
        // `list_` shares its word with `List`, which a guess by the
        // receiver's words would take; a `std::vector` member calls none of
        // the project's methods.
        let project = index(&[&[
            (
                "shelf.h",
                r#"#include <vector>
class List {
 public:
  void push_back(int v) {}
};
struct Shelf {
  std::vector<int> list_;
};
"#,
            ),
            (
                "fill.cc",
                r#"#include "shelf.h"
void Fill(Shelf& shelf) {
  shelf.list_.push_back(1);
}
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        typed_holding(&mut expect, "Fill", "push_back", &[]);
        expect.done();
    }

    #[test]
    fn a_member_chain_of_another_template_s_parameter_keeps_the_guess() {
        // `engine` is of `Box`'s parameter `T`, which the call's
        // specialization makes: no type is read, and the call is left to the
        // guess by the receiver's words, as before.
        let project = index(&[&[
            (
                "garage.h",
                r#"template <typename T>
struct Box {
  T engine;
};
class Engine {
 public:
  void Start() {}
};
struct Garage {
  Box<Engine> box;
};
"#,
            ),
            (
                "use.cc",
                r#"#include "garage.h"
void Use(Garage& garage) {
  garage.box.engine.Start();
}
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        typed_holding(&mut expect, "Use", "Start", &["Engine::Start @0.8"]);
        expect.done();
    }

    #[test]
    fn a_same_stem_header_the_index_does_not_hold_types_no_receiver() {
        // `src/holder.h` is excluded: a change to it comes with no sync to
        // read it again, so its declaration of `g_widget` types nothing.
        let project = index(&[&[
            (
                ".codegraph/config.toml",
                "[app]\nname = \"probe\"\n\n[indexing]\nexclude = [\"src/holder.h\"]\n",
            ),
            (
                "src/items.h",
                r#"class Widget {
 public:
  void Draw() {}
};
class Gadget {
 public:
  void Draw() {}
};
"#,
            ),
            (
                "src/holder.h",
                "#include \"items.h\"\nextern Widget* g_widget;\n",
            ),
            (
                "src/holder.cc",
                "#include \"holder.h\"\nvoid Paint() {\n  g_widget->Draw();\n}\n",
            ),
        ]]);
        let mut expect = Expect::new(&project);
        typed_holding(&mut expect, "Paint", "::Draw @0.9", &[]);
        expect.done();
    }

    #[test]
    fn the_declaration_holding_the_method_is_read_of_two_in_one_file() {
        // Two declarations of `Holder` in one file, each under its own
        // branch: each inline method reads the members of the declaration
        // holding it, not both, which disagree.
        let project = index(&[&[
            (
                "items.h",
                r#"class ItemA {
 public:
  void Touch() {}
};
class ItemB {
 public:
  void Touch() {}
};
"#,
            ),
            (
                "holder.h",
                r#"#include "items.h"
#ifdef HOLDER_A
class Holder {
 public:
  void RunA() { item_->Touch(); }
 private:
  ItemA* item_;
};
#else
class Holder {
 public:
  void RunB() { item_->Touch(); }
 private:
  ItemB* item_;
};
#endif
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        typed_holding(&mut expect, "Holder::RunA", "Touch", &["ItemA::Touch @0.9"]);
        typed_holding(&mut expect, "Holder::RunB", "Touch", &["ItemB::Touch @0.9"]);
        expect.done();
    }

    #[test]
    fn a_method_the_class_only_declares_is_no_member_of_its_name() {
        // `Motor* motor() const;` declares a method, not a member `motor`
        // (the call is in a file of another stem than the class's header,
        // which the same-stem reader would read otherwise).
        let project = index(&[&[
            (
                "car.h",
                r#"class Motor {
 public:
  void Spin() {}
};
class Car {
 public:
  Motor* motor() const;
  void Go();
};
"#,
            ),
            (
                "go.cc",
                "#include \"car.h\"\nvoid Car::Go() {\n  motor->Spin();\n}\n",
            ),
        ]]);
        let mut expect = Expect::new(&project);
        typed_holding(&mut expect, "Car::Go", "Spin @0.9", &[]);
        expect.done();
    }

    #[test]
    fn the_declaration_the_caller_s_file_includes_is_read_of_namesakes_in_other_files() {
        // Two headers declare a `Holder` whose `item_` has another type; the
        // caller's file includes one of them, whose declaration alone is read.
        let project = index(&[&[
            (
                "items.h",
                r#"class ItemA {
 public:
  void Touch() {}
};
class ItemB {
 public:
  void Touch() {}
};
"#,
            ),
            (
                "a/holder.h",
                "#include \"items.h\"\nclass Holder {\n public:\n  void Run();\n private:\n  ItemA* item_;\n};\n",
            ),
            (
                "b/holder.h",
                "#include \"items.h\"\nclass Holder {\n public:\n  void Run();\n private:\n  ItemB* item_;\n};\n",
            ),
            (
                "run.cc",
                "#include \"a/holder.h\"\nvoid Holder::Run() {\n  item_->Touch();\n}\n",
            ),
        ]]);
        let mut expect = Expect::new(&project);
        typed_holding(&mut expect, "Holder::Run", "Touch", &["ItemA::Touch @0.9"]);
        expect.done();
    }

    #[test]
    fn a_member_chain_of_a_class_that_surely_lacks_the_method_calls_no_namesake() {
        // `Engine` declares no `Stop`, and no base: the call is none of the
        // project's, though `EngineHelper`, whose name shares the member's
        // word, declares one.
        let project = index(&[&[
            (
                "car.h",
                r#"class Engine {
 public:
  void Start() {}
};
class EngineHelper {
 public:
  void Stop() {}
};
class Car {
 public:
  Engine engine;
};
class Driver {
 public:
  void Go();
  Car car_;
};
"#,
            ),
            (
                "drive.cc",
                r#"#include "car.h"
void Driver::Go() {
  car_.engine.Stop();
}
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        typed_holding(&mut expect, "Driver::Go", "Stop", &[]);
        expect.done();
    }
}

/// This port's cases that tell the inherited-member and anonymous-union
/// rules apart from a guess by the receiver's words: the member's name
/// shares no word with its class, and a namesake member is declared first.
mod rule_alone {
    use super::*;

    #[test]
    fn a_member_inherited_through_a_chain_is_read_from_the_base() {
        let project = index(&[&[
            (
                "car.h",
                r#"class Engine {
 public:
  void Run() {}
};
class Pump {
 public:
  void Run() {}
};
struct Base {
  Engine* motor;
};
struct Car : public Base {};
template <typename T>
struct Wrapped : public T {
  using T::motor;
};
"#,
            ),
            (
                "drive.cc",
                "#include \"car.h\"\nvoid Drive(Car& c) { c.motor->Run(); }\n",
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed("Drive", &["Engine::Run @0.9"]);
        expect.done();
    }

    #[test]
    fn a_dependent_base_s_member_a_using_declaration_brings_in() {
        let project = index(&[
            ROCKSDB,
            &[
                ("db/db_impl/db_impl.h", DB_IMPL_H),
                (
                    "util/guard.h",
                    r#"#include "db/db_impl/db_impl.h"
namespace rocksdb {
template <typename T>
class Holder {
 protected:
  InstrumentedMutex mutex_;
};
port::Mutex mutex_;
template <typename T>
class Guard : public Holder<T> {
 public:
  using Holder<T>::mutex_;
  void Enter();
};
}  // namespace rocksdb
"#,
                ),
                (
                    "util/guard.cc",
                    "#include \"util/guard.h\"\nnamespace rocksdb {\ntemplate <typename T>\nvoid Guard<T>::Enter() { mutex_.Lock(); }\n}  // namespace rocksdb\n",
                ),
            ],
        ]);
        let mut expect = Expect::new(&project);
        expect.typed(
            "rocksdb::Guard::Enter",
            &["rocksdb::InstrumentedMutex::Lock @0.9"],
        );
        expect.done();
    }

    #[test]
    fn a_dependent_base_s_member_a_using_declaration_brings_in_from_another_stem() {
        // As above, with the method defined in a file of another stem than
        // the class's header, which the same-stem reader would read.
        let project = index(&[
            ROCKSDB,
            &[
                ("db/db_impl/db_impl.h", DB_IMPL_H),
                (
                    "util/guard.h",
                    r#"#include "db/db_impl/db_impl.h"
namespace rocksdb {
template <typename T>
class Holder {
 protected:
  InstrumentedMutex mutex_;
};
template <typename T>
class Guard : public Holder<T> {
 public:
  using Holder<T>::mutex_;
  void Enter();
};
}  // namespace rocksdb
"#,
                ),
                (
                    "util/enter.cc",
                    "#include \"util/guard.h\"\nnamespace rocksdb {\ntemplate <typename T>\nvoid Guard<T>::Enter() { mutex_.Lock(); }\n}  // namespace rocksdb\n",
                ),
            ],
        ]);
        let mut expect = Expect::new(&project);
        expect.typed(
            "rocksdb::Guard::Enter",
            &["rocksdb::InstrumentedMutex::Lock @0.9"],
        );
        expect.done();
    }

    #[test]
    fn an_anonymous_union_s_member_is_its_class_s_not_a_namesake_declared_first() {
        let project = index(&[&[
            (
                "holder.h",
                r#"class Inner {
 public:
  void Flush() {}
};
class Other {
 public:
  void Flush() {}
};
struct First {
  Other u_member;
};
struct Holder {
  void Use();
  union { Inner u_member; };
};
"#,
            ),
            (
                "holder.cc",
                "#include \"holder.h\"\nvoid Holder::Use() { u_member.Flush(); }\n",
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed("Holder::Use", &["Inner::Flush @0.9"]);
        expect.done();
    }
}

/// A data member the caller's class inherits from several bases: C++ finds
/// it in one base subobject alone, or in the base a using-declaration of the
/// class names; found in two, the name is ambiguous, whatever its types,
/// and the call has no edge (fail closed, a diamond's shared base
/// included).
mod members_of_several_bases {
    use super::*;

    const AB_H: &str = "namespace ns {\nclass Alpha {\n public:\n  void Touch() {}\n};\nclass Beta {\n public:\n  void Touch() {}\n};\n}  // namespace ns\n";
    const RUN_CC: &str = "#include \"h.h\"\nnamespace ns {\nvoid Holder::Run() {\n  item_->Touch();\n}\n}  // namespace ns\n";

    /// `Holder::Run`'s typed `Touch` callees, its class's header
    /// `classes`.
    fn run_types(classes: &str, expected: &[&str]) {
        let header = format!("#include \"ab.h\"\nnamespace ns {{\n{classes}}}  // namespace ns\n");
        let project = index(&[&[("ab.h", AB_H), ("h.h", header.as_str()), ("run.cc", RUN_CC)]]);
        let mut expect = Expect::new(&project);
        expect.typed("ns::Holder::Run", expected);
        expect.done();
    }

    const BASES: &str = "class BaseA {\n protected:\n  Alpha* item_;\n};\nclass BaseB {\n protected:\n  Beta* item_;\n};\n";

    #[test]
    fn a_using_declaration_names_the_base_the_member_is_read_from() {
        run_types(
            &format!(
                "{BASES}class Holder : public BaseA, public BaseB {{\n public:\n  using BaseB::item_;\n  void Run();\n}};\n"
            ),
            &["ns::Beta::Touch @0.9"],
        );
        run_types(
            &format!(
                "{BASES}class Holder : public BaseB, public BaseA {{\n public:\n  using BaseA::item_;\n  void Run();\n}};\n"
            ),
            &["ns::Alpha::Touch @0.9"],
        );
    }

    #[test]
    fn a_member_two_bases_declare_gives_no_edge_in_either_order() {
        run_types(
            &format!(
                "{BASES}class Holder : public BaseA, public BaseB {{\n public:\n  void Run();\n}};\n"
            ),
            &[],
        );
        run_types(
            &format!(
                "{BASES}class Holder : public BaseB, public BaseA {{\n public:\n  void Run();\n}};\n"
            ),
            &[],
        );
    }

    #[test]
    fn a_member_two_bases_declare_of_one_type_gives_no_edge() {
        run_types(
            "class BaseA {\n protected:\n  Alpha* item_;\n};\nclass BaseB {\n protected:\n  Alpha* item_;\n};\nclass Holder : public BaseA, public BaseB {\n public:\n  void Run();\n};\n",
            &[],
        );
    }

    #[test]
    fn a_member_found_at_two_depths_gives_no_edge() {
        run_types(
            "class Deep {\n protected:\n  Alpha* item_;\n};\nclass Mid : public Deep {};\nclass BaseB {\n protected:\n  Beta* item_;\n};\nclass Holder : public Mid, public BaseB {\n public:\n  void Run();\n};\n",
            &[],
        );
    }

    #[test]
    fn a_using_declaration_of_a_base_the_index_does_not_hold_gives_no_edge() {
        run_types(
            "class BaseA {\n protected:\n  Alpha* item_;\n};\nclass Holder : public BaseA, public lib::External {\n public:\n  using lib::External::item_;\n  void Run();\n};\n",
            &[],
        );
    }

    #[test]
    fn a_member_one_base_alone_declares_or_the_class_hides_is_read_as_before() {
        // One base of two declares it.
        run_types(
            "class BaseA {\n protected:\n  Alpha* item_;\n};\nclass BaseB {\n};\nclass Holder : public BaseB, public BaseA {\n public:\n  void Run();\n};\n",
            &["ns::Alpha::Touch @0.9"],
        );
        // The class's own member hides a base's.
        run_types(
            "class Base {\n protected:\n  Alpha* item_;\n};\nclass Holder : public Base {\n public:\n  void Run();\n  Beta* item_;\n};\n",
            &["ns::Beta::Touch @0.9"],
        );
        // A base's method of the member's name is no member.
        run_types(
            "class Base {\n public:\n  Beta* item_() { return nullptr; }\n};\nclass Holder : public Base {\n public:\n  void Run();\n  Alpha* item_;\n};\n",
            &["ns::Alpha::Touch @0.9"],
        );
    }

    #[test]
    fn a_dependent_base_s_member_is_read_through_its_using_declaration_alone() {
        let project = index(&[&[
            ("ab.h", AB_H),
            (
                "base.h",
                "#include \"ab.h\"\nnamespace ns {\ntemplate <typename T>\nclass Base {\n protected:\n  Alpha* item_;\n};\n}  // namespace ns\n",
            ),
            (
                "h.h",
                "#include \"base.h\"\nnamespace ns {\ntemplate <typename T>\nclass With : public Base<T> {\n public:\n  using Base<T>::item_;\n  void Run() { item_->Touch(); }\n};\ntemplate <typename T>\nclass Without : public Base<T> {\n public:\n  void Run() { item_->Touch(); }\n};\n}  // namespace ns\n",
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed("ns::With::Run", &["ns::Alpha::Touch @0.9"]);
        expect.typed("ns::Without::Run", &[]);
        expect.done();
    }

    #[test]
    fn a_base_reached_directly_and_through_another_base_gives_no_edge_in_either_order() {
        // `B2` derives from `B1`, and `Holder` from both: two `B1`
        // subobjects, so `item_` is ambiguous in C++, whichever base is
        // written first.
        let shared = "class B1 {\n protected:\n  Alpha* item_;\n};\nclass B2 : public B1 {\n public:\n  int b2_;\n};\n";
        run_types(
            &format!(
                "{shared}class Holder : public B1, public B2 {{\n public:\n  void Run();\n}};\n"
            ),
            &[],
        );
        run_types(
            &format!(
                "{shared}class Holder : public B2, public B1 {{\n public:\n  void Run();\n}};\n"
            ),
            &[],
        );
    }

    #[test]
    fn a_using_of_one_of_two_instances_of_a_base_template_reads_the_member_once() {
        // `Base<int>` and `Base<char>` are one class template, which the
        // index holds once and `Holder`'s bases name twice; `using
        // Base<int>::item_;` names the one the member is read from.
        run_types(
            "template <typename T>\nclass Base {\n protected:\n  Alpha* item_;\n};\nclass Holder : public Base<int>, public Base<char> {\n public:\n  using Base<int>::item_;\n  void Run();\n};\n",
            &["ns::Alpha::Touch @0.9"],
        );
    }
}
