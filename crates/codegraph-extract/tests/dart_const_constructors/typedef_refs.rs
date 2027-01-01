//! A Dart typedef references the types it aliases (upstream #2763, #2327,
//! `dart-typedef-refs.test.ts` and its kernel-parity fixture
//! `TortureTypedefs.dart`): a function type's return and parameter types,
//! generic arguments, record fields, a type parameter's bound, and the legacy
//! form's return and parameter types, each from the typedef and on the
//! type's name. A type parameter, the typedef's own or a generic function
//! type's, means that parameter; an import prefix names no type; and a legacy
//! typedef is named by its own name, not its return type.

use codegraph_core::types::{EdgeKind, ExtractionResult, Language, NodeKind};
use codegraph_extract::extract_source;

/// Every typedef shape: new style and legacy, generic, prefixed, annotated,
/// wrapped.
const SOURCE: &str = "import 'model.dart' as m;

class Report {
  final int score;
  const Report(this.score);
}

typedef ReportCallback = void Function(Report r);
typedef ReportMaker = Report Function();
typedef Reports = List<Report>;
typedef ReportsByName = Map<String, Report>;
typedef Results = Future<List<Report>?> Function(int page);
typedef void LegacyCallback(Report r);
typedef Report LegacyMaker(int n);
typedef List<Report> LegacyLoader([Report? seed]);
typedef m.Report PrefixedLegacy(m.Report r);
typedef Mapper<T> = T Function(Report r);
typedef Picker = T Function<T>(T a, Report r);
typedef T LegacyPicker<T>(T a, Report r);
typedef Bounded<X extends Report> = List<X>;
typedef Sdk = Future<String>;
typedef Dynamic = dynamic Function(int n);
typedef Prefixed = m.Report;
typedef Named = void Function({required Report report, int? n});
typedef Pair = (Report, {m.Report other});
typedef Nested = void Function(Report Function(int) make);
/// Documented.
@Deprecated('Use ReportCallback')
typedef OldCallback = void Function(Report r);
typedef Formatted =
    Map<String, Report> Function(
      Report first,
      Report second,
    );
";

fn extract(source: &str) -> ExtractionResult {
    extract_source("lib/typedefs.dart", source, Some(Language::Dart))
}

/// `<typedef> <type>` for every `references` ref out of a typedef, sorted.
fn typedef_refs(result: &ExtractionResult) -> Vec<String> {
    let mut refs: Vec<String> = result
        .unresolved_references
        .iter()
        .filter(|r| r.reference_kind == EdgeKind::References)
        .filter_map(|r| {
            let from = result.nodes.iter().find(|n| n.id == r.from_node_id)?;
            (from.kind == NodeKind::TypeAlias)
                .then(|| format!("{} {}", from.name, r.reference_name))
        })
        .collect();
    refs.sort();
    refs
}

fn for_both_line_ends(check: impl Fn(&str)) {
    check(SOURCE);
    check(&SOURCE.replace('\n', "\r\n"));
}

#[test]
fn a_legacy_typedef_is_named_by_its_own_name_not_its_return_type() {
    for_both_line_ends(|source| {
        let result = extract(source);
        let names: Vec<&str> = result
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::TypeAlias)
            .map(|n| n.name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "ReportCallback",
                "ReportMaker",
                "Reports",
                "ReportsByName",
                "Results",
                "LegacyCallback",
                "LegacyMaker",
                "LegacyLoader",
                "PrefixedLegacy",
                "Mapper",
                "Picker",
                "LegacyPicker",
                "Bounded",
                "Sdk",
                "Dynamic",
                "Prefixed",
                "Named",
                "Pair",
                "Nested",
                "OldCallback",
                "Formatted",
            ]
        );
        // An annotated typedef keeps the dartdoc above its annotation.
        let old = result
            .nodes
            .iter()
            .find(|n| n.name == "OldCallback")
            .expect("OldCallback");
        assert_eq!(old.docstring.as_deref(), Some("Documented."));
    });
}

#[test]
fn every_type_the_alias_names_is_referenced_from_the_typedef() {
    for_both_line_ends(|source| {
        let result = extract(source);
        // Built-ins (`void`, `int`, `String`, `dynamic`) are no references,
        // an import prefix (`m`) is none, and neither is a type parameter
        // (`T`, `X`), declared by the typedef or by a generic function type.
        assert_eq!(
            typedef_refs(&result),
            [
                "Bounded List",
                "Bounded Report",
                "Formatted Map",
                "Formatted Report",
                "Formatted Report",
                "Formatted Report",
                "LegacyCallback Report",
                "LegacyLoader List",
                "LegacyLoader Report",
                "LegacyLoader Report",
                "LegacyMaker Report",
                "LegacyPicker Report",
                "Mapper Report",
                "Named Report",
                "Nested Report",
                "OldCallback Report",
                "Pair Report",
                "Pair Report",
                "Picker Report",
                "Prefixed Report",
                "PrefixedLegacy Report",
                "PrefixedLegacy Report",
                "ReportCallback Report",
                "ReportMaker Report",
                "Reports List",
                "Reports Report",
                "ReportsByName Map",
                "ReportsByName Report",
                "Results Future",
                "Results List",
                "Results Report",
                "Sdk Future",
            ]
        );
        // Each sits on the type's name, where resolution reads an import
        // prefix back.
        let lines: Vec<&str> = source.split('\n').collect();
        for r in result.unresolved_references.iter().filter(|r| {
            result
                .nodes
                .iter()
                .any(|n| n.id == r.from_node_id && n.kind == NodeKind::TypeAlias)
        }) {
            let line = lines[usize::try_from(r.line - 1).unwrap()];
            let at = usize::try_from(r.col).unwrap();
            assert!(
                line.get(at..)
                    .is_some_and(|rest| rest.starts_with(&r.reference_name)),
                "{} at {}:{}",
                r.reference_name,
                r.line,
                r.col
            );
        }
        // The file takes none of them: no type is credited twice.
        let file = result
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::File)
            .expect("file node");
        assert!(
            !result
                .unresolved_references
                .iter()
                .any(|r| r.from_node_id == file.id && r.reference_kind == EdgeKind::References),
            "{:#?}",
            result.unresolved_references
        );
    });
}

/// The kernel-parity fixture: every typedef shape, its CRLF variant reading
/// alike.
#[test]
fn the_typedef_fixture_reads_alike_with_crlf_line_ends() {
    let source =
        include_str!("../fixtures/dart_typedefs/TortureTypedefs.dart").replace("\r\n", "\n");
    let lf = extract_source("TortureTypedefs.dart", &source, Some(Language::Dart));
    let crlf = extract_source(
        "TortureTypedefs.dart",
        &source.replace('\n', "\r\n"),
        Some(Language::Dart),
    );
    assert!(lf.nodes.len() >= 40, "{}", lf.nodes.len());
    let shape = |result: &ExtractionResult| -> (Vec<String>, Vec<String>) {
        let mut nodes: Vec<String> = result
            .nodes
            .iter()
            .map(|n| format!("{} {} {}", n.kind.as_str(), n.qualified_name, n.start_line))
            .collect();
        nodes.sort();
        let mut refs: Vec<String> = result
            .unresolved_references
            .iter()
            .map(|r| {
                format!(
                    "{} {} {}:{}",
                    r.reference_kind.as_str(),
                    r.reference_name,
                    r.line,
                    r.col
                )
            })
            .collect();
        refs.sort();
        (nodes, refs)
    };
    assert_eq!(shape(&lf), shape(&crlf));
    // Type parameters are no references, the typedef's own, a bound's, or a
    // generic function type's (`Outer<S> = S Function<U>(U u, S s, T t)`
    // references the class `T`, which no parameter declares there), and an
    // import prefix names none (`m.T` is the model's `T`).
    let of = |name: &str| -> Vec<String> {
        let node = lf
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::TypeAlias && n.name == name)
            .unwrap_or_else(|| panic!("typedef {name}"));
        let mut refs: Vec<String> = lf
            .unresolved_references
            .iter()
            .filter(|r| r.from_node_id == node.id && r.reference_kind == EdgeKind::References)
            .map(|r| r.reference_name.clone())
            .collect();
        refs.sort();
        refs
    };
    assert_eq!(of("Outer"), ["T"]);
    assert_eq!(of("Shadow"), ["T"]);
    assert_eq!(of("SelfBounded"), ["Comparable"]);
    assert_eq!(of("TwoParams"), ["List", "Map", "Report"]);
    assert_eq!(of("Opt"), ["Report"]);
    assert_eq!(of("UpperPrefixed"), ["Report"]);
    assert_eq!(of("PrefixedGeneric"), ["Box", "Report"]);
    assert_eq!(of("Tagged"), ["Report", "Report"]);
    assert_eq!(of("Commented"), ["Report", "Report"]);
    assert!(of("Void").is_empty());
}
