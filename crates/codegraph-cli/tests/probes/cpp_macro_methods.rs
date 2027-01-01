//! C++ methods from the file's own macros (upstream #2605,
//! `cpp-macro-defined-methods` at v1.6.4). Each group keeps the upstream
//! fixture lines so a call can be checked against the invocation itself.

use super::cpp_receivers::{Expect, Files, Shape, index};
use super::support::Graph;

fn methods(graph: &Graph, file: &str) -> Vec<String> {
    let mut methods: Vec<_> = graph
        .nodes
        .iter()
        .filter(|n| n.kind == "method" && n.file_path == file)
        .map(|n| format!("{}:{}", n.qualified_name, n.start_line))
        .collect();
    methods.sort();
    methods
}

const DESCRIPTOR: Files<'static> = &[
    (
        "src/descriptor.h",
        r#"namespace google {
namespace protobuf {
class FieldDescriptor;
class Descriptor {
 public:
  absl::string_view name() const;
  absl::string_view full_name() const;
  int field_count() const;
  const FieldDescriptor* field(int index) const;
  const Descriptor* containing_type() const;
 private:
  int field_count_;
  const FieldDescriptor* fields_;
  const Descriptor* containing_type_;
};
class FieldDescriptor {
 public:
  int number() const;
  const Descriptor* containing_type() const;
 private:
  int number_;
  const Descriptor* containing_type_;
};

#define PROTOBUF_DEFINE_ACCESSOR(CLASS, FIELD, TYPE) \
  inline TYPE CLASS::FIELD() const { return FIELD##_; }

// Name and full name are stored in a single array to save space.
#define PROTOBUF_DEFINE_NAME_ACCESSOR(CLASS)                                 \
  inline absl::string_view CLASS::name() const { return all_names_.name(); } \
  inline absl::string_view CLASS::full_name() const {                        \
    return all_names_.full_name();                                           \
  }

#define PROTOBUF_DEFINE_ARRAY_ACCESSOR(CLASS, FIELD, TYPE) \
  inline TYPE CLASS::FIELD(int index) const {              \
    return FIELD##s_ + index;                              \
  }

PROTOBUF_DEFINE_NAME_ACCESSOR(Descriptor)
PROTOBUF_DEFINE_ACCESSOR(Descriptor, field_count, int)
PROTOBUF_DEFINE_ARRAY_ACCESSOR(Descriptor, field, const FieldDescriptor*)
PROTOBUF_DEFINE_ACCESSOR(Descriptor, containing_type,
                         const Descriptor*)
PROTOBUF_DEFINE_ACCESSOR(FieldDescriptor, number, int)
PROTOBUF_DEFINE_ACCESSOR(FieldDescriptor, containing_type, const Descriptor*)

#undef PROTOBUF_DEFINE_ACCESSOR
}  // namespace protobuf
}  // namespace google
"#,
    ),
    (
        "src/legacy.h",
        r#"namespace legacy {
class Descriptor {
 public:
  absl::string_view full_name() const { return ""; }
};
}  // namespace legacy
"#,
    ),
    (
        "src/printer.cc",
        r#"#include "src/legacy.h"
#include "src/descriptor.h"
namespace google {
namespace protobuf {
int Number(const FieldDescriptor* field) { return field->number(); }
int Count(const Descriptor& d) { return d.field_count(); }
absl::string_view Owner(const FieldDescriptor* field) { return field->containing_type()->full_name(); }
int First(const Descriptor* d) { return d->field(0)->number(); }
absl::string_view Parent(const FieldDescriptor* field) {
  auto parent = field->containing_type();
  return parent->full_name();
}
}  // namespace protobuf
}  // namespace google
"#,
    ),
];

const REFLECTION: Files<'static> = &[
    (
        "src/reflection.h",
        r#"class Reflection {
 public:
  int GetInt32(int index) const;
  void SetInt32(int index, int value) const;
  bool GetBool(int index) const;
  void SetBool(int index, bool value) const;
};
"#,
    ),
    (
        "src/reflection.cc",
        r#"#include "src/reflection.h"
#define DEFINE_PRIMITIVE_ACCESSORS(TYPENAME, TYPE)          \
  TYPE Reflection::Get##TYPENAME(int index) const {         \
    return TYPE();                                          \
  }                                                         \
  void Reflection::Set##TYPENAME(int index, TYPE value) const {}

DEFINE_PRIMITIVE_ACCESSORS(Int32, int)
DEFINE_PRIMITIVE_ACCESSORS(Bool, bool)
#undef DEFINE_PRIMITIVE_ACCESSORS
namespace {
class Local {
 public:
  int Get() const;
};
#define DEFINE_LOCAL_GET(C) inline int C::Get() const { return 1; }
DEFINE_LOCAL_GET(Local)
}  // namespace
"#,
    ),
    (
        "src/use.cc",
        r#"#include "src/reflection.h"
int Read(const Reflection& r) { r.SetBool(0, true); return r.GetInt32(1); }
"#,
    ),
];

const OVERLOAD: Files<'static> = &[
    (
        "src/getter.h",
        r#"class Getter {
 public:
  int Get(int index) const;
  int Get(const char* key) const;
};
#define DEFINE_GET(PARAM) \
  inline int Getter::Get(PARAM) const { return 0; }
DEFINE_GET(int index)
// Between two invocations, another class deletes a method of the same name.
class Blocked {
 public:
  int Get(double value) = delete;
};
DEFINE_GET(const char* key)
"#,
    ),
    (
        "src/use.cc",
        r#"#include "src/getter.h"
int ByKey(const Getter& g) { return g.Get("key"); }
int ByIndex(const Getter& g) { return g.Get(1); }
"#,
    ),
];

const SPECIALIZATION: Files<'static> = &[
    (
        "src/wire.h",
        r#"class Wire {
 public:
  template <typename T, int Kind> static bool Read(T* value);
};
#define READ_PRIMITIVE(CPPTYPE, KIND) \
  template <> inline bool Wire::Read<CPPTYPE, KIND>(CPPTYPE* value) { return true; }
READ_PRIMITIVE(int, 1)
READ_PRIMITIVE(double, 2)
"#,
    ),
    (
        "src/use.cc",
        r#"#include "src/wire.h"
bool Use(int* value) { return Wire::Read<int, 1>(value); }
"#,
    ),
];

const OTHER: Files<'static> = &[(
    "src/other.h",
    r#"class Widget {
 public:
  Widget();
  void Draw() const;
  void Paint() const;
  int Size() const;
  static void Log(int x);
};
/*
#define COMMENTED(C) inline void C::Draw() const {}
*/
#define DEFINE_DRAW(C) inline void C::Draw() const {}
#define DEFINE_CTOR(C) inline C::C() {}
#define DEFINE_FREE(NAME) inline void NAME##_fn() {}
#define CALL_LOG(x) Widget::Log(x);
#define DECLARE_SIZE(C) int C::Size() const;
COMMENTED(Widget)
DEFINE_CTOR(Widget)
DEFINE_FREE(widget)
DECLARE_SIZE(Widget)
inline void Use() {
  DEFINE_DRAW(Widget)
  CALL_LOG(1)
}
struct Holder {
  DEFINE_DRAW(Widget)
};
#undef DEFINE_DRAW
DEFINE_DRAW(Widget)
#define DEFINE_DRAW(C) inline void C::Paint() const {}
DEFINE_DRAW(Widget)
"#,
)];

const SMALL: Files<'static> = &[(
    "d.cc",
    r#"class FieldDescriptor {
 public:
  int number() const;
  int type() const;
 private:
  int number_;
  int type_;
};
#define PROTOBUF_DEFINE_ACCESSOR(CLASS, FIELD, TYPE) \
  TYPE CLASS::FIELD() const { return FIELD##_; }
PROTOBUF_DEFINE_ACCESSOR(FieldDescriptor, number, int)
PROTOBUF_DEFINE_ACCESSOR(FieldDescriptor, type, int)
void use(const FieldDescriptor* f) { f->number(); }
"#,
)];

#[test]
fn protobuf_accessors_link_from_an_unchanged_caller() {
    let indexed = index(&[SMALL]);
    let mut e = Expect::new(&indexed);
    e.same(
        "local accessors",
        methods(e.graph, "d.cc"),
        &["FieldDescriptor::number:11", "FieldDescriptor::type:12"],
    );
    e.calls("use", &["FieldDescriptor::number"]);
    e.done();
}

#[test]
fn descriptor_accessors_and_calls_through_their_written_returns() {
    let indexed = index(&[DESCRIPTOR]);
    let mut e = Expect::new(&indexed);
    e.same(
        "descriptor methods",
        methods(e.graph, "src/descriptor.h"),
        &[
            "google::protobuf::Descriptor::containing_type:43",
            "google::protobuf::Descriptor::field:42",
            "google::protobuf::Descriptor::field_count:41",
            "google::protobuf::Descriptor::full_name:40",
            "google::protobuf::Descriptor::name:40",
            "google::protobuf::FieldDescriptor::containing_type:46",
            "google::protobuf::FieldDescriptor::number:45",
        ],
    );
    e.calls(
        "google::protobuf::Number",
        &["google::protobuf::FieldDescriptor::number"],
    );
    e.calls(
        "google::protobuf::Count",
        &["google::protobuf::Descriptor::field_count"],
    );
    for caller in ["google::protobuf::Owner", "google::protobuf::Parent"] {
        e.calls(
            caller,
            &[
                "google::protobuf::Descriptor::full_name",
                "google::protobuf::FieldDescriptor::containing_type",
            ],
        );
    }
    e.calls(
        "google::protobuf::First",
        &[
            "google::protobuf::Descriptor::field",
            "google::protobuf::FieldDescriptor::number",
        ],
    );
    e.done();

    let graph = indexed.graph();
    let number = "method google::protobuf::FieldDescriptor::number";
    graph.assert_edge("file:src/descriptor.h", "contains", number, None);
    graph.assert_edge(
        "class google::protobuf::FieldDescriptor",
        "contains",
        number,
        None,
    );
    let node = graph.nodes_matching(number)[0];
    assert_eq!(
        node.signature.as_deref(),
        Some("inline int FieldDescriptor::number() const")
    );
    assert_eq!(node.return_type, None);
    assert_eq!(
        graph.nodes_matching("method google::protobuf::FieldDescriptor::containing_type")[0]
            .return_type
            .as_deref(),
        Some("Descriptor")
    );
    assert_eq!(
        graph.nodes_matching("method google::protobuf::Descriptor::containing_type")[0].end_line,
        44
    );
}

#[test]
fn a_source_can_paste_names_for_a_class_declared_in_a_header() {
    let indexed = index(&[REFLECTION]);
    let mut e = Expect::new(&indexed);
    e.same(
        "reflection",
        methods(e.graph, "src/reflection.cc"),
        &[
            "Local::Get:17",
            "Reflection::GetBool:9",
            "Reflection::GetInt32:8",
            "Reflection::SetBool:9",
            "Reflection::SetInt32:8",
        ],
    );
    e.calls("Read", &["Reflection::GetInt32", "Reflection::SetBool"]);
    e.done();
}

#[test]
fn overloads_keep_their_own_parameters_on_the_invocation_lines() {
    let indexed = index(&[OVERLOAD]);
    let graph = indexed.graph();
    for (line, parameter) in [(8, "int index"), (14, "const char* key")] {
        let ns = graph.nodes_matching(&format!("method Getter::Get @src/getter.h:{line}"));
        assert_eq!(ns.len(), 1, "line {line}: {}", graph.report());
        assert_eq!(
            ns[0].signature.as_ref(),
            Some(&format!("inline int Getter::Get({parameter}) const"))
        );
    }
}

#[test]
#[ignore = "B-C09: overload choice by argument type and exclusion of deleted declarations"]
fn a_namesake_delete_never_disqualifies_a_macro_defined_overload() {
    let indexed = index(&[OVERLOAD]);
    for (caller, line, other) in [("ByKey", 14, 8), ("ByIndex", 8, 14)] {
        indexed.graph().assert_edge(
            caller,
            "calls",
            &format!("Getter::Get @src/getter.h:{line}"),
            None,
        );
        indexed.graph().assert_no_edge(
            caller,
            "calls",
            &format!("Getter::Get @src/getter.h:{other}"),
        );
    }
}

#[test]
fn a_specialization_keeps_its_template_arguments_only_in_the_signature() {
    let indexed = index(&[SPECIALIZATION]);
    let mut e = Expect::new(&indexed);
    e.same(
        "wire",
        methods(e.graph, "src/wire.h"),
        &["Wire::Read:7", "Wire::Read:8"],
    );
    e.calls("Use", &["Wire::Read"]);
    e.done();
    let n = indexed.graph().nodes_matching("Wire::Read @src/wire.h:7")[0];
    assert_eq!(
        n.signature.as_deref(),
        Some("template <> inline bool Wire::Read<int, 1>(int* value)")
    );
}

#[test]
fn only_the_live_definition_at_namespace_scope_counts() {
    let indexed = index(&[OTHER]);
    assert_eq!(
        methods(indexed.graph(), "src/other.h"),
        ["Widget::Paint:31", "Widget::Widget:3"]
    );
}

#[test]
fn a_header_cannot_supply_a_different_files_macro() {
    let indexed = index(&[&[
        (
            "src/a.h",
            "class Box { public: void f(); };\n#define DEFINE(C) void C::f() {}\n",
        ),
        ("src/a.cc", "#include \"a.h\"\nDEFINE(Box)\n"),
    ]]);
    assert!(methods(indexed.graph(), "src/a.cc").is_empty());
    assert!(methods(indexed.graph(), "src/a.h").is_empty());
}

#[test]
fn a_member_call_chooses_the_macro_overload_of_the_right_arity() {
    let indexed = index(&[&[
        (
            "src/store.h",
            r#"class Table {
 public:
  void put(int);
  void put(int,int);
};
#define SINGLE(C) void C::put(int key) {}
#define PAIR(C) void C::put(int key, int value) {}
SINGLE(Table)
PAIR(Table)
"#,
        ),
        (
            "src/store.cc",
            r#"#include "store.h"
struct State {
  Table table;
};
void one(State& s) { s.table.put(1); }
void two(State& s) { s.table.put(1, 2); }
"#,
        ),
    ]]);
    for (caller, line, other) in [("one", 8, 9), ("two", 9, 8)] {
        indexed.graph().assert_edge(
            caller,
            "calls",
            &format!("Table::put @src/store.h:{line}"),
            None,
        );
        indexed.graph().assert_no_edge(
            caller,
            "calls",
            &format!("Table::put @src/store.h:{other}"),
        );
    }
}

#[test]
fn a_namespace_alias_keeps_the_macro_overloads_parameter_lists() {
    let indexed = index(&[&[
        (
            "src/store.h",
            r#"namespace store {
class Table {};
#define SINGLE(C) void C::write(int key) {}
#define PAIR(C) void C::write(int key, int value) {}
SINGLE(Table)
PAIR(Table)
}
"#,
        ),
        (
            "src/store.cc",
            r#"#include "store.h"
namespace s = store;
void one() { s::Table::write(1); }
void two() { s::Table::write(1, 2); }
"#,
        ),
    ]]);
    for (caller, line, other) in [("one", 5, 6), ("two", 6, 5)] {
        indexed.graph().assert_edge(
            caller,
            "calls",
            &format!("store::Table::write @src/store.h:{line}"),
            None,
        );
        indexed.graph().assert_no_edge(
            caller,
            "calls",
            &format!("store::Table::write @src/store.h:{other}"),
        );
    }
}

#[test]
fn an_untyped_call_keeps_its_existing_target_and_confidence() {
    let indexed = index(&[&[
        (
            "google/protobuf/use.cc",
            r#"#include "descriptor.h"
#include "unknown_field_set.h"
namespace google::protobuf {
template<class Message>
int unknown_size(const Message& message) {
  return message.unknown_fields().field_count();
}
int read_existing(const FieldDescriptor** value_field) {
  return (*value_field)->type();
}
template<class ServiceList>
const char* pending_service(const ServiceList& services) {
  for (const auto& service : services) {
    return service.name();
  }
  return nullptr;
}
int measured(const Descriptor& descriptor) {
  return descriptor.field_count();
}
const char* direct(const ServiceDescriptor& service) {
  return service.name();
}
}
"#,
        ),
        (
            "google/protobuf/unknown_field_set.h",
            r#"#pragma once
namespace google::protobuf {
struct UnknownFieldSet {
  int field_count() const { return 7; }
};
struct FieldDescriptor {
  int type() const { return 5; }
};
}
"#,
        ),
        (
            "google/protobuf/descriptor.h",
            r#"#pragma once
namespace google::protobuf {
struct Descriptor { int field_count() const; };
struct EnumValueDescriptor { int type() const; };
struct ServiceDescriptor { const char *name() const; };
#define ACCESS(C, T, M) inline T C::M() const { return {}; }
ACCESS(Descriptor, int, field_count)
ACCESS(EnumValueDescriptor, int, type)
ACCESS(ServiceDescriptor, const char *, name)
}
"#,
        ),
    ]]);
    let mut e = Expect::new(&indexed);
    for (caller, target) in [
        (
            "google::protobuf::unknown_size",
            "google::protobuf::UnknownFieldSet::field_count exact-match@0.9",
        ),
        (
            "google::protobuf::read_existing",
            "google::protobuf::FieldDescriptor::type exact-match@0.9",
        ),
        (
            "google::protobuf::measured",
            "google::protobuf::Descriptor::field_count instance-method@0.9",
        ),
        (
            "google::protobuf::direct",
            "google::protobuf::ServiceDescriptor::name instance-method@0.9",
        ),
    ] {
        e.shaped(caller, Shape::ResolvedAt, &[target]);
    }
    e.calls("google::protobuf::pending_service", &[]);
    e.done();
}

#[test]
fn receiver_words_and_capitalization_are_no_macro_owner() {
    let indexed = index(&[&[(
        "words.cc",
        r#"#define NAME(C) const char* C::name() const { return "ok"; }
class OneofDescriptor { public: const char* name() const; };
class ServiceDescriptor { public: const char* name() const; };
class Meter { public: int read() const; };
NAME(OneofDescriptor)
NAME(ServiceDescriptor)
#define GET(C) int C::read() const { return 1; }
GET(Meter)
template<typename DescriptorProto>
void parse(const DescriptorProto* message) {
  for (const auto& oneof : message->oneof_decl()) {
    oneof.name();
  }
}
template<typename FileProto>
void database(const FileProto& file) {
  for (const auto& service : file.service()) {
    service.name();
  }
}
template<class List>
void guess(const List& list) {
  for (const auto& meter : list) {
    meter.read();
  }
  for (const auto& current_meter : list) {
    current_meter.read();
  }
}
int real(const Meter& meter) { return meter.read(); }
"#,
    )]]);
    let mut e = Expect::new(&indexed);
    for caller in ["parse", "database", "guess"] {
        e.calls(caller, &[]);
    }
    e.shaped(
        "real",
        Shape::ResolvedAt,
        &["Meter::read instance-method@0.9"],
    );
    e.done();
}

#[test]
fn only_calls_with_an_owner_reach_a_macro_method() {
    let indexed = index(&[&[(
        "owner.cc",
        r#"#define GET(C) int C::read() const { return 7; }
struct Meter {
  int read() const;
  int direct() { return read(); }
  int explicit_this() { return this->read(); }
  template<typename T> int other(T** untyped) { return (*untyped)->read(); }
};
GET(Meter)
struct Child : public Meter {
  int inherited() { return read(); }
};
struct Fixed { static int size(); };
#define FIXED(C) int C::size() { return 0; }
FIXED(Fixed)
int qualified() { return Fixed::size(); }
int through(const Child& child) { return child.read(); }
template<typename T>
int without_type(T* x) { return (*x)->read(); }
template<typename T>
int unknown_chain(T& x) { return x.meter().read(); }
template<typename T> int bare(T t) { return read(t); }
"#,
    )]]);
    let mut e = Expect::new(&indexed);
    for caller in ["bare", "Meter::other", "without_type", "unknown_chain"] {
        e.calls(caller, &[]);
    }
    for caller in [
        "Meter::direct",
        "Meter::explicit_this",
        "Child::inherited",
        "through",
    ] {
        e.calls(caller, &["Meter::read"]);
    }
    e.shaped(
        "qualified",
        Shape::ResolvedAt,
        &["Fixed::size qualified-name@0.95"],
    );
    e.done();
}

/// A method and its owner can both be specialized. Neither a template
/// parameter nor an unmatched argument selects the first specialization.
const SPECIALIZATIONS: &str = r#"#include <cstdint>
namespace proto {
struct Reflection {
  template<class Value> int read() const;
};
#define HANDLE_TYPE(T, VALUE) template<> int Reflection::read<T>() const { return VALUE; }
HANDLE_TYPE(int32_t, 32)
HANDLE_TYPE(int64_t, 64)
HANDLE_TYPE(double, 100)
int explicit_int32(Reflection& reflection) { return reflection.read<int32_t>(); }
int explicit_int64(const Reflection* reflection) { return reflection->read<int64_t>(); }
int explicit_double(Reflection reflection) { return reflection.read<double>(); }
int explicit_unsupported(Reflection reflection) { return reflection.read<float>(); }
template<class T>
int not_deduced(Reflection* reflection) {
  return reflection->read<T>();
}
template<class Other>
int unknown_class(Other* reflection) {
  return reflection->template read<int64_t>();
}
}
namespace proto {
template<class FieldT> int multiline(Reflection* reflection) {
  return reflection
      ->read<FieldT>();
}
template<class T> struct Traits { static int get(); };
#define SPECIALIZE(T) template <> int Traits<T>::get() { return 0; }
SPECIALIZE(int32_t)
SPECIALIZE(int64_t)
int by_owner32() { return Traits<int32_t>::get(); }
int by_owner64() { return Traits<int64_t>::get(); }
template<class Value> int dependent_owner() { return Traits<Value>::get(); }
struct Reader {
  template<class T> int value() const;
  template<class T> int inside() const { return value<T>(); }
};
#define DECLARE(T) template <> int Reader::value<T>() const { return 1; }
DECLARE(int32_t)
DECLARE(int64_t)
struct Descriptor { const char* name() const; };
#define READ_NAME(C) const char* C::name() const { return ""; }
READ_NAME(Descriptor)
template<typename Descriptor>
const char* name_of(const Descriptor* descriptor) {
  return descriptor->name();
}
const char* ordinary(const Descriptor* descriptor) {
  return descriptor->name();
}
}
"#;

#[test]
fn explicit_template_arguments_select_the_matching_expanded_method() {
    let indexed = index(&[&[("template.cpp", SPECIALIZATIONS)]]);
    let graph = indexed.graph();
    let mut e = Expect::new(&indexed);
    for (caller, line) in [
        ("explicit_int32", 7),
        ("explicit_int64", 8),
        ("explicit_double", 9),
    ] {
        graph.assert_edge(
            &format!("proto::{caller}"),
            "calls",
            &format!("proto::Reflection::read @template.cpp:{line}"),
            None,
        );
        e.calls(&format!("proto::{caller}"), &["proto::Reflection::read"]);
    }
    for caller in [
        "explicit_unsupported",
        "not_deduced",
        "multiline",
        "unknown_class",
        "Reader::inside",
    ] {
        e.calls(&format!("proto::{caller}"), &[]);
    }
    e.done();
}

#[test]
fn a_specialized_owner_keeps_its_own_template_arguments() {
    let indexed = index(&[&[("template.cpp", SPECIALIZATIONS)]]);
    for (caller, line) in [("by_owner32", 30), ("by_owner64", 31)] {
        indexed.graph().assert_edge(
            &format!("proto::{caller}"),
            "calls",
            &format!("proto::Traits::get @template.cpp:{line}"),
            None,
        );
    }
    let mut e = Expect::new(&indexed);
    e.calls("proto::dependent_owner", &[]);
    e.done();
}

#[test]
fn a_template_parameter_cannot_supply_the_owner_of_a_generated_method() {
    let indexed = index(&[&[("template.cpp", SPECIALIZATIONS)]]);
    let mut e = Expect::new(&indexed);
    e.calls("proto::name_of", &[]);
    e.calls("proto::ordinary", &["proto::Descriptor::name"]);
    e.done();
}

/// A spelling that normally selects a specialization can name a template
/// parameter in the caller.
#[test]
fn a_dependent_template_argument_is_not_a_concrete_specialization() {
    let src = format!(
        "{SPECIALIZATIONS}
namespace proto {{
template<class int64_t>
int spelling_collision(Reflection& receiver) {{ return receiver.read<int64_t>(); }}
template<typename int32_t>
int owner_collision() {{ return Traits<int32_t>::get(); }}
}}
"
    );
    let indexed = index(&[&[("template.cpp", &src)]]);
    let mut e = Expect::new(&indexed);
    e.calls("proto::spelling_collision", &[]);
    e.calls("proto::owner_collision", &[]);
    e.done();
}

/// The same cached class/member lookup supplies all calls in the file.
/// Only the arguments after the terminal method tell its overload.
#[test]
fn a_generated_getter_leads_to_the_overload_taking_the_terminal_arguments() {
    let indexed = index(&[&[(
        "chain.cc",
        r#"struct Pair { int a, b; };
template<class T, class U> int mix(T, U) { return 0; }

struct Child {
  int DebugString() const { return 0; }
  int DebugString(const char *) const { return 1; }
  int DebugString(Pair, int) const { return 2; }
  int DebugString(int, int, const char *, bool) const { return 4; }
  int Locate(int, int) const { return 2; }
  int Locate() const { return 0; }
  int Print(int, int = 0) const { return 2; }
  int Print(int, const char *) const { return -1; }
  int Conflict(int) const { return 0; }
  int Conflict(double) const { return 1; }
  const Child* next() const { return this; }
};
struct Holder {
  const Child* child(int) const;
  const Child* DebugString(int) const;
  const Child* plain(int) const { return nullptr; }
  int repeat(int i) const {
    return DebugString(i)->DebugString(2, 3, "x", true);
  }
};
#define MAKE_GETTER(M) inline const Child* Holder::M(int) const { return nullptr; }
MAKE_GETTER(child)
MAKE_GETTER(DebugString)
int run(const Holder &h, int i) {
  h.child(i)->DebugString();
  h.child(i)->DebugString("),(");
  h.child(i)->DebugString(Pair{1, 2}, mix<int, int>(3, 4));
  h.child(i)->DebugString(1, mix(2, 3), "/*,*/",
                           /* say ), */ true);
  h.child(i)->next()->DebugString(1, 2, "ok", true);
  h.child(i)->Locate(1, 2);
  h.child(i)->Locate();
  h.child(i)->Print(1);
  h.child(i)->Conflict(i);
  h.child(i)->DebugString(1, 2, "again", true);
  return h.child(i)->DebugString();
}
"#,
    )]]);
    let graph = indexed.graph();
    let mut e = Expect::new(&indexed);
    for (line, target) in [
        (22, "DebugString:8"),
        (29, "DebugString:5"),
        (30, "DebugString:6"),
        (31, "DebugString:7"),
        (32, "DebugString:8"),
        (34, "DebugString:8"),
        (35, "Locate:9"),
        (36, "Locate:10"),
        (37, "Print:11"),
        (38, ""),
        (39, "DebugString:8"),
        (40, "DebugString:5"),
    ] {
        let actual = graph
            .edges
            .iter()
            .filter(|edge| edge.kind == "calls" && edge.line == Some(line))
            .filter_map(|edge| {
                let node = graph.node(&edge.target)?;
                (node.qualified_name.starts_with("Child::") && node.name != "next").then(|| {
                    format!(
                        "{}:{} @{}",
                        node.name,
                        node.start_line,
                        edge.confidence().unwrap_or_default()
                    )
                })
            })
            .collect();
        let expected = format!("{target} @0.85");
        let wanted = [expected.as_str()];
        e.same(
            &format!("chain.cc:{line}"),
            actual,
            if target.is_empty() { &[] } else { &wanted },
        );
    }
    e.done();
}

/// Declaration columns can differ even when the definitions share a line.
#[test]
fn the_chained_overloads_can_share_a_line() {
    let indexed = index(&[&[(
        "same.cc",
        r#"struct Item {
  int read() { return 0; } int read(int) { return 1; }
};
struct Store { Item item(); };
#define VALUE(C) Item C::item() { return {}; }
VALUE(Store)
int one(Store& s) { return s.item().read(1); }
int zero(Store& s) { return s.item().read(); }
"#,
    )]]);
    let graph = indexed.graph();
    let mut items = graph.nodes_matching("method Item::read");
    // The second id carries the same-line column suffix.
    items.sort_by_key(|n| n.id.len());
    assert_eq!(items.len(), 2);
    for (caller, wanted) in [("zero", 0), ("one", 1)] {
        let targets = graph.edges_matching(caller, "calls", "method Item::read");
        assert_eq!(targets.len(), 1, "{}", graph.report());
        assert_eq!(targets[0].target, items[wanted].id, "{caller}");
    }
}

/// A generic lambda may be instantiated for different classes. Inside
/// its body neither a same-named outer parameter nor a receiver-word guess
/// identifies a method. An explicit type and a capture still do.
#[test]
fn a_generic_lambda_hides_the_outer_receivers_type_only_in_its_scope() {
    let indexed = index(&[&[(
        "generic.cc",
        r#"namespace api {
struct Field {
  int full_name() const;
};
struct Message {
  int full_name() const;
};
#define NAME(C, tag) int C::full_name() const {return tag;}
NAME(Field, 1)
NAME(Message, 2)

int probe(Field* field, Message* message) {
  auto maybe = [](const auto* field) {return field->full_name();};
  int a = maybe(field);
  int b = maybe(message);
  return a + b + field->full_name();
}
int known(const Message* msg) {
  auto specific = [](const Message* field) {return field->full_name();};
  return specific(msg);
}
int outer(const Field* field) {
  auto capture = [field]() {return field->full_name();};
  return capture();
}
}

namespace api {
int visit(Field& field) {
  auto visitor = [&](const auto& field)
      -> decltype(field.full_name()) {
    return field.full_name();
  };
  return field.full_name();
}
}
"#,
    )]]);
    let mut e = Expect::new(&indexed);
    e.shaped("api::probe", Shape::LineAt(13), &[]);
    e.shaped(
        "api::probe",
        Shape::LineAt(16),
        &["api::Field::full_name:9 @0.9"],
    );
    e.shaped(
        "api::known",
        Shape::LineAt(19),
        &["api::Message::full_name:10 @0.9"],
    );
    e.shaped(
        "api::outer",
        Shape::LineAt(23),
        &["api::Field::full_name:9 @0.9"],
    );
    e.shaped("api::visit", Shape::LineAt(31), &[]);
    e.shaped("api::visit", Shape::LineAt(32), &[]);
    e.shaped(
        "api::visit",
        Shape::LineAt(34),
        &["api::Field::full_name:9 @0.9"],
    );
    e.done();
}
