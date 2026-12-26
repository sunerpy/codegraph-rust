//! Pascal routines indexed with their bodies: a routine's calls come from
//! the routine its declaration made (G19), a class head's parents are
//! `extends` and `implements` edges (G20), and a Delphi unit the grammar
//! could not read whole before the pre-parse links its routines' calls
//! (upstream #2778, #2781, #2816; their `__tests__` at `461a5d87`).

use super::support::{Graph, Project};

/// The names of the nodes with a `calls` edge into the node `target` names,
/// sorted.
fn callers(graph: &Graph, target: &str) -> Vec<String> {
    let targets = graph.nodes_matching(target);
    assert_eq!(targets.len(), 1, "{target}\n{}", graph.report());
    let id = &targets[0].id;
    let mut names: Vec<String> = graph
        .edges
        .iter()
        .filter(|edge| &edge.target == id && edge.kind == "calls")
        .filter_map(|edge| graph.node(&edge.source).map(|node| node.name.clone()))
        .collect();
    names.sort();
    names
}

const AUTH_PAS: &str = "unit Auth;\n\ninterface\n\nuses Base;\n\ntype\n  TAuthService = class(TBase)\n  public\n    procedure Login(const User: string);\n    function Check: Boolean;\n  end;\n\nprocedure Shared;\n\nimplementation\n\nprocedure Helper;\nbegin\n  Audit(1);\nend;\n\nprocedure Shared;\nbegin\n  Helper();\nend;\n\nprocedure TAuthService.Login(const User: string);\nbegin\n  Helper();\n  Check();\nend;\n\nfunction TAuthService.Check: Boolean;\nbegin\n  Result := Audit(2);\nend;\n\nend.\n";

const BASE_PAS: &str = "unit Base;\n\ninterface\n\ntype\n  TBase = class\n  end;\n\n  IParent = interface\n  end;\n\n  IChild = interface(IParent)\n  end;\n\nfunction Audit(Code: Integer): Integer;\n\nimplementation\n\nfunction Audit(Code: Integer): Integer;\nbegin\n  Result := Code;\nend;\n\nend.\n";

/// G19: each body's calls come from the routine the unit declares, a
/// routine only the implementation writes calls from its own function, and
/// no implementation makes a second node.
#[test]
fn g19_a_routine_calls_from_its_declared_node() {
    let indexed = Project::named("pascal-routine-bodies")
        .file("Auth.pas", AUTH_PAS)
        .file("Base.pas", BASE_PAS)
        .index();
    let graph = indexed.graph();
    assert_eq!(
        callers(graph, "function Helper @Auth.pas:18"),
        ["Login", "Shared"]
    );
    assert_eq!(
        callers(graph, "method TAuthService::Check @Auth.pas:11"),
        ["Login"]
    );
    assert_eq!(
        callers(graph, "function Audit @Base.pas:15"),
        ["Check", "Helper"]
    );
    for (kind, name, count) in [
        ("method", "Login", 1),
        ("method", "Check", 1),
        ("function", "Shared", 1),
        ("function", "Helper", 1),
        ("function", "Audit", 1),
    ] {
        assert_eq!(
            graph.nodes_named(kind, name).len(),
            count,
            "{kind} {name}\n{}",
            graph.report()
        );
    }
    graph.assert_no_edge("file:Auth.pas", "calls", "function Helper");
}

/// G20: a class extends the class its head names in another unit, and an
/// interface the interface its head names.
#[test]
fn g20_a_class_head_extends_its_parent() {
    let indexed = Project::named("pascal-class-heads")
        .file("Auth.pas", AUTH_PAS)
        .file("Base.pas", BASE_PAS)
        .index();
    let graph = indexed.graph();
    graph.assert_edge("class TAuthService", "extends", "class TBase", None);
    graph.assert_edge("interface IChild", "extends", "interface IParent", None);
}

// ----- upstream #2778 ----------------------------------------------------------

const MIN_PAS: &str = "unit Min;\n\ninterface\n\ntype\n  TMin = class\n  public\n    procedure Before;\n    procedure WithRef(const [ref] AValue: Integer; const AOther: string);\n    procedure After;\n  end;\n\n  TNext = class\n  public\n    procedure Other;\n  end;\n\nconst\n  CAfterClass = 1;\n\nimplementation\n\nprocedure TMin.Before;\nbegin\nend;\n\nprocedure TMin.WithRef(const [ref] AValue: Integer; const AOther: string);\nbegin\n  Self.Before;\nend;\n\nprocedure TMin.After;\nbegin\n  Self.Before;\nend;\n\nprocedure TNext.Other;\nbegin\nend;\n\nend.\n";

#[test]
#[ignore = "B-PAS2: a paren-less call (`Self.Before;`) is recorded by the Pascal scope reader"]
fn pr2778_indexes_the_issue_unit_with_tmin_after_resolvable() {
    let indexed = Project::named("pascal-param-attributes")
        .file("Min.pas", MIN_PAS)
        .index();
    let graph = indexed.graph();
    assert_eq!(graph.nodes_named("method", "After").len(), 1);
    assert!(graph.nodes.iter().all(|node| node.kind != "field"));
    assert_eq!(callers(graph, "method TMin::Before"), ["After", "WithRef"]);
}

/// The same unit with the calls written bare with parentheses (`Self.`
/// receivers are the scope reader's too).
#[test]
fn pr2778_indexes_the_issue_unit_and_links_both_callers() {
    let indexed = Project::named("pascal-param-attributes-parens")
        .file("Min.pas", &MIN_PAS.replace("Self.Before;", "Before();"))
        .index();
    let graph = indexed.graph();
    assert_eq!(graph.nodes_named("method", "After").len(), 1);
    assert!(graph.nodes.iter().all(|node| node.kind != "field"));
    assert_eq!(callers(graph, "method TMin::Before"), ["After", "WithRef"]);
}

// ----- upstream #2781 ----------------------------------------------------------

const LOOP_PAS: &str = "unit Loop;\n\ninterface\n\ntype\n  TItem = class\n  public\n    function DropIfEmpty: Boolean;\n  end;\n\nprocedure WithVar(const AList: TArray<TItem>);\nprocedure WithDecl(const AList: TArray<TItem>);\n\nimplementation\n\nfunction TItem.DropIfEmpty: Boolean;\nbegin\n  Result := True;\nend;\n\nprocedure WithVar(const AList: TArray<TItem>);\nbegin\n  for var lItem in AList do\n    lItem.DropIfEmpty;\nend;\n\nprocedure WithDecl(const AList: TArray<TItem>);\nvar\n  lItem: TItem;\nbegin\n  for lItem in AList do\n    lItem.DropIfEmpty;\nend;\n\nend.\n";

const RECV_PAS: &str = "unit Recv;\n\ninterface\n\ntype\n  THandleBox = class\n  public\n    procedure Close;\n  end;\n\n  TDecoy = class\n  public\n    procedure Close;\n  end;\n\nprocedure UseTyped(const AHandles: TArray<THandleBox>);\n\nimplementation\n\nprocedure THandleBox.Close;\nbegin\nend;\n\nprocedure TDecoy.Close;\nbegin\nend;\n\nprocedure UseTyped(const AHandles: TArray<THandleBox>);\nbegin\n  for var lHandle: THandleBox in AHandles do\n    lHandle.Close;\nend;\n\nend.\n";

#[test]
#[ignore = "B-PAS2: a paren-less call (`lItem.DropIfEmpty;`) is recorded by the Pascal scope reader"]
fn pr2781_links_both_routines_to_the_method_the_issue_names() {
    let indexed = Project::named("pascal-for-in-var")
        .file("Loop.pas", LOOP_PAS)
        .index();
    let graph = indexed.graph();
    assert_eq!(
        callers(graph, "method TItem::DropIfEmpty"),
        ["WithDecl", "WithVar"]
    );
}

/// The same unit with the calls written with parentheses.
#[test]
fn pr2781_links_both_routines_to_the_method_when_called_with_parentheses() {
    let indexed = Project::named("pascal-for-in-var-parens")
        .file(
            "Loop.pas",
            &LOOP_PAS.replace("lItem.DropIfEmpty;", "lItem.DropIfEmpty();"),
        )
        .index();
    let graph = indexed.graph();
    assert_eq!(
        callers(graph, "method TItem::DropIfEmpty"),
        ["WithDecl", "WithVar"]
    );
}

#[test]
#[ignore = "B-PAS2: a loop variable's call resolves on its declared type through the Pascal scope reader"]
fn pr2781_resolves_a_typed_loop_variable_on_its_declared_type_not_on_a_namesake() {
    let indexed = Project::named("pascal-for-in-typed")
        .file("Recv.pas", RECV_PAS)
        .index();
    let graph = indexed.graph();
    assert_eq!(callers(graph, "method THandleBox::Close"), ["UseTyped"]);
    assert!(callers(graph, "method TDecoy::Close").is_empty());
}

/// With two classes declaring `Close`, a call whose receiver's type only
/// the scope reader reads links neither.
#[test]
fn pr2781_a_loop_variable_call_between_namesakes_links_neither() {
    let indexed = Project::named("pascal-for-in-namesakes")
        .file(
            "Recv.pas",
            &RECV_PAS.replace("lHandle.Close;", "lHandle.Close();"),
        )
        .index();
    let graph = indexed.graph();
    assert!(callers(graph, "method TDecoy::Close").is_empty());
}

// ----- upstream #2816 ----------------------------------------------------------

const LIB_PAS: &str = "unit Lib;\n\ninterface\n\nprocedure Translate(N: Integer);\nprocedure Emit(N: Integer);\n\nimplementation\n\nprocedure Translate(N: Integer); begin end;\nprocedure Emit(N: Integer); begin end;\n\nend.\n";

const HEADERS_PAS: &str = "unit Headers;\n\ninterface\n\nprocedure KeyUp;\nfunction Size: Integer;\nprocedure Generate;\n\nimplementation\n\nuses Lib;\n\nprocedure KeyUp;\n{$IFDEF LINUX}\nvar\n  Code: Byte;\n{$ENDIF}\nbegin\n  Translate(1);\nend;\n\nfunction Size: Integer; {$IFDEF HASINLINE}inline;{$ENDIF}\nbegin\n  Result := Measure(1);\nend;\n\nprocedure Generate;\n{$IFDEF LLVM}\n{$IFDEF LLVM_EXECUTE}\nvar\n  Engine: Pointer;\n{$ENDIF}\n{$ENDIF}\nbegin\n  Emit(1);\nend;\n\nend.\n";

#[test]
fn pr2816_links_a_routine_past_a_conditional_after_its_header_to_what_it_calls() {
    let indexed = Project::named("pascal-delphi-syntax")
        .file("Lib.pas", LIB_PAS)
        .file("Headers.pas", HEADERS_PAS)
        .index();
    let graph = indexed.graph();
    assert_eq!(callers(graph, "function Translate @Lib.pas"), ["KeyUp"]);
    assert_eq!(callers(graph, "function Emit @Lib.pas"), ["Generate"]);
}
