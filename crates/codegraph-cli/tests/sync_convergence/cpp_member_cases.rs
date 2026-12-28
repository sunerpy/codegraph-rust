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
