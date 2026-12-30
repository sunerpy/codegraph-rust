//! The C++ cases of the plan's PR-CPP2: what an `auto` local's initializer
//! and a chained call read of the return type another file's function
//! writes (upstream #2532, #2556), what it reads of a class it writes whose
//! namesake comes or goes nearer the caller, and what a call on a data member
//! reads of the class another file declares (#2533, #2626, #2627, #2628,
//! #2731). Each edit is made in one direction and the other, with names
//! outside ASCII, with an alias or an order alone changed, and past the
//! ceiling of the sync's retry by a name's tail. `cases.rs` re-exports them,
//! so `main.rs` registers them in its `matrix!` list like the rest.

use std::sync::LazyLock;

use codegraph_core::types::Language;

use crate::{Case, Change};

/// The two classes a receiver's type moves between, each with `Touch`.
const ITEMS_H: &str = "namespace rocksdb {\nclass ItemA {\n public:\n  void Touch() {}\n};\nclass ItemB {\n public:\n  void Touch() {}\n};\n}  // namespace rocksdb\n";

/// More unresolved calls of `method` than one tail retries in a sync, each
/// `n{index}.{method}()` through a Python receiver nothing types.
fn untyped_python_calls(method: &str) -> String {
    let mut text = String::from("def noise():\n");
    for index in 0..501 {
        text.push_str(&format!("    n{index}.{method}()\n"));
    }
    text
}

static UNTYPED_PYTHON_TOUCH_CALLS: LazyLock<String> =
    LazyLock::new(|| untyped_python_calls("Touch"));

// ----- an auto local's initializer reads a written return type (#2532) -----

const MAKE_A_H: &str = "#include \"db/items.h\"\nnamespace rocksdb {\nItemA* Make() { return nullptr; }\n}  // namespace rocksdb\n";
const MAKE_B_H: &str = "#include \"db/items.h\"\nnamespace rocksdb {\nItemB* Make() { return nullptr; }\n}  // namespace rocksdb\n";
const MAKE_USE_CC: &str = "#include \"db/make.h\"\nnamespace rocksdb {\nvoid Use() {\n  auto item = Make();\n  item->Touch();\n}\n}  // namespace rocksdb\n";

/// Upstream #2532: `auto item = Make();` has the type `Make` is declared to
/// return in another header; `Foo* Make()` becomes `Bar* Make()` there, and
/// the unchanged caller's `item->Touch()` reaches the new class, as on a
/// fresh index.
pub fn cpp_auto_local_return_type_moves_an_unchanged_receiver() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", ITEMS_H)
        .file("db/make.h", MAKE_A_H)
        .file("db/use.cc", MAKE_USE_CC)
        .write("db/make.h", MAKE_B_H)
        .edge_before(
            "function rocksdb::Use",
            "calls",
            "method rocksdb::ItemA::Touch",
        )
        .edge_after(
            "function rocksdb::Use",
            "calls",
            "method rocksdb::ItemB::Touch",
        )
        .no_edge_after(
            "function rocksdb::Use",
            "calls",
            "method rocksdb::ItemA::Touch",
        )
}

/// [`cpp_auto_local_return_type_moves_an_unchanged_receiver`] the other
/// way, and back.
pub fn cpp_auto_local_return_type_moves_back_an_unchanged_receiver() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", ITEMS_H)
        .file("db/make.h", MAKE_B_H)
        .file("db/use.cc", MAKE_USE_CC)
        .write("db/make.h", MAKE_A_H)
        .then()
        .write("db/make.h", MAKE_B_H)
        .then()
        .write("db/make.h", MAKE_A_H)
        .edge_before(
            "function rocksdb::Use",
            "calls",
            "method rocksdb::ItemB::Touch",
        )
        .edge_after(
            "function rocksdb::Use",
            "calls",
            "method rocksdb::ItemA::Touch",
        )
        .no_edge_after(
            "function rocksdb::Use",
            "calls",
            "method rocksdb::ItemB::Touch",
        )
}

const FACTORY_A_H: &str = "#include \"db/items.h\"\nnamespace rocksdb {\nclass Factory {\n public:\n  ItemA* item() { return nullptr; }\n};\n}  // namespace rocksdb\n";
const FACTORY_B_H: &str = "#include \"db/items.h\"\nnamespace rocksdb {\nclass Factory {\n public:\n  ItemB* item() { return nullptr; }\n};\n}  // namespace rocksdb\n";

/// Upstream #2532: a chained call `f->item()->Touch()` reaches the class the
/// inner call is declared to return; the method's return type changes in its
/// header, and the unchanged caller's chain follows it.
pub fn cpp_chained_call_return_type_moves_an_unchanged_call() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", ITEMS_H)
        .file("db/factory.h", FACTORY_A_H)
        .file(
            "db/use.cc",
            "#include \"db/factory.h\"\nnamespace rocksdb {\nvoid Use(Factory* f) {\n  f->item()->Touch();\n}\n}  // namespace rocksdb\n",
        )
        .write("db/factory.h", FACTORY_B_H)
        .edge_before("function rocksdb::Use", "calls", "method rocksdb::ItemA::Touch")
        .edge_after("function rocksdb::Use", "calls", "method rocksdb::ItemB::Touch")
        .no_edge_after("function rocksdb::Use", "calls", "method rocksdb::ItemA::Touch")
}

/// Upstream #2532: the middle of `auto x = src->factory()->item();` changes
/// what it returns in another header (`Factory*` to `Other*`, whose `item()`
/// returns the other class), and the unchanged caller's `x->Touch()` follows
/// it.
pub fn cpp_auto_local_chain_middle_return_type_moves_an_unchanged_receiver() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", ITEMS_H)
        .file(
            "db/factories.h",
            "#include \"db/items.h\"\nnamespace rocksdb {\nclass Factory {\n public:\n  ItemA* item() { return nullptr; }\n};\nclass Other {\n public:\n  ItemB* item() { return nullptr; }\n};\n}  // namespace rocksdb\n",
        )
        .file(
            "db/source.h",
            "#include \"db/factories.h\"\nnamespace rocksdb {\nclass Source {\n public:\n  Factory* factory() { return nullptr; }\n};\n}  // namespace rocksdb\n",
        )
        .file(
            "db/use.cc",
            "#include \"db/source.h\"\nnamespace rocksdb {\nvoid Use(Source* src) {\n  auto x = src->factory()->item();\n  x->Touch();\n}\n}  // namespace rocksdb\n",
        )
        .write(
            "db/source.h",
            "#include \"db/factories.h\"\nnamespace rocksdb {\nclass Source {\n public:\n  Other* factory() { return nullptr; }\n};\n}  // namespace rocksdb\n",
        )
        .edge_before("function rocksdb::Use", "calls", "method rocksdb::ItemA::Touch")
        .edge_after("function rocksdb::Use", "calls", "method rocksdb::ItemB::Touch")
        .no_edge_after("function rocksdb::Use", "calls", "method rocksdb::ItemA::Touch")
}

const NON_ASCII_ITEMS_H: &str = "namespace größe {\nclass GrößeA {\n public:\n  void Touch() {}\n};\nclass GrößeB {\n public:\n  void Touch() {}\n};\n}  // namespace größe\n";
const NON_ASCII_MAKE_A_H: &str = "#include \"db/items.h\"\nnamespace größe {\ngröße::GrößeA* Make() { return nullptr; }\n}  // namespace größe\n";
const NON_ASCII_MAKE_B_H: &str = "#include \"db/items.h\"\nnamespace größe {\ngröße::GrößeB* Make() { return nullptr; }\n}  // namespace größe\n";
const NON_ASCII_USE_CC: &str = "#include \"db/make.h\"\nnamespace größe {\nvoid Use() {\n  auto stück = Make();\n  stück->Touch();\n}\n}  // namespace größe\n";

/// [`cpp_auto_local_return_type_moves_an_unchanged_receiver`] with the
/// receiver, the classes, their namespace and a qualifier of the return type
/// named outside ASCII. (A callee named outside ASCII is read by none of the
/// initializer's readers, which read a callee's name by ASCII bytes as the
/// other C++ receiver readers do, so its call goes untyped on both indexes.)
pub fn cpp_auto_local_return_type_named_outside_ascii_moves_an_unchanged_receiver() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", NON_ASCII_ITEMS_H)
        .file("db/make.h", NON_ASCII_MAKE_A_H)
        .file("db/use.cc", NON_ASCII_USE_CC)
        .write("db/make.h", NON_ASCII_MAKE_B_H)
        .edge_before(
            "function größe::Use",
            "calls",
            "method größe::GrößeA::Touch",
        )
        .edge_after(
            "function größe::Use",
            "calls",
            "method größe::GrößeB::Touch",
        )
        .no_edge_after(
            "function größe::Use",
            "calls",
            "method größe::GrößeA::Touch",
        )
}

/// [`cpp_auto_local_return_type_named_outside_ascii_moves_an_unchanged_receiver`]
/// the other way.
pub fn cpp_auto_local_return_type_named_outside_ascii_moves_back_an_unchanged_receiver() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", NON_ASCII_ITEMS_H)
        .file("db/make.h", NON_ASCII_MAKE_B_H)
        .file("db/use.cc", NON_ASCII_USE_CC)
        .write("db/make.h", NON_ASCII_MAKE_A_H)
        .edge_before(
            "function größe::Use",
            "calls",
            "method größe::GrößeB::Touch",
        )
        .edge_after(
            "function größe::Use",
            "calls",
            "method größe::GrößeA::Touch",
        )
        .no_edge_after(
            "function größe::Use",
            "calls",
            "method größe::GrößeB::Touch",
        )
}

/// Upstream #2532 through an alias: `Make` is declared to return `Held`,
/// and only the alias changes (`using Held = ItemA*;` to `ItemB*`); the
/// unchanged caller, which writes neither, follows it.
pub fn cpp_auto_local_return_alias_retarget_moves_an_unchanged_receiver() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", ITEMS_H)
        .file(
            "db/held.h",
            "#include \"db/items.h\"\nnamespace rocksdb {\nusing Held = ItemA*;\n}  // namespace rocksdb\n",
        )
        .file(
            "db/make.h",
            "#include \"db/held.h\"\nnamespace rocksdb {\nHeld Make() { return nullptr; }\n}  // namespace rocksdb\n",
        )
        .file("db/use.cc", MAKE_USE_CC)
        .write(
            "db/held.h",
            "#include \"db/items.h\"\nnamespace rocksdb {\nusing Held = ItemB*;\n}  // namespace rocksdb\n",
        )
        .edge_before("function rocksdb::Use", "calls", "method rocksdb::ItemA::Touch")
        .edge_after("function rocksdb::Use", "calls", "method rocksdb::ItemB::Touch")
        .no_edge_after("function rocksdb::Use", "calls", "method rocksdb::ItemA::Touch")
}

/// Upstream #2556: only the order of a member template's overloads changes
/// (`const T* GetOptions() const` and `T* GetOptions()`); the call written
/// with explicit template arguments keeps the class it names.
pub fn cpp_member_template_overloads_reordered_keep_an_unchanged_receiver() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", ITEMS_H)
        .file(
            "db/configurable.h",
            "#include \"db/items.h\"\nnamespace rocksdb {\nclass Configurable {\n public:\n  template <typename T>\n  const T* GetOptions() const { return nullptr; }\n  template <typename T>\n  T* GetOptions() { return nullptr; }\n};\n}  // namespace rocksdb\n",
        )
        .file(
            "db/use.cc",
            "#include \"db/configurable.h\"\nnamespace rocksdb {\nvoid Use(Configurable* c) {\n  auto item = c->GetOptions<ItemA>();\n  item->Touch();\n}\n}  // namespace rocksdb\n",
        )
        .write(
            "db/configurable.h",
            "#include \"db/items.h\"\nnamespace rocksdb {\nclass Configurable {\n public:\n  template <typename T>\n  T* GetOptions() { return nullptr; }\n  template <typename T>\n  const T* GetOptions() const { return nullptr; }\n};\n}  // namespace rocksdb\n",
        )
        .edge_before("function rocksdb::Use", "calls", "method rocksdb::ItemA::Touch")
        .edge_after("function rocksdb::Use", "calls", "method rocksdb::ItemA::Touch")
        .no_edge_after("function rocksdb::Use", "calls", "method rocksdb::ItemB::Touch")
}

/// Upstream #2532 with namesakes: two namespaces each declare a `Make` and
/// a pair of item classes, and one edit swaps both functions' return types
/// at once; each unchanged caller follows its own namespace's.
pub fn cpp_auto_local_namesake_return_types_move_at_once() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", ITEMS_H)
        .file(
            "db/other_items.h",
            "namespace other {\nclass ItemA {\n public:\n  void Touch() {}\n};\nclass ItemB {\n public:\n  void Touch() {}\n};\n}  // namespace other\n",
        )
        .file(
            "db/makes.h",
            "#include \"db/items.h\"\n#include \"db/other_items.h\"\nnamespace rocksdb {\nItemA* Make() { return nullptr; }\n}  // namespace rocksdb\nnamespace other {\nItemB* Make() { return nullptr; }\n}  // namespace other\n",
        )
        .file(
            "db/use.cc",
            "#include \"db/makes.h\"\nnamespace rocksdb {\nvoid Use() {\n  auto item = Make();\n  item->Touch();\n}\n}  // namespace rocksdb\nnamespace other {\nvoid Use() {\n  auto item = Make();\n  item->Touch();\n}\n}  // namespace other\n",
        )
        .write(
            "db/makes.h",
            "#include \"db/items.h\"\n#include \"db/other_items.h\"\nnamespace rocksdb {\nItemB* Make() { return nullptr; }\n}  // namespace rocksdb\nnamespace other {\nItemA* Make() { return nullptr; }\n}  // namespace other\n",
        )
        .edge_before("function rocksdb::Use", "calls", "method rocksdb::ItemA::Touch")
        .edge_before("function other::Use", "calls", "method other::ItemB::Touch")
        .edge_after("function rocksdb::Use", "calls", "method rocksdb::ItemB::Touch")
        .edge_after("function other::Use", "calls", "method other::ItemA::Touch")
}

/// Upstream #2532 and #2530 past the retry ceiling: `Make` returns a class
/// that surely lacks `Touch`, so the call waits unresolved among more parked
/// `Touch` calls than one tail retries; the return type changes to a class
/// with the method, and the unchanged caller links as on a fresh index.
pub fn cpp_auto_local_return_type_wakes_a_parked_call_past_the_tail_ceiling() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp, Language::Python])
        .file(
            "db/items.h",
            "namespace rocksdb {\nclass Lacking {\n public:\n  void Other() {}\n};\nclass ItemA {\n public:\n  void Touch() {}\n};\n}  // namespace rocksdb\n",
        )
        .file(
            "db/make.h",
            "#include \"db/items.h\"\nnamespace rocksdb {\nLacking* Make() { return nullptr; }\n}  // namespace rocksdb\n",
        )
        .file("db/use.cc", MAKE_USE_CC)
        .file("noise.py", UNTYPED_PYTHON_TOUCH_CALLS.as_str())
        .write("db/make.h", MAKE_A_H)
        .no_edge_before("function rocksdb::Use", "calls", "method rocksdb::ItemA::Touch")
        .edge_after("function rocksdb::Use", "calls", "method rocksdb::ItemA::Touch")
}

const SPLIT_ITEMS_H: &str = "namespace a {\nclass Item {\n public:\n  void Touch() {}\n};\n}  // namespace a\nnamespace b {\nclass Item {\n public:\n  void Touch() {}\n};\n}  // namespace b\n";

/// Upstream #2532 through a using: `Make` is declared to return `Item*`, the
/// `Item` a using before it brings in; only the using changes (`using
/// a::Item;` to `using b::Item;`), and the unchanged caller follows it.
pub fn cpp_auto_local_return_type_using_retarget_moves_an_unchanged_receiver() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", SPLIT_ITEMS_H)
        .file(
            "db/make.h",
            "#include \"db/items.h\"\nusing a::Item;\nItem* Make() { return nullptr; }\n",
        )
        .file(
            "db/use.cc",
            "#include \"db/make.h\"\nvoid Use() {\n  auto item = Make();\n  item->Touch();\n}\n",
        )
        .write(
            "db/make.h",
            "#include \"db/items.h\"\nusing b::Item;\nItem* Make() { return nullptr; }\n",
        )
        .edge_before("function Use", "calls", "method a::Item::Touch")
        .edge_after("function Use", "calls", "method b::Item::Touch")
        .no_edge_after("function Use", "calls", "method a::Item::Touch")
}

/// Upstream #2532: the function an `auto` local's initializer calls goes
/// from another header, and the unchanged caller's `item->Touch()` loses the
/// class its return type named, as on a fresh index.
pub fn cpp_auto_local_return_type_goes_with_its_function() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", ITEMS_H)
        .file("db/make.h", MAKE_A_H)
        .file("db/use.cc", MAKE_USE_CC)
        .write(
            "db/make.h",
            "#include \"db/items.h\"\nnamespace rocksdb {\n}  // namespace rocksdb\n",
        )
        .edge_before(
            "function rocksdb::Use",
            "calls",
            "method rocksdb::ItemA::Touch",
        )
        .no_edge_after(
            "function rocksdb::Use",
            "calls",
            "method rocksdb::ItemB::Touch",
        )
}

// ----- a call on a data member reads the class another file declares -------

const HOLDER_RUN_CC: &str = "#include \"db/holder.h\"\nnamespace rocksdb {\nvoid Holder::Run() {\n  item_->Touch();\n}\n}  // namespace rocksdb\n";
const HOLDER_A_H: &str = "#include \"db/items.h\"\nnamespace rocksdb {\nclass Holder {\n public:\n  void Run();\n private:\n  ItemA* item_;\n};\n}  // namespace rocksdb\n";
const HOLDER_B_H: &str = "#include \"db/items.h\"\nnamespace rocksdb {\nclass Holder {\n public:\n  void Run();\n private:\n  ItemB* item_;\n};\n}  // namespace rocksdb\n";
const HOLDER_NONE_H: &str = "#include \"db/items.h\"\nnamespace rocksdb {\nclass Holder {\n public:\n  void Run();\n};\n}  // namespace rocksdb\n";

/// Upstream #2533: a method defined in a source of another stem calls
/// through a data member its class declares in its header; the member's
/// type changes there, and the unchanged method's `item_->Touch()` follows
/// it, as on a fresh index.
pub fn cpp_member_type_moves_an_unchanged_method_of_another_stem() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", ITEMS_H)
        .file("db/holder.h", HOLDER_A_H)
        .file("db/holder_run.cc", HOLDER_RUN_CC)
        .write("db/holder.h", HOLDER_B_H)
        .edge_before(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::ItemA::Touch",
        )
        .edge_after(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::ItemB::Touch",
        )
        .no_edge_after(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::ItemA::Touch",
        )
}

/// Upstream #2533: the member comes, and goes again.
pub fn cpp_member_comes_and_goes_under_an_unchanged_method() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", ITEMS_H)
        .file("db/holder.h", HOLDER_NONE_H)
        .file("db/holder_run.cc", HOLDER_RUN_CC)
        .write("db/holder.h", HOLDER_A_H)
        .then()
        .write("db/holder.h", HOLDER_NONE_H)
        .then()
        .write("db/holder.h", HOLDER_B_H)
        .no_edge_before(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::ItemB::Touch",
        )
        .edge_after(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::ItemB::Touch",
        )
}

/// [`cpp_member_comes_and_goes_under_an_unchanged_method`] the other way:
/// the member goes.
pub fn cpp_member_goes_from_under_an_unchanged_method() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", ITEMS_H)
        .file("db/holder.h", HOLDER_B_H)
        .file("db/holder_run.cc", HOLDER_RUN_CC)
        .write("db/holder.h", HOLDER_NONE_H)
        .edge_before(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::ItemB::Touch",
        )
        .no_edge_after(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::ItemB::Touch",
        )
}

/// Upstream #2533: the member is the base class's, declared in the base's
/// header, which changes its type; the derived class's unchanged method
/// follows it.
pub fn cpp_base_member_type_moves_an_unchanged_derived_method() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", ITEMS_H)
        .file(
            "db/base.h",
            "#include \"db/items.h\"\nnamespace rocksdb {\nclass Base {\n protected:\n  ItemA* item_;\n};\n}  // namespace rocksdb\n",
        )
        .file(
            "db/holder.h",
            "#include \"db/base.h\"\nnamespace rocksdb {\nclass Holder : public Base {\n public:\n  void Run();\n};\n}  // namespace rocksdb\n",
        )
        .file("db/holder_run.cc", HOLDER_RUN_CC)
        .write(
            "db/base.h",
            "#include \"db/items.h\"\nnamespace rocksdb {\nclass Base {\n protected:\n  ItemB* item_;\n};\n}  // namespace rocksdb\n",
        )
        .edge_before(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::ItemA::Touch",
        )
        .edge_after(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::ItemB::Touch",
        )
}

/// A member chain's member is declared two bases below the chain's object's
/// class, whose header moves it from one base to another, each deriving
/// from a root declaring the member with another type: the unchanged call,
/// in a class that derives from none of them and in a file that names none
/// of those classes, follows it, as the caller's member it is read through
/// is declared with the class whose bases changed.
pub fn cpp_rebased_class_moves_an_unchanged_member_chain_call() -> Case {
    const BASES_H: &str = "#include \"db/items.h\"\nnamespace rocksdb {\nclass RootA {\n public:\n  ItemA* part_;\n};\nclass RootB {\n public:\n  ItemB* part_;\n};\nclass BaseA : public RootA {};\nclass BaseB : public RootB {};\n}  // namespace rocksdb\n";
    const DRIVER_H: &str = "#include \"db/car.h\"\nnamespace rocksdb {\nclass Driver {\n public:\n  void Go();\n  Car car_;\n};\n}  // namespace rocksdb\n";
    const GO_CC: &str = "#include \"db/driver.h\"\nnamespace rocksdb {\nvoid Driver::Go() {\n  car_.part_->Touch();\n}\n}  // namespace rocksdb\n";
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", ITEMS_H)
        .file("db/bases.h", BASES_H)
        .file(
            "db/car.h",
            "#include \"db/bases.h\"\nnamespace rocksdb {\nclass Car : public BaseA {};\n}  // namespace rocksdb\n",
        )
        .file("db/driver.h", DRIVER_H)
        .file("db/go.cc", GO_CC)
        .write(
            "db/car.h",
            "#include \"db/bases.h\"\nnamespace rocksdb {\nclass Car : public BaseB {};\n}  // namespace rocksdb\n",
        )
        .edge_before(
            "method rocksdb::Driver::Go",
            "calls",
            "method rocksdb::ItemA::Touch",
        )
        .edge_after(
            "method rocksdb::Driver::Go",
            "calls",
            "method rocksdb::ItemB::Touch",
        )
}

/// A namesake of the caller's class comes in a header the caller's file
/// includes, declaring no member: the caller's lookup now reads that
/// declaration alone, and the unchanged call through the member the other
/// declaration holds loses its type.
pub fn cpp_included_namesake_class_without_the_member_moves_an_unchanged_method() -> Case {
    const FWD_BEFORE: &str = "namespace rocksdb {\nclass ItemA;\n}  // namespace rocksdb\n";
    const FWD_AFTER: &str = "namespace rocksdb {\nclass ItemA;\nclass Holder {\n public:\n  void Run();\n};\n}  // namespace rocksdb\n";
    const RUN_CC: &str = "#include \"db/fwd.h\"\nnamespace rocksdb {\nvoid Holder::Run() {\n  item_->Touch();\n}\n}  // namespace rocksdb\n";
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", ITEMS_H)
        .file("db/holder.h", HOLDER_A_H)
        .file("db/fwd.h", FWD_BEFORE)
        .file("db/holder_run.cc", RUN_CC)
        .write("db/fwd.h", FWD_AFTER)
        .edge_before(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::ItemA::Touch",
        )
}

const UNION_A_H: &str = "#include \"db/items.h\"\nnamespace rocksdb {\nclass Holder {\n public:\n  void Run();\n private:\n  union { ItemA* item_; };\n};\n}  // namespace rocksdb\n";
const UNION_B_H: &str = "#include \"db/items.h\"\nnamespace rocksdb {\nclass Holder {\n public:\n  void Run();\n private:\n  union { ItemB* item_; };\n};\n}  // namespace rocksdb\n";

/// Upstream #2731: the member is an anonymous union's, whose member's type
/// changes in the class's header.
pub fn cpp_anonymous_union_member_moves_an_unchanged_method() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", ITEMS_H)
        .file("db/holder.h", UNION_A_H)
        .file("db/holder_run.cc", HOLDER_RUN_CC)
        .write("db/holder.h", UNION_B_H)
        .edge_before(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::ItemA::Touch",
        )
        .edge_after(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::ItemB::Touch",
        )
        .no_edge_after(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::ItemA::Touch",
        )
}

/// Upstream #2731: the anonymous union gains a declarator, so its member is
/// no longer the class's, and the unchanged method's call loses its type.
pub fn cpp_anonymous_union_gains_a_declarator_under_an_unchanged_method() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", ITEMS_H)
        .file("db/holder.h", UNION_B_H)
        .file("db/holder_run.cc", HOLDER_RUN_CC)
        .write(
            "db/holder.h",
            "#include \"db/items.h\"\nnamespace rocksdb {\nclass Holder {\n public:\n  void Run();\n private:\n  union { ItemB* item_; } u_;\n};\n}  // namespace rocksdb\n",
        )
        .edge_before(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::ItemB::Touch",
        )
        .no_edge_after(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::ItemB::Touch",
        )
}

/// Upstream #2627: a member chain `h.item_->Touch()` in a function of another
/// file reads the member's type in its class, which changes.
pub fn cpp_member_chain_type_moves_an_unchanged_call() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", ITEMS_H)
        .file(
            "db/holder.h",
            "#include \"db/items.h\"\nnamespace rocksdb {\nstruct Holder {\n  ItemA* item_;\n};\n}  // namespace rocksdb\n",
        )
        .file(
            "db/use.cc",
            "#include \"db/holder.h\"\nnamespace rocksdb {\nvoid Use(Holder& h) {\n  h.item_->Touch();\n}\n}  // namespace rocksdb\n",
        )
        .write(
            "db/holder.h",
            "#include \"db/items.h\"\nnamespace rocksdb {\nstruct Holder {\n  ItemB* item_;\n};\n}  // namespace rocksdb\n",
        )
        .edge_before("function rocksdb::Use", "calls", "method rocksdb::ItemA::Touch")
        .edge_after("function rocksdb::Use", "calls", "method rocksdb::ItemB::Touch")
        .no_edge_after("function rocksdb::Use", "calls", "method rocksdb::ItemA::Touch")
}

/// Upstream #2533 failing closed: only the order of two declarations of
/// the member changes, each under its own preprocessor branch. A build reads
/// one branch, and which one is not told, so neither order types the call.
pub fn cpp_member_declarations_reordered_keep_no_edge_under_an_unchanged_method() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", ITEMS_H)
        .file(
            "db/holder.h",
            "#include \"db/items.h\"\nnamespace rocksdb {\nclass Holder {\n public:\n  void Run();\n private:\n#ifdef USE_A\n  ItemA* item_;\n#else\n  ItemB* item_;\n#endif\n};\n}  // namespace rocksdb\n",
        )
        .file("db/holder_run.cc", HOLDER_RUN_CC)
        .write(
            "db/holder.h",
            "#include \"db/items.h\"\nnamespace rocksdb {\nclass Holder {\n public:\n  void Run();\n private:\n#ifdef USE_B\n  ItemB* item_;\n#else\n  ItemA* item_;\n#endif\n};\n}  // namespace rocksdb\n",
        )
        .no_edge_before(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::ItemA::Touch",
        )
        .no_edge_before(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::ItemB::Touch",
        )
        .no_edge_after(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::ItemA::Touch",
        )
        .no_edge_after(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::ItemB::Touch",
        )
}

/// The two branches declare the member with one type, and one branch's
/// type changes: the call's edge goes, as on a fresh index.
pub fn cpp_member_declaration_branches_come_to_disagree_under_an_unchanged_method() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", ITEMS_H)
        .file(
            "db/holder.h",
            "#include \"db/items.h\"\nnamespace rocksdb {\nclass Holder {\n public:\n  void Run();\n private:\n#ifdef USE_A\n  ItemA* item_;\n#else\n  ItemA* item_;\n#endif\n};\n}  // namespace rocksdb\n",
        )
        .file("db/holder_run.cc", HOLDER_RUN_CC)
        .write(
            "db/holder.h",
            "#include \"db/items.h\"\nnamespace rocksdb {\nclass Holder {\n public:\n  void Run();\n private:\n#ifdef USE_A\n  ItemA* item_;\n#else\n  ItemB* item_;\n#endif\n};\n}  // namespace rocksdb\n",
        )
        .edge_before(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::ItemA::Touch",
        )
        .no_edge_after(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::ItemA::Touch",
        )
        .no_edge_after(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::ItemB::Touch",
        )
}

const NON_ASCII_HOLDER_A_H: &str = "#include \"db/items.h\"\nnamespace größe {\nclass Hälter {\n public:\n  void Run();\n private:\n  größe::GrößeA* stück_;\n};\n}  // namespace größe\n";
const NON_ASCII_HOLDER_B_H: &str = "#include \"db/items.h\"\nnamespace größe {\nclass Hälter {\n public:\n  void Run();\n private:\n  größe::GrößeB* stück_;\n};\n}  // namespace größe\n";
const NON_ASCII_HOLDER_RUN_CC: &str = "#include \"db/holder.h\"\nnamespace größe {\nvoid Hälter::Run() {\n  stück_->Touch();\n}\n}  // namespace größe\n";

/// [`cpp_member_type_moves_an_unchanged_method_of_another_stem`] with the
/// member, its class, the classes, their namespace and a qualifier of the
/// member's type named outside ASCII.
pub fn cpp_member_named_outside_ascii_moves_an_unchanged_method() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", NON_ASCII_ITEMS_H)
        .file("db/holder.h", NON_ASCII_HOLDER_A_H)
        .file("db/holder_run.cc", NON_ASCII_HOLDER_RUN_CC)
        .write("db/holder.h", NON_ASCII_HOLDER_B_H)
        .edge_before(
            "method größe::Hälter::Run @db/holder_run.cc",
            "calls",
            "method größe::GrößeA::Touch",
        )
        .edge_after(
            "method größe::Hälter::Run @db/holder_run.cc",
            "calls",
            "method größe::GrößeB::Touch",
        )
}

/// [`cpp_member_named_outside_ascii_moves_an_unchanged_method`] the other
/// way.
pub fn cpp_member_named_outside_ascii_moves_back_an_unchanged_method() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", NON_ASCII_ITEMS_H)
        .file("db/holder.h", NON_ASCII_HOLDER_B_H)
        .file("db/holder_run.cc", NON_ASCII_HOLDER_RUN_CC)
        .write("db/holder.h", NON_ASCII_HOLDER_A_H)
        .edge_before(
            "method größe::Hälter::Run @db/holder_run.cc",
            "calls",
            "method größe::GrößeB::Touch",
        )
        .edge_after(
            "method größe::Hälter::Run @db/holder_run.cc",
            "calls",
            "method größe::GrößeA::Touch",
        )
}

/// Upstream #2533 with namesakes: two namespaces each declare a `Holder`
/// with an `item_`, and one edit changes both members' types at once.
pub fn cpp_namesake_member_types_move_at_once() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", ITEMS_H)
        .file(
            "db/other_items.h",
            "namespace other {\nclass ItemA {\n public:\n  void Touch() {}\n};\nclass ItemB {\n public:\n  void Touch() {}\n};\n}  // namespace other\n",
        )
        .file(
            "db/holders.h",
            "#include \"db/items.h\"\n#include \"db/other_items.h\"\nnamespace rocksdb {\nclass Holder {\n public:\n  void Run();\n private:\n  ItemA* item_;\n};\n}  // namespace rocksdb\nnamespace other {\nclass Holder {\n public:\n  void Run();\n private:\n  ItemB* item_;\n};\n}  // namespace other\n",
        )
        .file(
            "db/run.cc",
            "#include \"db/holders.h\"\nnamespace rocksdb {\nvoid Holder::Run() {\n  item_->Touch();\n}\n}  // namespace rocksdb\nnamespace other {\nvoid Holder::Run() {\n  item_->Touch();\n}\n}  // namespace other\n",
        )
        .write(
            "db/holders.h",
            "#include \"db/items.h\"\n#include \"db/other_items.h\"\nnamespace rocksdb {\nclass Holder {\n public:\n  void Run();\n private:\n  ItemB* item_;\n};\n}  // namespace rocksdb\nnamespace other {\nclass Holder {\n public:\n  void Run();\n private:\n  ItemA* item_;\n};\n}  // namespace other\n",
        )
        .edge_before("method rocksdb::Holder::Run", "calls", "method rocksdb::ItemA::Touch")
        .edge_before("method other::Holder::Run", "calls", "method other::ItemB::Touch")
        .edge_after("method rocksdb::Holder::Run", "calls", "method rocksdb::ItemB::Touch")
        .edge_after("method other::Holder::Run", "calls", "method other::ItemA::Touch")
}

/// Upstream #2533 and #2493: the member's type is `Item`, which C++ lookup
/// finds through the header's using; a nearer `Item` comes in another
/// header, which the holder's header includes, and the unchanged method
/// follows the class the lookup now finds.
pub fn cpp_member_type_gains_a_nearer_class_in_another_header() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", SPLIT_ITEMS_H)
        .file("db/near.h", "// nothing yet\n")
        .file(
            "db/holder.h",
            "#include \"db/items.h\"\n#include \"db/near.h\"\nusing a::Item;\nnamespace rocksdb {\nclass Holder {\n public:\n  void Run();\n private:\n  Item* item_;\n};\n}  // namespace rocksdb\n",
        )
        .file("db/holder_run.cc", HOLDER_RUN_CC)
        .write(
            "db/near.h",
            "namespace rocksdb {\nclass Item {\n public:\n  void Touch() {}\n};\n}  // namespace rocksdb\n",
        )
        .edge_before(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method a::Item::Touch",
        )
        .edge_after(
            "method rocksdb::Holder::Run @db/holder_run.cc",
            "calls",
            "method rocksdb::Item::Touch",
        )
}

const VEC_H: &str = "#include <vector>\nnamespace rocksdb {\nclass Vec {\n public:\n  void emplace_back(int v) {}\n};\n}  // namespace rocksdb\n";

/// Upstream #2626 past the retry ceiling: `options.paths.emplace_back(…)` on
/// a `std::vector` member calls none of the project's methods, so it waits
/// unresolved among more parked `emplace_back` calls than one tail retries;
/// the member becomes the project's `Vec`, and the unchanged call links, as
/// on a fresh index.
pub fn cpp_member_chain_type_wakes_a_parked_call_past_the_tail_ceiling() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp, Language::Python])
        .file("db/vec.h", VEC_H)
        .file(
            "db/options.h",
            "#include \"db/vec.h\"\nnamespace rocksdb {\nstruct Options {\n  std::vector<int> paths;\n};\n}  // namespace rocksdb\n",
        )
        .file(
            "db/use.cc",
            "#include \"db/options.h\"\nnamespace rocksdb {\nvoid Use(Options& options) {\n  options.paths.emplace_back(1);\n}\n}  // namespace rocksdb\n",
        )
        .file("noise.py", UNTYPED_PYTHON_EMPLACE_CALLS.as_str())
        .write(
            "db/options.h",
            "#include \"db/vec.h\"\nnamespace rocksdb {\nstruct Options {\n  Vec paths;\n};\n}  // namespace rocksdb\n",
        )
        .no_edge_before(
            "function rocksdb::Use",
            "calls",
            "method rocksdb::Vec::emplace_back",
        )
        .edge_after(
            "function rocksdb::Use",
            "calls",
            "method rocksdb::Vec::emplace_back",
        )
}

static UNTYPED_PYTHON_EMPLACE_CALLS: LazyLock<String> =
    LazyLock::new(|| untyped_python_calls("emplace_back"));

// ----- an auto local's initializer writes a class whose namesake comes or goes (#2532) -----

/// The outer class an `auto` local's initializer writes, with `Next`, and a
/// registry whose member template returns what its argument names.
const AUTO_OUTER_H: &str = "namespace ns {\nclass Iterator {\n public:\n  void Next() {}\n};\nclass Registry {\n public:\n  template <typename T>\n  T* Get() { return nullptr; }\n};\n}  // namespace ns\n";
/// A class of the same name nearer the walker, without `Next`, which no
/// file includes.
const AUTO_INNER_H: &str = "namespace ns {\nnamespace inner {\nclass Iterator {\n public:\n  void Prev() {}\n};\n}  // namespace inner\n}  // namespace ns\n";
/// [`AUTO_INNER_H`] with `Next`.
const AUTO_INNER_WITH_NEXT_H: &str = "namespace ns {\nnamespace inner {\nclass Iterator {\n public:\n  void Next() {}\n};\n}  // namespace inner\n}  // namespace ns\n";
/// [`AUTO_INNER_H`] with its class under another name.
const AUTO_INNER_RENAMED_H: &str = "namespace ns {\nnamespace inner {\nclass Cursor {\n public:\n  void Prev() {}\n};\n}  // namespace inner\n}  // namespace ns\n";

/// A walker in `ns::inner` whose body is `body`, including the header of
/// the outer `ns::Iterator`.
macro_rules! auto_walk {
    ($body:expr) => {
        concat!(
            "#include \"ns/iter.h\"\nnamespace ns {\nnamespace inner {\nvoid Walk(void* base, Registry* reg) {\n",
            $body,
            "}\n}  // namespace inner\n}  // namespace ns\n"
        )
    };
}

const AUTO_WALK_CONSTRUCTION: &str = auto_walk!("  auto it = Iterator();\n  it.Next();\n");
const AUTO_WALK_NEW: &str = auto_walk!("  auto* it = new Iterator();\n  it->Next();\n");
const AUTO_WALK_MAKE_UNIQUE: &str =
    auto_walk!("  auto it = std::make_unique<Iterator>();\n  it->Next();\n");
const AUTO_WALK_MAKE_SHARED: &str =
    auto_walk!("  auto it = std::make_shared<Iterator>();\n  it->Next();\n");
const AUTO_WALK_HOLDER: &str =
    auto_walk!("  auto it = std::unique_ptr<Iterator>(nullptr);\n  it->Next();\n");
const AUTO_WALK_STATIC_CAST: &str =
    auto_walk!("  auto* it = static_cast<Iterator*>(base);\n  it->Next();\n");
const AUTO_WALK_DYNAMIC_CAST: &str =
    auto_walk!("  auto* it = dynamic_cast<Iterator*>(base);\n  it->Next();\n");
const AUTO_WALK_CONST_CAST: &str =
    auto_walk!("  auto* it = const_cast<Iterator*>(base);\n  it->Next();\n");
const AUTO_WALK_REINTERPRET_CAST: &str =
    auto_walk!("  auto* it = reinterpret_cast<Iterator*>(base);\n  it->Next();\n");
const AUTO_WALK_MEMBER_TEMPLATE: &str =
    auto_walk!("  auto* it = reg->Get<Iterator>();\n  it->Next();\n");
const AUTO_WALK_TWO_LINES: &str = auto_walk!("  auto it =\n      Iterator();\n  it.Next();\n");
const AUTO_WALK_AUTO_OF_AUTO: &str =
    auto_walk!("  auto it = Iterator();\n  auto jt = it;\n  jt.Next();\n");
const AUTO_WALK_AUTO_OF_DECLARED: &str =
    auto_walk!("  Iterator* p = nullptr;\n  auto q = p;\n  q->Next();\n");
const AUTO_WALK_USING_AFTER: &str =
    auto_walk!("  auto it = Iterator();\n  using ns::Iterator;\n  it.Next();\n");
const AUTO_WALK_BRACES: &str = auto_walk!("  auto it = Iterator{};\n  it.Next();\n");
const AUTO_WALK_FOR_INIT: &str =
    auto_walk!("  for (auto it = Iterator(); base; base = nullptr) {\n    it.Next();\n  }\n");
const AUTO_WALK_IF_INIT: &str =
    auto_walk!("  if (auto* it = new Iterator(); it) {\n    it->Next();\n  }\n");

/// Upstream #2532: `walk`'s `auto` local has the type its initializer
/// writes, looked up from the walker; a header no file includes gains a
/// class of that name nearer the walker, which lacks `Next`, so the
/// unchanged walker's call has no edge, as on a fresh index.
fn cpp_auto_initializer_gains_a_nearer_class(walk: &'static str) -> Case {
    Case::new(Change::AddCompetitor, &[Language::Cpp])
        .file("ns/iter.h", AUTO_OUTER_H)
        .file("ns/inner/walk.cc", walk)
        .write("ns/inner/iter2.h", AUTO_INNER_H)
        .edge_before(
            "function ns::inner::Walk",
            "calls",
            "method ns::Iterator::Next",
        )
        .no_edge_after(
            "function ns::inner::Walk",
            "calls",
            "method ns::Iterator::Next",
        )
}

/// [`cpp_auto_initializer_gains_a_nearer_class`] the other way: the nearer
/// class goes, and the call reaches the outer class's method.
fn cpp_auto_initializer_loses_a_nearer_class(walk: &'static str) -> Case {
    Case::new(Change::AddCompetitor, &[Language::Cpp])
        .file("ns/iter.h", AUTO_OUTER_H)
        .file("ns/inner/walk.cc", walk)
        .file("ns/inner/iter2.h", AUTO_INNER_H)
        .remove("ns/inner/iter2.h")
        .no_edge_before(
            "function ns::inner::Walk",
            "calls",
            "method ns::Iterator::Next",
        )
        .edge_after(
            "function ns::inner::Walk",
            "calls",
            "method ns::Iterator::Next",
        )
}

/// A construction, `auto it = Iterator();`.
pub fn cpp_auto_construction_gains_a_nearer_class() -> Case {
    cpp_auto_initializer_gains_a_nearer_class(AUTO_WALK_CONSTRUCTION)
}

pub fn cpp_auto_construction_loses_a_nearer_class() -> Case {
    cpp_auto_initializer_loses_a_nearer_class(AUTO_WALK_CONSTRUCTION)
}

/// `auto* it = new Iterator();`.
pub fn cpp_auto_new_gains_a_nearer_class() -> Case {
    cpp_auto_initializer_gains_a_nearer_class(AUTO_WALK_NEW)
}

pub fn cpp_auto_new_loses_a_nearer_class() -> Case {
    cpp_auto_initializer_loses_a_nearer_class(AUTO_WALK_NEW)
}

/// `auto it = std::make_unique<Iterator>();`.
pub fn cpp_auto_make_unique_gains_a_nearer_class() -> Case {
    cpp_auto_initializer_gains_a_nearer_class(AUTO_WALK_MAKE_UNIQUE)
}

pub fn cpp_auto_make_unique_loses_a_nearer_class() -> Case {
    cpp_auto_initializer_loses_a_nearer_class(AUTO_WALK_MAKE_UNIQUE)
}

/// `auto it = std::make_shared<Iterator>();`.
pub fn cpp_auto_make_shared_gains_a_nearer_class() -> Case {
    cpp_auto_initializer_gains_a_nearer_class(AUTO_WALK_MAKE_SHARED)
}

pub fn cpp_auto_make_shared_loses_a_nearer_class() -> Case {
    cpp_auto_initializer_loses_a_nearer_class(AUTO_WALK_MAKE_SHARED)
}

/// A smart pointer written out, `auto it = std::unique_ptr<Iterator>(…);`.
pub fn cpp_auto_held_pointer_gains_a_nearer_class() -> Case {
    cpp_auto_initializer_gains_a_nearer_class(AUTO_WALK_HOLDER)
}

pub fn cpp_auto_held_pointer_loses_a_nearer_class() -> Case {
    cpp_auto_initializer_loses_a_nearer_class(AUTO_WALK_HOLDER)
}

/// `auto* it = static_cast<Iterator*>(base);`.
pub fn cpp_auto_static_cast_gains_a_nearer_class() -> Case {
    cpp_auto_initializer_gains_a_nearer_class(AUTO_WALK_STATIC_CAST)
}

pub fn cpp_auto_static_cast_loses_a_nearer_class() -> Case {
    cpp_auto_initializer_loses_a_nearer_class(AUTO_WALK_STATIC_CAST)
}

/// `auto* it = dynamic_cast<Iterator*>(base);`.
pub fn cpp_auto_dynamic_cast_gains_a_nearer_class() -> Case {
    cpp_auto_initializer_gains_a_nearer_class(AUTO_WALK_DYNAMIC_CAST)
}

pub fn cpp_auto_dynamic_cast_loses_a_nearer_class() -> Case {
    cpp_auto_initializer_loses_a_nearer_class(AUTO_WALK_DYNAMIC_CAST)
}

/// `auto* it = const_cast<Iterator*>(base);`.
pub fn cpp_auto_const_cast_gains_a_nearer_class() -> Case {
    cpp_auto_initializer_gains_a_nearer_class(AUTO_WALK_CONST_CAST)
}

pub fn cpp_auto_const_cast_loses_a_nearer_class() -> Case {
    cpp_auto_initializer_loses_a_nearer_class(AUTO_WALK_CONST_CAST)
}

/// `auto* it = reinterpret_cast<Iterator*>(base);`.
pub fn cpp_auto_reinterpret_cast_gains_a_nearer_class() -> Case {
    cpp_auto_initializer_gains_a_nearer_class(AUTO_WALK_REINTERPRET_CAST)
}

pub fn cpp_auto_reinterpret_cast_loses_a_nearer_class() -> Case {
    cpp_auto_initializer_loses_a_nearer_class(AUTO_WALK_REINTERPRET_CAST)
}

/// Upstream #2556: a member template called with an explicit argument,
/// `auto* it = reg->Get<Iterator>();`, returns what the argument names.
pub fn cpp_auto_member_template_argument_gains_a_nearer_class() -> Case {
    cpp_auto_initializer_gains_a_nearer_class(AUTO_WALK_MEMBER_TEMPLATE)
}

pub fn cpp_auto_member_template_argument_loses_a_nearer_class() -> Case {
    cpp_auto_initializer_loses_a_nearer_class(AUTO_WALK_MEMBER_TEMPLATE)
}

/// An initializer that goes on past the `auto`'s line.
pub fn cpp_auto_initializer_on_the_next_line_gains_a_nearer_class() -> Case {
    cpp_auto_initializer_gains_a_nearer_class(AUTO_WALK_TWO_LINES)
}

pub fn cpp_auto_initializer_on_the_next_line_loses_a_nearer_class() -> Case {
    cpp_auto_initializer_loses_a_nearer_class(AUTO_WALK_TWO_LINES)
}

/// An `auto` local initialized from another, `auto jt = it;`, has its type.
pub fn cpp_auto_local_of_an_auto_local_gains_a_nearer_class() -> Case {
    cpp_auto_initializer_gains_a_nearer_class(AUTO_WALK_AUTO_OF_AUTO)
}

pub fn cpp_auto_local_of_an_auto_local_loses_a_nearer_class() -> Case {
    cpp_auto_initializer_loses_a_nearer_class(AUTO_WALK_AUTO_OF_AUTO)
}

/// An `auto` local initialized from a local whose type is written,
/// `auto q = p;`, has its type.
pub fn cpp_auto_local_of_a_declared_local_gains_a_nearer_class() -> Case {
    cpp_auto_initializer_gains_a_nearer_class(AUTO_WALK_AUTO_OF_DECLARED)
}

pub fn cpp_auto_local_of_a_declared_local_loses_a_nearer_class() -> Case {
    cpp_auto_initializer_loses_a_nearer_class(AUTO_WALK_AUTO_OF_DECLARED)
}

/// The initializer's type is looked up from the `auto`'s line, above a
/// using-declaration of the outer class that the call comes after.
pub fn cpp_auto_initializer_above_a_using_gains_a_nearer_class() -> Case {
    cpp_auto_initializer_gains_a_nearer_class(AUTO_WALK_USING_AFTER)
}

pub fn cpp_auto_initializer_above_a_using_loses_a_nearer_class() -> Case {
    cpp_auto_initializer_loses_a_nearer_class(AUTO_WALK_USING_AFTER)
}

/// A `for` statement's own `auto` local, `for (auto it = Iterator(); …)`.
pub fn cpp_auto_for_statement_local_gains_a_nearer_class() -> Case {
    cpp_auto_initializer_gains_a_nearer_class(AUTO_WALK_FOR_INIT)
}

pub fn cpp_auto_for_statement_local_loses_a_nearer_class() -> Case {
    cpp_auto_initializer_loses_a_nearer_class(AUTO_WALK_FOR_INIT)
}

/// An `if` statement's own `auto` local, `if (auto* it = new Iterator(); it)`.
pub fn cpp_auto_if_statement_local_gains_a_nearer_class() -> Case {
    cpp_auto_initializer_gains_a_nearer_class(AUTO_WALK_IF_INIT)
}

pub fn cpp_auto_if_statement_local_loses_a_nearer_class() -> Case {
    cpp_auto_initializer_loses_a_nearer_class(AUTO_WALK_IF_INIT)
}

const AUTO_GLOBAL_ITERATOR_H: &str = "class Iterator {\n public:\n  void Prev() {}\n};\n";
const AUTO_APP_WALK_ABOVE_A_BLOCK_USING: &str = "#include \"ns/iter.h\"\nnamespace app {\nvoid Walk() {\n  auto it = Iterator();\n  using ns::Iterator;\n  it.Next();\n}\n}  // namespace app\n";
const AUTO_APP_CAST_ABOVE_A_BLOCK_USING: &str = "#include \"ns/iter.h\"\nnamespace app {\nvoid Walk(void* base) {\n  auto* it = static_cast<Iterator*>(base);\n  using ns::Iterator;\n  it->Next();\n}\n}  // namespace app\n";

/// The initializer's type is looked up from the `auto`'s line, where only
/// one class of its name is seen; a header no file includes gains a global
/// one, which lacks `Next`, so the local has it, though the call comes
/// after a block-scope using-declaration of the outer class, as on a fresh
/// index.
fn cpp_auto_initializer_above_a_block_using_gains_a_global_namesake(walk: &'static str) -> Case {
    Case::new(Change::AddCompetitor, &[Language::Cpp])
        .file("ns/iter.h", AUTO_OUTER_H)
        .file("app/walk.cc", walk)
        .write("iter2.h", AUTO_GLOBAL_ITERATOR_H)
        .edge_before("function app::Walk", "calls", "method ns::Iterator::Next")
        .no_edge_after("function app::Walk", "calls", "method ns::Iterator::Next")
}

/// [`cpp_auto_initializer_above_a_block_using_gains_a_global_namesake`]
/// the other way: the global class goes.
fn cpp_auto_initializer_above_a_block_using_loses_a_global_namesake(walk: &'static str) -> Case {
    Case::new(Change::AddCompetitor, &[Language::Cpp])
        .file("ns/iter.h", AUTO_OUTER_H)
        .file("app/walk.cc", walk)
        .file("iter2.h", AUTO_GLOBAL_ITERATOR_H)
        .remove("iter2.h")
        .no_edge_before("function app::Walk", "calls", "method ns::Iterator::Next")
        .edge_after("function app::Walk", "calls", "method ns::Iterator::Next")
}

pub fn cpp_auto_construction_above_a_block_using_gains_a_global_namesake() -> Case {
    cpp_auto_initializer_above_a_block_using_gains_a_global_namesake(
        AUTO_APP_WALK_ABOVE_A_BLOCK_USING,
    )
}

pub fn cpp_auto_construction_above_a_block_using_loses_a_global_namesake() -> Case {
    cpp_auto_initializer_above_a_block_using_loses_a_global_namesake(
        AUTO_APP_WALK_ABOVE_A_BLOCK_USING,
    )
}

pub fn cpp_auto_cast_above_a_block_using_gains_a_global_namesake() -> Case {
    cpp_auto_initializer_above_a_block_using_gains_a_global_namesake(
        AUTO_APP_CAST_ABOVE_A_BLOCK_USING,
    )
}

pub fn cpp_auto_cast_above_a_block_using_loses_a_global_namesake() -> Case {
    cpp_auto_initializer_above_a_block_using_loses_a_global_namesake(
        AUTO_APP_CAST_ABOVE_A_BLOCK_USING,
    )
}

/// A braced construction, `auto it = Iterator{};`, gives the local no
/// type either way: the nearer class coming moves nothing.
pub fn cpp_auto_braced_construction_keeps_no_edge_as_a_nearer_class_comes() -> Case {
    Case::new(Change::AddCompetitor, &[Language::Cpp])
        .file("ns/iter.h", AUTO_OUTER_H)
        .file("ns/inner/walk.cc", AUTO_WALK_BRACES)
        .write("ns/inner/iter2.h", AUTO_INNER_H)
        .no_edge_before(
            "function ns::inner::Walk",
            "calls",
            "method ns::Iterator::Next",
        )
        .no_edge_after(
            "function ns::inner::Walk",
            "calls",
            "method ns::Iterator::Next",
        )
}

static UNTYPED_PYTHON_NEXT_CALLS: LazyLock<String> = LazyLock::new(|| untyped_python_calls("Next"));

/// Upstream #2532 and #2530 past the retry ceiling: the nearer class the
/// construction names lacks `Next`, so `it.Next()` waits unresolved among
/// more parked `Next` calls than one tail retries; the class gains `Next`,
/// and the unchanged walker links to it, as on a fresh index.
pub fn cpp_auto_construction_nearer_class_gains_the_method_past_the_tail_ceiling() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp, Language::Python])
        .file("ns/iter.h", AUTO_OUTER_H)
        .file("ns/inner/walk.cc", AUTO_WALK_CONSTRUCTION)
        .file("ns/inner/iter2.h", AUTO_INNER_H)
        .file("noise.py", UNTYPED_PYTHON_NEXT_CALLS.as_str())
        .write("ns/inner/iter2.h", AUTO_INNER_WITH_NEXT_H)
        .no_edge_before(
            "function ns::inner::Walk",
            "calls",
            "method ns::Iterator::Next",
        )
        .edge_after(
            "function ns::inner::Walk",
            "calls",
            "method ns::inner::Iterator::Next",
        )
}

/// [`cpp_auto_construction_nearer_class_gains_the_method_past_the_tail_ceiling`]
/// the other way: the nearer class loses `Next`, and the call has no edge.
pub fn cpp_auto_construction_nearer_class_loses_the_method() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp, Language::Python])
        .file("ns/iter.h", AUTO_OUTER_H)
        .file("ns/inner/walk.cc", AUTO_WALK_CONSTRUCTION)
        .file("ns/inner/iter2.h", AUTO_INNER_WITH_NEXT_H)
        .file("noise.py", UNTYPED_PYTHON_NEXT_CALLS.as_str())
        .write("ns/inner/iter2.h", AUTO_INNER_H)
        .edge_before(
            "function ns::inner::Walk",
            "calls",
            "method ns::inner::Iterator::Next",
        )
        .no_edge_after(
            "function ns::inner::Walk",
            "calls",
            "method ns::Iterator::Next",
        )
}

/// The nearer class is renamed, so the construction names the outer class
/// again: the unchanged walker's call reaches its method.
pub fn cpp_auto_construction_nearer_class_renamed_away() -> Case {
    Case::new(Change::RenameSymbol, &[Language::Cpp])
        .file("ns/iter.h", AUTO_OUTER_H)
        .file("ns/inner/walk.cc", AUTO_WALK_CONSTRUCTION)
        .file("ns/inner/iter2.h", AUTO_INNER_H)
        .write("ns/inner/iter2.h", AUTO_INNER_RENAMED_H)
        .no_edge_before(
            "function ns::inner::Walk",
            "calls",
            "method ns::Iterator::Next",
        )
        .edge_after(
            "function ns::inner::Walk",
            "calls",
            "method ns::Iterator::Next",
        )
}

/// [`cpp_auto_construction_nearer_class_renamed_away`] the other way: a
/// nearer class is renamed to the construction's name, then back, then
/// again.
pub fn cpp_auto_construction_nearer_class_renamed_to_its_name() -> Case {
    Case::new(Change::RenameSymbol, &[Language::Cpp])
        .file("ns/iter.h", AUTO_OUTER_H)
        .file("ns/inner/walk.cc", AUTO_WALK_CONSTRUCTION)
        .file("ns/inner/iter2.h", AUTO_INNER_RENAMED_H)
        .write("ns/inner/iter2.h", AUTO_INNER_H)
        .then()
        .write("ns/inner/iter2.h", AUTO_INNER_RENAMED_H)
        .then()
        .write("ns/inner/iter2.h", AUTO_INNER_H)
        .edge_before(
            "function ns::inner::Walk",
            "calls",
            "method ns::Iterator::Next",
        )
        .no_edge_after(
            "function ns::inner::Walk",
            "calls",
            "method ns::Iterator::Next",
        )
}

/// Only the order of the nearer header's classes changes: the walker keeps
/// no edge, as on a fresh index.
pub fn cpp_auto_construction_nearer_classes_reordered_keep_no_edge() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("ns/iter.h", AUTO_OUTER_H)
        .file("ns/inner/walk.cc", AUTO_WALK_CONSTRUCTION)
        .file(
            "ns/inner/iter2.h",
            "namespace ns {\nnamespace inner {\nclass Cursor {\n public:\n  void Prev() {}\n};\nclass Iterator {\n public:\n  void Prev() {}\n};\n}  // namespace inner\n}  // namespace ns\n",
        )
        .write(
            "ns/inner/iter2.h",
            "namespace ns {\nnamespace inner {\nclass Iterator {\n public:\n  void Prev() {}\n};\nclass Cursor {\n public:\n  void Prev() {}\n};\n}  // namespace inner\n}  // namespace ns\n",
        )
        .no_edge_before("function ns::inner::Walk", "calls", "method ns::Iterator::Next")
        .no_edge_after("function ns::inner::Walk", "calls", "method ns::Iterator::Next")
}

/// Two `auto` locals construct two classes whose nearer namesakes come in
/// one edit, and go in the next: both unchanged calls follow, as on a
/// fresh index.
pub fn cpp_auto_constructions_namesakes_come_and_go_at_once() -> Case {
    Case::new(Change::AddCompetitor, &[Language::Cpp])
        .file(
            "ns/iter.h",
            "namespace ns {\nclass Iterator {\n public:\n  void Next() {}\n};\nclass Cursor {\n public:\n  void Seek() {}\n};\n}  // namespace ns\n",
        )
        .file(
            "ns/inner/walk.cc",
            "#include \"ns/iter.h\"\nnamespace ns {\nnamespace inner {\nvoid Walk() {\n  auto it = Iterator();\n  auto* c = new Cursor();\n  it.Next();\n  c->Seek();\n}\n}  // namespace inner\n}  // namespace ns\n",
        )
        .write(
            "ns/inner/iter2.h",
            "namespace ns {\nnamespace inner {\nclass Iterator {\n public:\n  void Prev() {}\n};\n}  // namespace inner\n}  // namespace ns\n",
        )
        .write(
            "ns/inner/cursor.h",
            "namespace ns {\nnamespace inner {\nclass Cursor {\n public:\n  void Prev() {}\n};\n}  // namespace inner\n}  // namespace ns\n",
        )
        .then()
        .remove("ns/inner/iter2.h")
        .remove("ns/inner/cursor.h")
        .then()
        .write(
            "ns/inner/iter2.h",
            "namespace ns {\nnamespace inner {\nclass Iterator {\n public:\n  void Prev() {}\n};\n}  // namespace inner\n}  // namespace ns\n",
        )
        .write(
            "ns/inner/cursor.h",
            "namespace ns {\nnamespace inner {\nclass Cursor {\n public:\n  void Prev() {}\n};\n}  // namespace inner\n}  // namespace ns\n",
        )
        .edge_before("function ns::inner::Walk", "calls", "method ns::Iterator::Next")
        .edge_before("function ns::inner::Walk", "calls", "method ns::Cursor::Seek")
        .no_edge_after("function ns::inner::Walk", "calls", "method ns::Iterator::Next")
        .no_edge_after("function ns::inner::Walk", "calls", "method ns::Cursor::Seek")
}

const AUTO_WALK_VARIABLE_OUTSIDE_ASCII: &str =
    auto_walk!("  auto größe_it = Iterator();\n  größe_it.Next();\n");
const AUTO_WALK_VARIABLE_STARTING_OUTSIDE_ASCII: &str =
    auto_walk!("  auto* ürsprung = new Iterator();\n  ürsprung->Next();\n");

/// A local named outside ASCII (`größe_it`), which receiver inference reads
/// as one word.
pub fn cpp_auto_local_named_outside_ascii_gains_a_nearer_class() -> Case {
    cpp_auto_initializer_gains_a_nearer_class(AUTO_WALK_VARIABLE_OUTSIDE_ASCII)
}

pub fn cpp_auto_local_named_outside_ascii_loses_a_nearer_class() -> Case {
    cpp_auto_initializer_loses_a_nearer_class(AUTO_WALK_VARIABLE_OUTSIDE_ASCII)
}

/// A local whose name starts outside ASCII (`ürsprung`).
pub fn cpp_auto_local_named_from_outside_ascii_gains_a_nearer_class() -> Case {
    cpp_auto_initializer_gains_a_nearer_class(AUTO_WALK_VARIABLE_STARTING_OUTSIDE_ASCII)
}

pub fn cpp_auto_local_named_from_outside_ascii_loses_a_nearer_class() -> Case {
    cpp_auto_initializer_loses_a_nearer_class(AUTO_WALK_VARIABLE_STARTING_OUTSIDE_ASCII)
}

const AUTO_OUTSIDE_ASCII_OUTER_H: &str =
    "namespace 名 {\nclass Iterator {\n public:\n  void Next() {}\n};\n}  // namespace 名\n";
const AUTO_OUTSIDE_ASCII_INNER_H: &str = "namespace 名 {\nnamespace 内 {\nclass Iterator {\n public:\n  void Prev() {}\n};\n}  // namespace 内\n}  // namespace 名\n";
const AUTO_OUTSIDE_ASCII_WALK: &str = "#include \"ns/iter.h\"\nnamespace 名 {\nnamespace 内 {\nvoid Walk() {\n  auto it = Iterator();\n  it.Next();\n}\n}  // namespace 内\n}  // namespace 名\n";

/// [`cpp_auto_construction_gains_a_nearer_class`] in namespaces named
/// outside ASCII.
pub fn cpp_auto_construction_in_namespaces_outside_ascii_gains_a_nearer_class() -> Case {
    Case::new(Change::AddCompetitor, &[Language::Cpp])
        .file("ns/iter.h", AUTO_OUTSIDE_ASCII_OUTER_H)
        .file("ns/inner/walk.cc", AUTO_OUTSIDE_ASCII_WALK)
        .write("ns/inner/iter2.h", AUTO_OUTSIDE_ASCII_INNER_H)
        .edge_before(
            "function 名::内::Walk",
            "calls",
            "method 名::Iterator::Next",
        )
        .no_edge_after(
            "function 名::内::Walk",
            "calls",
            "method 名::Iterator::Next",
        )
}

/// [`cpp_auto_construction_in_namespaces_outside_ascii_gains_a_nearer_class`]
/// the other way.
pub fn cpp_auto_construction_in_namespaces_outside_ascii_loses_a_nearer_class() -> Case {
    Case::new(Change::AddCompetitor, &[Language::Cpp])
        .file("ns/iter.h", AUTO_OUTSIDE_ASCII_OUTER_H)
        .file("ns/inner/walk.cc", AUTO_OUTSIDE_ASCII_WALK)
        .file("ns/inner/iter2.h", AUTO_OUTSIDE_ASCII_INNER_H)
        .remove("ns/inner/iter2.h")
        .no_edge_before(
            "function 名::内::Walk",
            "calls",
            "method 名::Iterator::Next",
        )
        .edge_after(
            "function 名::内::Walk",
            "calls",
            "method 名::Iterator::Next",
        )
}

// ----- a namespace the project declared no type in gains or loses one (#2532) -----

/// A project class of the name an outside library's type has.
const UPB_STATUS_H: &str = "namespace upb {\nclass Status {\n public:\n  bool ok() const { return true; }\n};\n}  // namespace upb\n";
/// A project type under `absl`, which then is no namespace from outside the
/// project.
const ABSL_CORD_H: &str =
    "namespace absl {\nclass Cord {\n public:\n  void Clear() {}\n};\n}  // namespace absl\n";

/// A caller in `app`, beside [`UPB_STATUS_H`], whose body is `body`.
macro_rules! outside_use {
    ($body:expr) => {
        concat!(
            "#include \"upb/status.h\"\nnamespace app {\n",
            $body,
            "\n}  // namespace app\n"
        )
    };
}

const OUTSIDE_USE_DECLARED: &str =
    outside_use!("bool Passed(const absl::Status& status) {\n  return status.ok();\n}");
const OUTSIDE_USE_RETURN: &str = outside_use!(
    "absl::Status Parse(int p) { return absl::Status(); }\nbool Parsed(int p) {\n  return Parse(p).ok();\n}"
);
const OUTSIDE_USE_AUTO: &str = outside_use!(
    "absl::Status MakeStatus() { return absl::Status(); }\nbool Run() {\n  auto status = MakeStatus();\n  return status.ok();\n}"
);
const OUTSIDE_USE_MEMBER: &str = outside_use!(
    "class Holder {\n public:\n  bool Run();\n private:\n  absl::Status status_;\n};\nbool Holder::Run() {\n  return status_.ok();\n}"
);
const OUTSIDE_USE_CHAIN: &str = outside_use!(
    "struct Box {\n  absl::Status status;\n};\nbool Run(Box& box) {\n  return box.status.ok();\n}"
);
/// The return type and the member written in a header the caller includes,
/// so that the caller's own text writes no `absl`.
const OUTSIDE_PARSE_H: &str =
    "namespace app {\nabsl::Status Parse(int p) { return absl::Status(); }\n}  // namespace app\n";
const OUTSIDE_USE_RETURN_OF_HEADER: &str = "#include \"upb/status.h\"\n#include \"app/parse.h\"\nnamespace app {\nbool Parsed(int p) {\n  return Parse(p).ok();\n}\n}  // namespace app\n";
const OUTSIDE_HOLDER_H: &str = "namespace app {\nclass Holder {\n public:\n  bool Run();\n private:\n  absl::Status status_;\n};\n}  // namespace app\n";
const OUTSIDE_USE_MEMBER_OF_HEADER: &str = "#include \"upb/status.h\"\n#include \"app/holder.h\"\nnamespace app {\nbool Holder::Run() {\n  return status_.ok();\n}\n}  // namespace app\n";

/// Upstream #2532 `isCppOutsideQualifiedType`: a type written under a
/// namespace the project declares no type in (`absl::Status`) is from
/// outside it, and a call on it reaches none of the project's methods; a
/// header nobody includes adds a type under `absl`, which makes `absl` one
/// of the project's scopes, and the unchanged caller's call goes on to the
/// name match (`upb::Status::ok`), as on a fresh index.
fn cpp_outside_namespace_gains_a_type(
    caller: &'static str,
    files: &[(&'static str, &'static str)],
) -> Case {
    let mut case =
        Case::new(Change::AddCompetitor, &[Language::Cpp]).file("upb/status.h", UPB_STATUS_H);
    for &(path, text) in files {
        case = case.file(path, text);
    }
    case.write("third/absl/cord.h", ABSL_CORD_H)
        .no_edge_before(caller, "calls", "method upb::Status::ok")
        .edge_after(caller, "calls", "method upb::Status::ok")
}

/// [`cpp_outside_namespace_gains_a_type`] the other way: the only type
/// under `absl` goes, and the call reaches no project method again.
fn cpp_outside_namespace_loses_its_type(
    caller: &'static str,
    files: &[(&'static str, &'static str)],
) -> Case {
    let mut case = Case::new(Change::AddCompetitor, &[Language::Cpp])
        .file("upb/status.h", UPB_STATUS_H)
        .file("third/absl/cord.h", ABSL_CORD_H);
    for &(path, text) in files {
        case = case.file(path, text);
    }
    case.remove("third/absl/cord.h")
        .edge_before(caller, "calls", "method upb::Status::ok")
        .no_edge_after(caller, "calls", "method upb::Status::ok")
}

/// A declared parameter, `const absl::Status& status`.
pub fn cpp_outside_declared_type_gains_a_project_namespace() -> Case {
    cpp_outside_namespace_gains_a_type(
        "function app::Passed",
        &[("app/use.cc", OUTSIDE_USE_DECLARED)],
    )
}

pub fn cpp_outside_declared_type_loses_its_project_namespace() -> Case {
    cpp_outside_namespace_loses_its_type(
        "function app::Passed",
        &[("app/use.cc", OUTSIDE_USE_DECLARED)],
    )
}

/// A call chained on a return type, `Parse(p).ok()`.
pub fn cpp_outside_return_type_gains_a_project_namespace() -> Case {
    cpp_outside_namespace_gains_a_type(
        "function app::Parsed",
        &[("app/use.cc", OUTSIDE_USE_RETURN)],
    )
}

pub fn cpp_outside_return_type_loses_its_project_namespace() -> Case {
    cpp_outside_namespace_loses_its_type(
        "function app::Parsed",
        &[("app/use.cc", OUTSIDE_USE_RETURN)],
    )
}

/// An `auto` local typed by a return type, `auto status = MakeStatus();`.
pub fn cpp_outside_auto_local_gains_a_project_namespace() -> Case {
    cpp_outside_namespace_gains_a_type("function app::Run", &[("app/use.cc", OUTSIDE_USE_AUTO)])
}

pub fn cpp_outside_auto_local_loses_its_project_namespace() -> Case {
    cpp_outside_namespace_loses_its_type("function app::Run", &[("app/use.cc", OUTSIDE_USE_AUTO)])
}

/// A data member of the caller's class, `absl::Status status_;`.
pub fn cpp_outside_data_member_gains_a_project_namespace() -> Case {
    cpp_outside_namespace_gains_a_type(
        "method app::Holder::Run",
        &[("app/use.cc", OUTSIDE_USE_MEMBER)],
    )
}

pub fn cpp_outside_data_member_loses_its_project_namespace() -> Case {
    cpp_outside_namespace_loses_its_type(
        "method app::Holder::Run",
        &[("app/use.cc", OUTSIDE_USE_MEMBER)],
    )
}

/// A member chain, `box.status.ok()`.
pub fn cpp_outside_member_chain_gains_a_project_namespace() -> Case {
    cpp_outside_namespace_gains_a_type("function app::Run", &[("app/use.cc", OUTSIDE_USE_CHAIN)])
}

pub fn cpp_outside_member_chain_loses_its_project_namespace() -> Case {
    cpp_outside_namespace_loses_its_type("function app::Run", &[("app/use.cc", OUTSIDE_USE_CHAIN)])
}

/// The return type written in a header the caller includes: the caller's
/// text writes no `absl`.
pub fn cpp_outside_return_type_of_a_header_gains_a_project_namespace() -> Case {
    cpp_outside_namespace_gains_a_type(
        "function app::Parsed",
        &[
            ("app/parse.h", OUTSIDE_PARSE_H),
            ("app/use.cc", OUTSIDE_USE_RETURN_OF_HEADER),
        ],
    )
}

pub fn cpp_outside_return_type_of_a_header_loses_its_project_namespace() -> Case {
    cpp_outside_namespace_loses_its_type(
        "function app::Parsed",
        &[
            ("app/parse.h", OUTSIDE_PARSE_H),
            ("app/use.cc", OUTSIDE_USE_RETURN_OF_HEADER),
        ],
    )
}

/// The data member declared in a header: the caller's text writes no
/// `absl`.
pub fn cpp_outside_data_member_of_a_header_gains_a_project_namespace() -> Case {
    cpp_outside_namespace_gains_a_type(
        "method app::Holder::Run",
        &[
            ("app/holder.h", OUTSIDE_HOLDER_H),
            ("app/use.cc", OUTSIDE_USE_MEMBER_OF_HEADER),
        ],
    )
}

pub fn cpp_outside_data_member_of_a_header_loses_its_project_namespace() -> Case {
    cpp_outside_namespace_loses_its_type(
        "method app::Holder::Run",
        &[
            ("app/holder.h", OUTSIDE_HOLDER_H),
            ("app/use.cc", OUTSIDE_USE_MEMBER_OF_HEADER),
        ],
    )
}

// ----- a member's class gains the method a parked call names, past the tail ceiling (#2530, #2533) -----

/// The member's class, without `Touch` and with it, and a namesake method
/// no typed call may fall back to.
const MEMBER_ALPHA_LACKING_H: &str =
    "namespace ns {\nclass Alpha {\n public:\n  void Other() {}\n};\n}  // namespace ns\n";
const MEMBER_ALPHA_TOUCHING_H: &str = "namespace ns {\nclass Alpha {\n public:\n  void Other() {}\n  void Touch() {}\n};\n}  // namespace ns\n";
const MEMBER_SPARE_H: &str =
    "namespace ns {\nclass Spare {\n public:\n  void Touch() {}\n};\n}  // namespace ns\n";
const MEMBER_HOLDER_H: &str = "#include \"alpha.h\"\nnamespace ns {\nclass Holder {\n public:\n  void Run();\n private:\n  Alpha* item_;\n};\n}  // namespace ns\n";
const MEMBER_BASE_HOLDER_H: &str = "#include \"alpha.h\"\nnamespace ns {\nclass Base {\n protected:\n  Alpha* item_;\n};\nclass Holder : public Base {\n public:\n  void Run();\n};\n}  // namespace ns\n";
const MEMBER_HOLDER_RUN_CC: &str = "#include \"holder.h\"\n#include \"spare.h\"\nnamespace ns {\nvoid Holder::Run() {\n  item_->Touch();\n}\n}  // namespace ns\n";
const MEMBER_BOX_H: &str =
    "#include \"alpha.h\"\nnamespace ns {\nstruct Box {\n  Alpha item;\n};\n}  // namespace ns\n";
const MEMBER_BOX_RUN_CC: &str = "#include \"box.h\"\n#include \"spare.h\"\nnamespace ns {\nvoid Run(Box& box) {\n  box.item.Touch();\n}\n}  // namespace ns\n";

/// Upstream #2530 and #2533 past the retry ceiling: a call on a data member
/// (or a member chain) whose class surely lacks `Touch` waits unresolved
/// among more parked `Touch` calls than one tail retries; the member's
/// class gains `Touch` in its own header, and the unchanged caller links as
/// on a fresh index.
fn cpp_member_class_gains_a_parked_method(
    holder: (&'static str, &'static str),
    run: &'static str,
    caller: &'static str,
) -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp, Language::Python])
        .file("alpha.h", MEMBER_ALPHA_LACKING_H)
        .file("spare.h", MEMBER_SPARE_H)
        .file(holder.0, holder.1)
        .file("run.cc", run)
        .file("noise.py", UNTYPED_PYTHON_TOUCH_CALLS.as_str())
        .write("alpha.h", MEMBER_ALPHA_TOUCHING_H)
        .no_edge_before(caller, "calls", "method ns::Spare::Touch")
        .edge_after(caller, "calls", "method ns::Alpha::Touch")
}

/// [`cpp_member_class_gains_a_parked_method`] the other way: the member's
/// class loses `Touch`, and the call reaches no namesake.
fn cpp_member_class_loses_a_called_method(
    holder: (&'static str, &'static str),
    run: &'static str,
    caller: &'static str,
) -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp, Language::Python])
        .file("alpha.h", MEMBER_ALPHA_TOUCHING_H)
        .file("spare.h", MEMBER_SPARE_H)
        .file(holder.0, holder.1)
        .file("run.cc", run)
        .file("noise.py", UNTYPED_PYTHON_TOUCH_CALLS.as_str())
        .write("alpha.h", MEMBER_ALPHA_LACKING_H)
        .edge_before(caller, "calls", "method ns::Alpha::Touch")
        .no_edge_after(caller, "calls", "method ns::Spare::Touch")
}

/// `item_->Touch()` on the caller's own class's `Alpha* item_`.
pub fn cpp_data_member_class_gains_a_parked_method_past_the_tail_ceiling() -> Case {
    cpp_member_class_gains_a_parked_method(
        ("holder.h", MEMBER_HOLDER_H),
        MEMBER_HOLDER_RUN_CC,
        "method ns::Holder::Run",
    )
}

pub fn cpp_data_member_class_loses_a_called_method_past_the_tail_ceiling() -> Case {
    cpp_member_class_loses_a_called_method(
        ("holder.h", MEMBER_HOLDER_H),
        MEMBER_HOLDER_RUN_CC,
        "method ns::Holder::Run",
    )
}

/// The member declared in a base of the caller's class.
pub fn cpp_base_data_member_class_gains_a_parked_method_past_the_tail_ceiling() -> Case {
    cpp_member_class_gains_a_parked_method(
        ("holder.h", MEMBER_BASE_HOLDER_H),
        MEMBER_HOLDER_RUN_CC,
        "method ns::Holder::Run",
    )
}

pub fn cpp_base_data_member_class_loses_a_called_method_past_the_tail_ceiling() -> Case {
    cpp_member_class_loses_a_called_method(
        ("holder.h", MEMBER_BASE_HOLDER_H),
        MEMBER_HOLDER_RUN_CC,
        "method ns::Holder::Run",
    )
}

/// A member chain, `box.item.Touch()`.
pub fn cpp_member_chain_class_gains_a_parked_method_past_the_tail_ceiling() -> Case {
    cpp_member_class_gains_a_parked_method(
        ("box.h", MEMBER_BOX_H),
        MEMBER_BOX_RUN_CC,
        "function ns::Run",
    )
}

pub fn cpp_member_chain_class_loses_a_called_method_past_the_tail_ceiling() -> Case {
    cpp_member_class_loses_a_called_method(
        ("box.h", MEMBER_BOX_H),
        MEMBER_BOX_RUN_CC,
        "function ns::Run",
    )
}

// ----- a header's includes pick another of two namesake class declarations (#2533) -----

/// Two headers each declaring an `ns::Holder` with an `item_` of its own
/// class, and the caller's file, which includes only `mid.h`.
const INCLUDED_A_HOLDER_H: &str = "namespace ns {\nclass Alpha {\n public:\n  void Touch() {}\n};\nclass Holder {\n public:\n  void Run();\n private:\n  Alpha* item_;\n};\n}  // namespace ns\n";
const INCLUDED_B_HOLDER_H: &str = "namespace ns {\nclass Beta {\n public:\n  void Touch() {}\n};\nclass Holder {\n public:\n  void Run();\n private:\n  Beta* item_;\n};\n}  // namespace ns\n";
const INCLUDED_IMPL_CC: &str = "#include \"mid.h\"\nnamespace ns {\nvoid Holder::Run() {\n  item_->Touch();\n}\n}  // namespace ns\n";
const MID_INCLUDES_A_H: &str = "#include \"a/holder.h\"\n";
const MID_INCLUDES_B_H: &str = "#include \"b/holder.h\"\n";
const MID_INCLUDES_NOTHING_H: &str = "// nothing\n";

/// Upstream #2533 `cppScopeDeclarations`: of two namesake class
/// declarations, the caller's member lookup reads the one its file
/// includes; a header the caller includes switches its include from one to
/// the other, and the unchanged caller's call follows, as on a fresh index.
fn cpp_middle_include_moves_a_member_call(
    before: &'static str,
    after: &'static str,
    edge_before: Option<&'static str>,
    edge_after: Option<&'static str>,
) -> Case {
    cpp_middle_include_moves(
        Case::new(Change::AddImportTarget, &[Language::Cpp]),
        before,
        after,
        edge_before,
        edge_after,
    )
}

/// [`cpp_middle_include_moves_a_member_call`] among more parked `Touch`
/// calls than one tail retries: the call is re-resolved at its site.
fn cpp_middle_include_moves_a_member_call_past_the_tail_ceiling(
    before: &'static str,
    after: &'static str,
    edge_before: Option<&'static str>,
    edge_after: Option<&'static str>,
) -> Case {
    cpp_middle_include_moves(
        Case::new(Change::AddImportTarget, &[Language::Cpp, Language::Python])
            .file("noise.py", UNTYPED_PYTHON_TOUCH_CALLS.as_str()),
        before,
        after,
        edge_before,
        edge_after,
    )
}

fn cpp_middle_include_moves(
    case: Case,
    before: &'static str,
    after: &'static str,
    edge_before: Option<&'static str>,
    edge_after: Option<&'static str>,
) -> Case {
    let mut case = case
        .file("a/holder.h", INCLUDED_A_HOLDER_H)
        .file("b/holder.h", INCLUDED_B_HOLDER_H)
        .file("mid.h", before)
        .file("impl.cc", INCLUDED_IMPL_CC)
        .write("mid.h", after);
    for target in ["method ns::Alpha::Touch", "method ns::Beta::Touch"] {
        case = if edge_before == Some(target) {
            case.edge_before("method ns::Holder::Run", "calls", target)
        } else {
            case.no_edge_before("method ns::Holder::Run", "calls", target)
        };
        case = if edge_after == Some(target) {
            case.edge_after("method ns::Holder::Run", "calls", target)
        } else {
            case.no_edge_after("method ns::Holder::Run", "calls", target)
        };
    }
    case
}

pub fn cpp_middle_include_switches_the_namesake_class_a_member_call_reads() -> Case {
    cpp_middle_include_moves_a_member_call(
        MID_INCLUDES_A_H,
        MID_INCLUDES_B_H,
        Some("method ns::Alpha::Touch"),
        Some("method ns::Beta::Touch"),
    )
}

pub fn cpp_middle_include_switches_back_the_namesake_class_a_member_call_reads() -> Case {
    cpp_middle_include_moves_a_member_call(
        MID_INCLUDES_B_H,
        MID_INCLUDES_A_H,
        Some("method ns::Beta::Touch"),
        Some("method ns::Alpha::Touch"),
    )
}

/// The middle header gains the include: of the two declarations, the
/// caller reads the included one rather than neither.
pub fn cpp_middle_include_comes_to_pick_a_namesake_class_a_member_call_reads() -> Case {
    cpp_middle_include_moves_a_member_call(
        MID_INCLUDES_NOTHING_H,
        MID_INCLUDES_A_H,
        None,
        Some("method ns::Alpha::Touch"),
    )
}

pub fn cpp_middle_include_goes_from_a_namesake_class_a_member_call_reads() -> Case {
    cpp_middle_include_moves_a_member_call(
        MID_INCLUDES_A_H,
        MID_INCLUDES_NOTHING_H,
        Some("method ns::Alpha::Touch"),
        None,
    )
}

// ----- a class template's base starts or stops depending on its parameters (#2533, #2628) -----

const DEPENDENT_ITEMS_H: &str =
    "namespace ns {\nclass Alpha {\n public:\n  void Touch() {}\n};\n}  // namespace ns\n";
/// A class template deriving from `B<T>`, a base that depends on its
/// parameter, and from `B<int>`, one that does not.
const DEPENDENT_BASE_H: &str = "#include \"ab.h\"\nnamespace ns {\ntemplate <typename T>\nclass B {\n public:\n  Alpha* item_;\n};\ntemplate <typename T>\nclass D : public B<T> {\n public:\n  void Run();\n};\n}  // namespace ns\n";
const PLAIN_BASE_H: &str = "#include \"ab.h\"\nnamespace ns {\ntemplate <typename T>\nclass B {\n public:\n  Alpha* item_;\n};\ntemplate <typename T>\nclass D : public B<int> {\n public:\n  void Run();\n};\n}  // namespace ns\n";
const DEPENDENT_RUN_CC: &str = "#include \"d.h\"\nnamespace ns {\ntemplate <typename T>\nvoid D<T>::Run() {\n  item_->Touch();\n}\n}  // namespace ns\n";

/// Upstream #2533 `isCppDependentBase`: a bare name is not looked up in a
/// base that depends on the template's parameters; the class's head
/// changes `B<T>` to `B<int>`, the base edge stays, and the unchanged
/// out-of-line method's call on the base's member links, as on a fresh
/// index.
pub fn cpp_dependent_base_becomes_plain_under_an_unchanged_method() -> Case {
    Case::new(Change::EditHeritage, &[Language::Cpp])
        .file("ab.h", DEPENDENT_ITEMS_H)
        .file("d.h", DEPENDENT_BASE_H)
        .file("run.cc", DEPENDENT_RUN_CC)
        .write("d.h", PLAIN_BASE_H)
        .no_edge_before("method ns::D::Run", "calls", "method ns::Alpha::Touch")
        .edge_after("method ns::D::Run", "calls", "method ns::Alpha::Touch")
}

/// [`cpp_dependent_base_becomes_plain_under_an_unchanged_method`] the other
/// way.
pub fn cpp_plain_base_becomes_dependent_under_an_unchanged_method() -> Case {
    Case::new(Change::EditHeritage, &[Language::Cpp])
        .file("ab.h", DEPENDENT_ITEMS_H)
        .file("d.h", PLAIN_BASE_H)
        .file("run.cc", DEPENDENT_RUN_CC)
        .write("d.h", DEPENDENT_BASE_H)
        .edge_before("method ns::D::Run", "calls", "method ns::Alpha::Touch")
        .no_edge_after("method ns::D::Run", "calls", "method ns::Alpha::Touch")
}

// ----- a class comes to declare, or stops declaring, a method its methods call bare (#2532) -----

const OWN_ENGINES_H: &str = "namespace ns {\nclass Engine {\n public:\n  void Start() {}\n};\nclass Other {\n public:\n  void Start() {}\n};\n}  // namespace ns\n";
/// The caller's class without and with a method of the namespace
/// function's name, declared only.
const OWN_BASE_H: &str = "#include \"engines.h\"\nnamespace ns {\nclass Base {\n public:\n  void Run();\n};\nOther* Make() { return nullptr; }\n}  // namespace ns\n";
const OWN_BASE_DECLARING_H: &str = "#include \"engines.h\"\nnamespace ns {\nclass Base {\n public:\n  Engine* Make();\n  void Run();\n};\nOther* Make() { return nullptr; }\n}  // namespace ns\n";
const OWN_RUN_CC: &str = "#include \"base.h\"\nnamespace ns {\nvoid Base::Run() {\n  auto* e = Make();\n  e->Start();\n}\n}  // namespace ns\n";

/// Upstream #2532 read as C++ looks a name up: an `auto` local's bare
/// initializer call finds the caller's class's method before a namespace
/// function; the class's header comes to declare `Make` (no node holds a
/// declaration alone), and the unchanged method's call no longer reaches
/// what the namespace function returns, as on a fresh index.
pub fn cpp_own_class_comes_to_declare_a_method_an_auto_local_calls() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("engines.h", OWN_ENGINES_H)
        .file("base.h", OWN_BASE_H)
        .file("run.cc", OWN_RUN_CC)
        .write("base.h", OWN_BASE_DECLARING_H)
        .edge_before("method ns::Base::Run", "calls", "method ns::Other::Start")
        .no_edge_after("method ns::Base::Run", "calls", "method ns::Other::Start")
}

/// [`cpp_own_class_comes_to_declare_a_method_an_auto_local_calls`] the
/// other way.
pub fn cpp_own_class_stops_declaring_a_method_an_auto_local_calls() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("engines.h", OWN_ENGINES_H)
        .file("base.h", OWN_BASE_DECLARING_H)
        .file("run.cc", OWN_RUN_CC)
        .write("base.h", OWN_BASE_H)
        .no_edge_before("method ns::Base::Run", "calls", "method ns::Other::Start")
        .edge_after("method ns::Base::Run", "calls", "method ns::Other::Start")
}

// ----- a class of the name a member's unplaced type writes comes or goes (#2533) -----

const ONE_ITER_H: &str =
    "namespace lib {\nclass Iter {\n public:\n  void Next() {}\n};\n}  // namespace lib\n";
const SECOND_ITER_H: &str =
    "namespace lib2 {\nclass Iter {\n public:\n  void Next() {}\n};\n}  // namespace lib2\n";
const ITER_ALIASES_H: &str =
    "#include \"libs.h\"\nnamespace app {\nusing lib::Iter;\n}  // namespace app\n";
const ITER_HOLDER_H: &str = "#include \"aliases.h\"\nnamespace app {\nclass Holder {\n public:\n  void Run();\n private:\n  Iter* item_;\n};\n}  // namespace app\n";
const ITER_RUN_CC: &str = "#include \"holder.h\"\nnamespace app {\nvoid Holder::Run() {\n  item_->Next();\n}\n}  // namespace app\n";

/// Upstream #2533 failing closed: the member's `Iter` comes through a using
/// in another header, which the lookup from the class does not read; with
/// one class of that name the call reaches it, and a second one coming
/// makes which one is meant untold, as on a fresh index.
pub fn cpp_member_type_namesake_comes_beside_the_one_it_reached() -> Case {
    Case::new(Change::AddCompetitor, &[Language::Cpp])
        .file("libs.h", ONE_ITER_H)
        .file("aliases.h", ITER_ALIASES_H)
        .file("holder.h", ITER_HOLDER_H)
        .file("run.cc", ITER_RUN_CC)
        .write("lib2/iter.h", SECOND_ITER_H)
        .edge_before("method app::Holder::Run", "calls", "method lib::Iter::Next")
        .no_edge_after("method app::Holder::Run", "calls", "method lib::Iter::Next")
        .no_edge_after(
            "method app::Holder::Run",
            "calls",
            "method lib2::Iter::Next",
        )
}

/// [`cpp_member_type_namesake_comes_beside_the_one_it_reached`] the other
/// way.
pub fn cpp_member_type_namesake_goes_from_beside_the_one_it_reaches() -> Case {
    Case::new(Change::AddCompetitor, &[Language::Cpp])
        .file("libs.h", ONE_ITER_H)
        .file("aliases.h", ITER_ALIASES_H)
        .file("holder.h", ITER_HOLDER_H)
        .file("run.cc", ITER_RUN_CC)
        .file("lib2/iter.h", SECOND_ITER_H)
        .remove("lib2/iter.h")
        .no_edge_before("method app::Holder::Run", "calls", "method lib::Iter::Next")
        .no_edge_before(
            "method app::Holder::Run",
            "calls",
            "method lib2::Iter::Next",
        )
        .edge_after("method app::Holder::Run", "calls", "method lib::Iter::Next")
}

// ----- an auto local declared after a comma (#2532) -----

const AUTO_WALK_SECOND_DECLARATOR: &str =
    auto_walk!("  auto n = 0, b = Iterator();\n  b.Next();\n");

/// A local declared after a comma in an `auto` statement, `auto n = 0, b =
/// Iterator();`, whose initializer receiver inference reads as the first's.
pub fn cpp_auto_second_declarator_gains_a_nearer_class() -> Case {
    cpp_auto_initializer_gains_a_nearer_class(AUTO_WALK_SECOND_DECLARATOR)
}

pub fn cpp_auto_second_declarator_loses_a_nearer_class() -> Case {
    cpp_auto_initializer_loses_a_nearer_class(AUTO_WALK_SECOND_DECLARATOR)
}

// ----- the guards of the round's lane pieces -----

/// The member's class with an alias of it, without `Touch` and with it.
const ALIASED_ALPHA_LACKING_H: &str = "namespace ns {\nclass Alpha {\n public:\n  void Other() {}\n};\nusing Item = Alpha;\n}  // namespace ns\n";
const ALIASED_ALPHA_TOUCHING_H: &str = "namespace ns {\nclass Alpha {\n public:\n  void Other() {}\n  void Touch() {}\n};\nusing Item = Alpha;\n}  // namespace ns\n";
const ALIASED_HOLDER_H: &str = "#include \"alpha.h\"\nnamespace ns {\nclass Holder {\n public:\n  void Run();\n private:\n  Item* item_;\n};\n}  // namespace ns\n";

/// [`cpp_data_member_class_gains_a_parked_method_past_the_tail_ceiling`]
/// with the member written through an alias of its class (`Item* item_;`
/// over `using Item = Alpha;`).
pub fn cpp_aliased_data_member_class_gains_a_parked_method_past_the_tail_ceiling() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp, Language::Python])
        .file("alpha.h", ALIASED_ALPHA_LACKING_H)
        .file("spare.h", MEMBER_SPARE_H)
        .file("holder.h", ALIASED_HOLDER_H)
        .file("run.cc", MEMBER_HOLDER_RUN_CC)
        .file("noise.py", UNTYPED_PYTHON_TOUCH_CALLS.as_str())
        .write("alpha.h", ALIASED_ALPHA_TOUCHING_H)
        .no_edge_before("method ns::Holder::Run", "calls", "method ns::Spare::Touch")
        .edge_after("method ns::Holder::Run", "calls", "method ns::Alpha::Touch")
}

/// Two `holder.h`s each declaring an `ns::Holder`, and a middle header
/// including `holder.h` by its name alone: no file beside it is named so,
/// so the include reaches neither. A `holder.h` beside it comes, including
/// one of them: the caller now reads that one's member.
const SPELLED_X_HOLDER_H: &str = INCLUDED_A_HOLDER_H;
const SPELLED_Y_HOLDER_H: &str = INCLUDED_B_HOLDER_H;
const SPELLED_MID_H: &str = "#include \"holder.h\"\n";
const SPELLED_ROOT_HOLDER_H: &str = "#include \"x/holder.h\"\n";

/// Upstream #2533 `cppScopeDeclarations` through an include whose target
/// comes: the middle header's `#include "holder.h"` starts reaching a file,
/// which includes one of two namesake class declarations, and the unchanged
/// caller's member call follows, as on a fresh index.
pub fn cpp_include_target_comes_to_pick_a_namesake_class_a_member_call_reads() -> Case {
    Case::new(Change::AddImportTarget, &[Language::Cpp])
        .file("x/holder.h", SPELLED_X_HOLDER_H)
        .file("y/holder.h", SPELLED_Y_HOLDER_H)
        .file("mid.h", SPELLED_MID_H)
        .file("impl.cc", INCLUDED_IMPL_CC)
        .write("holder.h", SPELLED_ROOT_HOLDER_H)
        .no_edge_before("method ns::Holder::Run", "calls", "method ns::Alpha::Touch")
        .edge_after("method ns::Holder::Run", "calls", "method ns::Alpha::Touch")
}

/// [`cpp_include_target_comes_to_pick_a_namesake_class_a_member_call_reads`]
/// the other way.
pub fn cpp_include_target_goes_from_a_namesake_class_a_member_call_reads() -> Case {
    Case::new(Change::DeleteImportedModule, &[Language::Cpp])
        .file("x/holder.h", SPELLED_X_HOLDER_H)
        .file("y/holder.h", SPELLED_Y_HOLDER_H)
        .file("mid.h", SPELLED_MID_H)
        .file("impl.cc", INCLUDED_IMPL_CC)
        .file("holder.h", SPELLED_ROOT_HOLDER_H)
        .remove("holder.h")
        .edge_before("method ns::Holder::Run", "calls", "method ns::Alpha::Touch")
        .no_edge_after("method ns::Holder::Run", "calls", "method ns::Alpha::Touch")
}

/// Two `ns::Holder`s inheriting `item_` from bases of their own.
const INHERITING_A_HOLDER_H: &str = "namespace ns {\nclass Alpha {\n public:\n  void Touch() {}\n};\nclass BaseA {\n protected:\n  Alpha* item_;\n};\nclass Holder : public BaseA {\n public:\n  void Run();\n};\n}  // namespace ns\n";
const INHERITING_B_HOLDER_H: &str = "namespace ns {\nclass Beta {\n public:\n  void Touch() {}\n};\nclass BaseB {\n protected:\n  Beta* item_;\n};\nclass Holder : public BaseB {\n public:\n  void Run();\n};\n}  // namespace ns\n";

/// [`cpp_middle_include_switches_the_namesake_class_a_member_call_reads`]
/// with the member inherited from each declaration's own base.
pub fn cpp_middle_include_switches_the_namesake_class_an_inherited_member_call_reads() -> Case {
    Case::new(Change::AddImportTarget, &[Language::Cpp])
        .file("a/holder.h", INHERITING_A_HOLDER_H)
        .file("b/holder.h", INHERITING_B_HOLDER_H)
        .file("mid.h", MID_INCLUDES_A_H)
        .file("impl.cc", INCLUDED_IMPL_CC)
        .write("mid.h", MID_INCLUDES_B_H)
        .edge_before("method ns::Holder::Run", "calls", "method ns::Alpha::Touch")
        .no_edge_after("method ns::Holder::Run", "calls", "method ns::Alpha::Touch")
        .edge_after("method ns::Holder::Run", "calls", "method ns::Beta::Touch")
}

pub fn cpp_middle_include_switches_back_the_namesake_class_an_inherited_member_call_reads() -> Case
{
    Case::new(Change::AddImportTarget, &[Language::Cpp])
        .file("a/holder.h", INHERITING_A_HOLDER_H)
        .file("b/holder.h", INHERITING_B_HOLDER_H)
        .file("mid.h", MID_INCLUDES_B_H)
        .file("impl.cc", INCLUDED_IMPL_CC)
        .write("mid.h", MID_INCLUDES_A_H)
        .edge_before("method ns::Holder::Run", "calls", "method ns::Beta::Touch")
        .no_edge_after("method ns::Holder::Run", "calls", "method ns::Beta::Touch")
        .edge_after("method ns::Holder::Run", "calls", "method ns::Alpha::Touch")
}

/// A class template deriving from `B<T>`, which derives from a plain `C`
/// declaring the member, and the same with `B<int>`.
const DEEP_DEPENDENT_BASE_H: &str = "#include \"ab.h\"\nnamespace ns {\nclass C {\n public:\n  Alpha* item_;\n};\ntemplate <typename T>\nclass B : public C {\n};\ntemplate <typename T>\nclass D : public B<T> {\n public:\n  void Run();\n};\n}  // namespace ns\n";
const DEEP_PLAIN_BASE_H: &str = "#include \"ab.h\"\nnamespace ns {\nclass C {\n public:\n  Alpha* item_;\n};\ntemplate <typename T>\nclass B : public C {\n};\ntemplate <typename T>\nclass D : public B<int> {\n public:\n  void Run();\n};\n}  // namespace ns\n";

/// [`cpp_dependent_base_becomes_plain_under_an_unchanged_method`] with the
/// member declared in a base of the base.
pub fn cpp_dependent_base_becomes_plain_over_a_member_of_its_base() -> Case {
    Case::new(Change::EditHeritage, &[Language::Cpp])
        .file("ab.h", DEPENDENT_ITEMS_H)
        .file("d.h", DEEP_DEPENDENT_BASE_H)
        .file("run.cc", DEPENDENT_RUN_CC)
        .write("d.h", DEEP_PLAIN_BASE_H)
        .no_edge_before("method ns::D::Run", "calls", "method ns::Alpha::Touch")
        .edge_after("method ns::D::Run", "calls", "method ns::Alpha::Touch")
}

pub fn cpp_plain_base_becomes_dependent_over_a_member_of_its_base() -> Case {
    Case::new(Change::EditHeritage, &[Language::Cpp])
        .file("ab.h", DEPENDENT_ITEMS_H)
        .file("d.h", DEEP_PLAIN_BASE_H)
        .file("run.cc", DEPENDENT_RUN_CC)
        .write("d.h", DEEP_DEPENDENT_BASE_H)
        .edge_before("method ns::D::Run", "calls", "method ns::Alpha::Touch")
        .no_edge_after("method ns::D::Run", "calls", "method ns::Alpha::Touch")
}

const SPLIT_CHAIN_BOX_A_H: &str = "#include \"db/items.h\"\nnamespace rocksdb {\nstruct Box {\n  ItemA* item;\n};\n}  // namespace rocksdb\n";
const SPLIT_CHAIN_BOX_B_H: &str = "#include \"db/items.h\"\nnamespace rocksdb {\nstruct Box {\n  ItemB* item;\n};\n}  // namespace rocksdb\n";
const SPLIT_CHAIN_USE_CC: &str = "#include \"db/box.h\"\nnamespace rocksdb {\nvoid Use(Box& box) {\n  box\n      .item\n      ->Touch();\n}\n}  // namespace rocksdb\n";

/// Upstream #2626 over lines: a member chain written over three lines
/// (`box` / `.item` / `->Touch()`), whose call starts on the line before
/// the member's; the member's type changes in its header, and the unchanged
/// call follows, as on a fresh index.
pub fn cpp_member_chain_over_lines_type_moves_an_unchanged_call() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("db/items.h", ITEMS_H)
        .file("db/box.h", SPLIT_CHAIN_BOX_A_H)
        .file("db/use.cc", SPLIT_CHAIN_USE_CC)
        .write("db/box.h", SPLIT_CHAIN_BOX_B_H)
        .edge_before(
            "function rocksdb::Use",
            "calls",
            "method rocksdb::ItemA::Touch",
        )
        .edge_after(
            "function rocksdb::Use",
            "calls",
            "method rocksdb::ItemB::Touch",
        )
        .no_edge_after(
            "function rocksdb::Use",
            "calls",
            "method rocksdb::ItemA::Touch",
        )
}

// ----- a data member's seed against a call of its name -----

const SEED_KINDS_TYPES_H: &str = "namespace ns {\nclass Alpha {\n public:\n  void Touch() {}\n};\nclass Beta {\n public:\n  void Touch() {}\n};\n}  // namespace ns\n";
const SEED_KINDS_ALIAS_ALPHA_H: &str =
    "#include \"types.h\"\nnamespace ns {\nusing ItemPtr = Alpha*;\n}  // namespace ns\n";
const SEED_KINDS_ALIAS_BETA_H: &str =
    "#include \"types.h\"\nnamespace ns {\nusing ItemPtr = Beta*;\n}  // namespace ns\n";
const SEED_KINDS_HOLDER_H: &str = "#include \"alias.h\"\nnamespace ns {\nclass Holder {\n public:\n  void Run();\n private:\n  ItemPtr item_;\n};\n}  // namespace ns\n";
const SEED_KINDS_MAKER_H: &str = "#include \"alias.h\"\nnamespace ns {\nclass Maker {\n public:\n  ItemPtr item_() { return nullptr; }\n};\n}  // namespace ns\n";
const SEED_KINDS_RUN_CC: &str = "#include \"holder.h\"\n#include \"maker.h\"\nnamespace ns {\nvoid Holder::Run() {\n  item_->Touch();\n}\nvoid Use(Maker* maker) {\n  maker->item_()->Touch();\n}\n}  // namespace ns\n";

/// A data member and a method of one name both write an alias that changes
/// what it names: the member's seed is also a return type's, so a call of
/// the method, at which the member's seed alone is not followed, re-resolves
/// too.
fn cpp_member_and_namesake_method_read_a_changed_alias(
    from: (&'static str, &'static str),
    to: (&'static str, &'static str),
) -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("types.h", SEED_KINDS_TYPES_H)
        .file("alias.h", from.0)
        .file("holder.h", SEED_KINDS_HOLDER_H)
        .file("maker.h", SEED_KINDS_MAKER_H)
        .file("run.cc", SEED_KINDS_RUN_CC)
        .write("alias.h", to.0)
        .edge_before("method ns::Holder::Run", "calls", from.1)
        .edge_before("function ns::Use", "calls", from.1)
        .edge_after("method ns::Holder::Run", "calls", to.1)
        .edge_after("function ns::Use", "calls", to.1)
        .no_edge_after("function ns::Use", "calls", from.1)
}

pub fn cpp_member_and_namesake_method_read_an_alias_moved_to_another_type() -> Case {
    cpp_member_and_namesake_method_read_a_changed_alias(
        (SEED_KINDS_ALIAS_ALPHA_H, "method ns::Alpha::Touch"),
        (SEED_KINDS_ALIAS_BETA_H, "method ns::Beta::Touch"),
    )
}

pub fn cpp_member_and_namesake_method_read_an_alias_moved_back() -> Case {
    cpp_member_and_namesake_method_read_a_changed_alias(
        (SEED_KINDS_ALIAS_BETA_H, "method ns::Beta::Touch"),
        (SEED_KINDS_ALIAS_ALPHA_H, "method ns::Alpha::Touch"),
    )
}

const MEMBER_TO_METHOD_FUNCS_H: &str =
    "#include \"types.h\"\nnamespace ns {\nBeta* value() { return nullptr; }\n}  // namespace ns\n";
const MEMBER_TO_METHOD_DATA_H: &str = "#include \"funcs.h\"\nnamespace ns {\nclass Holder {\n public:\n  void Run();\n private:\n  Alpha* value;\n};\n}  // namespace ns\n";
const MEMBER_TO_METHOD_DECLARED_H: &str = "#include \"funcs.h\"\nnamespace ns {\nclass Holder {\n public:\n  void Run();\n private:\n  Alpha* value();\n};\n}  // namespace ns\n";
const MEMBER_TO_METHOD_RUN_CC: &str = "#include \"holder.h\"\nnamespace ns {\nvoid Holder::Run() {\n  value()->Touch();\n}\n}  // namespace ns\n";

/// A class's data member becomes a method it only declares, of the name a
/// bare call in its method calls: the call's chain is no longer typed by the
/// namespace's function of that name in another header (`Beta*`), and the
/// unchanged caller follows; the member's seed is a declared method's too,
/// which a call of it is followed at.
pub fn cpp_data_member_becomes_a_declared_method_of_a_bare_call() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("types.h", SEED_KINDS_TYPES_H)
        .file("funcs.h", MEMBER_TO_METHOD_FUNCS_H)
        .file("holder.h", MEMBER_TO_METHOD_DATA_H)
        .file("run.cc", MEMBER_TO_METHOD_RUN_CC)
        .write("holder.h", MEMBER_TO_METHOD_DECLARED_H)
        .edge_before("method ns::Holder::Run", "calls", "method ns::Beta::Touch")
        .no_edge_after("method ns::Holder::Run", "calls", "method ns::Beta::Touch")
}

/// [`cpp_data_member_becomes_a_declared_method_of_a_bare_call`] the other
/// way: the declared method becomes a data member again.
pub fn cpp_declared_method_becomes_a_data_member_of_a_bare_call() -> Case {
    Case::new(Change::BodyEdit, &[Language::Cpp])
        .file("types.h", SEED_KINDS_TYPES_H)
        .file("funcs.h", MEMBER_TO_METHOD_FUNCS_H)
        .file("holder.h", MEMBER_TO_METHOD_DECLARED_H)
        .file("run.cc", MEMBER_TO_METHOD_RUN_CC)
        .write("holder.h", MEMBER_TO_METHOD_DATA_H)
        .no_edge_before("method ns::Holder::Run", "calls", "method ns::Beta::Touch")
        .edge_after("method ns::Holder::Run", "calls", "method ns::Beta::Touch")
}

// ----- a class deriving from one that gains a parked method, past the tail ceiling (#2530, #2533) -----

const DERIVED_H: &str = "#include \"alpha.h\"\nnamespace ns {\nclass Derived : public Alpha {\n public:\n  void Own() {}\n};\nusing DerivedPtr = Derived*;\n}  // namespace ns\n";
const DERIVED_TWICE_H: &str = "#include \"alpha.h\"\nnamespace ns {\nclass Derived : public Alpha {};\nclass Derived2 : public Derived {};\n}  // namespace ns\n";
const DERIVED_THROUGH_ALIAS_H: &str = "#include \"alpha.h\"\nnamespace ns {\nusing AlphaT = Alpha;\nclass Derived : public AlphaT {};\n}  // namespace ns\n";
const DERIVED_HOLDER_H: &str = "#include \"derived.h\"\nnamespace ns {\nclass Holder {\n public:\n  void Run();\n private:\n  Derived* item_;\n};\n}  // namespace ns\n";
const DERIVED_PTR_HOLDER_H: &str = "#include \"derived.h\"\nnamespace ns {\nclass Holder {\n public:\n  void Run();\n private:\n  DerivedPtr item_;\n};\n}  // namespace ns\n";
const DERIVED2_HOLDER_H: &str = "#include \"derived.h\"\nnamespace ns {\nclass Holder {\n public:\n  void Run();\n private:\n  Derived2* item_;\n};\n}  // namespace ns\n";
const DERIVED_BOX_H: &str = "#include \"derived.h\"\nnamespace ns {\nstruct Box {\n  Derived item;\n};\n}  // namespace ns\n";
const DERIVED_MAKE_H: &str = "#include \"derived.h\"\nnamespace ns {\nDerived* Make() { return nullptr; }\n}  // namespace ns\n";
const DERIVED_MAKE_RUN_CC: &str = "#include \"make.h\"\n#include \"spare.h\"\nnamespace ns {\nvoid Run() {\n  auto* d = Make();\n  d->Touch();\n}\n}  // namespace ns\n";

/// Each way a receiver is typed with a class deriving from `Alpha`: the
/// derived class's header, the header typing the receiver, the caller and
/// the calling node.
type DerivedForm = (
    &'static str,
    (&'static str, &'static str),
    &'static str,
    &'static str,
);

/// Upstream #2530 and #2533 past the retry ceiling, through a derived
/// class: a call on a receiver of a class deriving from `Alpha`, which
/// surely lacks `Touch`, waits unresolved among more parked `Touch` calls
/// than one tail retries; `Alpha` gains `Touch` in its own header, and the
/// unchanged caller links to it as on a fresh index (`gains`), or `Alpha`
/// loses it and the call reaches no namesake.
fn cpp_derived_class_gains_or_loses_a_parked_method(form: DerivedForm, gains: bool) -> Case {
    let (derived, typed, run, caller) = form;
    let (before, after) = if gains {
        (MEMBER_ALPHA_LACKING_H, MEMBER_ALPHA_TOUCHING_H)
    } else {
        (MEMBER_ALPHA_TOUCHING_H, MEMBER_ALPHA_LACKING_H)
    };
    let case = Case::new(Change::BodyEdit, &[Language::Cpp, Language::Python])
        .file("alpha.h", before)
        .file("spare.h", MEMBER_SPARE_H)
        .file("derived.h", derived)
        .file(typed.0, typed.1)
        .file("run.cc", run)
        .file("noise.py", UNTYPED_PYTHON_TOUCH_CALLS.as_str())
        .write("alpha.h", after);
    if gains {
        case.no_edge_before(caller, "calls", "method ns::Spare::Touch")
            .edge_after(caller, "calls", "method ns::Alpha::Touch")
    } else {
        case.edge_before(caller, "calls", "method ns::Alpha::Touch")
            .no_edge_after(caller, "calls", "method ns::Spare::Touch")
    }
}

const DERIVED_MEMBER: DerivedForm = (
    DERIVED_H,
    ("holder.h", DERIVED_HOLDER_H),
    MEMBER_HOLDER_RUN_CC,
    "method ns::Holder::Run",
);
const DERIVED_CHAIN: DerivedForm = (
    DERIVED_H,
    ("box.h", DERIVED_BOX_H),
    MEMBER_BOX_RUN_CC,
    "function ns::Run",
);
const DERIVED_ALIAS: DerivedForm = (
    DERIVED_H,
    ("holder.h", DERIVED_PTR_HOLDER_H),
    MEMBER_HOLDER_RUN_CC,
    "method ns::Holder::Run",
);
const DERIVED_AUTO: DerivedForm = (
    DERIVED_H,
    ("make.h", DERIVED_MAKE_H),
    DERIVED_MAKE_RUN_CC,
    "function ns::Run",
);
const DERIVED_TWICE: DerivedForm = (
    DERIVED_TWICE_H,
    ("holder.h", DERIVED2_HOLDER_H),
    MEMBER_HOLDER_RUN_CC,
    "method ns::Holder::Run",
);
const DERIVED_THROUGH_ALIAS: DerivedForm = (
    DERIVED_THROUGH_ALIAS_H,
    ("holder.h", DERIVED_HOLDER_H),
    MEMBER_HOLDER_RUN_CC,
    "method ns::Holder::Run",
);

/// `item_->Touch()` on a `Derived* item_`.
pub fn cpp_derived_member_class_gains_a_parked_method_past_the_tail_ceiling() -> Case {
    cpp_derived_class_gains_or_loses_a_parked_method(DERIVED_MEMBER, true)
}

pub fn cpp_derived_member_class_loses_a_called_method_past_the_tail_ceiling() -> Case {
    cpp_derived_class_gains_or_loses_a_parked_method(DERIVED_MEMBER, false)
}

/// `box.item.Touch()` on a `Derived item`.
pub fn cpp_derived_member_chain_class_gains_a_parked_method_past_the_tail_ceiling() -> Case {
    cpp_derived_class_gains_or_loses_a_parked_method(DERIVED_CHAIN, true)
}

pub fn cpp_derived_member_chain_class_loses_a_called_method_past_the_tail_ceiling() -> Case {
    cpp_derived_class_gains_or_loses_a_parked_method(DERIVED_CHAIN, false)
}

/// `item_->Touch()` on a `DerivedPtr item_`, `using DerivedPtr = Derived*;`.
pub fn cpp_derived_alias_member_class_gains_a_parked_method_past_the_tail_ceiling() -> Case {
    cpp_derived_class_gains_or_loses_a_parked_method(DERIVED_ALIAS, true)
}

pub fn cpp_derived_alias_member_class_loses_a_called_method_past_the_tail_ceiling() -> Case {
    cpp_derived_class_gains_or_loses_a_parked_method(DERIVED_ALIAS, false)
}

/// `auto* d = Make(); d->Touch();`, `Derived* Make()` in another header.
pub fn cpp_derived_auto_local_class_gains_a_parked_method_past_the_tail_ceiling() -> Case {
    cpp_derived_class_gains_or_loses_a_parked_method(DERIVED_AUTO, true)
}

pub fn cpp_derived_auto_local_class_loses_a_called_method_past_the_tail_ceiling() -> Case {
    cpp_derived_class_gains_or_loses_a_parked_method(DERIVED_AUTO, false)
}

/// Two bases deep: `Derived2 : Derived : Alpha`, a `Derived2* item_`.
pub fn cpp_twice_derived_member_class_gains_a_parked_method_past_the_tail_ceiling() -> Case {
    cpp_derived_class_gains_or_loses_a_parked_method(DERIVED_TWICE, true)
}

pub fn cpp_twice_derived_member_class_loses_a_called_method_past_the_tail_ceiling() -> Case {
    cpp_derived_class_gains_or_loses_a_parked_method(DERIVED_TWICE, false)
}

/// Through an alias of the base: `class Derived : public AlphaT`,
/// `using AlphaT = Alpha;`.
pub fn cpp_derived_through_an_alias_member_class_gains_a_parked_method_past_the_tail_ceiling()
-> Case {
    cpp_derived_class_gains_or_loses_a_parked_method(DERIVED_THROUGH_ALIAS, true)
}

pub fn cpp_derived_through_an_alias_member_class_loses_a_called_method_past_the_tail_ceiling()
-> Case {
    cpp_derived_class_gains_or_loses_a_parked_method(DERIVED_THROUGH_ALIAS, false)
}

// ----- a using-declaration read by its scope (#2532) -----

static UNTYPED_PYTHON_START_CALLS: LazyLock<String> =
    LazyLock::new(|| untyped_python_calls("Start"));

const USING_ENGINES_H: &str = "namespace ns {\nclass Engine {\n public:\n  void Start() {}\n};\n}  // namespace ns\nnamespace other {\nclass Other {\n public:\n  void Start() {}\n};\n}  // namespace other\n";
const USING_OTHER_MAKES_OTHER_H: &str = "#include \"engines.h\"\nnamespace other {\nOther* Make() { return nullptr; }\n}  // namespace other\n";
const USING_OTHER_MAKES_ENGINE_H: &str = "#include \"engines.h\"\nnamespace other {\nns::Engine* Make() { return nullptr; }\n}  // namespace other\n";
const USING_NS_LACKS_MAKE_H: &str =
    "#include \"engines.h\"\nnamespace ns {\nvoid Unrelated() {}\n}  // namespace ns\n";
const USING_NS_MAKES_H: &str = "#include \"engines.h\"\nnamespace ns {\nvoid Unrelated() {}\nEngine* Make() { return nullptr; }\n}  // namespace ns\n";
const USING_FILE_SCOPE_CC: &str = "#include \"other.h\"\n#include \"make.h\"\nusing other::Make;\nnamespace ns {\nvoid Chain() {\n  Make()->Start();\n}\n}  // namespace ns\n";
const USING_SAME_BLOCK_CC: &str = "#include \"other.h\"\nnamespace ns {\nEngine* Make() { return nullptr; }\nvoid Chain() {\n  using other::Make;\n  Make()->Start();\n}\n}  // namespace ns\n";

/// A file-scope `using other::Make;` and a call `Make()->Start()` in
/// namespace `ns`, where another header comes to declare `ns::Make`, which
/// C++ finds first (or no longer does), among more parked `Start` calls
/// than one tail retries: the unchanged caller follows as on a fresh index.
fn cpp_namespace_function_beside_a_file_scope_using(gains: bool) -> Case {
    let (before, after) = if gains {
        (USING_NS_LACKS_MAKE_H, USING_NS_MAKES_H)
    } else {
        (USING_NS_MAKES_H, USING_NS_LACKS_MAKE_H)
    };
    let (from, to) = if gains {
        ("method other::Other::Start", "method ns::Engine::Start")
    } else {
        ("method ns::Engine::Start", "method other::Other::Start")
    };
    Case::new(Change::BodyEdit, &[Language::Cpp, Language::Python])
        .file("engines.h", USING_ENGINES_H)
        .file("other.h", USING_OTHER_MAKES_OTHER_H)
        .file("make.h", before)
        .file("use.cc", USING_FILE_SCOPE_CC)
        .file("noise.py", UNTYPED_PYTHON_START_CALLS.as_str())
        .write("make.h", after)
        .edge_before("function ns::Chain", "calls", from)
        .edge_after("function ns::Chain", "calls", to)
        .no_edge_after("function ns::Chain", "calls", from)
}

pub fn cpp_namespace_function_comes_beside_a_file_scope_using() -> Case {
    cpp_namespace_function_beside_a_file_scope_using(true)
}

pub fn cpp_namespace_function_goes_beside_a_file_scope_using() -> Case {
    cpp_namespace_function_beside_a_file_scope_using(false)
}

/// A `using other::Make;` in the calling block, before the call: the
/// function it names changes its return type in its header, and the
/// unchanged caller follows.
fn cpp_function_of_a_block_using_changes_its_return_type(to_engine: bool) -> Case {
    let (before, after) = if to_engine {
        (USING_OTHER_MAKES_OTHER_H, USING_OTHER_MAKES_ENGINE_H)
    } else {
        (USING_OTHER_MAKES_ENGINE_H, USING_OTHER_MAKES_OTHER_H)
    };
    let (from, to) = if to_engine {
        ("method other::Other::Start", "method ns::Engine::Start")
    } else {
        ("method ns::Engine::Start", "method other::Other::Start")
    };
    Case::new(Change::BodyEdit, &[Language::Cpp, Language::Python])
        .file("engines.h", USING_ENGINES_H)
        .file("other.h", before)
        .file("use.cc", USING_SAME_BLOCK_CC)
        .file("noise.py", UNTYPED_PYTHON_START_CALLS.as_str())
        .write("other.h", after)
        .edge_before("function ns::Chain", "calls", from)
        .edge_after("function ns::Chain", "calls", to)
        .no_edge_after("function ns::Chain", "calls", from)
}

pub fn cpp_function_of_a_block_using_comes_to_return_another_type() -> Case {
    cpp_function_of_a_block_using_changes_its_return_type(true)
}

pub fn cpp_function_of_a_block_using_returns_its_type_again() -> Case {
    cpp_function_of_a_block_using_changes_its_return_type(false)
}

// ----- a data member inherited from several bases (#2533, #2628) -----

const BASES_AB_H: &str = "namespace ns {\nclass Alpha {\n public:\n  void Touch() {}\n};\nclass Beta {\n public:\n  void Touch() {}\n};\n}  // namespace ns\n";
const BASES_A_H: &str = "#include \"ab.h\"\nnamespace ns {\nclass BaseA {\n protected:\n  Alpha* item_;\n};\n}  // namespace ns\n";
const BASES_B_H: &str = "#include \"ab.h\"\nnamespace ns {\nclass BaseB {\n protected:\n  Beta* item_;\n};\n}  // namespace ns\n";
const BASES_B_LACKING_H: &str = "#include \"ab.h\"\nnamespace ns {\nclass BaseB {\n protected:\n  int other_;\n};\n}  // namespace ns\n";
const BASES_HOLDER_H: &str = "#include \"a.h\"\n#include \"b.h\"\nnamespace ns {\nclass Holder : public BaseA, public BaseB {\n public:\n  void Run();\n};\n}  // namespace ns\n";
const BASES_HOLDER_USING_H: &str = "#include \"a.h\"\n#include \"b.h\"\nnamespace ns {\nclass Holder : public BaseA, public BaseB {\n public:\n  using BaseB::item_;\n  void Run();\n};\n}  // namespace ns\n";
const BASES_HOLDER_ONE_H: &str = "#include \"a.h\"\n#include \"b.h\"\nnamespace ns {\nclass Holder : public BaseA {\n public:\n  void Run();\n};\n}  // namespace ns\n";
const BASES_RUN_CC: &str = "#include \"h.h\"\nnamespace ns {\nvoid Holder::Run() {\n  item_->Touch();\n}\n}  // namespace ns\n";

/// `Holder::Run`'s `item_->Touch()` on a member `Holder` inherits from its
/// bases `BaseA` (`Alpha* item_`) and `BaseB`: `changed` is rewritten from
/// `before` to `after`; `typed_before` and `typed_after` are the class it
/// reaches, `None` when two bases give it the member (no edge).
fn cpp_member_of_several_bases(
    changed: &'static str,
    before: &'static str,
    after: &'static str,
    typed: (Option<&'static str>, Option<&'static str>),
) -> Case {
    let (holder, b) = match changed {
        "h.h" => (before, BASES_B_H),
        _ => (BASES_HOLDER_H, before),
    };
    let mut case = Case::new(Change::BodyEdit, &[Language::Cpp, Language::Python])
        .file("ab.h", BASES_AB_H)
        .file("a.h", BASES_A_H)
        .file("b.h", b)
        .file("h.h", holder)
        .file("run.cc", BASES_RUN_CC)
        .file("noise.py", UNTYPED_PYTHON_TOUCH_CALLS.as_str())
        .write(changed, after);
    let caller = "method ns::Holder::Run";
    for (class, before) in [(typed.0, true), (typed.1, false)] {
        for target in ["method ns::Alpha::Touch", "method ns::Beta::Touch"] {
            let reached = class.is_some_and(|class| target.ends_with(&format!("{class}::Touch")));
            case = match (before, reached) {
                (true, true) => case.edge_before(caller, "calls", target),
                (true, false) => case.no_edge_before(caller, "calls", target),
                (false, true) => case.edge_after(caller, "calls", target),
                (false, false) => case.no_edge_after(caller, "calls", target),
            };
        }
    }
    case
}

/// `Holder` comes to write `using BaseB::item_;`: the member is `BaseB`'s.
pub fn cpp_class_using_comes_to_name_the_base_of_an_inherited_member() -> Case {
    cpp_member_of_several_bases(
        "h.h",
        BASES_HOLDER_H,
        BASES_HOLDER_USING_H,
        (None, Some("ns::Beta")),
    )
}

pub fn cpp_class_using_of_the_base_of_an_inherited_member_goes() -> Case {
    cpp_member_of_several_bases(
        "h.h",
        BASES_HOLDER_USING_H,
        BASES_HOLDER_H,
        (Some("ns::Beta"), None),
    )
}

/// `BaseB` comes to declare `Beta* item_`, which `BaseA` declares too.
pub fn cpp_second_base_comes_to_declare_an_inherited_member() -> Case {
    cpp_member_of_several_bases(
        "b.h",
        BASES_B_LACKING_H,
        BASES_B_H,
        (Some("ns::Alpha"), None),
    )
}

pub fn cpp_second_base_no_longer_declares_an_inherited_member() -> Case {
    cpp_member_of_several_bases(
        "b.h",
        BASES_B_H,
        BASES_B_LACKING_H,
        (None, Some("ns::Alpha")),
    )
}

/// `Holder` comes to derive from `BaseB` too.
pub fn cpp_class_comes_to_derive_from_a_second_base_declaring_its_member() -> Case {
    cpp_member_of_several_bases(
        "h.h",
        BASES_HOLDER_ONE_H,
        BASES_HOLDER_H,
        (Some("ns::Alpha"), None),
    )
}

pub fn cpp_class_no_longer_derives_from_a_second_base_declaring_its_member() -> Case {
    cpp_member_of_several_bases(
        "h.h",
        BASES_HOLDER_H,
        BASES_HOLDER_ONE_H,
        (None, Some("ns::Alpha")),
    )
}

// ----- an auto local's initializer read where it is written on its line (#2532) -----

const CLOSED_BRANCH_MAKES_ENGINE_H: &str = "#include \"engines.h\"\nnamespace ns {\nclass Spare {\n public:\n  void Start() {}\n};\nEngine* Make() { return nullptr; }\n}  // namespace ns\n";
const CLOSED_BRANCH_MAKES_SPARE_H: &str = "#include \"engines.h\"\nnamespace ns {\nclass Spare {\n public:\n  void Start() {}\n};\nSpare* Make() { return nullptr; }\n}  // namespace ns\n";
const CLOSED_BRANCH_USE_CC: &str = "#include \"other.h\"\n#include \"make.h\"\nnamespace ns {\nvoid Run(bool ok) {\n  if (ok) {\n    using other::Make;\n    Make();\n  } else { auto* e = Make();\n    e->Start();\n  }\n}\n}  // namespace ns\n";

/// `} else { auto* e = Make();`: the else branch sees no using of the if
/// branch, so its local has what `ns::Make` returns; that function changes
/// its return type in its header, among more parked `Start` calls than one
/// tail retries, and the unchanged caller follows, as on a fresh index.
fn cpp_auto_local_after_a_closed_branch_follows_its_function(to_spare: bool) -> Case {
    let (before, after) = if to_spare {
        (CLOSED_BRANCH_MAKES_ENGINE_H, CLOSED_BRANCH_MAKES_SPARE_H)
    } else {
        (CLOSED_BRANCH_MAKES_SPARE_H, CLOSED_BRANCH_MAKES_ENGINE_H)
    };
    let (from, to) = if to_spare {
        ("method ns::Engine::Start", "method ns::Spare::Start")
    } else {
        ("method ns::Spare::Start", "method ns::Engine::Start")
    };
    Case::new(Change::BodyEdit, &[Language::Cpp, Language::Python])
        .file("engines.h", USING_ENGINES_H)
        .file("other.h", USING_OTHER_MAKES_OTHER_H)
        .file("make.h", before)
        .file("use.cc", CLOSED_BRANCH_USE_CC)
        .file("noise.py", UNTYPED_PYTHON_START_CALLS.as_str())
        .write("make.h", after)
        .edge_before("function ns::Run", "calls", from)
        .no_edge_before("function ns::Run", "calls", "method other::Other::Start")
        .edge_after("function ns::Run", "calls", to)
        .no_edge_after("function ns::Run", "calls", from)
        .no_edge_after("function ns::Run", "calls", "method other::Other::Start")
}

pub fn cpp_auto_local_after_a_closed_branch_follows_its_function_s_new_return_type() -> Case {
    cpp_auto_local_after_a_closed_branch_follows_its_function(true)
}

pub fn cpp_auto_local_after_a_closed_branch_follows_its_function_s_old_return_type() -> Case {
    cpp_auto_local_after_a_closed_branch_follows_its_function(false)
}

// ----- a base reached directly and through another base (#2533, #2628) -----

const SHARED_B1_H: &str = "#include \"ab.h\"\nnamespace ns {\nclass B1 {\n protected:\n  Alpha* item_;\n};\n}  // namespace ns\n";
const SHARED_B2_ALONE_H: &str =
    "#include \"b1.h\"\nnamespace ns {\nclass B2 {\n public:\n  int b2_;\n};\n}  // namespace ns\n";
const SHARED_B2_DERIVED_H: &str = "#include \"b1.h\"\nnamespace ns {\nclass B2 : public B1 {\n public:\n  int b2_;\n};\n}  // namespace ns\n";
const SHARED_HOLDER_H: &str = "#include \"b1.h\"\n#include \"b2.h\"\nnamespace ns {\nclass Holder : public B1, public B2 {\n public:\n  void Run();\n};\n}  // namespace ns\n";

/// `Holder` derives from `B1` and `B2`, written in that order; `B2` comes
/// to derive from `B1` too (or no longer does), which makes `item_`
/// ambiguous in C++ (two `B1` subobjects), among more parked `Touch` calls
/// than one tail retries: the unchanged caller follows, as on a fresh
/// index.
fn cpp_second_base_derives_from_the_first(derives: bool) -> Case {
    let (before, after) = if derives {
        (SHARED_B2_ALONE_H, SHARED_B2_DERIVED_H)
    } else {
        (SHARED_B2_DERIVED_H, SHARED_B2_ALONE_H)
    };
    let caller = "method ns::Holder::Run";
    let touch = "method ns::Alpha::Touch";
    let case = Case::new(Change::EditHeritage, &[Language::Cpp, Language::Python])
        .file("ab.h", BASES_AB_H)
        .file("b1.h", SHARED_B1_H)
        .file("b2.h", before)
        .file("h.h", SHARED_HOLDER_H)
        .file("run.cc", BASES_RUN_CC)
        .file("noise.py", UNTYPED_PYTHON_TOUCH_CALLS.as_str())
        .write("b2.h", after);
    if derives {
        case.edge_before(caller, "calls", touch)
            .no_edge_after(caller, "calls", touch)
    } else {
        case.no_edge_before(caller, "calls", touch)
            .edge_after(caller, "calls", touch)
    }
}

pub fn cpp_second_base_comes_to_derive_from_the_first_base_of_a_member() -> Case {
    cpp_second_base_derives_from_the_first(true)
}

pub fn cpp_second_base_no_longer_derives_from_the_first_base_of_a_member() -> Case {
    cpp_second_base_derives_from_the_first(false)
}

// ----- an include change that leaves, or changes, what a header reaches (#2533) -----

/// Two `ns::Holder`s with an `item_` of their own class (`a/alpha_holder.h`
/// `Alpha*`, `b/beta_holder.h` `Beta*`), and the caller's method, whose file
/// includes `top.h`.
const REACH_ALPHA_HOLDER_H: &str = INCLUDED_A_HOLDER_H;
const REACH_BETA_HOLDER_H: &str = INCLUDED_B_HOLDER_H;
const REACH_IMPL_CC: &str = "#include \"top.h\"\nnamespace ns {\nvoid Holder::Run() {\n  item_->Touch();\n}\n}  // namespace ns\n";
const REACH_MID_H: &str = "#include \"a/alpha_holder.h\"\n";
const REACH_MID_NOTHING_H: &str = "// nothing\n";
const REACH_MID_ELSEWHERE_H: &str = "#include \"zz/alpha_holder.h\"\n";
const REACH_TOP_BOTH_H: &str = "#include \"a/alpha_holder.h\"\n#include \"mid.h\"\n";
const REACH_TOP_MID_H: &str = "#include \"mid.h\"\n";
const REACH_TOP_A_H: &str = "#include \"a.h\"\n";
const REACH_A_H: &str = "#include \"a/alpha_holder.h\"\n";
const REACH_TOP_ELSEWHERE_H: &str = "#include \"zz/alpha_holder.h\"\n";

/// `ns::Holder::Run` reads the `ns::Holder` its file reaches through
/// `top.h`, and neither when it reaches none (their members' types
/// differ): `files` are written from their first text to their second in
/// one sync, and `reached` tells whether `a/alpha_holder.h` is reached
/// before and after.
fn cpp_namesake_reach(
    files: &[(&'static str, &'static str, &'static str)],
    reached: (bool, bool),
) -> Case {
    cpp_namesake_reach_in(
        Case::new(Change::AddImportTarget, &[Language::Cpp]),
        files,
        reached,
    )
}

fn cpp_namesake_reach_in(
    case: Case,
    files: &[(&'static str, &'static str, &'static str)],
    reached: (bool, bool),
) -> Case {
    let mut case = case
        .file("a/alpha_holder.h", REACH_ALPHA_HOLDER_H)
        .file("b/beta_holder.h", REACH_BETA_HOLDER_H)
        .file("a.h", REACH_A_H)
        .file("impl.cc", REACH_IMPL_CC);
    for &(path, before, _) in files {
        case = case.file(path, before);
    }
    for &(path, _, after) in files {
        case = case.write(path, after);
    }
    let caller = "method ns::Holder::Run";
    case = case
        .no_edge_before(caller, "calls", "method ns::Beta::Touch")
        .no_edge_after(caller, "calls", "method ns::Beta::Touch");
    case = if reached.0 {
        case.edge_before(caller, "calls", "method ns::Alpha::Touch")
    } else {
        case.no_edge_before(caller, "calls", "method ns::Alpha::Touch")
    };
    if reached.1 {
        case.edge_after(caller, "calls", "method ns::Alpha::Touch")
    } else {
        case.no_edge_after(caller, "calls", "method ns::Alpha::Touch")
    }
}

/// `top.h` drops its include of `a/alpha_holder.h`, which it still reaches
/// through `mid.h`: the call reads the same declaration.
pub fn cpp_header_drops_an_include_it_still_reaches_through_another() -> Case {
    cpp_namesake_reach(
        &[
            ("mid.h", REACH_MID_H, REACH_MID_H),
            ("top.h", REACH_TOP_BOTH_H, REACH_TOP_MID_H),
        ],
        (true, true),
    )
}

pub fn cpp_header_takes_back_an_include_it_reaches_through_another() -> Case {
    cpp_namesake_reach(
        &[
            ("mid.h", REACH_MID_H, REACH_MID_H),
            ("top.h", REACH_TOP_MID_H, REACH_TOP_BOTH_H),
        ],
        (true, true),
    )
}

/// `top.h` and `mid.h` both drop their include of `a/alpha_holder.h` in
/// one sync: the call reaches neither declaration any more.
pub fn cpp_two_headers_drop_the_include_of_a_namesake_header_in_one_sync() -> Case {
    cpp_namesake_reach(
        &[
            ("mid.h", REACH_MID_H, REACH_MID_NOTHING_H),
            ("top.h", REACH_TOP_BOTH_H, REACH_TOP_MID_H),
        ],
        (true, false),
    )
}

pub fn cpp_two_headers_take_back_the_include_of_a_namesake_header_in_one_sync() -> Case {
    cpp_namesake_reach(
        &[
            ("mid.h", REACH_MID_NOTHING_H, REACH_MID_H),
            ("top.h", REACH_TOP_MID_H, REACH_TOP_BOTH_H),
        ],
        (false, true),
    )
}

/// `top.h` drops its include of `a/alpha_holder.h`, which `mid.h`'s
/// `#include "zz/alpha_holder.h"` spells by its name but does not include
/// (the graph links it by its path's name, the include walk does not): the
/// call reaches neither declaration any more.
pub fn cpp_header_drops_an_include_another_spells_under_another_folder() -> Case {
    cpp_namesake_reach(
        &[
            ("mid.h", REACH_MID_ELSEWHERE_H, REACH_MID_ELSEWHERE_H),
            ("top.h", REACH_TOP_BOTH_H, REACH_TOP_MID_H),
        ],
        (true, false),
    )
}

pub fn cpp_header_takes_back_an_include_another_spells_under_another_folder() -> Case {
    cpp_namesake_reach(
        &[
            ("mid.h", REACH_MID_ELSEWHERE_H, REACH_MID_ELSEWHERE_H),
            ("top.h", REACH_TOP_MID_H, REACH_TOP_BOTH_H),
        ],
        (false, true),
    )
}

/// `top.h`'s include of `a.h`, which includes `a/alpha_holder.h`, gives
/// way to `#include "zz/alpha_holder.h"`, which spells that header's name
/// under a folder holding no such file: the call reaches neither
/// declaration any more.
pub fn cpp_include_spelling_a_namesake_header_s_name_replaces_the_one_reaching_it() -> Case {
    cpp_namesake_reach(
        &[("top.h", REACH_TOP_A_H, REACH_TOP_ELSEWHERE_H)],
        (true, false),
    )
}

pub fn cpp_include_reaching_a_namesake_header_replaces_one_spelling_its_name() -> Case {
    cpp_namesake_reach(
        &[("top.h", REACH_TOP_ELSEWHERE_H, REACH_TOP_A_H)],
        (false, true),
    )
}

/// [`cpp_namesake_reach`] among more parked `Touch` calls than one tail
/// retries: the call is re-resolved at its site.
fn cpp_namesake_reach_past_the_tail_ceiling(
    files: &[(&'static str, &'static str, &'static str)],
    reached: (bool, bool),
) -> Case {
    cpp_namesake_reach_in(
        Case::new(Change::AddImportTarget, &[Language::Cpp, Language::Python])
            .file("noise.py", UNTYPED_PYTHON_TOUCH_CALLS.as_str()),
        files,
        reached,
    )
}

const REACH_TOP_OF_MID_H: &str = "#include \"mid.h\"\n";
const REACH_MID_OF_TOP_H: &str = "#include \"top.h\"\n";
const REACH_TOP_OF_MID_AND_A_H: &str = "#include \"mid.h\"\n#include \"a/alpha_holder.h\"\n";
const REACH_MID_OF_TOP_AND_A_H: &str = "#include \"top.h\"\n#include \"a/alpha_holder.h\"\n";

/// `top.h` and `mid.h`, which include each other, both come to include
/// `a/alpha_holder.h` in one sync: the call, parked among more `Touch`
/// calls than one tail retries, now reads that declaration. Each header
/// reaches it after the sync through the other's new include too, so
/// neither reached it on both sides.
pub fn cpp_headers_including_each_other_come_to_include_a_namesake_header() -> Case {
    cpp_namesake_reach_past_the_tail_ceiling(
        &[
            ("mid.h", REACH_MID_OF_TOP_H, REACH_MID_OF_TOP_AND_A_H),
            ("top.h", REACH_TOP_OF_MID_H, REACH_TOP_OF_MID_AND_A_H),
        ],
        (false, true),
    )
}

pub fn cpp_headers_including_each_other_drop_the_include_of_a_namesake_header() -> Case {
    cpp_namesake_reach_past_the_tail_ceiling(
        &[
            ("mid.h", REACH_MID_OF_TOP_AND_A_H, REACH_MID_OF_TOP_H),
            ("top.h", REACH_TOP_OF_MID_AND_A_H, REACH_TOP_OF_MID_H),
        ],
        (true, false),
    )
}

// ----- a middle header's include picks a namesake class, past the tail ceiling (#2533) -----

/// [`cpp_middle_include_switches_the_namesake_class_a_member_call_reads`]
/// among more parked `Touch` calls than one tail retries.
pub fn cpp_middle_include_switches_the_namesake_class_past_the_tail_ceiling() -> Case {
    cpp_middle_include_moves_a_member_call_past_the_tail_ceiling(
        MID_INCLUDES_A_H,
        MID_INCLUDES_B_H,
        Some("method ns::Alpha::Touch"),
        Some("method ns::Beta::Touch"),
    )
}

pub fn cpp_middle_include_switches_back_the_namesake_class_past_the_tail_ceiling() -> Case {
    cpp_middle_include_moves_a_member_call_past_the_tail_ceiling(
        MID_INCLUDES_B_H,
        MID_INCLUDES_A_H,
        Some("method ns::Beta::Touch"),
        Some("method ns::Alpha::Touch"),
    )
}

/// The middle header gains the include, and the parked call reads the
/// included declaration.
pub fn cpp_middle_include_comes_to_pick_a_namesake_class_past_the_tail_ceiling() -> Case {
    cpp_middle_include_moves_a_member_call_past_the_tail_ceiling(
        MID_INCLUDES_NOTHING_H,
        MID_INCLUDES_A_H,
        None,
        Some("method ns::Alpha::Touch"),
    )
}

pub fn cpp_middle_include_goes_from_a_namesake_class_past_the_tail_ceiling() -> Case {
    cpp_middle_include_moves_a_member_call_past_the_tail_ceiling(
        MID_INCLUDES_A_H,
        MID_INCLUDES_NOTHING_H,
        Some("method ns::Alpha::Touch"),
        None,
    )
}

// ----- a header coming beside an include takes it from a namesake class (#2533) -----

/// `src/mid.h`'s `#include "holder.h"` names its own folder's
/// `holder.h` when there is one, else the project root's, which declares one
/// of two `ns::Holder`s; the caller's file includes `src/mid.h`.
const BESIDE_MID_H: &str = "#include \"holder.h\"\n";
const BESIDE_IMPL_CC: &str = "#include \"src/mid.h\"\nnamespace ns {\nvoid Holder::Run() {\n  item_->Touch();\n}\n}  // namespace ns\n";
const BESIDE_HOLDER_H: &str = "// beside mid.h\n";

/// A `holder.h` comes beside `src/mid.h`, which now includes it rather
/// than the root's: the caller reads neither declaration any more. The
/// include's spelling is unchanged; the file it names moved folder.
pub fn cpp_header_coming_beside_an_include_takes_it_from_a_namesake_class() -> Case {
    Case::new(Change::AddImportTarget, &[Language::Cpp, Language::Python])
        .file("holder.h", INCLUDED_A_HOLDER_H)
        .file("b/holder.h", INCLUDED_B_HOLDER_H)
        .file("src/mid.h", BESIDE_MID_H)
        .file("impl.cc", BESIDE_IMPL_CC)
        .file("noise.py", UNTYPED_PYTHON_TOUCH_CALLS.as_str())
        .write("src/holder.h", BESIDE_HOLDER_H)
        .edge_before("method ns::Holder::Run", "calls", "method ns::Alpha::Touch")
        .no_edge_after("method ns::Holder::Run", "calls", "method ns::Alpha::Touch")
        .no_edge_after("method ns::Holder::Run", "calls", "method ns::Beta::Touch")
}

/// [`cpp_header_coming_beside_an_include_takes_it_from_a_namesake_class`]
/// the other way: the header beside `src/mid.h` goes, its include names the
/// root's `holder.h` again, and the call, parked among more `Touch` calls
/// than one tail retries, reads that declaration.
pub fn cpp_header_going_from_beside_an_include_gives_it_back_to_a_namesake_class() -> Case {
    Case::new(
        Change::DeleteImportedModule,
        &[Language::Cpp, Language::Python],
    )
    .file("holder.h", INCLUDED_A_HOLDER_H)
    .file("b/holder.h", INCLUDED_B_HOLDER_H)
    .file("src/mid.h", BESIDE_MID_H)
    .file("src/holder.h", BESIDE_HOLDER_H)
    .file("impl.cc", BESIDE_IMPL_CC)
    .file("noise.py", UNTYPED_PYTHON_TOUCH_CALLS.as_str())
    .remove("src/holder.h")
    .no_edge_before("method ns::Holder::Run", "calls", "method ns::Alpha::Touch")
    .no_edge_before("method ns::Holder::Run", "calls", "method ns::Beta::Touch")
    .edge_after("method ns::Holder::Run", "calls", "method ns::Alpha::Touch")
}
