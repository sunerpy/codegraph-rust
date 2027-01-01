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
