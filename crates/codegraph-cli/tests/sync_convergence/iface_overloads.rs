//! Same-length changes that distinguish the declaration slices `ifaceEdges`
//! reads from the method bodies it does not inspect.

use super::{Case, Change, LastSyncs, run_case_observing};
use codegraph_core::types::Language;

const GENERIC: &str =
    "interface Source<T> {\n    void take(T value);\n    void take(int value);\n}\nclass T {}\n";
const CONCRETE: &str =
    "interface Source<U> {\n    void take(T value);\n    void take(int value);\n}\nclass T {}\n";
const CHILD: &str = "abstract class Child implements Source<String> {\n    public void take(String value) { }\n    public void take(int value) { }\n    int other() { return 1; }\n}\n";
const BODY: &str = "abstract class Child implements Source<String> {\n    public void take(String value) { }\n    public void take(int value) { }\n    int other() { return 2; }\n}\n";
const BASE_METHOD: &str = "method Source::take @Source.java:2";
const CHILD_METHOD: &str = "method Child::take @Child.java:2";

fn ran_iface(syncs: &LastSyncs<'_>) -> bool {
    let at = codegraph_resolve::synthesis::step_names()
        .position(|n| n == "ifaceEdges")
        .unwrap();
    syncs
        .watch
        .synthesis
        .as_ref()
        .is_some_and(|s| s.rerun & (1 << at) != 0)
}

#[test]
fn a_base_type_parameter_can_become_a_concrete_name() {
    let case = Case::new(Change::BodyEdit, &[Language::Java])
        .file("Source.java", GENERIC)
        .file("Child.java", CHILD)
        .write("Source.java", CONCRETE)
        .edge_before(BASE_METHOD, "calls", CHILD_METHOD)
        .no_edge_after(BASE_METHOD, "calls", CHILD_METHOD);
    run_case_observing("override-type-parameter", &case, &[], |syncs| {
        assert!(ran_iface(syncs))
    });
}

#[test]
fn an_edit_to_a_body_outside_the_pairing_inputs_keeps_the_step() {
    let case = Case::new(Change::BodyEdit, &[Language::Java])
        .file("Source.java", GENERIC)
        .file("Child.java", CHILD)
        .write("Child.java", BODY)
        .edge_before(BASE_METHOD, "calls", CHILD_METHOD)
        .edge_after(BASE_METHOD, "calls", CHILD_METHOD);
    run_case_observing("override-body", &case, &[], |syncs| {
        assert!(!ran_iface(syncs))
    });
}

/// Version 24 paired both overloads with the only implementation. A new build
/// alone cannot invalidate a current stage on a sync that sees no source edit.
#[test]
fn an_unedited_index_drops_the_previous_overload_pairs_only_once() {
    use super::{support::Project, watcher_sync_outcome};
    use codegraph_bench::oracle::{canonicalize_db, diff_canonical};
    let indexed = |name| {
        Project::named(name)
            .file(
                "Base.java",
                "interface Base {\n    void take(long value);\n    void take(char value);\n}\n",
            )
            .file(
                "Child.java",
                "class Child implements Base {\n    public void take(long value) {}\n}\n",
            )
            .index()
    };
    let fresh = indexed("fresh-override-marker");
    let expected = canonicalize_db(&fresh.db()).unwrap();
    for driver in ["cli", "watch"] {
        let mut old = indexed(driver);
        let db = rusqlite::Connection::open(old.db()).unwrap();
        assert_eq!(db.execute("INSERT INTO edges (source, target, kind, line, col, metadata, provenance) SELECT wrong.id, e.target, e.kind, wrong.start_line, e.col, e.metadata, e.provenance FROM edges e JOIN nodes wrong ON wrong.qualified_name = 'Base::take' AND wrong.start_line = 3 WHERE json_extract(e.metadata,'$.synthesizedBy') = 'interface-impl'",[]).unwrap(),1);
        assert_eq!(
            db.execute(
                "UPDATE project_metadata SET value='24' WHERE key='synthesis_version'",
                []
            )
            .unwrap(),
            1
        );
        db.close().unwrap();
        assert!(diff_canonical(&expected, &canonicalize_db(&old.db()).unwrap(), None).is_err());
        for first in [true, false] {
            if driver == "cli" {
                old.sync();
            } else {
                let (_run, outcome) = watcher_sync_outcome(&old, &[]);
                assert_eq!(
                    outcome.synthesis.as_ref().is_some_and(|s| s.rerun != 0),
                    first,
                    "only the first no-edit sync rebuilds dispatch"
                );
                old.reload();
            }
            diff_canonical(&expected, &canonicalize_db(&old.db()).unwrap(), None).unwrap();
            assert_eq!(
                super::support::project_metadata_with_prefix(&old.db(), "synthesis_version"),
                [("synthesis_version".to_owned(), "25".to_owned())]
            );
        }
    }
}
