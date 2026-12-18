//! The unresolved references a sync retries through their receiver (W5-07):
//! a class-name call whose walk reads a changed head waits under its method's
//! tail, which the tail lookup caps, so it is found by its receiver instead.

use std::ops::{Deref, DerefMut};
use std::path::PathBuf;

use codegraph_core::types::{EdgeKind, Language, Node, NodeKind, UnresolvedRef};
use codegraph_store::Store;

fn file_node(file: &str) -> Node {
    Node {
        id: format!("file:{file}"),
        kind: NodeKind::File,
        name: file.to_string(),
        qualified_name: file.to_string(),
        file_path: file.to_string(),
        language: Language::Python,
        start_line: 1,
        end_line: 1,
        start_column: 0,
        end_column: 0,
        docstring: None,
        signature: None,
        visibility: None,
        is_exported: false,
        is_async: false,
        is_static: false,
        is_abstract: false,
        decorators: Vec::new(),
        type_parameters: Vec::new(),
        return_type: None,
        updated_at: 0,
    }
}

fn parked(name: &str) -> UnresolvedRef {
    UnresolvedRef {
        id: None,
        from_node_id: "file:a.py".to_string(),
        reference_name: name.to_string(),
        reference_kind: EdgeKind::Calls,
        line: 1,
        col: 0,
        candidates: None,
        file_path: "a.py".to_string(),
        language: Language::Python,
        is_function_ref: false,
        reference_subkind: None,
    }
}

/// A fresh database path in the temporary folder. Dropping it removes the
/// database and the sidecars SQLite may leave beside it.
struct TempDbPath(PathBuf);

impl Drop for TempDbPath {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let mut file = self.0.clone().into_os_string();
            file.push(suffix);
            let file = PathBuf::from(file);
            match std::fs::remove_file(&file) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                // The test is already failing; a second panic would abort.
                Err(_) if std::thread::panicking() => {}
                Err(error) => panic!("remove {}: {error}", file.display()),
            }
        }
    }
}

/// A store on a [`TempDbPath`]. Fields drop in declaration order, so the
/// store closes its connection before the path removes the files: Windows
/// refuses to delete a file that is still open.
struct TempStore {
    store: Store,
    _path: TempDbPath,
}

impl TempStore {
    fn open(name: &str) -> Self {
        let path = TempDbPath(std::env::temp_dir().join(format!(
            "codegraph-store-{name}-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )));
        let store = Store::open(&path.0).expect("open store");
        Self { store, _path: path }
    }
}

impl Deref for TempStore {
    type Target = Store;

    fn deref(&self) -> &Store {
        &self.store
    }
}

impl DerefMut for TempStore {
    fn deref_mut(&mut self) -> &mut Store {
        &mut self.store
    }
}

#[test]
fn a_reference_is_found_through_its_receiver_and_nothing_else() {
    let mut store = TempStore::open("receiver-refs");
    store.upsert_nodes(&[file_node("a.py")]).expect("file node");
    store
        .insert_unresolved_refs(&[
            parked("User.create"),
            parked("User::create"),
            parked("User.create.save"),
            parked("UserX.create"),
            parked("User"),
            parked("Admin.User.create"),
            parked("Other.create"),
        ])
        .expect("park refs");
    let mut names: Vec<String> = store
        .unresolved_refs_by_receivers(&["User".to_string(), "Absent".to_string()])
        .expect("by receivers")
        .into_iter()
        .map(|reference| reference.reference_name)
        .collect();
    names.sort();
    assert_eq!(names, ["User.create", "User.create.save", "User::create"]);
    assert!(
        store
            .unresolved_refs_by_receivers(&[])
            .expect("no receivers")
            .is_empty()
    );
}

#[test]
fn a_site_lane_reads_the_names_and_lines_alone() {
    let mut store = TempStore::open("ref-names");
    let mut class = file_node("a.py");
    class.id = "class:a".to_string();
    class.kind = NodeKind::Class;
    class.name = "A".to_string();
    class.qualified_name = "ns::A".to_string();
    class.start_line = 2;
    class.end_line = 9;
    store
        .upsert_nodes(&[file_node("a.py"), class])
        .expect("nodes");
    let at = |name: &str, kind: EdgeKind, line: i64| UnresolvedRef {
        reference_kind: kind,
        line,
        col: 4,
        ..parked(name)
    };
    store
        .insert_unresolved_refs(&[
            at("it.Next", EdgeKind::Calls, 3),
            at("Base", EdgeKind::Extends, 2),
            at("Next", EdgeKind::Calls, 5),
        ])
        .expect("park refs");
    let names: Vec<(String, EdgeKind, String, i64, i64)> = store
        .stored_ref_names_of_file("a.py")
        .expect("ref names")
        .into_iter()
        .map(|reference| {
            (
                reference.reference_name,
                reference.reference_kind,
                reference.site.from_node_id,
                reference.site.line,
                reference.site.col,
            )
        })
        .collect();
    let site = |name: &str, kind: EdgeKind, line: i64| {
        (name.to_string(), kind, "file:a.py".to_string(), line, 4)
    };
    assert_eq!(
        names,
        [
            site("it.Next", EdgeKind::Calls, 3),
            site("Base", EdgeKind::Extends, 2),
            site("Next", EdgeKind::Calls, 5),
        ]
    );
    assert!(
        store
            .stored_ref_names_of_file("b.py")
            .expect("none")
            .is_empty()
    );
    let spans: Vec<(String, NodeKind, String, String, i64, i64)> = store
        .node_names_and_spans_in_file("a.py")
        .expect("spans")
        .into_iter()
        .map(|node| {
            (
                node.id,
                node.kind,
                node.name,
                node.qualified_name,
                node.start_line,
                node.end_line,
            )
        })
        .collect();
    let span = |id: &str, kind: NodeKind, name: &str, qualified: &str, lines: (i64, i64)| {
        (
            id.to_string(),
            kind,
            name.to_string(),
            qualified.to_string(),
            lines.0,
            lines.1,
        )
    };
    assert_eq!(
        spans,
        [
            span("file:a.py", NodeKind::File, "a.py", "a.py", (1, 1)),
            span("class:a", NodeKind::Class, "A", "ns::A", (2, 9)),
        ]
    );
}

#[test]
fn a_file_level_test_reads_the_spans_and_the_names_through_another_at_once() {
    let mut store = TempStore::open("lane-batch");
    let node = |id: &str, kind: NodeKind, qualified: &str, file: &str, lines: (i64, i64)| Node {
        id: id.to_string(),
        kind,
        name: qualified
            .rsplit("::")
            .next()
            .unwrap_or(qualified)
            .to_string(),
        qualified_name: qualified.to_string(),
        start_line: lines.0,
        end_line: lines.1,
        ..file_node(file)
    };
    store
        .upsert_nodes(&[
            file_node("a.py"),
            file_node("b.py"),
            node("function:f", NodeKind::Function, "ns::F", "a.py", (2, 4)),
            node("class:c", NodeKind::Class, "ns::C", "a.py", (5, 9)),
            node("import:i", NodeKind::Import, "ns", "a.py", (1, 1)),
            node("function:g", NodeKind::Function, "G", "b.py", (1, 3)),
        ])
        .expect("nodes");
    let spans = store
        .node_names_and_spans_in_files(
            &["a.py".to_string(), "c.py".to_string(), "a.py".to_string()],
            &[NodeKind::Function, NodeKind::Class],
        )
        .expect("spans");
    let mut found: Vec<(String, NodeKind, String, String, i64, i64)> = spans["a.py"]
        .iter()
        .map(|node| {
            (
                node.id.clone(),
                node.kind,
                node.name.clone(),
                node.qualified_name.clone(),
                node.start_line,
                node.end_line,
            )
        })
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        found,
        [
            (
                "class:c".to_string(),
                NodeKind::Class,
                "C".to_string(),
                "ns::C".to_string(),
                5,
                9
            ),
            (
                "function:f".to_string(),
                NodeKind::Function,
                "F".to_string(),
                "ns::F".to_string(),
                2,
                4
            ),
        ]
    );
    // Neither another file's nodes nor a path with none.
    assert_eq!(spans.len(), 1);
    assert!(
        store
            .node_names_and_spans_in_files(&["a.py".to_string()], &[])
            .expect("no kinds")
            .is_empty()
    );

    let at = |name: &str, line: i64| UnresolvedRef {
        line,
        ..parked(name)
    };
    store
        .insert_unresolved_refs(&[
            at("x.Slice", 3),
            at("Slice", 4),
            at("ns::Slice::make", 5),
            at("it->Slice", 6),
            at("Other.go", 7),
            at("PinnableSlice.get", 8),
        ])
        .expect("park refs");
    let through = store
        .stored_ref_names_through(
            &["a.py".to_string(), "b.py".to_string()],
            &["Slice".to_string()],
        )
        .expect("names through");
    let names: Vec<(&str, i64)> = through["a.py"]
        .iter()
        .map(|reference| (reference.reference_name.as_str(), reference.site.line))
        .collect();
    // By the needle's bytes: a longer name holding it comes too.
    assert_eq!(
        names,
        [
            ("x.Slice", 3),
            ("ns::Slice::make", 5),
            ("it->Slice", 6),
            ("PinnableSlice.get", 8)
        ]
    );
    assert_eq!(through.len(), 1);
    assert!(
        store
            .stored_ref_names_through(&["a.py".to_string()], &[])
            .expect("no needles")
            .is_empty()
    );
}

#[test]
fn names_through_more_needles_than_one_expression_holds_are_one_list() {
    let mut store = TempStore::open("lane-many-needles");
    store
        .upsert_nodes(&[file_node("a.py"), file_node("b.py")])
        .expect("nodes");
    // More needles than SQLite's expression depth (1000) lets one statement
    // OR together, many of them inside another (`N1` in `N10`, `N100`).
    let needles: Vec<String> = (0..1200).map(|index| format!("N{index}")).collect();
    let in_file = |file: &str, name: String, line: i64| UnresolvedRef {
        line,
        file_path: file.to_string(),
        from_node_id: format!("file:{file}"),
        ..parked(&name)
    };
    let mut refs = Vec::new();
    for index in (0..1200).step_by(7) {
        let line = i64::try_from(index).expect("line");
        refs.push(in_file("a.py", format!("x.N{index}"), line));
        refs.push(in_file("a.py", format!("N{index}"), line));
        refs.push(in_file("b.py", format!("ns::N{index}::make"), line));
        refs.push(in_file("b.py", format!("y->M{index}"), line));
    }
    store.insert_unresolved_refs(&refs).expect("park refs");
    // More files than one statement's share of the parameters, most of them
    // with no reference.
    let mut files: Vec<String> = (0..700).map(|index| format!("f{index}.py")).collect();
    files.push("b.py".to_string());
    files.insert(350, "a.py".to_string());
    let through = store
        .stored_ref_names_through(&files, &needles)
        .expect("names through every needle");
    let through_another =
        |name: &str| name.contains('.') || name.contains("->") || name.contains("::");
    for file in ["a.py", "b.py"] {
        let expected: Vec<_> = store
            .stored_ref_names_of_file(file)
            .expect("ref names")
            .into_iter()
            .filter(|reference| {
                through_another(&reference.reference_name)
                    && needles
                        .iter()
                        .any(|needle| reference.reference_name.contains(needle.as_str()))
            })
            .collect();
        assert_eq!(expected.len(), 172, "{file}");
        assert_eq!(through[file], expected, "{file}");
    }
    assert_eq!(through.len(), 2);
}
