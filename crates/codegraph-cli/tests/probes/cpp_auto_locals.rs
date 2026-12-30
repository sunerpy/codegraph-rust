//! C++ `auto` locals typed by their initializers, and member templates
//! called with explicit template arguments.
//!
//! An `auto` local has the type its initializer has, as written where that
//! is declared: a cast or a smart pointer written out, `new`,
//! `std::make_unique` or a construction of a class, or what a function or a
//! method is declared to return, the initializer read to its `;` across
//! lines; a chained call `a->b()->c()` reaches the class C++ lookup finds for
//! `b`'s written return type; a type from outside the project calls none of
//! its classes (upstream `79cd737b` #2532). A member template called with
//! explicit template arguments returns what its own template parameter is
//! made by them, and a macro body's `\`-spliced lines are one statement
//! (`1753472a` #2556).
//!
//! The tests are the upstream test files' versions at v1.6.4 (`461a5d87`):
//! `cpp-auto-local-receiver` (12) and `cpp-member-template-returns` (3), each
//! case one project as upstream has it, then this port's negatives.

use super::cpp_receivers::{Expect, Files, Shape, callees_shaped, index};

/// `caller`'s callees as `qualified @confidence`, those whose text holds
/// `needle` (upstream `calls(…).filter((c) => c.includes(needle))`).
fn typed_holding(expect: &mut Expect<'_>, caller: &str, needle: &str, expected: &[&str]) {
    let actual: Vec<String> = callees_shaped(expect.graph, caller, Shape::Confidence)
        .into_iter()
        .filter(|callee| callee.contains(needle))
        .collect();
    expect.same(&format!("{caller} holding {needle}"), actual, expected);
}

/// `caller`'s callees as `qualified resolvedBy@confidence` whose target ends
/// in `::method` (upstream `cpp-member-template-returns`' `calls`).
fn resolved_ending(expect: &mut Expect<'_>, caller: &str, method: &str, expected: &[&str]) {
    let suffix = format!("::{method}");
    let actual: Vec<String> = callees_shaped(expect.graph, caller, Shape::ResolvedAt)
        .into_iter()
        .filter(|callee| {
            callee
                .split(' ')
                .next()
                .is_some_and(|name| name.ends_with(&suffix))
        })
        .collect();
    expect.same(&format!("{caller} ending ::{method}"), actual, expected);
}

/// rocksdb's iterators, trimmed: the public Iterator inherits its cursor
/// methods; a nested namesake declares them.
const ITERATORS: Files<'static> = &[
    (
        "include/rocksdb/iterator_base.h",
        r#"namespace rocksdb {
class IteratorBase {
 public:
  virtual ~IteratorBase() {}
  virtual bool Valid() const = 0;
  virtual void SeekToFirst() = 0;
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
    virtual void SeekToFirst() = 0;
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
class Transaction {
 public:
  virtual Iterator* GetIterator() = 0;
};
}  // namespace rocksdb
"#,
    ),
];

/// Upstream `cpp-auto-local-receiver`: an `auto` local has the type its
/// initializer has where that is written.
mod initializer_types {
    use super::*;

    #[test]
    fn reproduction_a_smart_pointer_cast_to_and_what_a_method_is_declared_to_return() {
        let project = index(&[
            ITERATORS,
            &[(
                "db/db_iterator_test.cc",
                r#"#include <memory>
#include "include/rocksdb/db.h"
#include "include/rocksdb/memtablerep.h"
namespace rocksdb {
int CountKeys(DB* db) {
  int n = 0;
  auto iter = std::unique_ptr<Iterator>(db->NewIterator());
  for (iter->SeekToFirst(); iter->Valid(); iter->Next()) n += iter->value();
  return n;
}
bool FirstValid(Transaction* txn) {
  auto it = txn->GetIterator();
  it->SeekToFirst();
  return it->Valid();
}
}  // namespace rocksdb
"#,
            )],
        ]);
        let mut expect = Expect::new(&project);
        // IteratorBase's, which Iterator derives from; not MemTableRep::Iterator's.
        expect.typed(
            "rocksdb::CountKeys",
            &[
                "rocksdb::DB::NewIterator @0.9",
                "rocksdb::Iterator::value @0.9",
                "rocksdb::IteratorBase::Next @0.9",
                "rocksdb::IteratorBase::SeekToFirst @0.9",
                "rocksdb::IteratorBase::Valid @0.9",
            ],
        );
        expect.typed(
            "rocksdb::FirstValid",
            &[
                "rocksdb::IteratorBase::SeekToFirst @0.9",
                "rocksdb::IteratorBase::Valid @0.9",
                "rocksdb::Transaction::GetIterator @0.9",
            ],
        );
        expect.done();
    }

    #[test]
    fn a_smart_pointer_to_a_class_template_of_the_project_s_whatever_its_arguments() {
        // rocksdb's ExternalTableReaderAdapter<Mode> holds an ExternalTableReaderBase<Mode>.
        let project = index(&[&[(
            "table/external_table.cc",
            r#"#include <memory>
namespace rocksdb {
template <int Mode>
class ExternalTableReaderBase {
 public:
  virtual ~ExternalTableReaderBase() {}
  int NewIterator() { return Mode; }
};
class IndexFactoryReader {
 public:
  int NewIterator() { return 0; }
};
template <int Mode>
class ExternalTableReaderAdapter {
 public:
  int Open() {
    auto reader = std::unique_ptr<ExternalTableReaderBase<Mode>>(nullptr);
    return reader->NewIterator();
  }
};
}  // namespace rocksdb
"#,
        )]]);
        let mut expect = Expect::new(&project);
        expect.typed(
            "rocksdb::ExternalTableReaderAdapter::Open",
            &["rocksdb::ExternalTableReaderBase::NewIterator @0.9"],
        );
        expect.done();
    }

    #[test]
    fn a_cast_and_a_construction_through_a_typedef() {
        // rocksdb's sync-point callbacks cast their argument; HashSkipListRep's
        // `Bucket` is a typedef of a SkipList.
        let project = index(&[&[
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
            (
                "memtable/skiplist.h",
                r#"namespace rocksdb {
template <typename Key, class Comparator>
class SkipList {
 public:
  void Insert(const Key& key) {}
};
class InlineSkipList {
 public:
  void Insert(const char* key) {}
};
}  // namespace rocksdb
"#,
            ),
            (
                "db/merge_test.cc",
                r#"#include "monitoring/instrumented_mutex.h"
#include "memtable/skiplist.h"
namespace rocksdb {
void Callback(void* arg) {
  auto* mutex = static_cast<InstrumentedMutex*>(arg);
  mutex->Unlock();
  mutex->Lock();
}
class HashSkipListRep {
 public:
  typedef SkipList<const char*, int> Bucket;
  void Add(const char* key) {
    auto list = new Bucket();
    list->Insert(key);
  }
};
}  // namespace rocksdb
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed(
            "rocksdb::Callback",
            &[
                "rocksdb::InstrumentedMutex::Lock @0.9",
                "rocksdb::InstrumentedMutex::Unlock @0.9",
            ],
        );
        expect.typed(
            "rocksdb::HashSkipListRep::Add",
            &["rocksdb::SkipList::Insert @0.9"],
        );
        expect.done();
    }

    #[test]
    fn a_bare_call_to_a_method_the_caller_s_class_inherits_and_a_smart_pointer_made_for_a_class() {
        // protobuf's `auto* h = micro_rep();` read an earlier function's
        // `LargeRep* h`; a test helper's `Widget` shares a name with the UI's.
        let project = index(&[&[
            (
                "src/google/protobuf/micro_string.h",
                r#"#include <memory>
namespace google {
namespace protobuf {
struct LargeRep {
  void ChangeSize(int n) {}
};
struct MicroRep {
  void ChangeSize(int n) {}
};
class MicroStringBase {
 protected:
  MicroRep* micro_rep() { return nullptr; }
  LargeRep* large_rep() { return nullptr; }
};
class MicroString : public MicroStringBase {
 public:
  void Grow();
  void Clear();
};
namespace ui {
class Widget {
 public:
  void Draw() {}
};
}  // namespace ui
}  // namespace protobuf
}  // namespace google
"#,
            ),
            (
                "src/google/protobuf/micro_string.cc",
                r#"#include "src/google/protobuf/micro_string.h"
namespace google {
namespace protobuf {
void MicroString::Grow() {
  LargeRep* h = large_rep();
  h->ChangeSize(2);
}
namespace test {
class Widget {
 public:
  void Draw() {}
};
}  // namespace test
void MicroString::Clear() {
  auto* h = micro_rep();
  h->ChangeSize(0);
}
namespace ui {
void Paint() {
  auto w = std::make_unique<Widget>();
  w->Draw();
}
void Repaint() {
  auto w = Widget();
  w.Draw();
}
}  // namespace ui
}  // namespace protobuf
}  // namespace google
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed(
            "google::protobuf::MicroString::Clear",
            &[
                "google::protobuf::MicroRep::ChangeSize @0.9",
                "google::protobuf::MicroStringBase::micro_rep @0.9",
            ],
        );
        typed_holding(
            &mut expect,
            "google::protobuf::ui::Paint",
            "Draw",
            &["google::protobuf::ui::Widget::Draw @0.9"],
        );
        typed_holding(
            &mut expect,
            "google::protobuf::ui::Repaint",
            "Draw",
            &["google::protobuf::ui::Widget::Draw @0.9"],
        );
        expect.done();
    }

    #[test]
    fn a_chained_call_through_a_smart_pointer_reaches_a_method_of_the_class_it_holds() {
        let project = index(&[&[(
            "table/table_test.cc",
            r#"#include <memory>
namespace rocksdb {
class PinnedReader {
 public:
  void SetPinnedData(int data) {}
};
class OtherReader {
 public:
  void SetPinnedData(int data) {}
};
class PinnedFactory {
 public:
  PinnedReader* last_reader() const { return nullptr; }
};
void Pin() {
  auto factory = std::make_shared<PinnedFactory>();
  factory->last_reader()->SetPinnedData(1);
}
void PinAgain(const std::unique_ptr<PinnedFactory>& factory) {
  factory->last_reader()->SetPinnedData(2);
}
}  // namespace rocksdb
"#,
        )]]);
        let mut expect = Expect::new(&project);
        expect.typed(
            "rocksdb::Pin",
            &[
                "rocksdb::PinnedFactory::last_reader @0.9",
                "rocksdb::PinnedReader::SetPinnedData @0.85",
            ],
        );
        expect.typed(
            "rocksdb::PinAgain",
            &[
                "rocksdb::PinnedFactory::last_reader @0.9",
                "rocksdb::PinnedReader::SetPinnedData @0.85",
            ],
        );
        expect.done();
    }

    #[test]
    fn the_type_of_a_local_a_chained_call_reads_first_is_the_same_for_its_other_calls() {
        // rocksdb's compaction test reads `cfd` while it works out a three-call
        // chain on it; the local's type is kept for its other calls too.
        let project = index(&[&[
            (
                "db/version_set.h",
                r#"#include <memory>
namespace rocksdb {
class VersionStorageInfo {
 public:
  int LevelFiles(int level) const { return level; }
};
class Version {
 public:
  VersionStorageInfo* storage_info() { return nullptr; }
};
class ColumnFamilyData {
 public:
  Version* current() const { return nullptr; }
};
class ColumnFamilySet {
 public:
  ColumnFamilyData* GetDefault() const { return nullptr; }
};
class VersionSet {
 public:
  ColumnFamilySet* GetColumnFamilySet() { return nullptr; }
};
}  // namespace rocksdb
"#,
            ),
            (
                "db/compaction/compaction_job_test.cc",
                r#"#include "db/version_set.h"
namespace rocksdb {
class CompactionJobTestBase {
 public:
  void VerifyTables(int output_level);
 protected:
  std::unique_ptr<VersionSet> versions_;
};
void CompactionJobTestBase::VerifyTables(int output_level) {
  auto cfd = versions_->GetColumnFamilySet()->GetDefault();
  cfd->current()->storage_info()->LevelFiles(output_level);
}
}  // namespace rocksdb
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        // This port reads a chain where it is written, however long, so the
        // third call, `LevelFiles`, reaches its class too; upstream's
        // encoding (`cfd.current().storage_info().LevelFiles`) gives a chain
        // whose inner receiver is itself a call no type, and no edge.
        expect.typed(
            "rocksdb::CompactionJobTestBase::VerifyTables",
            &[
                "rocksdb::ColumnFamilyData::current @0.9",
                "rocksdb::ColumnFamilySet::GetDefault @0.85",
                "rocksdb::Version::storage_info @0.85",
                "rocksdb::VersionSet::GetColumnFamilySet @0.9",
                "rocksdb::VersionStorageInfo::LevelFiles @0.85",
            ],
        );
        expect.done();
    }

    #[test]
    fn a_chained_call_reaches_the_class_the_inner_call_is_declared_to_return_not_a_namesake() {
        // protobuf's Java and C# generators each declare an EnumGenerator.
        let project = index(&[&[
            (
                "src/google/protobuf/compiler/csharp/csharp_enum.h",
                r#"namespace google {
namespace protobuf {
namespace compiler {
namespace csharp {
class EnumGenerator {
 public:
  void Generate(int printer) {}
};
}  // namespace csharp
}  // namespace compiler
}  // namespace protobuf
}  // namespace google
"#,
            ),
            (
                "src/google/protobuf/compiler/java/generator_factory.h",
                r#"namespace google {
namespace protobuf {
namespace compiler {
namespace java {
class EnumGenerator {
 public:
  void Generate(int printer) {}
};
class GeneratorFactory {
 public:
  EnumGenerator* NewEnumGenerator(int descriptor) const { return nullptr; }
};
}  // namespace java
}  // namespace compiler
}  // namespace protobuf
}  // namespace google
"#,
            ),
            (
                "src/google/protobuf/compiler/java/file.cc",
                r#"#include "src/google/protobuf/compiler/java/generator_factory.h"
namespace google {
namespace protobuf {
namespace compiler {
namespace java {
void GenerateEnums(const GeneratorFactory* generator_factory) {
  generator_factory->NewEnumGenerator(1)->Generate(2);
}
}  // namespace java
}  // namespace compiler
}  // namespace protobuf
}  // namespace google
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed(
            "google::protobuf::compiler::java::GenerateEnums",
            &[
                "google::protobuf::compiler::java::EnumGenerator::Generate @0.85",
                "google::protobuf::compiler::java::GeneratorFactory::NewEnumGenerator @0.9",
            ],
        );
        expect.done();
    }
}

/// Upstream `cpp-auto-local-receiver`: what keeps the call as it was.
mod kept_as_before {
    use super::*;

    #[test]
    fn an_initializer_that_goes_on_past_its_line_is_read_to_its_end() {
        // rocksdb's options test casts a member it reads on the line above the cast.
        let project = index(&[&[
            (
                "include/rocksdb/merge_operator.h",
                r#"#include <memory>
namespace rocksdb {
class Customizable {
 public:
  template <typename T>
  T* CheckedCast() { return nullptr; }
};
class MergeOperator : public Customizable {
 public:
  virtual const char* Name() const { return ""; }
};
struct ColumnFamilyOptions {
  std::shared_ptr<MergeOperator> merge_operator;
};
namespace test {
class ChanglingMergeOperator : public MergeOperator {
 public:
  void SetName(const char* name) {}
};
}  // namespace test
}  // namespace rocksdb
"#,
            ),
            (
                "options/options_test.cc",
                r#"#include "include/rocksdb/merge_operator.h"
namespace rocksdb {
void Rename(ColumnFamilyOptions* base_cf_opt) {
  auto* merge_operator = base_cf_opt->merge_operator
                             ->CheckedCast<test::ChanglingMergeOperator>();
  merge_operator->SetName("other");
}
}  // namespace rocksdb
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        // Not the shared_ptr<MergeOperator> member's type, which has no SetName:
        // the type `CheckedCast<test::ChanglingMergeOperator>()` returns.
        typed_holding(
            &mut expect,
            "rocksdb::Rename",
            "SetName",
            &["rocksdb::test::ChanglingMergeOperator::SetName @0.9"],
        );
        expect.done();
    }

    #[test]
    fn what_a_function_template_returns_is_a_template_parameter_after_the_macros_that_follow_its_header()
     {
        // protobuf's `Arena::Create<T>` is declared `PROTOBUF_NDEBUG_INLINE static T* PROTOBUF_NONNULL Create(…)`.
        let project = index(&[&[
            (
                "src/google/protobuf/arena.h",
                r#"namespace google {
namespace protobuf {
class Arena {
 public:
  void Reset() {}
  template <typename T, typename... Args>
  PROTOBUF_FUTURE_ADD_EARLY_NODISCARD PROTOBUF_NDEBUG_INLINE static T*
      PROTOBUF_NONNULL
      Create(Arena* arena, Args&&... args) {
    return new T();
  }
};
template <typename Element>
class RepeatedPtrField {
 public:
  Element* Add() { return nullptr; }
};
class MessageLite {
 public:
  int AccessCachedSize() const { return 0; }
};
class Message : public MessageLite {};
class Pool {
 public:
  void Reset() {}
};
PROTOBUF_EXPORT Arena* PROTOBUF_NONNULL DefaultArena() { return nullptr; }
// Overloads by argument: what each returns depends on T.
template <typename T>
PROTOBUF_FUTURE_ADD_EARLY_NODISCARD std::shared_ptr<T> DownCastMessage(const std::shared_ptr<MessageLite>& from) {
  return nullptr;
}
template <typename T>
PROTOBUF_FUTURE_ADD_EARLY_NODISCARD const T& DownCastMessage(const MessageLite& from) {
  return *static_cast<const T*>(&from);
}
}  // namespace protobuf
}  // namespace google
"#,
            ),
            (
                "src/google/protobuf/repeated_ptr_field_unittest.cc",
                r#"#include "src/google/protobuf/arena.h"
namespace google {
namespace protobuf {
void Fill(Arena* arena) {
  auto* field = Arena::Create<RepeatedPtrField<int>>(arena);
  field->Add();
}
int ByteSizeLong(const MessageLite& msg) {
  auto& _this = DownCastMessage<Message>(msg);
  return _this.AccessCachedSize();
}
void Clear() {
  auto* arena = DefaultArena();
  arena->Reset();
}
}  // namespace protobuf
}  // namespace google
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        typed_holding(
            &mut expect,
            "google::protobuf::Fill",
            "::Add",
            &["google::protobuf::RepeatedPtrField::Add @0.7"],
        );
        // Not read as the first overload's `std::shared_ptr<T>`, which would
        // call a library method. Upstream then guesses `MessageLite`'s by the
        // method's name (0.7); a receiver nothing types binds a candidate here
        // only when it shares a word with the owner (KNOWN_DIFFS "Receiver
        // words"), which `_this` does not.
        typed_holding(
            &mut expect,
            "google::protobuf::ByteSizeLong",
            "AccessCachedSize",
            &[],
        );
        // A macro after the return type is no part of it.
        typed_holding(
            &mut expect,
            "google::protobuf::Clear",
            "::Reset",
            &["google::protobuf::Arena::Reset @0.9"],
        );
        expect.done();
    }
}

/// Upstream `cpp-auto-local-receiver`: a type from outside the project
/// reaches none of its classes.
mod outside_types {
    use super::*;

    #[test]
    fn one_under_a_namespace_the_project_declares_nothing_in() {
        let project = index(&[&[
            (
                "upb/status.h",
                r#"namespace upb {
class Status {
 public:
  bool ok() const { return true; }
};
}  // namespace upb
"#,
            ),
            (
                "conformance/conformance_test.cc",
                r#"#include "absl/status/status.h"
#include "upb/status.h"
namespace google {
namespace protobuf {
bool Passed(const absl::Status& status) {
  return status.ok();
}
absl::Status Parse(int payload) { return absl::Status(); }
bool Parsed(int payload) {
  return Parse(payload).ok();
}
}  // namespace protobuf
}  // namespace google
"#,
            ),
            // A specialization the index reads as a method named `google::protobuf::absl::Cord`.
            (
                "src/google/protobuf/lite_unittest.cc",
                r#"#include "absl/strings/cord.h"
namespace google {
namespace protobuf {
template <typename T>
T SerializeAs(const int& msg);
template <>
absl::Cord SerializeAs<absl::Cord>(const int& msg) {
  return absl::Cord();
}
}  // namespace protobuf
}  // namespace google
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed("google::protobuf::Passed", &[]);
        // What a function returns, for a chained call.
        typed_holding(&mut expect, "google::protobuf::Parsed", "::ok", &[]);
        expect.done();
    }

    #[test]
    fn a_standard_one_whose_name_a_class_of_the_project_shares() {
        // fmt opens its namespace with a macro and declares an `ostream` of its own.
        let project = index(&[&[
            (
                "include/fmt/os.h",
                r#"#define FMT_BEGIN_NAMESPACE namespace fmt { inline namespace v11 {
#define FMT_END_NAMESPACE } }
FMT_BEGIN_NAMESPACE
class ostream {
 public:
  void flush() {}
};
FMT_END_NAMESPACE
"#,
            ),
            (
                "src/ostream.cc",
                r#"#include <ostream>
#include "include/fmt/os.h"
FMT_BEGIN_NAMESPACE
void flush_stream(std::ostream& os) {
  os.flush();
}
FMT_END_NAMESPACE
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed("flush_stream", &[]);
        expect.done();
    }

    #[test]
    fn not_one_of_a_namespace_the_project_declares_which_the_file_does_not_see() {
        let project = index(&[&[
            (
                "src/google/protobuf/descriptor.pb.h",
                r#"namespace google {
namespace protobuf {
class FileDescriptorProto {
 public:
  void Clear() {}
};
}  // namespace protobuf
}  // namespace google
"#,
            ),
            (
                "src/google/protobuf/compiler/java/shared_code_generator.cc",
                r#"namespace google {
namespace protobuf {
void Reset(google::protobuf::FileDescriptorProto& file_proto) {
  file_proto.Clear();
}
}  // namespace protobuf
}  // namespace google
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed(
            "google::protobuf::Reset",
            &["google::protobuf::FileDescriptorProto::Clear @0.9"],
        );
        expect.done();
    }
}

/// The shapes `cpp-member-template-returns` draws on.
const SHAPES: &str = r#"class Widget {
 public:
  void Draw() {}
};
class Gadget {
 public:
  void Draw() {}
};
"#;

/// Upstream `cpp-member-template-returns`: C++ member templates called with
/// explicit template arguments.
mod member_templates {
    use super::*;

    #[test]
    fn types_protobuf_s_const_auto_rep_from_get_raw_its_line_spliced() {
        let project = index(&[&[
            (
                "src/google/protobuf/reflection.h",
                r#"namespace google {
namespace protobuf {
class Message {};
class FieldDescriptor {};
template <typename Element>
class RepeatedPtrField {
 public:
  int size() const { return 0; }
};
class SooRep {
 public:
  int size() const { return 0; }
};
class Reflection {
 public:
  template <typename Type>
  const Type& GetRaw(const Message& message, const FieldDescriptor* field) const;
};
template <typename Type>
const Type& Reflection::GetRaw(const Message& message, const FieldDescriptor* field) const {
  static Type value;
  return value;
}
}  // namespace protobuf
}  // namespace google
"#,
            ),
            (
                "src/google/protobuf/reflection_visit_fields.h",
                // protobuf writes this in a macro, whose lines end in `\`.
                "#include \"src/google/protobuf/reflection.h\"\nnamespace google {\nnamespace protobuf {\nint VisitFields(const Reflection* reflection, const Message& message,\n                const FieldDescriptor* field) {\n  const auto& rep =                                                  \\\n      reflection->GetRaw<RepeatedPtrField<int>>(message, field);     \\\n      ;\n  return rep.size();\n}\n}  // namespace protobuf\n}  // namespace google\n",
            ),
        ]]);
        let mut expect = Expect::new(&project);
        resolved_ending(
            &mut expect,
            "google::protobuf::VisitFields",
            "size",
            &["google::protobuf::RepeatedPtrField::size instance-method@0.9"],
        );
        expect.done();
    }

    #[test]
    fn types_rocksdb_s_auto_bbto_from_get_options_const_and_not() {
        let project = index(&[&[
            (
                "include/rocksdb/configurable.h",
                r#"namespace rocksdb {
class Configurable {
 public:
  template <typename T>
  const T* GetOptions() const { return nullptr; }
  template <typename T>
  T* GetOptions() { return nullptr; }
};
struct BlockBasedTableOptions {
  bool IsValid() const { return true; }
};
struct PlainTableOptions {
  bool IsValid() const { return true; }
};
}  // namespace rocksdb
"#,
            ),
            (
                "db/check.cc",
                r#"#include "include/rocksdb/configurable.h"
namespace rocksdb {
bool Check(Configurable* factory) {
  auto bbto = factory->GetOptions<BlockBasedTableOptions>();
  return bbto->IsValid();
}
}  // namespace rocksdb
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        resolved_ending(
            &mut expect,
            "rocksdb::Check",
            "IsValid",
            &["rocksdb::BlockBasedTableOptions::IsValid instance-method@0.9"],
        );
        expect.done();
    }

    #[test]
    fn reads_a_template_overload_only_a_defaulted_parameter_by_its_name_and_no_guess_between_overloads()
     {
        let project = index(&[&[
            ("shapes.h", SHAPES),
            (
                "store.cc",
                r#"#include "shapes.h"
class Store {
 public:
  Widget* Find() { return nullptr; }
  template <typename T>
  T* Find() { return nullptr; }
  template <typename T = Widget>
  T* Make() { return nullptr; }
  template <typename A, typename B>
  A* Get() { return nullptr; }
  template <typename A, typename B>
  B* Get(int key) { return nullptr; }
};
void Found(Store* store) {
  auto found = store->Find<Gadget>();
  found->Draw();
}
void Made(Store* store) {
  auto made = store->Make<Gadget>();
  made->Draw();
}
void Got(Store* store) {
  auto got = store->Get<Widget, Gadget>(1);
  got->Draw();
}
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        // Explicit template arguments call `T* Find()`, never `Widget* Find()`.
        resolved_ending(
            &mut expect,
            "Found",
            "Draw",
            &["Gadget::Draw instance-method@0.9"],
        );
        resolved_ending(
            &mut expect,
            "Made",
            "Draw",
            &["Gadget::Draw instance-method@0.9"],
        );
        // The overloads return different parameters; which one the call takes
        // isn't read, so neither is guessed.
        let got: Vec<String> = callees_shaped(expect.graph, "Got", Shape::ResolvedAt)
            .into_iter()
            .filter(|callee| callee.ends_with("@0.9") && callee.contains("::Draw"))
            .collect();
        expect.same("Got at 0.9", got, &[]);
        expect.done();
    }
}

/// This port's negatives: what an initializer's type gives no project
/// method.
mod negatives {
    use super::*;

    #[test]
    fn a_return_type_that_is_a_template_parameter_or_a_library_type_gives_no_typed_edge() {
        let project = index(&[&[
            ("shapes.h", SHAPES),
            (
                "make.cc",
                r#"#include <memory>
#include <string>
#include "shapes.h"
class Painter {
 public:
  void Draw() {}
};
template <typename T>
T* Make() { return nullptr; }
std::string Name() { return ""; }
template <typename T>
void Generic() {
  auto made = Make<T>();
  made->Draw();
}
void Named() {
  auto name = Name();
  name.size();
}
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        // `T` is what the specialization makes it: no class is typed at 0.9.
        let generic: Vec<String> = callees_shaped(expect.graph, "Generic", Shape::Confidence)
            .into_iter()
            .filter(|callee| callee.contains("::Draw @0.9"))
            .collect();
        expect.same("Generic at 0.9", generic, &[]);
        // A `std::string` calls none of the project's methods.
        typed_holding(&mut expect, "Named", "::size", &[]);
        expect.done();
    }

    #[test]
    fn a_call_chained_on_a_library_return_and_a_local_its_own_initializer_reads_give_no_typed_edge()
    {
        let project = index(&[&[
            (
                "slice.h",
                r#"class Slice {
 public:
  int size() const { return 0; }
  Slice* Next() { return this; }
  void Touch() {}
};
"#,
            ),
            (
                "list.cc",
                r#"#include <vector>
#include "slice.h"
std::vector<int> Files() { return {}; }
int Count() {
  return Files().size();
}
void Loop() {
  auto it = it->Next();
  it->Touch();
}
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        // A `std::vector` calls none of the project's methods, whatever
        // shares the method's name.
        typed_holding(&mut expect, "Count", "::size", &[]);
        // A local its own initializer reads has no type to read, and reading
        // it ends.
        let typed: Vec<String> = callees_shaped(expect.graph, "Loop", Shape::Confidence)
            .into_iter()
            .filter(|callee| callee.contains("@0.85") || callee.contains("@0.9"))
            .collect();
        expect.same("Loop typed", typed, &[]);
        expect.done();
    }

    #[test]
    fn overloads_declared_to_return_different_classes_give_no_typed_guess() {
        let project = index(&[&[
            ("shapes.h", SHAPES),
            (
                "pick.cc",
                r#"#include "shapes.h"
Widget* Pick(int n) { return nullptr; }
Gadget* Pick(const char* s) { return nullptr; }
void Draw() {
  auto picked = Pick(1);
  picked->Draw();
}
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        let picked: Vec<String> = callees_shaped(expect.graph, "Draw", Shape::Confidence)
            .into_iter()
            .filter(|callee| callee.contains("::Draw @0.9"))
            .collect();
        expect.same("Draw at 0.9", picked, &[]);
        expect.done();
    }
}

mod long_chains {
    use super::*;

    /// A class with `Next` and `Touch`, a namesake `Touch` no chain types,
    /// and a function returning the first.
    const NODE_H: &str = r#"namespace ns {
class Node {
 public:
  Node* Next() { return this; }
  void Touch() {}
};
class Other {
 public:
  void Touch() {}
};
Node* Make() { return nullptr; }
}  // namespace ns
"#;

    /// A function `name` whose body declares `count` locals, the first
    /// initialized by `first` and each later one by `next` of the one
    /// before it (`{}` stands for its name), then calls `last` on the last.
    fn chain(name: &str, count: usize, first: &str, next: &str, last: &str) -> String {
        let mut body = format!("void {name}() {{\n  auto x0 = {first};\n");
        for at in 1..count {
            let before = format!("x{}", at - 1);
            body.push_str(&format!(
                "  auto x{at} = {};\n",
                next.replace("{}", &before)
            ));
        }
        body.push_str(&format!("  x{}{last};\n}}\n", count - 1));
        body
    }

    #[test]
    fn six_hundred_auto_locals_each_a_copy_of_the_one_before_are_indexed() {
        let source = format!(
            "#include \"node.h\"\nnamespace ns {{\n{}}}  // namespace ns\n",
            chain("Run", 600, "Node()", "{}", ".Touch()")
        );
        let project = index(&[&[("node.h", NODE_H), ("use.cc", &source)]]);
        let mut expect = Expect::new(&project);
        // The index is built; a chain this long types nothing more than
        // the name match does.
        let typed: Vec<String> = callees_shaped(expect.graph, "ns::Run", Shape::Confidence)
            .into_iter()
            .filter(|callee| callee.contains("::Touch @0.85"))
            .collect();
        expect.same("ns::Run typed at 0.85", typed, &[]);
        expect.done();
    }

    #[test]
    fn five_thousand_auto_locals_each_a_call_on_the_one_before_are_indexed() {
        let source = format!(
            "#include \"node.h\"\nnamespace ns {{\n{}}}  // namespace ns\n",
            chain("Run", 5000, "Make()", "{}->Next()", "->Touch()")
        );
        let project = index(&[&[("node.h", NODE_H), ("use.cc", &source)]]);
        let mut expect = Expect::new(&project);
        // The calls on the first eight locals, read through at most eight,
        // are typed by the chain.
        typed_holding(
            &mut expect,
            "ns::Run",
            "::Next",
            &["ns::Node::Next @0.9"; 8],
        );
        expect.done();
    }

    #[test]
    fn a_chain_of_eight_auto_locals_types_its_last() {
        let source = format!(
            "#include \"node.h\"\nnamespace ns {{\n{}{}}}  // namespace ns\n",
            chain("Copies", 8, "Node()", "{}", ".Touch()"),
            chain("Calls", 8, "Make()", "{}->Next()", "->Touch()")
        );
        let project = index(&[&[("node.h", NODE_H), ("use.cc", &source)]]);
        let mut expect = Expect::new(&project);
        typed_holding(
            &mut expect,
            "ns::Copies",
            "::Touch",
            &["ns::Node::Touch @0.9"],
        );
        typed_holding(
            &mut expect,
            "ns::Calls",
            "::Touch",
            &["ns::Node::Touch @0.9"],
        );
        expect.done();
    }
}

mod chain_operators {
    use super::*;

    const ENGINE_H: &str = r#"#include <memory>
namespace ns {
class Engine {
 public:
  void Start() {}
  Engine* get() { return this; }
  void reset() {}
};
class Handle {
 public:
  Engine* operator->() { return nullptr; }
  void Start() {}
};
Handle GetHandle() { return Handle(); }
std::unique_ptr<Engine> MakeEngine() { return nullptr; }
}  // namespace ns
"#;

    #[test]
    fn a_chain_s_written_operator_reads_the_value_or_what_it_points_at() {
        let project = index(&[&[
            ("engine.h", ENGINE_H),
            (
                "use.cc",
                r#"#include "engine.h"
namespace ns {
void Arrow() {
  GetHandle()->Start();
}
void Dot() {
  GetHandle().Start();
}
void Get() {
  MakeEngine().get();
}
void Reset() {
  MakeEngine().reset();
}
void Held() {
  MakeEngine()->Start();
}
}  // namespace ns
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        // `->` on a value is its class's `operator->`, which this reading
        // does not follow: no typed edge to the value's own method.
        typed_holding(&mut expect, "ns::Arrow", "::Start @0.85", &[]);
        // `.` on a value is its own class's method.
        typed_holding(
            &mut expect,
            "ns::Dot",
            "::Start",
            &["ns::Handle::Start @0.85"],
        );
        // `.` on a `std::unique_ptr` is the library's own member.
        typed_holding(&mut expect, "ns::Get", "::get", &[]);
        typed_holding(&mut expect, "ns::Reset", "::reset", &[]);
        // `->` on it is the held class's.
        typed_holding(
            &mut expect,
            "ns::Held",
            "::Start",
            &["ns::Engine::Start @0.85"],
        );
        expect.done();
    }
}

mod functions_cpp_finds_first {
    use super::*;

    const ENGINES_H: &str = r#"namespace ns {
class Engine {
 public:
  void Start() {}
};
class Other {
 public:
  void Start() {}
};
}  // namespace ns
"#;

    #[test]
    fn a_method_the_caller_s_class_only_declares_hides_a_namespace_function_of_its_name() {
        let project = index(&[&[
            ("engines.h", ENGINES_H),
            (
                "base.cc",
                r#"#include "engines.h"
namespace ns {
class Base {
 public:
  Engine* Make();
  void Run();
  void Chain();
};
Other* Make() { return nullptr; }
void Base::Run() {
  auto* e = Make();
  e->Start();
}
void Base::Chain() {
  Make()->Start();
}
}  // namespace ns
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        // C++ calls `Base::Make`, which the index holds no node of: its
        // type is not read, and no namespace function of its name stands
        // for it.
        typed_holding(&mut expect, "ns::Base::Run", "::Start", &[]);
        typed_holding(&mut expect, "ns::Base::Chain", "ns::Other::Start", &[]);
        expect.done();
    }

    #[test]
    fn a_pure_virtual_method_of_the_caller_s_class_types_its_call() {
        let project = index(&[&[
            ("engines.h", ENGINES_H),
            (
                "base.cc",
                r#"#include "engines.h"
namespace ns {
class Base {
 public:
  virtual Engine* Make() = 0;
  void Run();
};
Other* Make() { return nullptr; }
void Base::Run() {
  auto* e = Make();
  e->Start();
}
}  // namespace ns
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        typed_holding(
            &mut expect,
            "ns::Base::Run",
            "::Start",
            &["ns::Engine::Start @0.9"],
        );
        expect.done();
    }

    #[test]
    fn a_using_declaration_before_the_call_brings_in_the_function_it_names() {
        let project = index(&[&[
            ("engines.h", ENGINES_H),
            (
                "use.cc",
                r#"#include "engines.h"
namespace ns {
namespace other {
Other* Make() { return nullptr; }
}  // namespace other
Engine* Make() { return nullptr; }
namespace inner {
using other::Make;
void Run() {
  auto* e = Make();
  e->Start();
}
}  // namespace inner
}  // namespace ns
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        typed_holding(
            &mut expect,
            "ns::inner::Run",
            "::Start",
            &["ns::Other::Start @0.9"],
        );
        expect.done();
    }
}

/// A using-declaration brings its function in where C++ reads it: in the
/// block or namespace it is written in, after it, and that namespace's
/// other blocks; a function its lookup finds first, in a nearer namespace,
/// is the one called (upstream #2532's `using` reading, by scope).
mod using_declarations_by_scope {
    use super::*;

    const ENGINES_H: &str = r#"namespace ns {
class Engine {
 public:
  void Start() {}
};
}  // namespace ns
namespace other {
class Other {
 public:
  void Start() {}
};
Other* Make() { return nullptr; }
}  // namespace other
"#;

    /// Each caller of `body` (`ns::...::Run`, the `auto` form, and
    /// `ns::...::Chain`, the chain form) reaches `expected`'s `Start` with
    /// the confidence each form types it with, or none when `None`.
    fn calls_reach(file: &str, run: &str, chain: &str, expected: Option<&str>) {
        calls_reach_beside(&[], file, run, chain, expected);
    }

    /// [`calls_reach`] with the files `beside` indexed too.
    fn calls_reach_beside(
        beside: &[(&str, &str)],
        file: &str,
        run: &str,
        chain: &str,
        expected: Option<&str>,
    ) {
        let mut files = vec![("engines.h", ENGINES_H), ("use.cc", file)];
        files.extend_from_slice(beside);
        let project = index(&[files.as_slice()]);
        let mut expect = Expect::new(&project);
        let auto = expected.map(|class| format!("{class}::Start @0.9"));
        let chained = expected.map(|class| format!("{class}::Start @0.85"));
        typed_holding(
            &mut expect,
            run,
            "::Start @0.9",
            auto.as_slice()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice(),
        );
        typed_holding(
            &mut expect,
            chain,
            "::Start @0.85",
            chained
                .as_slice()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice(),
        );
        expect.done();
    }

    /// The two forms, in a namespace or block a test writes around them.
    const RUN: &str = "void Run() {\n  auto* e = Make();\n  e->Start();\n}\nvoid Chain() {\n  Make()->Start();\n}\n";

    #[test]
    fn a_using_at_file_scope_yields_to_the_caller_s_namespace_function() {
        let file = format!(
            "#include \"engines.h\"\nusing other::Make;\nnamespace ns {{\nEngine* Make() {{ return nullptr; }}\n{RUN}}}  // namespace ns\n"
        );
        calls_reach(&file, "ns::Run", "ns::Chain", Some("ns::Engine"));
    }

    #[test]
    fn a_using_in_a_closed_sibling_namespace_is_not_read() {
        let file = format!(
            "#include \"engines.h\"\nnamespace ns {{\nEngine* Make() {{ return nullptr; }}\nnamespace a {{\nusing other::Make;\n}}  // namespace a\nnamespace b {{\n{RUN}}}  // namespace b\n}}  // namespace ns\n"
        );
        calls_reach(&file, "ns::b::Run", "ns::b::Chain", Some("ns::Engine"));
    }

    #[test]
    fn a_using_in_a_closed_function_body_or_block_is_not_read() {
        let file = format!(
            "#include \"engines.h\"\nnamespace ns {{\nEngine* Make() {{ return nullptr; }}\nvoid F() {{\n  using other::Make;\n  Make();\n}}\n{RUN}}}  // namespace ns\n"
        );
        calls_reach(&file, "ns::Run", "ns::Chain", Some("ns::Engine"));
        let file = format!(
            "#include \"engines.h\"\nnamespace ns {{\nEngine* Make() {{ return nullptr; }}\nvoid G() {{\n  {{\n    using other::Make;\n  }}\n}}\n{RUN}}}  // namespace ns\n"
        );
        calls_reach(&file, "ns::Run", "ns::Chain", Some("ns::Engine"));
    }

    #[test]
    fn a_using_in_the_caller_s_own_block_is_read_first() {
        let file = "#include \"engines.h\"\nnamespace ns {\nEngine* Make() { return nullptr; }\nvoid Run() {\n  using other::Make;\n  auto* e = Make();\n  e->Start();\n}\nvoid Chain() {\n  using other::Make;\n  Make()->Start();\n}\n}  // namespace ns\n";
        calls_reach(file, "ns::Run", "ns::Chain", Some("other::Other"));
    }

    #[test]
    fn a_using_in_the_caller_s_namespace_or_a_block_of_it_before_is_read() {
        // In the same block of the namespace, and in a block before it of
        // the same namespace reopened.
        let file = format!(
            "#include \"engines.h\"\nnamespace ns {{\nEngine* Make() {{ return nullptr; }}\nnamespace a {{\nusing other::Make;\n{RUN}}}  // namespace a\n}}  // namespace ns\n"
        );
        calls_reach(&file, "ns::a::Run", "ns::a::Chain", Some("other::Other"));
        let file = format!(
            "#include \"engines.h\"\nnamespace ns {{\nEngine* Make() {{ return nullptr; }}\nnamespace a {{\nusing other::Make;\n}}  // namespace a\nnamespace a {{\n{RUN}}}  // namespace a\n}}  // namespace ns\n"
        );
        calls_reach(&file, "ns::a::Run", "ns::a::Chain", Some("other::Other"));
    }

    #[test]
    fn a_using_at_file_scope_is_read_when_no_nearer_namespace_has_the_function() {
        let file = format!(
            "#include \"engines.h\"\nusing other::Make;\nnamespace ns {{\n{RUN}}}  // namespace ns\n"
        );
        calls_reach(&file, "ns::Run", "ns::Chain", Some("other::Other"));
    }

    #[test]
    fn a_using_beside_a_function_of_another_return_type_types_no_call() {
        // `ns::a` brings `other::Make` in and declares its own `Make`: an
        // overload set whose return types differ.
        let file = format!(
            "#include \"engines.h\"\nnamespace ns {{\nnamespace a {{\nusing other::Make;\n}}  // namespace a\nnamespace a {{\nEngine* Make() {{ return nullptr; }}\n{RUN}}}  // namespace a\n}}  // namespace ns\n"
        );
        calls_reach(&file, "ns::a::Run", "ns::a::Chain", None);
    }

    #[test]
    fn a_using_whose_scope_braces_do_not_tell_types_no_call() {
        // The branches of an `#if` each open a body: the file's braces no
        // longer pair, so where the using is written can't be told.
        let file = format!(
            "#include \"engines.h\"\nusing other::Make;\nnamespace ns {{\nEngine* Make() {{ return nullptr; }}\n{RUN}}}  // namespace ns\n#if defined(ONE)\nvoid F(int) {{\n#else\nvoid F() {{\n#endif\n}}\n"
        );
        calls_reach(&file, "ns::Run", "ns::Chain", None);
    }

    #[test]
    fn a_using_of_the_caller_s_class_body_types_no_call() {
        // A class's using-declaration brings in a member of a base the index
        // holds nothing of: the call is not typed, by the namespace's
        // function of its name neither.
        let file = "#include \"engines.h\"\nnamespace ns {\nEngine* Make() { return nullptr; }\nclass Holder : public lib::External {\n public:\n  using lib::External::Make;\n  void Run() {\n    auto* e = Make();\n    e->Start();\n  }\n  void Chain() {\n    Make()->Start();\n  }\n};\n}  // namespace ns\n";
        calls_reach(file, "ns::Holder::Run", "ns::Holder::Chain", None);
    }

    /// The `Run` callees holding `::Start @0.9` of `file`, beside a header
    /// declaring `ns::Engine` alone.
    fn auto_reaches(file: &str, expected: &[&str]) {
        let engine_h = "namespace ns {\nclass Engine {\n public:\n  void Start() {}\n};\n}  // namespace ns\nnamespace other {\nclass Other {\n public:\n  void Start() {}\n};\nOther* Make() { return nullptr; }\n}  // namespace other\n";
        let project = index(&[&[("engines.h", engine_h), ("use.cc", file)]]);
        let mut expect = Expect::new(&project);
        typed_holding(&mut expect, "ns::Run", "::Start @0.9", expected);
        expect.done();
    }

    #[test]
    fn a_block_its_declaration_line_closes_before_an_auto_local_is_not_read() {
        // `} else { auto* e = Make();`: the else branch sees no using of the
        // if branch; the chain on that line was read where it is written.
        let file = "#include \"engines.h\"\nnamespace ns {\nEngine* Make() { return nullptr; }\nvoid Run(bool ok) {\n  if (ok) {\n    using other::Make;\n    Make();\n  } else { auto* e = Make();\n    e->Start();\n  }\n}\nvoid Chain(bool ok) {\n  if (ok) {\n    using other::Make;\n    Make();\n  } else { Make()->Start();\n  }\n}\n}  // namespace ns\n";
        calls_reach(file, "ns::Run", "ns::Chain", Some("ns::Engine"));
    }

    #[test]
    fn a_block_closed_before_an_auto_local_on_its_line_is_not_read() {
        // `} auto* e = Make();`: the block ended before the local.
        let file = "#include \"engines.h\"\nnamespace ns {\nEngine* Make() { return nullptr; }\nvoid Run() {\n  {\n    using other::Make;\n    Make();\n  } auto* e = Make();\n  e->Start();\n}\nvoid Chain() {\n  {\n    using other::Make;\n    Make();\n  } Make()->Start();\n}\n}  // namespace ns\n";
        calls_reach(file, "ns::Run", "ns::Chain", Some("ns::Engine"));
    }

    #[test]
    fn a_using_hiding_an_auto_local_s_function_leaves_no_guess() {
        // The function body's `using gone::Make;` names a function the index
        // holds none of: the local has no type, and the namespaces' `Make`s,
        // which agree on `Engine*`, give none either. The closed if branch's
        // using is not read.
        let file = "#include \"engines.h\"\nnamespace alt {\nns::Engine* Make() { return nullptr; }\n}  // namespace alt\nnamespace ns {\nEngine* Make() { return nullptr; }\nvoid Run(bool ok) {\n  using gone::Make;\n  if (ok) {\n    using alt::Make;\n    Make();\n  } else { auto* e = Make();\n    e->Start();\n  }\n}\n}  // namespace ns\n";
        let project = index(&[&[
            (
                "engines.h",
                "namespace ns {\nclass Engine {\n public:\n  void Start() {}\n};\n}  // namespace ns\n",
            ),
            ("use.cc", file),
        ]]);
        let mut expect = Expect::new(&project);
        typed_holding(&mut expect, "ns::Run", "::Start @0.9", &[]);
        expect.done();
    }

    #[test]
    fn an_auto_local_read_through_another_s_initializer_reads_it_where_it_is_written() {
        // `auto* f = e;` reads `e`'s initializer, which the function body's
        // `using gone::Make;` leaves untyped: the closed if branch's using is
        // not read there either.
        auto_reaches(
            "#include \"engines.h\"\nnamespace ns {\nEngine* Make() { return nullptr; }\nvoid Run(bool ok) {\n  using gone::Make;\n  if (ok) {\n    using other::Make;\n    Make();\n  } else { auto* e = Make();\n    auto* f = e;\n    f->Start();\n  }\n}\n}  // namespace ns\n",
            &[],
        );
    }

    #[test]
    fn a_using_of_an_inner_block_hides_one_of_the_block_around_it() {
        // Only the innermost block with a using of the name is read: the
        // outer block's `a::Make` is hidden.
        let file = "#include \"engines.h\"\nnamespace a {\nns::Engine* Make() { return nullptr; }\n}  // namespace a\nnamespace ns {\nvoid Run() {\n  using a::Make;\n  {\n    using other::Make;\n    auto* e = Make();\n    e->Start();\n  }\n}\nvoid Chain() {\n  using a::Make;\n  {\n    using other::Make;\n    Make()->Start();\n  }\n}\n}  // namespace ns\n";
        calls_reach(file, "ns::Run", "ns::Chain", Some("other::Other"));
    }

    #[test]
    fn a_using_under_a_namespace_macro_the_call_is_not_under_types_no_call() {
        // The using sits in the namespace `MAC_BEGIN` opens, which the braces
        // do not show; the call is outside it, where C++ sees no `Make`
        // through it.
        let file = "#include \"engines.h\"\n#include \"mac.h\"\nns::Engine* Make() { return nullptr; }\nMAC_BEGIN\nusing other::Make;\nMAC_END\nnamespace ns {\nvoid Run() {\n  auto* e = Make();\n  e->Start();\n}\nvoid Chain() {\n  Make()->Start();\n}\n}  // namespace ns\n";
        calls_reach_beside(
            &[(
                "mac.h",
                "#define MAC_BEGIN namespace mac {\n#define MAC_END }\n",
            )],
            file,
            "ns::Run",
            "ns::Chain",
            None,
        );
    }

    #[test]
    fn a_using_a_namespace_macro_opens_inside_the_caller_s_namespace_types_no_call() {
        // The braces put the using in `ns`, the caller's namespace, but it
        // sits in the `ns::mac` that `MAC_BEGIN` opens: C++ finds the
        // global `Make` from `ns::Run`, which the macro's namespace can't be
        // told apart from here.
        let file = "#include \"engines.h\"\n#include \"mac.h\"\nns::Engine* Make() { return nullptr; }\nnamespace ns {\nMAC_BEGIN\nusing other::Make;\nMAC_END\nvoid Run() {\n  auto* e = Make();\n  e->Start();\n}\nvoid Chain() {\n  Make()->Start();\n}\n}  // namespace ns\n";
        calls_reach_beside(
            &[(
                "mac.h",
                "#define MAC_BEGIN namespace mac {\n#define MAC_END }\n",
            )],
            file,
            "ns::Run",
            "ns::Chain",
            None,
        );
    }

    #[test]
    fn a_namespace_using_of_a_call_whose_caller_s_name_lacks_its_namespace_types_no_call() {
        // The extractor names `Run` of an `export namespace ns` without
        // `ns`, which the braces open: where the using sits for the caller
        // can't be told.
        let file = "#include \"engines.h\"\nns::Engine* Make() { return nullptr; }\nexport namespace ns {\nusing other::Make;\nvoid Run() {\n  auto* e = Make();\n  e->Start();\n}\nvoid Chain() {\n  Make()->Start();\n}\n}  // namespace ns\n";
        calls_reach(file, "Run", "Chain", None);
    }

    #[test]
    fn two_usings_of_one_line_in_two_scopes_type_no_call() {
        // `{ using a::Make; } using other::Make;`: the line's two usings sit
        // in two scopes, which a using's line alone does not tell apart.
        let file = "#include \"engines.h\"\nnamespace a {\nns::Engine* Make() { return nullptr; }\n}  // namespace a\nnamespace ns {\nEngine* Make() { return nullptr; }\nvoid Run() {\n  { using a::Make; } using other::Make;\n  auto* e = Make();\n  e->Start();\n}\nvoid Chain() {\n  { using a::Make; } using other::Make;\n  Make()->Start();\n}\n}  // namespace ns\n";
        calls_reach(file, "ns::Run", "ns::Chain", None);
    }
}
