//! All 12 upstream `override-overload-pairing` cases (#2820), sharing one index.

use super::support::{Graph, NodeRow, Project};

fn pairs(graph: &Graph, owner: &str) -> Vec<String> {
    let label = |n: &NodeRow| {
        let mut parts = n.qualified_name.rsplit("::");
        let name = parts.next().unwrap();
        (
            parts.next().unwrap_or_default().to_owned(),
            format!("{name}:{}", n.start_line),
        )
    };
    let mut edges = Vec::new();
    for edge in &graph.edges {
        if edge.kind != "calls" || edge.metadata["synthesizedBy"] != "interface-impl" {
            continue;
        }
        let (s, t) = (
            graph.node(&edge.source).unwrap(),
            graph.node(&edge.target).unwrap(),
        );
        let (class, method) = label(s);
        if class == owner && s.kind == "method" {
            let (to, target) = label(t);
            edges.push(format!("{class}::{method} -> {to}::{target}"));
        }
    }
    edges.sort();
    edges
}

fn upstream_project() -> Project {
    Project::named("interface-overloads")
        .file("src/main/java/com/example/ExampleService.java", r##"package com.example;

import java.util.List;

interface ExampleService {
    Object putTairValue(String tairKey);

    Object putTairValue(List<String> tairKey, double count);
}
"##)
        .file("src/main/java/com/example/ExampleServiceImpl.java", r##"package com.example;

import java.util.List;

class ExampleServiceImpl implements ExampleService {
    @Override
    public Object putTairValue(String tairKey) {
        return null;
    }

    @Override
    public Object putTairValue(List<String> tairKey, double count) {
        return null;
    }
}
"##)
        .file("src/main/java/com/example/Shapes.java", r##"package com.example;

import java.util.List;

// One parameter each, told apart by type; \`final\` and annotations aside.
interface Slots {
    void put(String key);
    void put(int index);
}

class ArraySlots implements Slots {
    public void put(@Deprecated final String key) {}
    public void put(int index) {}
}

// A subclass overriding one overload of its base.
class Base {
    void draw(int x) {}
    void draw(String label) {}
}

class Sub extends Base {
    @Override
    void draw(int x) {}
}

// An implementation with an overload of its own.
interface Logger {
    void log(String msg);
}

class FileLogger implements Logger {
    public void log(String msg) {}
    public void log(String msg, int level) {}
}

// Written another way but the same types: qualified, varargs as an array,
// a C-style array, a raw type.
interface Codec {
    void write(java.util.List<String> lines);
    void write(String... parts);
    void write(int[] data, int length);
    void write(List<Integer> codes, String sep);
}

class CodecImpl implements Codec {
    public void write(List<String> lines) {}
    public void write(String[] parts) {}
    public void write(int data[], int length) {}
    public void write(List codes, String sep) {}
}

// Generic methods: a type parameter can be any type.
interface Mapper {
    <T> T map(Class<T> type);
    Object map(String name);
}

class ReflectMapper implements Mapper {
    public <U> U map(Class<U> type) { return null; }
    public Object map(String name) { return null; }
}

// One method on each side: linked as before, whatever its parameters.
interface Single {
    void only(int x);
}

class SingleImpl implements Single {
    public void only(long x) {}
}

// A Java interface a Kotlin class implements: the count decides.
interface Sink {
    void accept(int x);
    void accept(String s, int n);
}

// A method's own type parameter stands in for no concrete type of its base:
// the generic appendTo overrides only the generic one.
class Appender {
    <A extends Appendable> A appendTo(A appendable, java.util.Iterator<?> parts) { return appendable; }
    StringBuilder appendTo(StringBuilder builder, java.util.Iterator<?> parts) { return builder; }
}

class SkippingAppender extends Appender {
    @Override
    <A extends Appendable> A appendTo(A appendable, java.util.Iterator<?> parts) { return appendable; }
}
"##)
        .file("src/main/kotlin/com/example/Repos.kt", r##"package com.example

interface Repository<T> {
    fun save(entity: T)
    fun save(entities: List<T>, flush: Boolean)
}

class UserRepository : Repository<String> {
    override fun save(entity: String) {}
    fun save(entities: Map<String, Int>) {}
    override fun save(entities: List<String>, flush: Boolean) {}
}

interface Cache {
    fun put(key: String): Any?
    fun put(keys: List<String>, count: Double = 1.0): Any?
    fun put(key: String, value: Int): Any?
}

class MemoryCache : Cache {
    override fun put(key: String): Any? = null
    override fun put(keys: List<String>, count: Double): Any? = null
    override fun put(key: kotlin.String, value: Int): Any? = null
}

open class Shape {
    open fun draw(x: Int) {}
    open fun draw(label: String) {}
}

class Circle : Shape() {
    override fun draw(x: Int) {}
}

class KotlinSink : Sink {
    override fun accept(x: Int) {}
    override fun accept(s: String, n: Int) {}
}
"##)
        .file("src/Store.cs", r##"using System;
using System.Collections.Generic;

namespace Example
{
    public interface IStore
    {
        object Put(string key);
        object Put(List<string> keys, double count);
        object Put(int index);
    }

    public class Store : IStore
    {
        public object Put(string key) { return null; }
        public object Put(List<string> keys, double count) { return null; }
        public object Put(int index) { return null; }
    }

    public class ExplicitStore : IStore
    {
        object IStore.Put(string key) => null;
        object IStore.Put(List<string> keys, double count) => null;
        object IStore.Put(int index) => null;
    }

    // BCL names for the keywords, a namespace, a default value, an
    // attribute and a comment that mention the method.
    public class SpelledStore : IStore
    {
        [Obsolete("Put(int) is the one to use")]
        public object Put(String key) => null;
        public object Put(System.Collections.Generic.List<String> keys, Double count = 1.0) => null;
        // Put(string) and Put(List<string>, double) above.
        public object Put(
            Int32 index) => null;
    }

    public interface IRepo<T>
    {
        void Save(T entity);
        void Save(IList<T> entities, bool flush);
    }

    public class UserRepo : IRepo<string>
    {
        public void Save(string entity) { }
        public void Save(IList<string> entities, bool flush) { }
    }

    public abstract class Widget
    {
        public virtual void Draw(int x) { }
        public virtual void Draw(string label) { }
        public virtual void Move(ref int x) { }
        public virtual void Move(int x) { }
    }

    public class Button : Widget
    {
        public override void Draw(int x) { }
        public override void Move(ref int x) { }
    }
}
"##)
        .file("src/Repo.scala", r##"package example

trait Repo {
  def find(id: Long): Any
  def find(ids: List[Long], limit: Int = 10): Any
}

class SqlRepo extends Repo {
  def find(id: Long): Any = null
  def find(ids: List[Long], limit: Int): Any = null
}
"##)
}

#[test]
fn overrides_pair_with_the_parameters_of_each_base_overload() {
    let (one, _) = upstream_project().index_with_env(&[("RAYON_NUM_THREADS", "1".as_ref())]);
    let (sixteen, _) = upstream_project().index_with_env(&[("RAYON_NUM_THREADS", "16".as_ref())]);
    let mut mismatches = Vec::new();
    let required: &[(&str, &[&str])] = &[
        (
            "ExampleService",
            &[
                "ExampleService::putTairValue:6 -> ExampleServiceImpl::putTairValue:6",
                "ExampleService::putTairValue:8 -> ExampleServiceImpl::putTairValue:11",
            ],
        ),
        (
            "Slots",
            &[
                "Slots::put:7 -> ArraySlots::put:12",
                "Slots::put:8 -> ArraySlots::put:13",
            ],
        ),
        ("Base", &["Base::draw:18 -> Sub::draw:23"]),
        ("Logger", &["Logger::log:29 -> FileLogger::log:33"]),
        (
            "Codec",
            &[
                "Codec::write:40 -> CodecImpl::write:47",
                "Codec::write:41 -> CodecImpl::write:48",
                "Codec::write:42 -> CodecImpl::write:49",
                "Codec::write:43 -> CodecImpl::write:50",
            ],
        ),
        (
            "Mapper",
            &[
                "Mapper::map:55 -> ReflectMapper::map:60",
                "Mapper::map:56 -> ReflectMapper::map:61",
            ],
        ),
        (
            "Appender",
            &["Appender::appendTo:82 -> SkippingAppender::appendTo:87"],
        ),
        ("Single", &["Single::only:66 -> SingleImpl::only:70"]),
        (
            "Repository",
            &[
                "Repository::save:4 -> UserRepository::save:10",
                "Repository::save:4 -> UserRepository::save:9",
                "Repository::save:5 -> UserRepository::save:11",
            ],
        ),
        (
            "Cache",
            &[
                "Cache::put:15 -> MemoryCache::put:21",
                "Cache::put:16 -> MemoryCache::put:22",
                "Cache::put:17 -> MemoryCache::put:23",
            ],
        ),
        ("Shape", &["Shape::draw:27 -> Circle::draw:32"]),
        (
            "Sink",
            &[
                "Sink::accept:75 -> KotlinSink::accept:36",
                "Sink::accept:76 -> KotlinSink::accept:37",
            ],
        ),
        (
            "IStore",
            &[
                "IStore::Put:10 -> ExplicitStore::Put:24",
                "IStore::Put:10 -> SpelledStore::Put:35",
                "IStore::Put:10 -> Store::Put:17",
                "IStore::Put:8 -> ExplicitStore::Put:22",
                "IStore::Put:8 -> SpelledStore::Put:31",
                "IStore::Put:8 -> Store::Put:15",
                "IStore::Put:9 -> ExplicitStore::Put:23",
                "IStore::Put:9 -> SpelledStore::Put:33",
                "IStore::Put:9 -> Store::Put:16",
            ],
        ),
        (
            "IRepo",
            &[
                "IRepo::Save:41 -> UserRepo::Save:47",
                "IRepo::Save:42 -> UserRepo::Save:48",
            ],
        ),
        (
            "Widget",
            &[
                "Widget::Draw:53 -> Button::Draw:61",
                "Widget::Move:55 -> Button::Move:62",
            ],
        ),
        (
            "Repo",
            &[
                "Repo::find:4 -> SqlRepo::find:9",
                "Repo::find:5 -> SqlRepo::find:10",
            ],
        ),
    ];
    for (owner, expected) in required {
        let actual = pairs(one.graph(), owner);
        if actual != *expected {
            mismatches.push(format!("{owner}: want {expected:?}; got {actual:?}"));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    use codegraph_bench::oracle::{canonicalize_db, diff_canonical};
    diff_canonical(
        &canonicalize_db(&one.db()).unwrap(),
        &canonicalize_db(&sixteen.db()).unwrap(),
        None,
    )
    .expect("one and sixteen workers produce identical canonical graphs");
}

#[test]
fn csharp_aliases_and_nullable_candidates_use_the_most_specific_fit() {
    let indexed = Project::named("override-aliases")
        .file(
            "Alias.cs",
            r#"interface IAlias {
    void Read(global::System.Int32 n);
    void Read(string? s);
    void Write(int? n);
    void Write(string s);
}
class Alias : IAlias {
    public void Read(int n) {}
    public void Read(string s) {}
    public void Write(int n) {}
    public void Write(string s) {}
    public void Write(System.Int32? n) {}
}
"#,
        )
        .index();
    assert_eq!(
        pairs(indexed.graph(), "IAlias"),
        [
            "IAlias::Read:2 -> Alias::Read:8",
            "IAlias::Read:3 -> Alias::Read:9",
            "IAlias::Write:4 -> Alias::Write:12",
            "IAlias::Write:5 -> Alias::Write:11"
        ]
    );
}

#[test]
fn each_supertype_can_emit_forty_correct_pairs() {
    let mut p = Project::named("override-cap");
    let mut class = String::from("class Both implements Left, Right {\n");
    for owner in ["Left", "Right"] {
        let mut face = format!("interface {owner} {{\n");
        for i in 0..42 {
            face.push_str(&format!("    void {owner}{i}(int x);\n"));
            class.push_str(&format!("    public void {owner}{i}(String x) {{}}\n    public void {owner}{i}(int x) {{}}\n"));
        }
        face.push_str("}\n");
        p = p.file(&format!("{owner}.java"), &face);
    }
    class.push_str("}\n");
    let indexed = p.file("Both.java", &class).index();
    for owner in ["Left", "Right"] {
        let list = pairs(indexed.graph(), owner);
        assert_eq!(list.len(), 40, "{owner}: {list:?}");
        let targets = list
            .iter()
            .map(|s| s.rsplit_once(':').unwrap().1.parse::<usize>().unwrap());
        assert!(
            targets.into_iter().all(|line| line % 2 == 1),
            "{owner} must not spend its budget on String overloads: {list:?}"
        );
    }
}
/// The stored declaration columns are tree-sitter byte offsets for these four
/// languages. Exercise them through extraction and SQLite rather than inferring
/// their unit from the separate UTF-16 column used when disambiguating node IDs.
#[test]
fn multibyte_prefixes_preserve_the_same_overrides() {
    let project = |prefix: &str| {
        Project::named("overload-byte-columns")
            .file("Parent.cs", &format!("using System;\ninterface CShape {{\n    /*{prefix}*/ void Pick(global::System.Int32[,] input);\n    void Pick(string[] input);\n}}\n"))
            .file("Child.cs", "class CInk : CShape {\n    public void Pick(int[,] x) {}\n    public void Pick(string[] x) {}\n    public void Pick(long[,] x) {}\n}\n")
            .file("J.java", &format!("/*{prefix}*/ interface JPort<T> {{\n    void save(T v);\n    void save(int v, int n);\n}}\nabstract class JPlug implements JPort<String> {{\n    public void save(String v) {{}}\n    public void save(int v, int n) {{}}\n}}\n"))
            .file("K.kt", &format!("/*{prefix}*/ interface KPort<T> {{\n    fun put(v: T)\n    fun put(v: Int, n: Int)\n}}\nclass KPlug : KPort<String> {{\n    override fun put(v: String) {{}}\n    override fun put(v: Int, n: Int) {{}}\n}}\n"))
            .file("S.scala", &format!("/*{prefix}*/ trait SPort[T] {{\n  def send(v: T): Unit\n  def send(v: Int, n: Int): Unit\n}}\nclass SPlug extends SPort[String] {{\n  def send(v: String): Unit = ()\n  def send(v: Int,n: Int): Unit = ()\n}}\n"))
            .index()
    };
    let ascii = project("x");
    let prefix = "文🧪".repeat(16);
    let multi = project(&prefix);
    let line = format!("    /*{prefix}*/ void Pick(global::System.Int32[,] input);");
    let db = rusqlite::Connection::open(multi.db()).unwrap();
    let columns: (i64, i64) = db.query_row(
        "SELECT start_column,end_column FROM nodes WHERE qualified_name='CShape::Pick' AND start_line=3",
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    let start = line.find("void").unwrap();
    assert_eq!(columns, (start as i64, line.len() as i64));
    assert_ne!(start, line[..start].encode_utf16().count());
    let expected: &[(&str, &[&str])] = &[
        (
            "CShape",
            &[
                "CShape::Pick:3 -> CInk::Pick:2",
                "CShape::Pick:4 -> CInk::Pick:3",
            ],
        ),
        (
            "JPort",
            &[
                "JPort::save:2 -> JPlug::save:6",
                "JPort::save:3 -> JPlug::save:7",
            ],
        ),
        (
            "KPort",
            &[
                "KPort::put:2 -> KPlug::put:6",
                "KPort::put:3 -> KPlug::put:7",
            ],
        ),
        (
            "SPort",
            &[
                "SPort::send:2 -> SPlug::send:6",
                "SPort::send:3 -> SPlug::send:7",
            ],
        ),
    ];
    let mut mismatches = Vec::new();
    for (owner, want) in expected {
        assert_eq!(
            pairs(ascii.graph(), owner),
            *want,
            "ASCII control for {owner}"
        );
        let found = pairs(multi.graph(), owner);
        if found != *want {
            mismatches.push(format!("{owner}: {found:?}, expected {want:?}"));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

fn modifier_pairs(graph: &Graph, owner: &str) -> Vec<String> {
    let mut got: Vec<_> = graph
        .edges
        .iter()
        .filter_map(|edge| {
            if edge.metadata["synthesizedBy"] != "interface-impl" || edge.kind != "calls" {
                return None;
            }
            let source = graph.node(&edge.source)?;
            let target = graph.node(&edge.target)?;
            (source.qualified_name.rsplit_once("::")?.0 == owner)
                .then(|| format!("{} -> {}", source.qualified_name, target.qualified_name))
        })
        .collect();
    got.sort();
    got
}

#[test]
fn java_declared_static_methods_do_not_dispatch_at_either_end() {
    let tree=Project::named("java-static-dispatch").file("Base.java", "class Base {\n public static void a(int v) {}\n public void b(int v) {}\n public static void hidden() {}\n public void normal() {}\n}\n").file("Child.java", "class Child extends Base {\n public void a() {}\n public static void b() {}\n public static void hidden() {}\n @Override public void normal() {}\n void call() { Child.hidden(); }\n}\n").index();
    let g = tree.graph();
    assert!(
        g.edges.iter().any(|e| e.kind == "calls"
            && e.metadata["synthesizedBy"].is_null()
            && g.node(&e.source).unwrap().qualified_name == "Child::call"
            && g.node(&e.target).unwrap().qualified_name == "Child::hidden"),
        "{}",
        g.report()
    );
    assert_eq!(
        modifier_pairs(g, "Base"),
        ["Base::normal -> Child::normal"],
        "{}",
        g.report()
    );
}

#[test]
fn java_declared_private_methods_do_not_dispatch_at_either_end() {
    let tree=Project::named("java-private-dispatch").file("Base.java", "class Base {\n private void a() {}\n public void b(int v) {}\n private void local() {}\n void ordinary() {}\n}\n").file("Child.java", "class Child extends Base {\n public void a() {}\n private void b() {}\n private void local() {}\n @Override void ordinary() {}\n void call() { local(); }\n}\n").index();
    let g = tree.graph();
    assert!(
        g.edges.iter().any(|e| e.kind == "calls"
            && e.metadata["synthesizedBy"].is_null()
            && g.node(&e.source).unwrap().qualified_name == "Child::call"
            && g.node(&e.target).unwrap().qualified_name == "Child::local"),
        "{}",
        g.report()
    );
    assert_eq!(
        modifier_pairs(g, "Base"),
        ["Base::ordinary -> Child::ordinary"],
        "{}",
        g.report()
    );
}

#[test]
fn java_ineligible_methods_leave_the_cap_for_a_later_instance_override() {
    let mut methods = String::new();
    for n in 0..41 {
        methods.push_str(&format!(" public static void skip{n:02}() {{}}\n"));
    }
    let tree = Project::named("java-dispatch-budget")
        .file(
            "Base.java",
            &format!("class Base {{\n{methods} public void usable() {{}}\n}}\n"),
        )
        .file(
            "Child.java",
            &format!(
                "class Child extends Base {{\n{methods} @Override public void usable() {{}}\n}}\n"
            ),
        )
        .index();
    assert_eq!(
        modifier_pairs(tree.graph(), "Base"),
        ["Base::usable -> Child::usable"],
        "{}",
        tree.graph().report()
    );
}

#[test]
fn only_the_java_endpoint_of_a_mixed_dispatch_pair_gets_the_java_rule() {
    let tree=Project::named("mixed-java-dispatch").file("JBase.java","interface JBase {\n static void s(int v) {}\n private void p() {}\n void keep();\n}\n").file("KChild.kt","class KChild : JBase {\n fun s() {}\n fun p() {}\n override fun keep() {}\n}\n").file("KBase.kt","interface KBase {\n fun s(v: Int)\n fun p(v: Int)\n fun keep()\n}\n").file("JChild.java","abstract class JChild implements KBase {\n public static void s() {}\n private void p() {}\n public void keep() {}\n}\n").file("Untouched.kt","open class KPlain {\n private fun local() {}\n}\nclass KDerived : KPlain() {\n private fun local() {}\n}\n").index();
    let g = tree.graph();
    assert_eq!(
        modifier_pairs(g, "KPlain"),
        ["KPlain::local -> KDerived::local"],
        "{}",
        g.report()
    );
    assert_eq!(
        modifier_pairs(g, "JBase"),
        ["JBase::keep -> KChild::keep"],
        "{}",
        g.report()
    );
    assert_eq!(
        modifier_pairs(g, "KBase"),
        ["KBase::keep -> JChild::keep"],
        "{}",
        g.report()
    );
}

#[test]
fn a_nonvirtual_overload_does_not_turn_incompatible_parameters_into_singletons() {
    let t=Project::named("java-dispatch-original-overloads").file("Base.java","class Base {\n public static void source(String x) {}\n public void source(int x) {}\n public void target(int x) {}\n}\n").file("Child.java","class Child extends Base {\n public void source(double x) {}\n private void target(String x) {}\n public void target(double x) {}\n}\n").index();
    assert!(
        modifier_pairs(t.graph(), "Base").is_empty(),
        "{}",
        t.graph().report()
    );
}

#[test]
fn an_ineligible_exact_spelling_cannot_hide_a_real_instance_override() {
    let t=Project::named("java-dispatch-eligible-overload").file("Base.java","class Base<T> {\n public void put(T value) {}\n}\n").file("Child.java","class Child extends Base<String> {\n static class T {}\n private static void put(T value) {}\n @Override public void put(String value) {}\n}\n").index();
    assert_eq!(
        pairs(t.graph(), "Base"),
        ["Base::put:2 -> Child::put:4"],
        "{}",
        t.graph().report()
    );
}

#[test]
fn all_forty_instance_overrides_survive_interleaved_static_declarations() {
    let mut body = String::new();
    for i in 0..41 {
        body.push_str(&format!(" public static void hidden{i:02}() {{}}\n"));
        if i < 40 {
            body.push_str(&format!(" public void handler{i:02}() {{}}\n"));
        }
    }
    let tree = Project::named("forty-instance-dispatch-budget")
        .file("Base.java", &format!("class Base {{\n{body}}}\n"))
        .file(
            "Child.java",
            &format!("class Child extends Base {{\n{body}}}\n"),
        )
        .index();
    let got = modifier_pairs(tree.graph(), "Base");
    let expected: Vec<_> = (0..40)
        .map(|i| format!("Base::handler{i:02} -> Child::handler{i:02}"))
        .collect();
    assert_eq!(
        got, expected,
        "all forty instance endpoints must keep their capacity"
    );
}
