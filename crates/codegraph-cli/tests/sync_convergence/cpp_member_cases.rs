//! The C++ cases of the plan's PR-CPP2: what an `auto` local's initializer
//! and a chained call read of the return type another file's function
//! writes (upstream #2532, #2556), and what a call on a data member reads of
//! the class another file declares (#2533, #2626, #2627, #2628, #2731). Each
//! edit is made in one direction and the other, with names outside ASCII,
//! with an alias or an order alone changed, and past the ceiling of the
//! sync's retry by a name's tail. `cases.rs` re-exports them, so `main.rs`
//! registers them in its `matrix!` list like the rest.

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

/// Upstream #2533: only the order of two declarations of the member
/// changes, each under its own preprocessor branch, and the first one
/// read is the member's type.
pub fn cpp_member_declarations_reordered_move_an_unchanged_method() -> Case {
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
