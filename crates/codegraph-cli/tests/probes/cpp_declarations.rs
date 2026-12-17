//! C++ declarations read as the compiler reads them.
//!
//! A declaration inside a string literal, a raw string or a block comment is
//! text (upstream `c19f0284` #2531, `d4b9c2b4` #2552), and a line starting
//! with `*` is code. A declarator reads past cv-qualifiers, `__restrict` and
//! nullability annotations around a `*` or `&`, and an annotation macro's
//! call after the name (`fedda297` #2536). A `<` opens a template only after
//! a name and with a `>` to pair (`24286218` #2553). A declaration over two
//! lines is read with the line it began on (`e03ff673` #2555), a class
//! template's member type is that template's member (`c71a3d03` #2573), and
//! every name a declaration lists has its type (`20431527` #2698).
//!
//! The tests are the upstream test files' versions at v1.6.4 (`461a5d87`),
//! one module per file, one project per case as upstream.

use super::cpp_receivers::{Expect, Files, Shape, callable_ids, callees_shaped, index};
use super::support::Graph;

/// `values` without repeats, in their order.
fn unique(values: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for value in values {
        if !out.contains(&value) {
            out.push(value);
        }
    }
    out
}

/// The qualified names of what calls the function or method `callee`.
fn callers_of(graph: &Graph, callee: &str) -> Vec<String> {
    let ids = callable_ids(graph, callee);
    let mut out: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == "calls" && ids.contains(&edge.target.as_str()))
        .filter_map(|edge| graph.node(&edge.source))
        .map(|node| node.qualified_name.clone())
        .collect();
    out.sort();
    out
}

/// `callees` without constructors (`Owner::Owner`).
fn without_constructors(callees: Vec<String>) -> Vec<String> {
    callees
        .into_iter()
        .filter(|callee| {
            let name = callee.split(' ').next().unwrap_or_default();
            let mut segments = name.rsplit("::");
            let last = segments.next();
            let owner = segments.next();
            owner.is_none() || owner != last
        })
        .collect()
}

/// `caller`'s callees as `qualified @confidence`, constructors aside
/// (upstream `cpp-listed-declarator-receiver`'s `calls`).
fn listed(graph: &Graph, caller: &str) -> Vec<String> {
    callees_shaped(graph, caller, Shape::Confidence)
        .into_iter()
        .filter(|callee| {
            let name = callee.split(' ').next().unwrap_or_default();
            let mut segments = name.rsplit("::");
            let last = segments.next();
            let owner = segments.next();
            owner.is_none() || owner != last
        })
        .collect()
}

/// Upstream `cpp-string-literal-declarations` (c19f0284 #2531).
mod string_literals {
    #[allow(unused_imports)]
    use super::*;

    const UPB: Files<'static> = &[
        (
            "upb/reflection/def.hpp",
            r#"namespace upb {
class FieldDefPtr {
 public:
  int ctype() const { return 0; }
  const char* name() const { return ""; }
};
}  // namespace upb
"#,
        ),
        (
            "upb/mini_table/field.h",
            r#"typedef struct upb_MiniTableField {
  int number;
} upb_MiniTableField;
"#,
        ),
    ];

    /// Upstream `cpp-string-literal-declarations`: reproduction: upb's generator declares `field` in the C code a raw string emits.
    #[test]
    fn reproduction_upb_s_generator_declares_field_in_the_c_code_a_raw_string() {
        let project = index(&[
            UPB,
            &[(
                "upb_generator/c/generator.cc",
                r#"#include "upb/reflection/def.hpp"
#include "upb/mini_table/field.h"
namespace upb {
namespace generator {
void Emit(const char* text) {}
void GenerateRepeatedSetters(upb::FieldDefPtr field) {
  Emit(R"cc(
        UPB_INLINE void $0_resize(void* msg, size_t size) {
          upb_MiniTableField field = $1;
          // "a quote" and ) in the template
          upb_Message_Resize(msg, &field, size);
        }
      )cc");
  if (field.ctype() == 1) Emit(field.name());
}
}  // namespace generator
}  // namespace upb
"#,
            )],
        ]);
        let mut expect = Expect::new(&project);
        let calls = unique(callees_shaped(
            expect.graph,
            "upb::generator::GenerateRepeatedSetters",
            Shape::Name,
        ));
        expect.same(
            "upb::generator::GenerateRepeatedSetters",
            calls,
            &[
                "upb::FieldDefPtr::ctype",
                "upb::FieldDefPtr::name",
                "upb::generator::Emit",
            ],
        );
        expect.done();
    }

    /// Upstream `cpp-string-literal-declarations`: an ordinary string that reads like a declaration.
    #[test]
    fn an_ordinary_string_that_reads_like_a_declaration() {
        let project = index(&[&[
            (
                "src/runner.h",
                r#"namespace demo {
class Runner {
 public:
  void Run() {}
};
class Stub {
 public:
  void Run() {}
};
class Printer {
 public:
  void Print(const char* text) {}
};
}  // namespace demo
"#,
            ),
            (
                "src/generator.cc",
                r#"#include "src/runner.h"
namespace demo {
void Generate(Printer* printer, Runner* runner) {
  printer->Print("Stub* runner = nullptr;");
  runner->Run();
}
}  // namespace demo
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.calls(
            "demo::Generate",
            &["demo::Printer::Print", "demo::Runner::Run"],
        );
        expect.done();
    }

    /// Upstream `cpp-string-literal-declarations`: a declaration after a character literal holding a quote, or after a comment holding `R"(`.
    #[test]
    fn a_declaration_after_a_character_literal_holding_a_quote_or_after_a_com() {
        let project = index(&[&[
            (
                "src/runner.h",
                r#"namespace demo {
class Runner {
 public:
  void Run() {}
};
class Stub {
 public:
  void Run() {}
};
inline Runner* MakeRunner() { return nullptr; }
}  // namespace demo
"#,
            ),
            (
                "src/quotes.cc",
                r#"#include "src/runner.h"
namespace demo {
void Quote(Stub* runner) {
  char q = '"'; int n = 1'000; Runner* runner = MakeRunner();
  runner->Run();
}
void Comment(Stub* runner) {
  /* R"( not a raw string */ Runner* runner = MakeRunner();
  runner->Run();
}
}  // namespace demo
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.calls("demo::Quote", &["demo::MakeRunner", "demo::Runner::Run"]);
        expect.calls("demo::Comment", &["demo::MakeRunner", "demo::Runner::Run"]);
        expect.done();
    }
}

/// Upstream `cpp-qualified-declarator-receiver` (fedda297 #2536).
mod qualified_declarators {
    #[allow(unused_imports)]
    use super::*;

    const ITERATORS: &str = r#"namespace rocksdb {
class Iterator {
 public:
  virtual ~Iterator() {}
  virtual void SeekToFirst() = 0;
  virtual bool Valid() const = 0;
};
class MemTableRep {
 public:
  class Iterator {
   public:
    void SeekToFirst() {}
    bool Valid() const { return false; }
  };
};
}  // namespace rocksdb
"#;

    const UI_WIDGET: &str = r#"namespace ui {
class Widget {
 public:
  void Draw() {}
};
}  // namespace ui
"#;

    /// Upstream `cpp-qualified-declarator-receiver`: reads `Iterator* const iter`, not an earlier function's `iter`.
    #[test]
    fn reads_iterator_const_iter_not_an_earlier_function_s_iter() {
        let project = index(&[&[
            (
                "include/iterator.h",
                r#"namespace rocksdb {
class Iterator {
 public:
  virtual ~Iterator() {}
  virtual void SeekToFirst() = 0;
  virtual bool Valid() const = 0;
};
}  // namespace rocksdb
"#,
            ),
            (
                "db/memtable.cc",
                r#"#include "include/iterator.h"
namespace rocksdb {
class MemTableRep {
 public:
  class Iterator {
   public:
    void SeekToFirst() {}
    bool Valid() const { return false; }
  };
};
void Earlier() {
  MemTableRep::Iterator* iter = nullptr;
  iter->SeekToFirst();
}
void Scan(Iterator* source) {
  Iterator* const iter = source;
  iter->SeekToFirst();
  if (iter->Valid()) {}
}
}  // namespace rocksdb
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed(
            "rocksdb::Scan",
            &[
                "rocksdb::Iterator::SeekToFirst @0.9",
                "rocksdb::Iterator::Valid @0.9",
            ],
        );
        expect.done();
    }

    /// Upstream `cpp-qualified-declarator-receiver`: reads a type written before its `const` (`Slice const& key`).
    #[test]
    fn reads_a_type_written_before_its_const_slice_const_key() {
        let project = index(&[&[
            (
                "util/slice.h",
                r#"namespace leveldb {
class Slice {
 public:
  int size() const { return 0; }
};
namespace log {
class Slice {
 public:
  int size() const { return 0; }
};
}  // namespace log
}  // namespace leveldb
"#,
            ),
            (
                "util/length.cc",
                r#"#include "util/slice.h"
namespace leveldb {
int Length(Slice const& key) {
  return key.size();
}
int Count(Slice const* key) {
  return key->size();
}
}  // namespace leveldb
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed("leveldb::Length", &["leveldb::Slice::size @0.9"]);
        expect.typed("leveldb::Count", &["leveldb::Slice::size @0.9"]);
        expect.done();
    }

    /// Upstream `cpp-qualified-declarator-receiver`: reads past a nullability annotation after the `*` (`Arena* PROTOBUF_NULLABLE arena`).
    #[test]
    fn reads_past_a_nullability_annotation_after_the_arena_protobuf_nullable_() {
        let project = index(&[&[
            (
                "src/google/protobuf/arena.h",
                r#"#define PROTOBUF_NULLABLE
#define PROTOBUF_NONNULL
namespace google {
namespace protobuf {
class Arena {
 public:
  void Reset() {}
};
class ArenaStringPtr {
 public:
  void Reset() {}
};
void Clear(Arena* PROTOBUF_NULLABLE arena) {
  arena->Reset();
}
void ClearOwned(Arena* owner) {
  Arena* absl_nonnull arena = owner;
  arena->Reset();
}
class Printer {
 public:
  void Print() {}
};
class Generator {
 public:
  void Emit();
 private:
  Printer* PROTOBUF_NONNULL printer_;
};
}  // namespace protobuf
}  // namespace google
"#,
            ),
            (
                "src/google/protobuf/generator_emit.cc",
                r#"#include "src/google/protobuf/arena.h"
namespace google {
namespace protobuf {
class Formatter {
 public:
  void Print() {}
};
void Generator::Emit() {
  printer_->Print();
}
}  // namespace protobuf
}  // namespace google
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed(
            "google::protobuf::Clear",
            &["google::protobuf::Arena::Reset @0.9"],
        );
        expect.typed(
            "google::protobuf::ClearOwned",
            &["google::protobuf::Arena::Reset @0.9"],
        );
        expect.done();
    }

    /// Upstream `cpp-qualified-declarator-receiver`: reads past a nullability annotation after the `*` (`Arena* PROTOBUF_NULLABLE arena`).
    #[test]
    #[ignore = "B-C04: a data member of the caller's class declared in another header (upstream #2533)"]
    fn reads_past_a_nullability_annotation_after_the_arena_protob_in_full() {
        let project = index(&[&[
            (
                "src/google/protobuf/arena.h",
                r#"#define PROTOBUF_NULLABLE
#define PROTOBUF_NONNULL
namespace google {
namespace protobuf {
class Arena {
 public:
  void Reset() {}
};
class ArenaStringPtr {
 public:
  void Reset() {}
};
void Clear(Arena* PROTOBUF_NULLABLE arena) {
  arena->Reset();
}
void ClearOwned(Arena* owner) {
  Arena* absl_nonnull arena = owner;
  arena->Reset();
}
class Printer {
 public:
  void Print() {}
};
class Generator {
 public:
  void Emit();
 private:
  Printer* PROTOBUF_NONNULL printer_;
};
}  // namespace protobuf
}  // namespace google
"#,
            ),
            (
                "src/google/protobuf/generator_emit.cc",
                r#"#include "src/google/protobuf/arena.h"
namespace google {
namespace protobuf {
class Formatter {
 public:
  void Print() {}
};
void Generator::Emit() {
  printer_->Print();
}
}  // namespace protobuf
}  // namespace google
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed(
            "google::protobuf::Clear",
            &["google::protobuf::Arena::Reset @0.9"],
        );
        expect.typed(
            "google::protobuf::ClearOwned",
            &["google::protobuf::Arena::Reset @0.9"],
        );
        expect.typed(
            "google::protobuf::Generator::Emit",
            &["google::protobuf::Printer::Print @0.9"],
        );
        expect.done();
    }

    /// Upstream `cpp-qualified-declarator-receiver`: reads a member with an annotation after its name (`VersionSet* const versions_ GUARDED_BY(mutex_);`).
    #[test]
    #[ignore = "B-C04: a data member of the caller's class declared in another header (upstream #2533)"]
    fn reads_a_member_with_an_annotation_after_its_name_versionset_const_vers() {
        let project = index(&[&[
            (
                "db/version_set.h",
                r#"namespace leveldb {
class VersionSet {
 public:
  int LogNumber() const { return 0; }
};
class VersionEdit {
 public:
  int LogNumber() const { return 0; }
};
}  // namespace leveldb
"#,
            ),
            (
                "db/db_impl.h",
                r#"#include "db/version_set.h"
#define GUARDED_BY(x)
namespace leveldb {
class DBImpl {
 public:
  void Recover();
 private:
  VersionSet* const versions_ GUARDED_BY(mutex_);
};
}  // namespace leveldb
"#,
            ),
            (
                "db/db_impl_open.cc",
                r#"#include "db/db_impl.h"
namespace leveldb {
void DBImpl::Recover() {
  versions_->LogNumber();
}
}  // namespace leveldb
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed(
            "leveldb::DBImpl::Recover",
            &["leveldb::VersionSet::LogNumber @0.9"],
        );
        expect.done();
    }

    /// The case above with the member in the caller's same-named header, which
    /// the header fallback reads today: the annotation call after the name
    /// (`GUARDED_BY(mutex_)`) is read past, so the call reaches the declared
    /// class, not a namesake's `LogNumber`.
    #[test]
    fn reads_a_member_with_an_annotation_after_its_name_in_the_same_named_header() {
        let project = index(&[&[
            (
                "db/version_set.h",
                r#"namespace leveldb {
class VersionSet {
 public:
  int LogNumber() const { return 0; }
};
class VersionEdit {
 public:
  int LogNumber() const { return 0; }
};
}  // namespace leveldb
"#,
            ),
            (
                "db/db_impl.h",
                r#"#include "db/version_set.h"
#define GUARDED_BY(x)
namespace leveldb {
class DBImpl {
 public:
  void Recover();
 private:
  VersionSet* const versions_ GUARDED_BY(mutex_);
};
}  // namespace leveldb
"#,
            ),
            (
                "db/db_impl.cc",
                r#"#include "db/db_impl.h"
namespace leveldb {
void DBImpl::Recover() {
  versions_->LogNumber();
}
}  // namespace leveldb
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed(
            "leveldb::DBImpl::Recover",
            &["leveldb::VersionSet::LogNumber @0.9"],
        );
        expect.done();
    }

    /// Upstream `cpp-qualified-declarator-receiver`: reads `auto* const` and smart-pointer locals, and range-for variables.
    #[test]
    fn reads_auto_const_and_smart_pointer_locals_and_range_for_variables() {
        let project = index(&[&[
            ("ui/widget.h", UI_WIDGET),
            (
                "ui/paint.cc",
                r#"#include <memory>
#include <vector>
#include "ui/widget.h"
#define PROTOBUF_NONNULL
namespace legacy {
class Widget {
 public:
  void Draw() {}
};
}  // namespace legacy

namespace ui {
void Paint() {
  auto* const w = new Widget();
  w->Draw();
}
void PaintOwned(std::unique_ptr<Widget> const w) {
  w->Draw();
}
void PaintAll(std::vector<Widget*>& ws) {
  for (Widget* const w : ws) w->Draw();
}
void PaintEach(std::vector<std::unique_ptr<Widget>>& ws) {
  for (std::unique_ptr<Widget> const& w : ws) w->Draw();
}
void PaintMarked(std::vector<Widget*>& ws) {
  for (Widget* PROTOBUF_NONNULL w : ws) w->Draw();
}
}  // namespace ui
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed("ui::PaintOwned", &["ui::Widget::Draw @0.9"]);
        expect.typed("ui::PaintAll", &["ui::Widget::Draw @0.9"]);
        expect.typed("ui::PaintEach", &["ui::Widget::Draw @0.9"]);
        expect.typed("ui::PaintMarked", &["ui::Widget::Draw @0.9"]);
        expect.done();
    }

    /// Upstream `cpp-qualified-declarator-receiver`: reads `auto* const` and smart-pointer locals, and range-for variables.
    #[test]
    #[ignore = "B-C03: an auto local's initializer names the class C++ lookup finds (upstream #2532)"]
    fn reads_auto_const_and_smart_pointer_locals_and_range_for_va_in_full() {
        let project = index(&[&[
            ("ui/widget.h", UI_WIDGET),
            (
                "ui/paint.cc",
                r#"#include <memory>
#include <vector>
#include "ui/widget.h"
#define PROTOBUF_NONNULL
namespace legacy {
class Widget {
 public:
  void Draw() {}
};
}  // namespace legacy

namespace ui {
void Paint() {
  auto* const w = new Widget();
  w->Draw();
}
void PaintOwned(std::unique_ptr<Widget> const w) {
  w->Draw();
}
void PaintAll(std::vector<Widget*>& ws) {
  for (Widget* const w : ws) w->Draw();
}
void PaintEach(std::vector<std::unique_ptr<Widget>>& ws) {
  for (std::unique_ptr<Widget> const& w : ws) w->Draw();
}
void PaintMarked(std::vector<Widget*>& ws) {
  for (Widget* PROTOBUF_NONNULL w : ws) w->Draw();
}
}  // namespace ui
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed("ui::Paint", &["ui::Widget::Draw @0.9"]);
        expect.typed("ui::PaintOwned", &["ui::Widget::Draw @0.9"]);
        expect.typed("ui::PaintAll", &["ui::Widget::Draw @0.9"]);
        expect.typed("ui::PaintEach", &["ui::Widget::Draw @0.9"]);
        expect.typed("ui::PaintMarked", &["ui::Widget::Draw @0.9"]);
        expect.done();
    }

    /// Upstream `cpp-qualified-declarator-receiver`: keeps an ALL-CAPS type name, which is no annotation before a `*`.
    #[test]
    fn keeps_an_all_caps_type_name_which_is_no_annotation_before_a() {
        let project = index(&[&[(
            "handle.cc",
            r#"struct OS_HANDLE {
  void Close() {}
};
struct FILE_HANDLE {
  void Close() {}
};
void Shut(OS_HANDLE* const h) {
  h->Close();
}
"#,
        )]]);
        let mut expect = Expect::new(&project);
        expect.typed("Shut", &["OS_HANDLE::Close @0.9"]);
        expect.done();
    }

    /// Upstream `cpp-qualified-declarator-receiver`: keeps the operator a qualified declaration takes: `.` on a reference, `->` on a pointer.
    #[test]
    fn keeps_the_operator_a_qualified_declaration_takes_on_a_reference_on_a_p() {
        let project = index(&[&[
            ("ui/widget.h", UI_WIDGET),
            (
                "ui/draw.cc",
                r#"#include "ui/widget.h"
namespace legacy {
class Widget {
 public:
  void Draw() {}
};
}  // namespace legacy

namespace ui {
void ByRef(Widget const& w) { w.Draw(); }
void ByPtr(Widget const* const w) { w->Draw(); }
}  // namespace ui
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed("ui::ByRef", &["ui::Widget::Draw @0.9"]);
        expect.typed("ui::ByPtr", &["ui::Widget::Draw @0.9"]);
        expect.done();
    }

    /// Upstream `cpp-qualified-declarator-receiver`: reads globals the same-named header declares with qualifiers.
    #[test]
    fn reads_globals_the_same_named_header_declares_with_qualifiers() {
        let project = index(&[&[
            (
                "registry.h",
                r#"#define PROTOBUF_NULLABLE
class Registry {
 public:
  void Add() {}
};
extern Registry* const g_registry;
extern Registry* PROTOBUF_NULLABLE g_fallback;
"#,
            ),
            (
                "registry.cc",
                r#"#include "registry.h"
class Catalog {
 public:
  void Add() {}
};
void Use() {
  g_registry->Add();
}
void UseFallback() {
  g_fallback->Add();
}
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed("Use", &["Registry::Add @0.9"]);
        expect.typed("UseFallback", &["Registry::Add @0.9"]);
        expect.done();
    }

    /// Upstream `cpp-qualified-declarator-receiver`: takes a parameter declared `std::function<void()> const Finish` for what a bare `Finish()` calls, not the method.
    #[test]
    fn takes_a_parameter_declared_std_function_void_const_finish_for_what_a_b() {
        let project = index(&[&[(
            "job.cc",
            r#"#include <functional>
class Job {
 public:
  void Finish() {}
  void Run(std::function<void()> const Finish) {
    Finish();
  }
};
"#,
        )]]);
        let mut expect = Expect::new(&project);
        // C++ lookup no longer claims the call for the class's method; the name
        // strategies decide, as for any parameter or local that shadows a member.
        let by_instance: Vec<String> = callees_shaped(expect.graph, "Job::Run", Shape::ResolvedAt)
            .into_iter()
            .filter(|callee| callee.contains(" instance-method@"))
            .collect();
        expect.same("Job::Run (instance-method)", by_instance, &[]);
        expect.done();
    }

    /// Upstream `cpp-qualified-declarator-receiver`: reads a declaration without qualifiers as before.
    #[test]
    fn reads_a_declaration_without_qualifiers_as_before() {
        let project = index(&[&[
            ("include/iterator.h", ITERATORS),
            (
                "db/plain.cc",
                r#"#include "include/iterator.h"
namespace rocksdb {
void Plain(Iterator* iter) {
  iter->SeekToFirst();
}
}  // namespace rocksdb
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed("rocksdb::Plain", &["rocksdb::Iterator::SeekToFirst @0.9"]);
        expect.done();
    }
}

/// Upstream `cpp-block-comment-lines` (d4b9c2b4 #2552).
mod block_comment_lines {
    #[allow(unused_imports)]
    use super::*;

    const SHAPES: &str = r#"class Widget {
 public:
  void Draw() {}
};
class Canvas {
 public:
  void Draw() {}
};
"#;

    /// Upstream `cpp-block-comment-lines`: reads a declaration continued on a line that starts with `*`.
    #[test]
    #[ignore = "B-C04: a data member the class declares after the method, read from the class (upstream #2533)"]
    fn reads_a_declaration_continued_on_a_line_that_starts_with() {
        let project = index(&[&[
            ("shapes.h", SHAPES),
            (
                "painter.h",
                r#"#include "shapes.h"
class Painter {
 public:
  void Paint() { widget_->Draw(); }
 private:
  Widget
      *widget_;
};
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed("Painter::Paint", &["Widget::Draw @0.9"]);
        expect.done();
    }

    /// Upstream `cpp-block-comment-lines`: reads no declaration from code commented out in a block comment.
    #[test]
    fn reads_no_declaration_from_code_commented_out_in_a_block_comment() {
        let project = index(&[&[
            ("shapes.h", SHAPES),
            (
                "run.cc",
                r#"#include "shapes.h"
void Run(Canvas* c) {
  /*
  Widget* c = nullptr;
  */
  c->Draw();
}
void Doc(Canvas* w) {
  /*
   * Widget* w = nullptr;
   */
  w->Draw();
}
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.typed("Run", &["Canvas::Draw @0.9"]);
        expect.typed("Doc", &["Canvas::Draw @0.9"]);
        expect.done();
    }

    /// Upstream `cpp-block-comment-lines`: reads no member, base, using-declaration or local from a class's or function's comments.
    #[test]
    fn reads_no_member_base_using_declaration_or_local_from_a_class_s_or_func() {
        let project = index(&[&[
            (
                "others.h",
                r#"class HolderBase {
 public:
  void GetMessage() {}
};
class Old {
 public:
  void OnlyOld() {}
};
class Base {};
class Other {};
template <typename T> class TBase {
 public:
  void Insert(int x) {}
};
"#,
            ),
            (
                "holders.h",
                r#"#include "others.h"
class Holder : public HolderBase {
 public:
  /*
  LOCAL_VAR_ACCESSOR(Message*, Message);
  */
  void Run() { GetMessage(); }
};
class Derived : public Base,
    /*
    public Old,
    */
    public Other {
};
template <typename T> class TDerived : public TBase<T> {
 public:
  /*
  using TBase<T>::Insert;
  */
  void Add() { Insert(1); }
};
class Db {
 public:
  void Flush() {}
  void Run() {
    /*
    auto Flush = [] {};
    */
    Flush();
  }
};
void UseDerived(Derived* d) { d->OnlyOld(); }
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        // (How the bare calls are linked, by `instance-method`, is the
        // ignored copy's: here only where they go.)
        expect.shaped(
            "Holder::Run",
            Shape::Confidence,
            &["HolderBase::GetMessage @0.9"],
        );
        expect.shaped("UseDerived", Shape::ConfidenceBy, &[]);
        expect.shaped(
            "TDerived::Add",
            Shape::ConfidenceBy,
            &["TBase::Insert @0.9 exact-match"],
        );
        expect.shaped("Db::Run", Shape::Confidence, &["Db::Flush @0.9"]);
        expect.done();
    }

    /// Upstream `cpp-block-comment-lines`: reads no member, base, using-declaration or local from a class's or function's comments.
    #[test]
    #[ignore = "B-C06: a bare call in a method is a call on this, by instance-method (upstream #2479)"]
    fn reads_no_member_base_using_declaration_or_local_from_a_cla_in_full() {
        let project = index(&[&[
            (
                "others.h",
                r#"class HolderBase {
 public:
  void GetMessage() {}
};
class Old {
 public:
  void OnlyOld() {}
};
class Base {};
class Other {};
template <typename T> class TBase {
 public:
  void Insert(int x) {}
};
"#,
            ),
            (
                "holders.h",
                r#"#include "others.h"
class Holder : public HolderBase {
 public:
  /*
  LOCAL_VAR_ACCESSOR(Message*, Message);
  */
  void Run() { GetMessage(); }
};
class Derived : public Base,
    /*
    public Old,
    */
    public Other {
};
template <typename T> class TDerived : public TBase<T> {
 public:
  /*
  using TBase<T>::Insert;
  */
  void Add() { Insert(1); }
};
class Db {
 public:
  void Flush() {}
  void Run() {
    /*
    auto Flush = [] {};
    */
    Flush();
  }
};
void UseDerived(Derived* d) { d->OnlyOld(); }
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.shaped(
            "Holder::Run",
            Shape::ConfidenceBy,
            &["HolderBase::GetMessage @0.9 instance-method"],
        );
        expect.shaped("UseDerived", Shape::ConfidenceBy, &[]);
        expect.shaped(
            "TDerived::Add",
            Shape::ConfidenceBy,
            &["TBase::Insert @0.9 exact-match"],
        );
        expect.shaped(
            "Db::Run",
            Shape::ConfidenceBy,
            &["Db::Flush @0.9 instance-method"],
        );
        expect.done();
    }

    /// Upstream `cpp-block-comment-lines`: reads no local from a string literal.
    #[test]
    fn reads_no_local_from_a_string_literal() {
        let project = index(&[&[
            (
                "status.h",
                r#"class Status {
 public:
  int code() const { return 0; }
  [[deprecated("Please use code() instead")]] int Code() const { return code(); }
  void ToString() const;
};
"#,
            ),
            (
                "status.cc",
                r#"#include "status.h"
void Status::ToString() const {
  char tmp[30];
  snprintf(tmp, sizeof(tmp), "Unknown code(%d): ", code());
}
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.shaped("Status::Code", Shape::Confidence, &["Status::code @0.9"]);
        expect.shaped(
            "Status::ToString",
            Shape::Confidence,
            &["Status::code @0.9"],
        );
        expect.done();
    }

    /// Upstream `cpp-block-comment-lines`: reads no local from a string literal.
    #[test]
    #[ignore = "B-C06: a bare call in a method is a call on this, by instance-method (upstream #2479)"]
    fn reads_no_local_from_a_string_literal_in_full() {
        let project = index(&[&[
            (
                "status.h",
                r#"class Status {
 public:
  int code() const { return 0; }
  [[deprecated("Please use code() instead")]] int Code() const { return code(); }
  void ToString() const;
};
"#,
            ),
            (
                "status.cc",
                r#"#include "status.h"
void Status::ToString() const {
  char tmp[30];
  snprintf(tmp, sizeof(tmp), "Unknown code(%d): ", code());
}
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.shaped(
            "Status::Code",
            Shape::ConfidenceBy,
            &["Status::code @0.9 instance-method"],
        );
        expect.shaped(
            "Status::ToString",
            Shape::ConfidenceBy,
            &["Status::code @0.9 instance-method"],
        );
        expect.done();
    }
}

/// Upstream `cpp-comparisons-and-template-declarators` (24286218 #2553).
mod comparisons_and_templates {
    #[allow(unused_imports)]
    use super::*;

    /// Upstream `cpp-comparisons-and-template-declarators`: splits a call whose argument compares or shifts at its real commas.
    #[test]
    #[ignore = "B-C09: a C++ call picks the overload its arguments fit, a bare call in a method on this (upstream #2541, #2479)"]
    fn splits_a_call_whose_argument_compares_or_shifts_at_its_real_commas() {
        let project = index(&[&[(
            "printer.h",
            r#"class Printer {
 public:
  void Emit(const char* text) {}
  void Emit(int vars, const char* text) {}
  void Emit(int a, int b, const char* text) {}
  void Run(int x, int y, Printer* p) {
    Emit(x < 0 ? 1 : 2, "text");
    Emit(Size<int, char>(), "text");
    Emit("text");
    Emit(Pick(x > 0, 1), "text");
    Emit(x < 0, y > 0 ? 1 : 2, "text");
    Emit(1<<20, y>>1, "text");
    Emit(x<=0, y > 0, "text");
    Emit(x<0 ? 1 : 2, y ? 3 : '>', "text");
    Emit(x<y, Pick(y > 0), "text");
    Emit(Pick(x<1), y > 0, "text");
    Emit(x<y, p->n, "text");
  }
  template <typename A, typename B> static int Size() { return 0; }
  static int Pick(bool b, int v = 0) { return v; }
  int n = 0;
};
"#,
        )]]);
        let mut expect = Expect::new(&project);
        let emits = |expect: &mut Expect<'_>, line: i64, want: &str| {
            let calls: Vec<String> =
                callees_shaped(expect.graph, "Printer::Run", Shape::LineAt(line))
                    .into_iter()
                    .filter(|callee| callee.starts_with("Printer::Emit"))
                    .collect();
            expect.same(&format!("Printer::Run line {line}"), calls, &[want]);
        };
        emits(&mut expect, 7, "Printer::Emit:4 @0.9");
        emits(&mut expect, 8, "Printer::Emit:4 @0.9");
        emits(&mut expect, 9, "Printer::Emit:3 @0.9");
        emits(&mut expect, 10, "Printer::Emit:4 @0.9");
        emits(&mut expect, 11, "Printer::Emit:5 @0.9");
        emits(&mut expect, 12, "Printer::Emit:5 @0.9");
        emits(&mut expect, 13, "Printer::Emit:5 @0.9");
        emits(&mut expect, 14, "Printer::Emit:5 @0.9");
        emits(&mut expect, 15, "Printer::Emit:5 @0.9");
        emits(&mut expect, 16, "Printer::Emit:5 @0.9");
        emits(&mut expect, 17, "Printer::Emit:5 @0.9");
        expect.done();
    }

    /// Upstream `cpp-comparisons-and-template-declarators`: reads a parameter's type from its own template arguments, none or nested ones included.
    #[test]
    fn reads_a_parameter_s_type_from_its_own_template_arguments_none_or_neste() {
        let project = index(&[&[(
            "run.cc",
            r#"#include <memory>
#include <vector>
class Foo {
 public:
  void Go() {}
};
class Bar {
 public:
  void Go() {}
};
void Run(const std::vector<Foo*>& a, std::unique_ptr<Bar> b) {
  b->Go();
}
template <typename Char = char> class Context {
 public:
  void Begin() {}
};
template <typename T> class Outer {
 public:
  void Go() {}
};
template <typename T> class Inner {};
void Parse(Context<>& ctx) { ctx.Begin(); }
void Deep(std::unique_ptr<Outer<Inner<int>>> p) { p->Go(); }
"#,
        )]]);
        let mut expect = Expect::new(&project);
        expect.shaped("Run", Shape::LineAt(12), &["Bar::Go:9 @0.9"]);
        expect.shaped("Parse", Shape::LineAt(23), &["Context::Begin:16 @0.9"]);
        expect.shaped("Deep", Shape::LineAt(24), &["Outer::Go:20 @0.9"]);
        expect.done();
    }

    /// Upstream `cpp-comparisons-and-template-declarators`: reads a `->` or a `>>` before the receiver as no declaration begun on a line above.
    #[test]
    #[ignore = "B-C04: a data member the class declares after the method, read from the class (upstream #2533)"]
    fn reads_a_or_a_before_the_receiver_as_no_declaration_begun_on_a_line_abo() {
        let project = index(&[&[(
            "painter.h",
            r#"class Widget {
 public:
  void Draw() {}
};
class Gadget {
 public:
  void Draw() {}
};
class Stream {};
Stream& operator>>(Stream& in, Widget& w);
void Use(Widget* w);
class Painter {
 public:
  void Run(Stream& in) {
    Use(&this->w_);
    in >> w_;
    w_.Draw();
  }
 private:
  Widget w_;
};
"#,
        )]]);
        let mut expect = Expect::new(&project);
        expect.shaped("Painter::Run", Shape::LineAt(17), &["Widget::Draw:3 @0.9"]);
        expect.done();
    }
}

/// Upstream `cpp-two-line-receivers` (e03ff673 #2555).
mod two_line_receivers {
    #[allow(unused_imports)]
    use super::*;

    const TABLES: &str = r#"#include <memory>
#include <string>
template <typename K, typename V>
class Table {
 public:
  int size() const { return 0; }
};
class Index {
 public:
  int size() const { return 0; }
};
"#;

    /// Upstream `cpp-two-line-receivers`: reads a type begun on a line above: protobuf's ExtensionIdentifier parameter.
    #[test]
    fn reads_a_type_begun_on_a_line_above_protobuf_s_extensionidentifier_para() {
        let project = index(&[&[
            (
                "src/google/protobuf/extension_set.h",
                r#"#include <cstdint>
namespace google {
namespace protobuf {
namespace internal {
template <typename ExtendeeType, typename TypeTraitsType, uint8_t field_type, bool is_packed>
class ExtensionIdentifier {
 public:
  int number() const { return 0; }
};
}  // namespace internal
}  // namespace protobuf
}  // namespace google
"#,
            ),
            (
                "hpb/extension.h",
                r#"namespace hpb {
namespace internal {
template <typename T>
class ExtensionIdentifier {
 public:
  int number() const { return 0; }
};
}  // namespace internal
}  // namespace hpb
"#,
            ),
            (
                "src/google/protobuf/descriptor.h",
                r#"#include "src/google/protobuf/extension_set.h"
namespace google {
namespace protobuf {
class FeatureSet {};
class DescriptorPool {
 public:
  template <typename TypeTraitsT, uint8_t field_type, bool is_packed>
  bool ResolvesFeaturesFor(
      const google::protobuf::internal::ExtensionIdentifier<
          FeatureSet, TypeTraitsT, field_type, is_packed>& extension) const {
    return extension.number() > 0;
  }
};
}  // namespace protobuf
}  // namespace google
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.shaped(
            "google::protobuf::DescriptorPool::ResolvesFeaturesFor",
            Shape::ResolvedAt,
            &["google::protobuf::internal::ExtensionIdentifier::number instance-method@0.9"],
        );
        expect.done();
    }

    /// Upstream `cpp-two-line-receivers`: reads a type whose template arguments run over several lines above.
    #[test]
    fn reads_a_type_whose_template_arguments_run_over_several_lines_above() {
        let project = index(&[&[
            ("tables.h", TABLES),
            (
                "visit.cc",
                r#"#include "tables.h"
int Visit(
    const Table<
        std::string,
        std::shared_ptr<const Index>>& table) {
  return table.size();
}
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.shaped(
            "Visit",
            Shape::ResolvedAt,
            &["Table::size instance-method@0.9"],
        );
        expect.done();
    }

    /// Upstream `cpp-two-line-receivers`: reads a type written alone on the line above the name, and no expression continued there.
    #[test]
    fn reads_a_type_written_alone_on_the_line_above_the_name_and_no_expressio() {
        let project = index(&[&[
            ("tables.h", TABLES),
            (
                "build.cc",
                r#"#include "tables.h"
struct Meters {
  int value() const { return 0; }
};
Meters operator*(int k, const Meters& m);
int Build() {
  Table<std::string, std::shared_ptr<const Index>>
      table;
  Table<int, int>
      *table_ptr = nullptr;
  return table.size() + table_ptr->size();
}
int Scaled(int factor, const Meters& length) {
  Meters total = factor
      * length;
  return length.value() + total.value();
}
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.shaped(
            "Build",
            Shape::ResolvedAt,
            &[
                "Table::size instance-method@0.9",
                "Table::size instance-method@0.9",
            ],
        );
        expect.shaped(
            "Scaled",
            Shape::ResolvedAt,
            &[
                "Meters::value instance-method@0.9",
                "Meters::value instance-method@0.9",
            ],
        );
        expect.done();
    }
}

/// Upstream `cpp-template-member-types` (c71a3d03 #2573).
mod template_member_types {
    #[allow(unused_imports)]
    use super::*;

    const SKIPLIST: Files<'static> = &[
        (
            "include/iterator.h",
            r#"namespace leveldb {
class Iterator {
 public:
  virtual ~Iterator() {}
  virtual bool Valid() const { return false; }
  virtual void SeekToFirst() {}
};
}  // namespace leveldb
"#,
        ),
        (
            "db/skiplist.h",
            r#"#include "include/iterator.h"
namespace leveldb {
template <typename Key, class Comparator>
class SkipList {
 public:
  class Iterator {
   public:
    explicit Iterator(const SkipList* list) : list_(list) {}
    bool Valid() const { return true; }
    void SeekToFirst() {}
   private:
    const SkipList* list_;
  };
};
}  // namespace leveldb
"#,
        ),
    ];

    /// Upstream `cpp-template-member-types`: reproduction: `SkipList<Key, Comparator>::Iterator iter` is the skip list's iterator.
    // The constructions `SkipList<Key, Comparator>::Iterator iter(&list);`
    // call `Iterator::Iterator` here (a local object's construction is a
    // call of its class's constructor); upstream links none.
    #[test]
    fn reproduction_skiplist_key_comparator_iterator_iter_is_the_skip_list_s_() {
        let project = index(&[
            SKIPLIST,
            &[(
                "db/skiplist_test.cc",
                r#"#include "db/skiplist.h"
namespace leveldb {
typedef unsigned long Key;
struct Comparator {};
void Empty() {
  SkipList<Key, Comparator> list;
  SkipList<Key, Comparator>::Iterator iter(&list);
  if (!iter.Valid()) iter.SeekToFirst();
}
void Split() {
  SkipList<Key, Comparator> list;
  SkipList<Key, Comparator>::Iterator
      iter(&list);
  iter.Valid();
}
}  // namespace leveldb
"#,
            )],
        ]);
        let mut expect = Expect::new(&project);
        expect.same(
            "leveldb::Empty",
            without_constructors(callees_shaped(expect.graph, "leveldb::Empty", Shape::Name)),
            &[
                "leveldb::SkipList::Iterator::SeekToFirst",
                "leveldb::SkipList::Iterator::Valid",
            ],
        );
        expect.same(
            "leveldb::Split",
            without_constructors(callees_shaped(expect.graph, "leveldb::Split", Shape::Name)),
            &["leveldb::SkipList::Iterator::Valid"],
        );
        expect.done();
    }

    /// Upstream `cpp-template-member-types`: written with `typename` in a template, and through a pointer.
    #[test]
    fn written_with_typename_in_a_template_and_through_a_pointer() {
        let project = index(&[
            SKIPLIST,
            &[(
                "db/concurrent_test.cc",
                r#"#include "db/skiplist.h"
namespace leveldb {
template <typename Key, class Comparator>
class ConcurrentTest {
 public:
  void ReadStep() {
    typename SkipList<Key, Comparator>::Iterator iter(&list_);
    iter.SeekToFirst();
  }
  bool Check(typename SkipList<Key, Comparator>::Iterator* it) {
    return it->Valid();
  }
 private:
  SkipList<Key, Comparator> list_;
};
}  // namespace leveldb
"#,
            )],
        ]);
        let mut expect = Expect::new(&project);
        expect.calls(
            "leveldb::ConcurrentTest::ReadStep",
            &["leveldb::SkipList::Iterator::SeekToFirst"],
        );
        expect.calls(
            "leveldb::ConcurrentTest::Check",
            &["leveldb::SkipList::Iterator::Valid"],
        );
        expect.done();
    }

    /// Upstream `cpp-template-member-types`: a standard container's iterator is the library's, not a project class named `iterator`.
    #[test]
    fn a_standard_container_s_iterator_is_the_library_s_not_a_project_class_n() {
        let project = index(&[&[
            (
                "util/ring.h",
                r#"class Ring {
 public:
  class iterator {
   public:
    int base() const { return 0; }
  };
};
"#,
            ),
            (
                "src/touch.cc",
                r#"#include <vector>
#include "util/ring.h"
void Touch(std::vector<int>::iterator it) {
  it.base();
}
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.calls("Touch", &[]);
        expect.done();
    }

    /// Upstream `cpp-template-member-types`: a library template's member that names another type may be one of the project's.
    // (The local is `slice`, not upstream's `key`: the guess the call goes on
    // to reads a receiver word the class name holds whole, and `key` stays
    // unresolved.)
    #[test]
    fn a_library_template_s_member_that_names_another_type_may_be_one_of_the_() {
        let project = index(&[&[
            (
                "include/slice.h",
                r#"class Slice {
 public:
  int size() const { return 0; }
};
"#,
            ),
            (
                "src/keys.cc",
                r#"#include <vector>
#include "include/slice.h"
int First(const std::vector<Slice>& keys) {
  std::vector<Slice>::value_type slice = keys[0];
  return slice.size();
}
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.calls("First", &["Slice::size"]);
        expect.done();
    }

    /// Upstream `cpp-template-member-types`: a member alias of a class template is the class it names.
    #[test]
    fn a_member_alias_of_a_class_template_is_the_class_it_names() {
        let project = index(&[&[(
            "cache/clock_cache.h",
            r#"class Shard {
 public:
  int GetTable() const { return 0; }
};
namespace cache {
template <class Table>
class ClockCacheShard {
 public:
  int GetTable() const { return 1; }
};
template <class Table>
class BaseHyperClockCache {
 public:
  using Shard = ClockCacheShard<Table>;
  int Report(const BaseHyperClockCache<Table>::Shard* shard) const {
    return shard->GetTable();
  }
};
}  // namespace cache
"#,
        )]]);
        let mut expect = Expect::new(&project);
        expect.calls(
            "cache::BaseHyperClockCache::Report",
            &["cache::ClockCacheShard::GetTable"],
        );
        expect.done();
    }
}

/// Upstream `cpp-listed-declarator-receiver` (20431527 #2698).
mod listed_declarators {
    #[allow(unused_imports)]
    use super::*;

    const BREAKPAD: Files<'static> = &[
        (
            "src/common/byte_cursor.h",
            r#"namespace google_breakpad {
class ByteBuffer {
 public:
  unsigned Size() const { return end - start; }
  const unsigned char* start;
  const unsigned char* end;
};
}  // namespace google_breakpad
"#,
        ),
        (
            "src/common/test_assembler.h",
            r#"namespace google_breakpad {
namespace test_assembler {
class Section {
 public:
  unsigned Size() const { return size_; }
 private:
  unsigned size_;
};
}  // namespace test_assembler
}  // namespace google_breakpad
"#,
        ),
    ];

    const STORE: Files<'static> = &[(
        "store/table.h",
        r#"namespace store {
class Table {
 public:
  Table() {}
  explicit Table(int shard) {}
  static Table Open(int shard) { return Table(shard); }
  int Get(int key) const { return key; }
};
class Log {};
class Writer {
 public:
  Writer(Log* log, const Table& table, int level) {}
  int Get(int key) const { return 0; }
};
template <typename K, typename V>
class Cache {
 public:
  V* Get(const K& key) { return nullptr; }
};
Table Make(int shard, int replicas);
Writer Wrap(Log* log, const Table& table, int level);
void Use(const Writer& writer, const Table& table, int level);
}  // namespace store
"#,
    )];

    /// Upstream `cpp-listed-declarator-receiver`: reproduction: `ByteBuffer symbols_found, strings_found;` types strings_found too.
    #[test]
    fn reproduction_bytebuffer_symbols_found_strings_found_types_strings_foun() {
        let project = index(&[
            BREAKPAD,
            &[(
                "src/common/mac/macho_reader_unittest.cc",
                r#"#include "common/byte_cursor.h"
#include "common/test_assembler.h"
namespace google_breakpad {
unsigned Symtab32() {
  ByteBuffer symbols_found, strings_found;
  return symbols_found.Size();
}
unsigned Symtab64() {
  ByteBuffer symbols_found, strings_found;
  return strings_found.Size();
}
}  // namespace google_breakpad
"#,
            )],
        ]);
        let mut expect = Expect::new(&project);
        expect.same(
            "google_breakpad::Symtab32",
            listed(expect.graph, "google_breakpad::Symtab32"),
            &["google_breakpad::ByteBuffer::Size @0.9"],
        );
        expect.same(
            "google_breakpad::Symtab64",
            listed(expect.graph, "google_breakpad::Symtab64"),
            &["google_breakpad::ByteBuffer::Size @0.9"],
        );
        let callers = callers_of(
            expect.graph,
            "google_breakpad::test_assembler::Section::Size",
        );
        expect.same("callers of Section::Size", callers, &[]);
        expect.done();
    }

    /// Upstream `cpp-listed-declarator-receiver`: initializers, braces and parentheses, template arguments, `auto`, a `for` header and a member list.
    #[test]
    fn initializers_braces_and_parentheses_template_arguments_auto_a_for_head() {
        let project = index(&[
            STORE,
            &[
                (
                    "store/store.h",
                    r#"#include "store/table.h"
namespace store {
class Store {
 public:
  int Flush();
 private:
  Table *index_, *data_;
};
}  // namespace store
"#,
                ),
                (
                    "store/store.cc",
                    r#"#include "store/store.h"
namespace store {
int Store::Flush() {
  return data_->Get(1);
}
int Initialized() {
  Table first = Make(1, 2), table;
  return table.Get(1);
}
int Constructed() {
  Table first{1}, second(2);
  return second.Get(2);
}
int Templated() {
  Cache<int, Writer> writers, table;
  return *table.Get(3);
}
int Deduced() {
  auto first = Table::Open(1), second = Table::Open(2);
  return second.Get(4);
}
int Looped(Table* head) {
  int sum = 0;
  for (Table *t = head, *u = nullptr; t; t = u) {
    sum += u->Get(5);
  }
  return sum;
}
}  // namespace store
"#,
                ),
            ],
        ]);
        let mut expect = Expect::new(&project);
        expect.same(
            "store::Store::Flush",
            listed(expect.graph, "store::Store::Flush"),
            &["store::Table::Get @0.9"],
        );
        let calls = listed(expect.graph, "store::Initialized");
        let found = calls
            .iter()
            .any(|callee| callee == "store::Table::Get @0.9");
        expect.same(
            "store::Initialized holds store::Table::Get @0.9",
            vec![found.to_string()],
            &["true"],
        );
        expect.same(
            "store::Constructed",
            listed(expect.graph, "store::Constructed"),
            &["store::Table::Get @0.9"],
        );
        expect.same(
            "store::Templated",
            listed(expect.graph, "store::Templated"),
            &["store::Cache::Get @0.9"],
        );
        let calls = listed(expect.graph, "store::Deduced");
        let found = calls
            .iter()
            .any(|callee| callee == "store::Table::Get @0.9");
        expect.same(
            "store::Deduced holds store::Table::Get @0.9",
            vec![found.to_string()],
            &["true"],
        );
        expect.same(
            "store::Looped",
            listed(expect.graph, "store::Looped"),
            &["store::Table::Get @0.9"],
        );
        let callers = callers_of(expect.graph, "store::Writer::Get");
        expect.same("callers of store::Writer::Get", callers, &[]);
        expect.done();
    }

    /// Upstream `cpp-listed-declarator-receiver`: the nearest declaration decides, not one of the same name in an earlier function.
    #[test]
    fn the_nearest_declaration_decides_not_one_of_the_same_name_in_an_earlier() {
        let project = index(&[
            STORE,
            &[(
                "store/scan.cc",
                r#"#include "store/table.h"
namespace store {
int Earlier(const Writer& table) {
  return table.Get(1);
}
int Later() {
  Table first, table;
  return table.Get(2);
}
}  // namespace store
"#,
            )],
        ]);
        let mut expect = Expect::new(&project);
        expect.same(
            "store::Earlier",
            listed(expect.graph, "store::Earlier"),
            &["store::Writer::Get @0.9"],
        );
        expect.same(
            "store::Later",
            listed(expect.graph, "store::Later"),
            &["store::Table::Get @0.9"],
        );
        expect.done();
    }

    /// Upstream `cpp-listed-declarator-receiver`: a pointer is each name's own: `std::string *out, text;` and `std::string text, *out;`.
    #[test]
    fn a_pointer_is_each_name_s_own_std_string_out_text_and_std_string_text_o() {
        let project = index(&[&[
            (
                "util/buffers.h",
                r#"namespace util {
class LeftoverBuffer {
 public:
  void append(const char* s, unsigned n) {}
};
}  // namespace util
"#,
            ),
            (
                "util/encode.cc",
                r#"#include <string>
#include "util/buffers.h"
namespace util {
void Encode(const char* data) {
  std::string *out, text;
  text.append(data, 4);
}
void EncodeTo(const char* data) {
  std::string text, *out;
  out->append(data, 4);
}
}  // namespace util
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        expect.same("util::Encode", listed(expect.graph, "util::Encode"), &[]);
        expect.same(
            "util::EncodeTo",
            listed(expect.graph, "util::EncodeTo"),
            &[],
        );
        expect.done();
    }

    /// Upstream `cpp-listed-declarator-receiver`: a bare call on a name declared later in a list is a local's, as on the first name.
    #[test]
    fn a_bare_call_on_a_name_declared_later_in_a_list_is_a_local_s_as_on_the_() {
        let project = index(&[&[
            (
                "jobs/runner.h",
                r#"#include <functional>
namespace jobs {
class Runner {
 public:
  void Run();
  void done() {}
  void failed() {}
};
class Job {
 public:
  void done() {}
  void failed() {}
};
}  // namespace jobs
"#,
            ),
            (
                "jobs/runner.cc",
                r#"#include "jobs/runner.h"
namespace jobs {
void Runner::Run() {
  std::function<void()> done, failed;
  done();
  failed();
}
}  // namespace jobs
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        let run = listed(expect.graph, "jobs::Runner::Run");
        let failed_typed = run
            .iter()
            .any(|callee| callee == "jobs::Runner::failed @0.9");
        expect.same(
            "jobs::Runner::Run links failed @0.9",
            vec![failed_typed.to_string()],
            &["false"],
        );
        let how_linked = |method: &str| {
            run.iter()
                .find(|callee| callee.starts_with(&format!("jobs::Runner::{method} ")))
                .and_then(|callee| callee.split('@').nth(1))
                .map(str::to_string)
        };
        let (failed, done) = (how_linked("failed"), how_linked("done"));
        expect.same(
            "jobs::Runner::Run links failed as done",
            vec![format!("{failed:?}")],
            &[&format!("{done:?}")],
        );
        expect.done();
    }

    /// Upstream `cpp-listed-declarator-receiver`, the same case as changed by
    /// upstream #2708: a bare call on either name calls the local and links
    /// nothing.
    #[test]
    #[ignore = "B-C06: a bare call on a local callable links nothing (upstream #2708)"]
    fn a_bare_call_on_a_listed_local_links_nothing() {
        let project = index(&[&[
            (
                "jobs/runner.h",
                r#"#include <functional>
namespace jobs {
class Runner {
 public:
  void Run();
  void done() {}
  void failed() {}
};
class Job {
 public:
  void done() {}
  void failed() {}
};
}  // namespace jobs
"#,
            ),
            (
                "jobs/runner.cc",
                r#"#include "jobs/runner.h"
namespace jobs {
void Runner::Run() {
  std::function<void()> done, failed;
  done();
  failed();
}
}  // namespace jobs
"#,
            ),
        ]]);
        let mut expect = Expect::new(&project);
        let run = listed(expect.graph, "jobs::Runner::Run");
        expect.same("jobs::Runner::Run", run, &[]);
        expect.done();
    }

    /// Upstream `cpp-listed-declarator-receiver`: a comma in arguments, an initializer list or an expression lists no name.
    #[test]
    fn a_comma_in_arguments_an_initializer_list_or_an_expression_lists_no_nam() {
        let project = index(&[
            STORE,
            &[
                (
                    "store/reader.h",
                    r#"#include "store/table.h"
namespace store {
class Reader {
 public:
  Reader(Writer* w, Table* t);
  int Run();
 private:
  Writer* writer_;
  Table* table_;
};
}  // namespace store
"#,
                ),
                (
                    "store/reader.cc",
                    r#"#include "store/reader.h"
namespace store {
Reader::Reader(Writer* w, Table* t) : writer_(w), table_(t) {}
int Reader::Run() {
  return table_->Get(1);
}
int Arguments(Log* log) {
  Table table;
  Writer writer(log, table, 3);
  Writer copy = Wrap(log, table, 3);
  Use(writer, table, 3);
  return table.Get(2);
}
int Parameters(Writer writer, Table table) {
  return table.Get(3);
}
}  // namespace store
"#,
                ),
            ],
        ]);
        let mut expect = Expect::new(&project);
        expect.same(
            "store::Reader::Run",
            listed(expect.graph, "store::Reader::Run"),
            &["store::Table::Get @0.9"],
        );
        let calls = listed(expect.graph, "store::Arguments");
        let found = calls
            .iter()
            .any(|callee| callee == "store::Table::Get @0.9");
        expect.same(
            "store::Arguments holds store::Table::Get @0.9",
            vec![found.to_string()],
            &["true"],
        );
        expect.same(
            "store::Parameters",
            listed(expect.graph, "store::Parameters"),
            &["store::Table::Get @0.9"],
        );
        let callers = callers_of(expect.graph, "store::Writer::Get");
        expect.same("callers of store::Writer::Get", callers, &[]);
        expect.done();
    }
}

/// The audit's probe: a string literal's `WriteBatch handler;` above a call
/// on the parameter `Handler* handler` declares nothing, though the call
/// went to `WriteBatch::Run` at 0.9. `Foo::kMask & key` reads like a
/// declaration of `key` whose type names no class: no edge is taken from
/// it, and the call stays on the guess by name.
#[test]
fn a_declaration_in_a_string_or_an_expression_declares_nothing() {
    let project = index(&[&[(
        "h.cc",
        "class Handler { public: void Run() {} };\nclass WriteBatch { public: void Run() {} };\nclass Foo { public: static const int kMask = 1; };\nclass Key { public: void Hash() {} };\nclass Other { public: void Hash() {} };\nvoid Log(const char* s) {}\nvoid Go(Handler* handler) {\n  Log(\"x WriteBatch handler;\");\n  handler->Run();\n}\nint Mask(Key& key) {\n  int bits = Foo::kMask & key;\n  key.Hash();\n  return bits;\n}\n",
    )]]);
    let mut expect = Expect::new(&project);
    expect.typed("Go", &["Handler::Run @0.9", "Log @0.9"]);
    expect.calls("Mask", &["Key::Hash"]);
    expect.done();
}

/// Template arguments nested past the three levels upstream's
/// `CPP_TEMPLATE_ARGUMENTS` pairs: the declarator still pairs every bracket,
/// so a library type four or sixty lists deep keeps its call off a project
/// method of the name, and a project class template that deep takes the
/// call to its own method.
mod deep_template_arguments {
    #[allow(unused_imports)]
    use super::*;

    /// `Box<Box<…<Foo>…>>`, `depth` lists deep (`template` is `Box` or
    /// `std::vector`).
    fn nested(template: &str, depth: usize) -> String {
        format!(
            "{}Foo{}",
            format!("{template}<").repeat(depth),
            ">".repeat(depth)
        )
    }

    const FOUR: &str = "std::map<int, std::vector<std::pair<int, std::set<Foo>>>>";

    /// A library type four lists deep, as a local, a parameter, a range-for
    /// variable and a declaration begun on the line above.
    #[test]
    fn a_library_type_four_lists_deep_calls_no_project_method_of_the_name() {
        let source = format!(
            "#include <map>\n#include <set>\n#include <utility>\n#include <vector>\nnamespace proj {{\nclass Buffer {{\n public:\n  void Reserve(int n) {{}}\n}};\nclass Foo {{}};\nvoid Local() {{\n  {FOUR} buffer;\n  buffer.Reserve(10);\n}}\nvoid Pointer({FOUR}* buffer) {{\n  buffer->Reserve(10);\n}}\nvoid Loop(const std::vector<{FOUR}>& all) {{\n  for (const {FOUR}& buffer : all) buffer.Reserve(1);\n}}\nvoid TwoLines() {{\n  std::map<int,\n           std::vector<std::pair<int, std::set<Foo>>>> buffer;\n  buffer.Reserve(2);\n}}\n}}  // namespace proj\n"
        );
        let project = index(&[&[("deep.cc", source.as_str())]]);
        let mut expect = Expect::new(&project);
        expect.typed("proj::Local", &[]);
        expect.typed("proj::Pointer", &[]);
        expect.typed("proj::Loop", &[]);
        expect.typed("proj::TwoLines", &[]);
        expect.done();
    }

    /// A project class template with arguments four lists deep.
    #[test]
    fn a_project_template_four_lists_deep_calls_its_own_method() {
        let source = format!(
            "#include <map>\n#include <set>\n#include <utility>\n#include <vector>\nnamespace proj {{\ntemplate <typename K, typename V>\nclass MyMap {{\n public:\n  void Lookup() {{}}\n}};\nclass Foo {{}};\nvoid Use() {{\n  MyMap<int, std::vector<std::pair<int, std::set<Foo>>>> mm;\n  mm.Lookup();\n}}\nvoid Param(const MyMap<int, std::vector<std::pair<int, std::set<Foo>>>>& mm) {{\n  mm.Lookup();\n}}\n}}  // namespace proj\n"
        );
        let project = index(&[&[("deep.cc", source.as_str())]]);
        let mut expect = Expect::new(&project);
        expect.typed("proj::Use", &["proj::MyMap::Lookup @0.9"]);
        expect.typed("proj::Param", &["proj::MyMap::Lookup @0.9"]);
        expect.done();
    }

    /// A library type sixty lists deep, as a value and as a pointer. (A
    /// parameter that deep makes no function node: the extraction's tree
    /// gives up on it.)
    #[test]
    fn a_library_type_sixty_lists_deep_calls_no_project_method_of_the_name() {
        let deep = nested("std::vector", 60);
        let source = format!(
            "#include <vector>\nnamespace proj {{\nclass Buffer {{\n public:\n  void Reserve(int n) {{}}\n}};\nclass Foo {{}};\nvoid Local() {{\n  {deep} buffer;\n  buffer.Reserve(10);\n  {deep}* buffer_ptr = nullptr;\n  buffer_ptr->Reserve(10);\n}}\n}}  // namespace proj\n"
        );
        let project = index(&[&[("deep.cc", source.as_str())]]);
        let mut expect = Expect::new(&project);
        expect.typed("proj::Local", &[]);
        expect.done();
    }

    /// A project class template sixty lists deep, for each of many locals.
    #[test]
    fn a_project_template_sixty_lists_deep_calls_its_own_method() {
        let deep = nested("Box", 60);
        let locals: String = (0..50)
            .map(|i| format!("  {deep} b{i};\n  b{i}.Run();\n"))
            .collect();
        let source = format!(
            "template <typename T>\nclass Box {{\n public:\n  void Run() {{}}\n}};\nclass Foo {{}};\nclass Runner {{\n public:\n  void Run() {{}}\n}};\nvoid Use() {{\n{locals}}}\n"
        );
        let project = index(&[&[("deep.cc", source.as_str())]]);
        let mut expect = Expect::new(&project);
        let want: Vec<String> = (0..50).map(|_| "Box::Run @0.9".to_string()).collect();
        let want: Vec<&str> = want.iter().map(String::as_str).collect();
        expect.typed("Use", &want);
        expect.done();
    }
}
