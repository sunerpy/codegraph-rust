//! Pascal routines and Delphi syntax.
//!
//! - A routine's implementation (`defProc`) walks its body under the routine
//!   its declaration made, and makes no second node for it (G19 of the
//!   2026-10-22 audit, upstream `extractPascalDefProc`).
//! - A class or interface head's parents are `extends` and `implements`
//!   (G20, upstream `extractPascalInheritance`).
//! - The pre-parse blanks what tree-sitter-pascal has no rule for, offsets
//!   kept: a parameter attribute (upstream #2778,
//!   `__tests__/pascal-param-attributes.test.ts`), the inline variable of a
//!   `for … in` loop (#2781, `pascal-for-in-var.test.ts`) and the Delphi
//!   syntax of #2816 (`pascal-delphi-syntax.test.ts`), ported from their
//!   versions at `461a5d87`.

use codegraph_core::types::{EdgeKind, ExtractionResult, Language, Node, NodeKind};
use codegraph_extract::{extract_source, lang::spec_for_language};

fn pre_parse(code: &str) -> String {
    spec_for_language(Language::Pascal)
        .expect("pascal spec")
        .pre_parse(code, "Unit.pas")
}

fn parse(code: &str) -> tree_sitter::Tree {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_pascal::LANGUAGE.into())
        .expect("pascal grammar");
    parser.parse(code, None).expect("tree")
}

/// Whether the unit parses whole after the pre-parse: a `unit` node and no
/// error anywhere (upstream `parsesWhole`).
fn parses_whole(code: &str) -> bool {
    let tree = parse(&pre_parse(code));
    let root = tree.root_node();
    !root.has_error()
        && root
            .named_children(&mut root.walk())
            .any(|child| child.kind() == "unit")
}

fn extract(file: &str, code: &str) -> ExtractionResult {
    extract_source(file, code, Some(Language::Pascal))
}

/// `qualified_name:start_line` of each node of `kind`, sorted.
fn of_kind(result: &ExtractionResult, kind: NodeKind) -> Vec<String> {
    let mut names: Vec<String> = result
        .nodes
        .iter()
        .filter(|node| node.kind == kind)
        .map(|node| format!("{}:{}", node.qualified_name, node.start_line))
        .collect();
    names.sort();
    names
}

fn node<'a>(result: &'a ExtractionResult, qualified_name: &str) -> &'a Node {
    result
        .nodes
        .iter()
        .find(|node| node.qualified_name == qualified_name)
        .unwrap_or_else(|| panic!("no {qualified_name}: {:#?}", result.nodes))
}

/// Every call's `Caller->Callee`, its caller by name (upstream `extract`).
fn calls(result: &ExtractionResult) -> Vec<String> {
    let mut calls: Vec<String> = result
        .unresolved_references
        .iter()
        .filter(|reference| reference.reference_kind == EdgeKind::Calls)
        .map(|reference| {
            let caller = result
                .nodes
                .iter()
                .find(|node| node.id == reference.from_node_id)
                .map_or("?", |node| node.name.as_str());
            format!("{caller}->{}", reference.reference_name)
        })
        .collect();
    calls.sort();
    calls
}

/// The calls of the node named `qualified_name`, as `Callee:line`, in order.
fn calls_from(result: &ExtractionResult, qualified_name: &str) -> Vec<String> {
    let from = node(result, qualified_name).id.clone();
    result
        .unresolved_references
        .iter()
        .filter(|reference| {
            reference.reference_kind == EdgeKind::Calls && reference.from_node_id == from
        })
        .map(|reference| format!("{}:{}", reference.reference_name, reference.line))
        .collect()
}

/// The calls of the node named `qualified_name` that starts on `line`, as
/// `Callee:line`, in order: one of several namesakes.
fn calls_at(result: &ExtractionResult, qualified_name: &str, line: i64) -> Vec<String> {
    let from = result
        .nodes
        .iter()
        .find(|node| node.qualified_name == qualified_name && node.start_line == line)
        .unwrap_or_else(|| panic!("no {qualified_name} on line {line}: {:#?}", result.nodes))
        .id
        .clone();
    result
        .unresolved_references
        .iter()
        .filter(|reference| {
            reference.reference_kind == EdgeKind::Calls && reference.from_node_id == from
        })
        .map(|reference| format!("{}:{}", reference.reference_name, reference.line))
        .collect()
}

/// Every node's qualified name.
fn names(result: &ExtractionResult) -> Vec<String> {
    result
        .nodes
        .iter()
        .map(|node| node.qualified_name.clone())
        .collect()
}

/// `kind name` of each supertype reference a class-like node named `name`
/// makes.
fn parents(result: &ExtractionResult, name: &str) -> Vec<String> {
    let from = result
        .nodes
        .iter()
        .find(|node| {
            node.name == name && matches!(node.kind, NodeKind::Class | NodeKind::Interface)
        })
        .unwrap_or_else(|| panic!("no type {name}"))
        .id
        .clone();
    result
        .unresolved_references
        .iter()
        .filter(|reference| {
            reference.from_node_id == from
                && matches!(
                    reference.reference_kind,
                    EdgeKind::Extends | EdgeKind::Implements
                )
        })
        .map(|reference| {
            format!(
                "{} {}",
                reference.reference_kind.as_str(),
                reference.reference_name
            )
        })
        .collect()
}

/// The positions of `\r\n` in `text`.
fn crlf_breaks(text: &str) -> Vec<usize> {
    text.match_indices("\r\n").map(|(at, _)| at).collect()
}

// ----- G19: a routine's body is the routine's --------------------------------

const AUTH_PAS: &str = "unit Auth;

interface

type
  TAuthService = class(TObject)
  public
    procedure Login(const User: string);
    function Check: Boolean;
  end;

procedure Shared;

implementation

procedure Helper;
begin
  WriteLn('helper');
end;

procedure Shared;
begin
  Helper();
end;

procedure TAuthService.Login(const User: string);
begin
  Helper();
  Check();
end;

function TAuthService.Check: Boolean;
begin
  Result := Valid(1);
end;

initialization
  Shared();
end.
";

#[test]
fn g19_a_routine_body_calls_from_the_routine_its_declaration_made() {
    let result = extract("Auth.pas", AUTH_PAS);
    assert_eq!(
        calls_from(&result, "TAuthService::Login"),
        ["Helper:28", "Check:29"]
    );
    assert_eq!(node(&result, "TAuthService::Login").start_line, 8);
    assert_eq!(calls_from(&result, "TAuthService::Check"), ["Valid:34"]);
    assert_eq!(calls_from(&result, "Shared"), ["Helper:23"]);
}

#[test]
fn g19_an_implementation_only_routine_has_its_own_function() {
    let result = extract("Auth.pas", AUTH_PAS);
    let helper = node(&result, "Helper");
    assert_eq!(helper.kind, NodeKind::Function);
    assert_eq!((helper.start_line, helper.end_line), (16, 16));
    assert_eq!(calls_from(&result, "Helper"), ["WriteLn:18"]);
}

#[test]
fn g19_an_implementation_of_a_declared_routine_makes_no_second_node() {
    let result = extract("Auth.pas", AUTH_PAS);
    assert_eq!(
        of_kind(&result, NodeKind::Method),
        ["TAuthService::Check:9", "TAuthService::Login:8"]
    );
    assert_eq!(
        of_kind(&result, NodeKind::Function),
        ["Helper:16", "Shared:12"]
    );
}

#[test]
fn g19_a_call_outside_every_routine_body_stays_the_files() {
    let result = extract("Auth.pas", AUTH_PAS);
    assert_eq!(calls_from(&result, "Auth.pas"), ["Shared:38"]);
}

#[test]
fn g19_a_routine_in_both_branches_of_a_conditional_is_one_node() {
    let code = "unit Twin;

interface

implementation

{$IFDEF FAST}
procedure Run;
begin
  Fast(1);
end;
{$ELSE}
procedure Run;
begin
  Slow(1);
end;
{$ENDIF}

end.
";
    let result = extract("Twin.pas", code);
    assert_eq!(of_kind(&result, NodeKind::Function), ["Run:8"]);
    assert_eq!(calls(&result), ["Run->Fast", "Run->Slow"]);
}

/// The class a dotted header names owns the routine, in either order of
/// the classes that declare a method of its name.
#[test]
fn g19_a_dotted_header_reaches_its_own_class_among_namesakes() {
    for (first, second) in [("TA", "TB"), ("TB", "TA")] {
        let code = format!(
            "unit Pair;

interface

type
  {first} = class
    procedure Run;
  end;
  {second} = class
    procedure Run;
  end;

implementation

procedure TB.Run;
begin
  FromB(1);
end;

procedure TA.Run;
begin
  FromA(1);
end;

end.
"
        );
        let result = extract("Pair.pas", &code);
        assert_eq!(
            calls_from(&result, "TA::Run"),
            ["FromA:22"],
            "{first} first"
        );
        assert_eq!(
            calls_from(&result, "TB::Run"),
            ["FromB:17"],
            "{first} first"
        );
        assert_eq!(
            result
                .nodes
                .iter()
                .filter(|node| node.name == "Run")
                .count(),
            2
        );
    }
}

/// A header's name reaches its routine in any case, as Pascal names do.
#[test]
fn g19_a_header_names_its_routine_in_any_case() {
    let code = "unit Cased;

interface

type
  TService = class
    procedure Start;
  end;

procedure Shared;

implementation

procedure tservice.START;
begin
  Go(1);
end;

procedure SHARED;
begin
  Go(2);
end;

end.
";
    let result = extract("Cased.pas", code);
    assert_eq!(calls(&result), ["Shared->Go", "Start->Go"]);
    assert_eq!(of_kind(&result, NodeKind::Function), ["Shared:10"]);
}

/// A routine nested in another before its body is an implementation of its
/// own: a free function, whose body's calls are its own.
#[test]
fn g19_a_nested_routine_reads_its_own_body() {
    let code = "unit Nest;

interface

procedure Outer;

implementation

procedure Outer;
  procedure Inner;
  begin
    Deep(1);
  end;
begin
  Inner();
end;

end.
";
    let result = extract("Nest.pas", code);
    assert_eq!(calls_from(&result, "Inner"), ["Deep:12"]);
    assert_eq!(calls_from(&result, "Outer"), ["Inner:15"]);
    assert_eq!(
        of_kind(&result, NodeKind::Function),
        ["Inner:10", "Outer:5"]
    );
}

/// A nested routine has no declaration anywhere else: it is its own
/// function, beside a routine of the unit and a method of a class that share
/// its name, and each keeps its own calls.
#[test]
fn g19_a_nested_routine_keeps_its_own_node_beside_its_namesakes() {
    let code = "unit N1;
interface
type
  TForm1 = class
    procedure Update;
    procedure Click;
  end;
procedure Check;
implementation
procedure Check;
begin
  M1();
end;
procedure TForm1.Update;
begin
  M0();
end;
procedure TForm1.Click;
  procedure Check;
  begin
    M2();
  end;
  procedure Update;
  begin
    M3();
  end;
begin
  Check();
  Update();
end;
end.
";
    let result = extract("N1.pas", code);
    assert_eq!(
        of_kind(&result, NodeKind::Function),
        ["Check:19", "Check:8", "Update:23"]
    );
    assert_eq!(
        of_kind(&result, NodeKind::Method),
        ["TForm1::Click:6", "TForm1::Update:5"]
    );
    assert_eq!(calls_at(&result, "Check", 8), ["M1:12"]);
    assert_eq!(calls_at(&result, "Check", 19), ["M2:21"]);
    assert_eq!(calls_from(&result, "TForm1::Update"), ["M0:16"]);
    assert_eq!(calls_at(&result, "Update", 23), ["M3:25"]);
    assert_eq!(
        calls_from(&result, "TForm1::Click"),
        ["Check:28", "Update:29"]
    );
}

/// A routine of the unit written after a nested namesake is not that
/// nested routine: it has its own function and its own calls.
#[test]
fn g19_a_routine_after_a_nested_namesake_has_its_own_node() {
    let code = "unit C5;
interface
procedure Outer;
implementation
procedure Outer;
  procedure Inner;
  begin
    E1();
  end;
begin
  Inner();
end;
procedure Inner;
begin
  E5();
end;
end.
";
    let result = extract("C5.pas", code);
    assert_eq!(
        of_kind(&result, NodeKind::Function),
        ["Inner:13", "Inner:6", "Outer:3"]
    );
    assert_eq!(calls_at(&result, "Inner", 6), ["E1:8"]);
    assert_eq!(calls_at(&result, "Inner", 13), ["E5:15"]);
    assert_eq!(calls_from(&result, "Outer"), ["Inner:11"]);
}

/// A routine nested two deep is its own function too, beside a routine of
/// the unit of its name.
#[test]
fn g19_a_routine_nested_two_deep_keeps_its_own_node() {
    let code = "unit Deep;
interface
procedure Leaf;
procedure Outer;
implementation
procedure Leaf;
begin
  L0();
end;
procedure Outer;
  procedure Mid;
    procedure Leaf;
    begin
      L2();
    end;
  begin
    Leaf();
  end;
begin
  Mid();
end;
end.
";
    let result = extract("Deep.pas", code);
    assert_eq!(
        of_kind(&result, NodeKind::Function),
        ["Leaf:12", "Leaf:3", "Mid:11", "Outer:4"]
    );
    assert_eq!(calls_at(&result, "Leaf", 3), ["L0:8"]);
    assert_eq!(calls_at(&result, "Leaf", 12), ["L2:14"]);
    assert_eq!(calls_from(&result, "Mid"), ["Leaf:17"]);
    assert_eq!(calls_from(&result, "Outer"), ["Mid:20"]);
}

/// A program's main block is the file's, and so are its routines' calls
/// only when no routine is there to own them.
#[test]
fn g19_a_program_reads_each_routine_under_itself() {
    let code = "program Demo;

procedure Greet(const Name: string);
begin
  WriteLn(Name);
end;

begin
  Greet('x');
end.
";
    let result = extract("Demo.dpr", code);
    assert_eq!(calls_from(&result, "Greet"), ["WriteLn:5"]);
    assert_eq!(calls_from(&result, "Demo.dpr"), ["Greet:9"]);
}

/// A routine passed as a value in a routine's body (`Register(@Handler)`) is
/// a function value of that routine, no longer of the file (KNOWN_DIFFS #2c).
#[test]
fn g19_a_callback_in_a_routine_body_is_the_routines() {
    let code = "unit Cb;\n\ninterface\n\nprocedure Handler;\nprocedure Setup;\n\nimplementation\n\nprocedure Handler;\nbegin\nend;\n\nprocedure Setup;\nbegin\n  Register(@Handler);\nend;\n\nend.\n";
    let result = extract("Cb.pas", code);
    let setup = node(&result, "Setup").id.clone();
    let values: Vec<(String, bool)> = result
        .unresolved_references
        .iter()
        .filter(|reference| reference.is_function_ref)
        .map(|reference| {
            (
                reference.reference_name.clone(),
                reference.from_node_id == setup,
            )
        })
        .collect();
    assert_eq!(
        values,
        [("Handler".to_string(), true)],
        "{:#?}",
        result.unresolved_references
    );
}

/// A routine whose tree has an error can swallow the routine after it, which
/// starts its line where the first does: that routine is still the unit's,
/// with its own calls.
#[test]
fn g19_a_routine_an_error_swallows_is_still_the_units() {
    let code = "unit Broken;\ninterface\nimplementation\nprocedure A;\nvar X: ;\nprocedure B;\nbegin\n  Go(1);\nend;\nbegin\n  Run(1);\nend;\nend.\n";
    let result = extract("Broken.pas", code);
    assert_eq!(calls_from(&result, "A"), ["Run:11"]);
    assert_eq!(calls_from(&result, "B"), ["Go:8"]);
    let file = node(&result, "Broken.pas").id.clone();
    let b = node(&result, "B").id.clone();
    assert!(
        result
            .edges
            .iter()
            .any(|edge| edge.kind == EdgeKind::Contains && edge.source == file && edge.target == b),
        "{:#?}",
        result.edges
    );
}

/// A node id's column counts the source as written: a character the
/// pre-parse blanks byte by byte before it on its line moves no id.
#[test]
fn a_blanked_character_moves_no_node_id() {
    let code = |written: &str| {
        format!(
            "unit Ids;\ninterface\ntype\n  TA = class\n    procedure Foo(const [Tag('{written}')] X: Integer); overload; procedure Foo; overload;\n  end;\nimplementation\nend.\n"
        )
    };
    let ids = |code: &str| {
        let mut ids: Vec<String> = extract("Ids.pas", code)
            .nodes
            .into_iter()
            .filter(|node| node.name == "Foo")
            .map(|node| node.id)
            .collect();
        ids.sort();
        ids
    };
    let accented = ids(&code("é"));
    assert_eq!(accented.len(), 2, "{accented:?}");
    assert_eq!(accented, ids(&code("e")));
}

// ----- G20: a class or interface head's parents ------------------------------

#[test]
fn g20_a_class_extends_its_first_parent_and_implements_the_rest() {
    let code = "unit Heads;

interface

type
  TPlain = class(TBase)
  end;
  TBoth = class(TBase, IFoo, IBar)
  end;
  TAbstract = class abstract(TBase)
  end;
  TForm1 = class(Vcl.Forms.TForm)
  end;
  TItems = class(TList<Integer>)
  end;
  TGenericItems<T> = class(Generics.Collections.TObjectList<T>)
  end;
  IChild = interface(IParent)
  end;
  TRoot = class
  end;

implementation

end.
";
    let result = extract("Heads.pas", code);
    assert_eq!(parents(&result, "TPlain"), ["extends TBase"]);
    assert_eq!(
        parents(&result, "TBoth"),
        ["extends TBase", "implements IFoo", "implements IBar"]
    );
    assert_eq!(parents(&result, "TAbstract"), ["extends TBase"]);
    assert_eq!(parents(&result, "TForm1"), ["extends Vcl.Forms.TForm"]);
    assert_eq!(parents(&result, "TItems"), ["extends TList"]);
    assert_eq!(
        parents(&result, "TGenericItems<T>"),
        ["extends Generics.Collections.TObjectList"]
    );
    assert_eq!(parents(&result, "IChild"), ["extends IParent"]);
    assert!(parents(&result, "TRoot").is_empty());
}

/// A head the tree reads with an error names no parent.
#[test]
fn g20_a_head_read_with_an_error_names_no_parent() {
    let code = "unit Sealed;

interface

type
  TLeaf = class sealed(TBase)
  end;

implementation

end.
";
    let result = extract("Sealed.pas", code);
    assert!(parents(&result, "TLeaf").is_empty());
}

/// A member the tree reads with an error, in a class or interface body
/// whose head reads cleanly, leaves the head's parents named.
#[test]
fn g20_an_error_in_the_body_leaves_the_heads_parents() {
    let units = [
        (
            "TK5",
            "unit K5;
interface
type
  TK5 = class(TBase, IFoo)
  public
    procedure Before;
    procedure Exec; safecall;
    procedure After;
  end;
implementation
end.
",
            &["extends TBase", "implements IFoo"][..],
        ),
        (
            "TK6",
            "unit K6;
interface
type
  TK6 = class(TBase, IFoo)
  public
    procedure Before;
    procedure W<T: class, constructor>(A: T);
    procedure After;
  end;
implementation
end.
",
            &["extends TBase", "implements IFoo"][..],
        ),
        (
            "IK7",
            "unit K7;
interface
type
  IK7 = interface(IBase)
    procedure Before;
    procedure Exec; safecall;
    procedure After;
  end;
implementation
end.
",
            &["extends IBase"][..],
        ),
    ];
    for (name, code, _) in units {
        assert!(
            parse(&pre_parse(code)).root_node().has_error(),
            "{name}: the body reads with an error"
        );
        let result = extract("K.pas", code);
        assert!(
            result
                .nodes
                .iter()
                .any(|node| node.qualified_name == format!("{name}::After")),
            "{name}: {:#?}",
            result.nodes
        );
    }
    let named: Vec<(&str, Vec<String>)> = units
        .iter()
        .map(|(name, code, _)| (*name, parents(&extract("K.pas", code), name)))
        .collect();
    let expected: Vec<(&str, Vec<String>)> = units
        .iter()
        .map(|(name, _, expected)| (*name, expected.iter().map(|p| p.to_string()).collect()))
        .collect();
    assert_eq!(named, expected);
}

/// A unit declaring one class, `name = head`, with `members` on their own
/// lines.
fn head_unit(name: &str, head: &str, members: &[&str]) -> String {
    let mut code = format!("unit H;\ninterface\ntype\n  {name} = {head}\n");
    for member in members {
        code.push_str(&format!("    {member}\n"));
    }
    code.push_str("  end;\nimplementation\nend.\n");
    code
}

/// A comment or a `{$…}` directive before the error in a head is no
/// member: the head still reads with an error and names no parent.
#[test]
fn g20_a_comment_or_directive_before_a_head_error_names_no_parent() {
    let heads = [
        ("TD1", "class { note } sealed(TBase)"),
        ("TD2", "class // note\n    sealed(TBase)"),
        ("TD3", "class {$IFDEF X}sealed{$ENDIF}(TBase)"),
        ("TD4", "class {$IFNDEF FPC}sealed{$ENDIF} (TBase, IFoo)"),
        ("TD5", "class { note } ({$IFDEF X}TA{$ELSE}TB{$ENDIF})"),
        ("TD6", "class({$IFDEF X}TA{$ELSE}TB{$ENDIF})"),
    ];
    let mut named = Vec::new();
    for (name, head) in heads {
        let code = head_unit(name, head, &["procedure A;"]);
        assert!(
            parse(&pre_parse(&code)).root_node().has_error(),
            "{name}: the head reads with an error"
        );
        named.push((name, parents(&extract("H.pas", &code), name)));
    }
    let expected: Vec<(&str, Vec<String>)> =
        heads.iter().map(|(name, _)| (*name, Vec::new())).collect();
    assert_eq!(named, expected);
}

/// A comment before a parent list the tree reads cleanly leaves its
/// parents, whatever error the class body has.
#[test]
fn g20_a_comment_before_a_clean_parent_list_leaves_the_parents() {
    let heads = [
        "class(TBase, IFoo)",
        "class { note } (TBase, IFoo)",
        "class // note\n    (TBase, IFoo)",
    ];
    let bodies = [
        "procedure Exec; safecall;",
        "procedure Exec; safecall; deprecated;",
        "procedure W<T: class, constructor>(A: T);",
        "procedure Ext; external 'lib.dll' name 'Ext';",
        "function Get: HResult; stdcall; safecall;",
    ];
    let mut named = Vec::new();
    let mut expected = Vec::new();
    for (h, head) in heads.iter().enumerate() {
        for (b, body) in bodies.iter().enumerate() {
            let name = format!("TP{h}{b}");
            let code = head_unit(
                &name,
                head,
                &["procedure Before;", body, "procedure After;"],
            );
            assert!(
                parse(&pre_parse(&code)).root_node().has_error(),
                "{name}: the body reads with an error"
            );
            named.push((name.clone(), parents(&extract("H.pas", &code), &name)));
            expected.push((
                name,
                vec!["extends TBase".to_string(), "implements IFoo".to_string()],
            ));
        }
    }
    assert_eq!(named, expected);
}

// ----- #2778: an attribute on a routine parameter ----------------------------

/// The issue's own unit, with its bodies calling `Self.Before`.
const MIN_PAS: &str = "unit Min;

interface

type
  TMin = class
  public
    procedure Before;
    procedure WithRef(const [ref] AValue: Integer; const AOther: string);
    procedure After;
  end;

  TNext = class
  public
    procedure Other;
  end;

const
  CAfterClass = 1;

implementation

procedure TMin.Before;
begin
end;

procedure TMin.WithRef(const [ref] AValue: Integer; const AOther: string);
begin
  Self.Before;
end;

procedure TMin.After;
begin
  Self.Before;
end;

procedure TNext.Other;
begin
end;

end.
";

#[test]
fn pr2778_keeps_every_class_member_after_a_const_ref_parameter() {
    let result = extract("Min.pas", MIN_PAS);
    assert_eq!(
        of_kind(&result, NodeKind::Method),
        [
            "TMin::After:10",
            "TMin::Before:8",
            "TMin::WithRef:9",
            "TNext::Other:15"
        ]
    );
    // The parameter after the attribute is not a field of the class.
    assert!(of_kind(&result, NodeKind::Field).is_empty());
    assert_eq!(of_kind(&result, NodeKind::Constant), ["CAfterClass:19"]);
}

#[test]
fn pr2778_keeps_the_member_after_a_ref_parameter_that_ends_its_list() {
    let code = MIN_PAS
        .replace(
            "procedure WithRef(const [ref] AValue: Integer; const AOther: string);",
            "procedure WithRef(const [ref] AValue: Integer);",
        )
        .replace(
            "procedure TMin.WithRef(const [ref] AValue: Integer; const AOther: string);",
            "procedure TMin.WithRef(const [ref] AValue: Integer);",
        );
    let result = extract("Min.pas", &code);
    assert_eq!(
        of_kind(&result, NodeKind::Method),
        [
            "TMin::After:10",
            "TMin::Before:8",
            "TMin::WithRef:9",
            "TNext::Other:15"
        ]
    );
}

#[test]
fn pr2778_keeps_the_attribute_in_the_signature_as_the_source_writes_it() {
    let result = extract("Min.pas", MIN_PAS);
    assert_eq!(
        node(&result, "TMin::WithRef").signature.as_deref(),
        Some("(const [ref] AValue: Integer; const AOther: string)")
    );
}

/// Upstream's case calls `Self.Before` without parentheses, which only the
/// paren-less call reading of the Pascal scope reader records.
#[test]
#[ignore = "B-PAS2: a paren-less call (`Self.Before;`) is recorded by the Pascal scope reader"]
fn pr2778_reads_the_calls_in_the_body_of_a_routine_whose_header_has_an_attribute() {
    let result = extract("Min.pas", MIN_PAS);
    assert_eq!(calls_from(&result, "TMin::WithRef"), ["Self.Before:29"]);
}

/// The same with the call written with parentheses, which the walk reads.
#[test]
fn pr2778_reads_a_call_in_the_body_of_a_routine_whose_header_has_an_attribute() {
    let code = MIN_PAS.replace(
        "  Self.Before;\nend;\n\nprocedure TMin.After;",
        "  Self.Before();\nend;\n\nprocedure TMin.After;",
    );
    let result = extract("Min.pas", &code);
    assert_eq!(calls_from(&result, "TMin::WithRef"), ["Self.Before:29"]);
}

#[test]
fn pr2778_takes_attributes_before_or_after_the_modifier_stacked_or_spanning_lines() {
    let code = "unit People;

interface

type
  TRec = record
    A: Integer;
    class operator Implicit(const [ref] Src: TRec): Integer;
    procedure CopyFrom([ref] const Source: TRec);
    procedure AfterRec;
  end;

  TPeopleController = class(TMVCController)
  public
    [MVCPath('/people')]
    [MVCHTTPMethod([httpPOST])]
    function CreatePerson([MVCFromBody] const Person: TPerson): IMVCResponse;
    function Search(const [MVCFromQueryString('q', '')] Query: string;
      [MVCFromHeader('X-Page')] [MVCInject] Page: Integer;
      const [MVCFromQueryString('order',
        'name')] Order: string): IMVCResponse;
    function Find<T>(const [ref] Key: TKey): T;
    procedure Last;
  end;

implementation

end.
";
    let result = extract("People.pas", code);
    assert_eq!(
        of_kind(&result, NodeKind::Method),
        [
            "TPeopleController::CreatePerson:15",
            "TPeopleController::Find<T>:22",
            "TPeopleController::Last:23",
            "TPeopleController::Search:18",
            "TRec::AfterRec:10",
            "TRec::CopyFrom:9",
            "TRec::Implicit:8",
        ]
    );
    assert_eq!(
        node(&result, "TPeopleController::CreatePerson")
            .signature
            .as_deref(),
        Some("([MVCFromBody] const Person: TPerson): IMVCResponse")
    );
    assert_eq!(
        node(&result, "TRec::CopyFrom").signature.as_deref(),
        Some("([ref] const Source: TRec)")
    );
}

#[test]
fn pr2778_blanks_only_parameter_attributes_keeping_every_offset() {
    let query = "[MVCFromQueryString('q', '')]";
    let page = "[MVCFromHeader('X-Page')]";
    let code = [
        format!("procedure Search(const {query} Query: string;"),
        format!("  {page}"),
        "  Page: Integer);".to_string(),
    ]
    .join("\r\n");
    let out = pre_parse(&code);
    assert_eq!(out.len(), code.len());
    assert_eq!(
        out.split("\r\n").collect::<Vec<_>>(),
        [
            format!(
                "procedure Search(const {} Query: string;",
                " ".repeat(query.len())
            ),
            format!("  {}", " ".repeat(page.len())),
            "  Page: Integer);".to_string(),
        ]
    );
}

#[test]
fn pr2778_leaves_brackets_alone_everywhere_else() {
    let code = "unit Keep;

interface

type
  TOwner = class
  private
    [Weak] FOwner: TObject;
    FItems: array[0..1] of Integer;
  public
    [MVCPath('/x')]
    procedure Get(const Options: TOptions = [ooA, ooB]; Count: Integer = 1);
    property Items[Index: Integer]: Integer read GetItem;
  end;

implementation

{ procedure Old(const [ref] A: Integer); }
// function Older([ref] const A: Integer): Integer;

procedure TOwner.Get(const Options: TOptions = [ooA, ooB]; Count: Integer = 1);
begin
  Foo([1, 2]);
  Bar(Format('%d', [Count]), [ooA]);
  WriteLn('procedure Fake(const [ref] A: Integer)');
  FItems[0] := Ord(ooA in [ooA]);
  Count := Operator([1, 2]); // Delphi doesn't reserve `operator`
end;

end.
";
    assert_eq!(pre_parse(code), code);
}

// ----- #2781: a `for var … in` loop -------------------------------------------

const LOOP_PAS: &str = "unit Loop;

interface

type
  TItem = class
  public
    function DropIfEmpty: Boolean;
  end;

procedure WithVar(const AList: TArray<TItem>);
procedure WithDecl(const AList: TArray<TItem>);

implementation

function TItem.DropIfEmpty: Boolean;
begin
  Result := True;
end;

procedure WithVar(const AList: TArray<TItem>);
begin
  for var lItem in AList do
    lItem.DropIfEmpty;
end;

procedure WithDecl(const AList: TArray<TItem>);
var
  lItem: TItem;
begin
  for lItem in AList do
    lItem.DropIfEmpty;
end;

end.
";

#[test]
#[ignore = "B-PAS2: a paren-less call (`lItem.DropIfEmpty;`) is recorded by the Pascal scope reader"]
fn pr2781_reads_the_call_in_the_body_of_a_for_var_in_loop() {
    let result = extract("Loop.pas", LOOP_PAS);
    assert_eq!(calls_from(&result, "WithVar"), ["lItem.DropIfEmpty:24"]);
    assert_eq!(calls_from(&result, "WithDecl"), ["lItem.DropIfEmpty:32"]);
}

/// The same with the calls written with parentheses, which the walk reads.
#[test]
fn pr2781_reads_a_call_in_the_body_of_a_for_var_in_loop_as_for_a_declared_variable() {
    let code = LOOP_PAS.replace("lItem.DropIfEmpty;", "lItem.DropIfEmpty();");
    let result = extract("Loop.pas", &code);
    assert_eq!(calls_from(&result, "WithVar"), ["lItem.DropIfEmpty:24"]);
    assert_eq!(calls_from(&result, "WithDecl"), ["lItem.DropIfEmpty:32"]);
}

const FORMS_PAS: &str = "unit Forms;

interface

implementation

procedure Run(const D: TDictionary<string, TList<Integer>>; const L: TArray<TItem>);
begin
  for var P: TPair<string, TList<Integer>> in D do
    P.Value.Clear;
  for var Q: System.Generics.Collections.TPair<string, Integer> in Pairs do Q.Free;
  TParallel.For(0, 9, procedure(I: Integer)
    begin
      for var X in L do X.Reset;
    end);
  if Assigned(L) then for var Y in L do Y.Done;
end;

end.
";

#[test]
fn pr2781_parses_generic_and_dotted_loop_types_anonymous_methods_and_one_line_loops() {
    assert!(!parse(&pre_parse(FORMS_PAS)).root_node().has_error());
    assert!(parse(FORMS_PAS).root_node().has_error());
}

#[test]
#[ignore = "B-PAS2: paren-less calls (`Q.Free`, `X.Reset`, `Y.Done`) are recorded by the Pascal scope reader"]
fn pr2781_reads_the_calls_of_generic_and_dotted_loops_under_their_routine() {
    let result = extract("Forms.pas", FORMS_PAS);
    // `P.Value.Clear` is a chain on a loop variable whose type the parse
    // doesn't keep, so no bare `Clear` is named for it (#2550); the anonymous
    // method's call belongs to `Run`.
    assert_eq!(
        calls_from(&result, "Run"),
        [
            "Q.Free:11",
            "TParallel.For:12",
            "X.Reset:14",
            "Assigned:16",
            "Y.Done:16"
        ]
    );
}

/// The calls of those loops written with parentheses, under their routine.
#[test]
fn pr2781_reads_the_calls_of_generic_and_dotted_loops_written_with_parentheses() {
    let code = FORMS_PAS
        .replace("Q.Free;", "Q.Free();")
        .replace("X.Reset;", "X.Reset();")
        .replace("Y.Done;", "Y.Done();");
    let result = extract("Forms.pas", &code);
    assert_eq!(
        calls_from(&result, "Run"),
        [
            "Q.Free:11",
            "TParallel.For:12",
            "X.Reset:14",
            "Assigned:16",
            "Y.Done:16"
        ]
    );
}

#[test]
fn pr2781_blanks_only_the_inline_var_and_its_type_keeping_every_offset() {
    let blank = |line: &str, parts: &[&str]| {
        parts.iter().fold(line.to_string(), |text, part| {
            text.replacen(part, &" ".repeat(part.len()), 1)
        })
    };
    let lines = [
        "for var lItem in AList do",
        "for var lHandle: THandle in lHandles do",
        "for var P: TPair<string, TList<Integer>>",
        "  in D do",
    ];
    let out = pre_parse(&lines.join("\r\n"));
    assert_eq!(
        out.split("\r\n").collect::<Vec<_>>(),
        [
            blank(lines[0], &["var"]),
            blank(lines[1], &["var", ": THandle"]),
            blank(lines[2], &["var", ": TPair<string, TList<Integer>>"]),
            lines[3].to_string(),
        ]
    );
}

#[test]
fn pr2781_leaves_every_other_for_alone() {
    let code = "unit Keep;

interface

type
  TStringHelper = record helper for string
    function Upper: string;
  end;

implementation

procedure Run(const L: TArray<Integer>);
var
  N: Integer;
begin
  for var I := 0 to 9 do Use(I);
  for var J: Integer := 0 to 9 do Use(J);
  for N in L do Use(N);
  for N := High(L) downto 0 do Use(N);
  // for var Old in L do Use(Old);
  { for var Older in L do }
  WriteLn('for var Text in L do');
end;

end.
";
    assert_eq!(pre_parse(code), code);
}

// ----- #2816: Delphi syntax the grammar has no rule for -----------------------

const OVERRIDES: &str = "unit Marks;

interface

type
  TMarkList = class(TObjectList)
  protected
    function GetItem(Index: Integer): TObject;
    property OwnsObjects;
  public
    constructor Create;
    property Items[Index: Integer]: TObject read GetItem; default;
  end;

  TEditor = class(TCustomControl)
  published
    property Align;
    property Cursor default crIBeam;
    class property Tag;
    property Lines: TStrings read FLines;
    procedure Paint;
  end;

implementation

procedure TEditor.Paint;
begin
  Refresh(1);
end;

end.
";

const HEADERS: &str = "unit Headers;

interface

procedure KeyUp;
function Size: Integer;
procedure Generate;

implementation

procedure KeyUp;
{$IFDEF LINUX}
var
  Code: Byte;
{$ENDIF}
begin
  Translate(1);
end;

function Size: Integer; {$IFDEF HASINLINE}inline;{$ENDIF}
begin
  Result := Measure(1);
end;

procedure Generate;
{$IFDEF LLVM}
{$IFDEF LLVM_EXECUTE}
var
  Engine: Pointer;
{$ENDIF}
{$ENDIF}
begin
  Emit(1);
end;

end.
";

const BEGINS: &str = "unit Begins;

interface

procedure Click;
procedure After;

implementation

procedure Click;
var
  I: Integer;
{$IFDEF FOLDING}
  Index: Integer;
begin
  Fold(1);
  if I > 0 then
  begin
    Exit;
  end;
{$ELSE}
begin
{$ENDIF}
  Paint(1);
end;

procedure After;
begin
  Finish(1);
end;

end.
";

const ASSEMBLER: &str = "unit Assembler;

interface

function Log2Of(const V: Double): Double;
function DivMod10(var Dividend: Cardinal): Cardinal;
procedure Fill(P: Pointer);
procedure After;

implementation

procedure Fill(P: Pointer);
{$IFDEF FPC}nostackframe; assembler; asm {$ELSE} asm .noframe {$ENDIF}
  mov eax, 1
end;

function Log2Of(const V: Double): Double;
{$IFDEF WIN32_ASM}
asm
  fld1
  fld V
  fyl2x
{$ELSE}
begin
  Result := Log2(V);
{$ENDIF}
end;

function DivMod10(var Dividend: Cardinal): Cardinal;
{$IFNDEF WIN32_ASM}
var
  Divided: Cardinal;
begin
  Divided := Dividend div 10;
  Result := Remainder(Dividend, Divided);
{$ELSE}
const
  C10: Cardinal = 10;
asm
  mov ecx, eax
  div C10
{$ENDIF}
end;

procedure After;
begin
  Finish(1);
end;

end.
";

const RERAISES: &str = "unit Reraises;

interface

procedure Load;
procedure Parse;

implementation

procedure Load;
begin
  try
    Read(1);
  except
    Log(1);
    raise;
  end
end;

procedure Parse;
begin
  try
    Scan(1);
  except
    on E: EConvertError do
      Recover(1);
    else raise
  end;
end;

end.
";

const RECORDS: &str = "unit Records;

interface

type
  TClient = class
  private
    fIn: record
      Headers: Pointer;
      URL, Method: string;
    end;
    fRows: array of packed record
      Id: Integer;
    end;
    fCount: Integer;
  public
    procedure Send;
  end;

  TCaches = array[1..4] of record
    Size: Integer;
  end;

  TState = record
    Seed: Integer;
    Data: record
      case Integer of
        0: (Lc: Pointer)
    end
  end;

var
  PosixInject: record
    GetSmbios: function(Index: Integer): string;
    OnIdle: procedure of object;
  end;
  Ready: Boolean;

const
  Origin: record X, Y: Integer; end = (X: 0; Y: 0);

implementation

procedure TClient.Send;
begin
  Post(fIn.URL);
end;

end.
";

const LABELS: &str = "unit Labels;

interface

function Find(P: PChar): Integer;
procedure After;

implementation

function Find(P: PChar): Integer;
label
  fnd, quit;
begin
  Result := 0;
  if P = nil then
    goto quit;
  if Match(P) then
    goto fnd;
  goto quit;
fnd:
  Result := 1;
quit:
end;

procedure After;
begin
  Finish(1);
end;

end.
";

const ALTERNATIVES: &str = "unit Alternatives;

interface

function Repeated(Op: Integer): Integer;
function Pick(Lookup: Pointer): Integer;

implementation

function Repeated(Op: Integer): Integer;
begin
  Result := 0;
  case Op of
    1:
      {$IFDEF UNICODE}
      begin
        CountWide(Result);
      end;
      {$ELSE}
      while Result < 10 do
        CountAnsi(Result);
      {$ENDIF}
    2:
      Result := 2;
  end;
end;

function Pick(Lookup: Pointer): Integer;
begin
  if Lookup = nil then
    {$IFDEF ASMX86}
    Result := PosAsm(0)
    {$ELSE}
    Result := PosPas(0)
    {$ENDIF}
  else
    Result := PosLookup(Lookup);
end;

end.
";

const UNITS: [(&str, &str); 8] = [
    ("re-published properties", OVERRIDES),
    ("conditionals after routine headers", HEADERS),
    ("branches that open the same begin", BEGINS),
    ("an assembler and a Pascal version of a body", ASSEMBLER),
    ("re-raises", RERAISES),
    ("anonymous records", RECORDS),
    ("a label that ends a block", LABELS),
    ("alternative statements where one goes", ALTERNATIVES),
];

#[test]
fn pr2816_parses_a_unit_whole_past_each_shape() {
    for (name, code) in UNITS {
        assert!(parses_whole(code), "{name}");
    }
}

/// Each unit is broken as written: the pre-parse is what makes it whole.
#[test]
fn pr2816_each_unit_breaks_as_written() {
    for (name, code) in UNITS {
        assert!(parse(code).root_node().has_error(), "{name}");
    }
}

#[test]
fn pr2816_keeps_a_class_whole_past_its_re_published_properties() {
    let result = extract("Marks.pas", OVERRIDES);
    let names = names(&result);
    for name in ["TMarkList::GetItem", "TMarkList::Create", "TEditor::Paint"] {
        assert!(names.iter().any(|n| n == name), "{name}: {names:?}");
    }
    // An override declares nothing new.
    assert!(!names.iter().any(|n| n == "TMarkList::OwnsObjects"));
    assert!(!names.iter().any(|n| n == "TEditor::Align"));
    assert_eq!(calls(&result), ["Paint->Refresh"]);
}

#[test]
fn pr2816_gives_each_routine_its_calls_past_a_conditional_after_its_header() {
    assert_eq!(
        calls(&extract("Headers.pas", HEADERS)),
        ["Generate->Emit", "KeyUp->Translate", "Size->Measure"]
    );
    assert_eq!(
        calls(&extract("Begins.pas", BEGINS)),
        ["After->Finish", "Click->Fold", "Click->Paint"]
    );
    assert_eq!(
        calls(&extract("Assembler.pas", ASSEMBLER)),
        ["After->Finish", "DivMod10->Remainder", "Log2Of->Log2"]
    );
}

#[test]
fn pr2816_gives_each_routine_its_calls_past_a_re_raise_and_a_label_that_ends_a_block() {
    assert_eq!(
        calls(&extract("Reraises.pas", RERAISES)),
        ["Load->Log", "Load->Read", "Parse->Recover", "Parse->Scan"]
    );
    assert_eq!(
        calls(&extract("Labels.pas", LABELS)),
        ["After->Finish", "Find->Match"]
    );
}

#[test]
fn pr2816_keeps_a_declaration_of_an_anonymous_record_type_and_every_declaration_after_it() {
    let result = extract("Records.pas", RECORDS);
    let names = names(&result);
    for name in ["TClient::Send", "TCaches", "TState", "Origin"] {
        assert!(names.iter().any(|n| n == name), "{name}: {names:?}");
    }
    // The record's own fields are no members of the class around it.
    assert!(!names.iter().any(|n| n == "TClient::URL"));
    assert!(!names.iter().any(|n| n == "GetSmbios"));
    assert_eq!(calls(&result), ["Send->Post"]);
}

#[test]
fn pr2816_reads_alternative_statements_where_one_goes_as_one_block() {
    assert_eq!(
        calls(&extract("Alternatives.pas", ALTERNATIVES)),
        [
            "Pick->PosAsm",
            "Pick->PosLookup",
            "Pick->PosPas",
            "Repeated->CountAnsi",
            "Repeated->CountWide"
        ]
    );
}

#[test]
fn pr2816_keeps_every_offset_and_line_crlf_and_lone_cr_included() {
    for (name, code) in UNITS {
        for breaks in ["\n", "\r\n", "\r"] {
            let text = code.replace('\n', breaks);
            let out = pre_parse(&text);
            assert_eq!(out.len(), text.len(), "{name}");
            let lines = |s: &str| -> Vec<usize> {
                s.bytes()
                    .enumerate()
                    .filter(|&(_, b)| b == b'\n' || b == b'\r')
                    .map(|(at, _)| at)
                    .collect()
            };
            assert_eq!(lines(&out), lines(&text), "{name}");
            assert_eq!(crlf_breaks(&out), crlf_breaks(&text), "{name}");
        }
        // A CRLF unit parses whole as its LF form does.
        assert!(parses_whole(&code.replace('\n', "\r\n")), "{name}");
    }
}

#[test]
fn pr2816_writes_the_words_it_needs_where_the_grammar_reads_them() {
    let blank = |s: &str| {
        s.chars()
            .map(|c| if c == '\r' || c == '\n' { c } else { ' ' })
            .collect::<String>()
    };
    assert_eq!(
        pre_parse("  1: {$IFDEF U} A(1); {$ELSE} B(2); {$ENDIF}\n"),
        "  1: begin      A(1); ;       B(2); end;    \n"
    );
    assert_eq!(
        pre_parse("  Data: record X: Integer; end;\n"),
        format!("  Data: string{};\n", blank(" X: Integer; end"))
    );
    assert_eq!(
        pre_parse("  Data: packed record X: Integer; end end;\n"),
        format!("  Data: string{};   end;\n", blank(" record X: Integer; "))
    );
    assert_eq!(
        pre_parse("  else raise\n  end;\n"),
        "  else ;    \n  end;\n"
    );
}

#[test]
fn pr2816_leaves_alone_what_the_grammar_reads_as_it_is() {
    let code = "unit Keep;

interface

type
  TList<T: record> = class
    property Items[Index: Integer]: T read GetItem; default;
    property Count: Integer read FCount;
    Value: {$IFDEF CPU64} Int64 {$ELSE} Integer {$ENDIF};
  end;
  TRec = record
    X: Integer;
  end;

function Load: Integer;

implementation

function Load: Integer;
{$IFDEF PUREPASCAL}
var
  I: Integer;
begin
  Result := Read(I);
end;
{$ELSE}
asm
  mov eax, 1
end;
{$ENDIF}

procedure Run;
begin
  with List do
    {$IFDEF CPU64}
    if A = B then
    {$ELSE}
    if C = D then
    {$ENDIF}
      Exit;
  if Ready then {$IFDEF X} Go(1); {$ELSE} Stay(1); {$ENDIF}
  raise EAbort.Create('stop');
  WriteLn('raise; property X; quit:');
end;

end.
";
    assert_eq!(pre_parse(code), code);
}
