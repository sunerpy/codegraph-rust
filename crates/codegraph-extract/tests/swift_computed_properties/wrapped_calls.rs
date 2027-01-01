//! A Swift call keeps its name and receiver through a prefix operator, `try`
//! and `await` (upstream #2686, its kernel-parity fixture
//! `TortureWrappedCalls.swift`).
//!
//! tree-sitter-swift 0.7.4 wraps a prefix operator around the whole member
//! access it is written before: `!isReady()` is a call of `!isReady`, and
//! `!store.contains(id)` a call of `!store.contains`. `try` and `await` before
//! a chain bind to the part before its last call: `try! Decoder().decode(d)`
//! is `.decode(d)` on `try! Decoder()`. None of them changes what is called.
//! An operator applied to a parenthesized value parses as a call of the
//! operator: `!(x)` calls `!` (a project may declare `prefix func !`), and
//! `-(x)`, with no callee node at all, is no call.

use codegraph_core::types::{EdgeKind, ExtractionResult, Language};
use codegraph_extract::extract_source;

fn fixture() -> String {
    include_str!("../fixtures/swift_wrapped_calls/TortureWrappedCalls.swift").replace("\r\n", "\n")
}

fn extract(source: &str) -> ExtractionResult {
    extract_source("TortureWrappedCalls.swift", source, Some(Language::Swift))
}

/// The names of the `kind` references on the first line of `source` holding
/// `text`, sorted.
fn on(result: &ExtractionResult, source: &str, text: &str, kind: EdgeKind) -> Vec<String> {
    let line = source
        .split('\n')
        .position(|line| line.contains(text))
        .unwrap_or_else(|| panic!("fixture line `{text}`"));
    let line = i64::try_from(line + 1).expect("line number");
    let mut names: Vec<String> = result
        .unresolved_references
        .iter()
        .filter(|r| r.line == line && r.reference_kind == kind)
        .map(|r| r.reference_name.clone())
        .collect();
    names.sort();
    names
}

fn assert_wrapped_calls(source: &str) {
    let result = extract(source);
    let calls = |text: &str| on(&result, source, text, EdgeKind::Calls);
    let references = |text: &str| on(&result, source, text, EdgeKind::References);
    assert_eq!(calls("let a = !isReady()"), ["isReady"]);
    assert_eq!(calls("let b = !store.contains(id)"), ["store.contains"]);
    assert_eq!(calls("let c = !Config.check()"), ["Config.check"]);
    assert_eq!(calls("let d = -abs(id)"), ["abs"]);
    assert_eq!(
        calls("let e = !Settings.Defaults.isOn()"),
        ["Settings.Defaults.isOn"]
    );
    assert_eq!(
        references("let e = !Settings.Defaults.isOn()"),
        ["Settings"]
    );
    assert_eq!(references("let h = !Config.shared.isEnabled"), ["Config"]);
    assert_eq!(references("let i = ~Mask.all.rawValue"), ["Mask"]);
    assert_eq!(
        calls("var negated: Bool = !Store.isEmpty()"),
        ["Store.isEmpty"]
    );
    assert_eq!(
        calls("let j = try! Decoder()"),
        ["Decoder", "Decoder().decode"]
    );
    assert_eq!(
        calls("let k = try Parser.make()"),
        ["Parser.make", "Parser.make().parse"]
    );
    assert_eq!(
        calls("let l = try! Parser.make().tokens()"),
        [
            "Parser.make",
            "Parser.make().tokens",
            "Parser.make().tokens().first"
        ]
    );
    assert_eq!(calls("let o = try !isValid(data)"), ["isValid"]);
    assert_eq!(calls("let q = !(items.isEmpty)"), ["!"]);
    assert!(calls("let r = -(id + 1)").is_empty());
    assert!(calls("let s = -(id)").is_empty());
    assert_eq!(calls("return !store.remove(id)"), ["store.remove"]);
    assert_eq!(calls("guard !Task.isCancelled"), ["isReady"]);
    assert_eq!(references("guard !Task.isCancelled"), ["Task"]);
    // Unchanged: an implicit member keeps its dot, a lowercase chain stays
    // bare.
    assert_eq!(
        calls("let p: Result<Int, Error> = .success(id)"),
        [".success"]
    );
    assert_eq!(
        calls("let n = await loader.load().items()"),
        ["items", "loader.load"]
    );
}

#[test]
fn a_call_through_a_prefix_operator_try_or_await_keeps_its_name_and_receiver() {
    assert_wrapped_calls(&fixture());
}

/// The same with CRLF line ends: every reference, and where it is, is the
/// LF text's.
#[test]
fn a_wrapped_call_reads_alike_with_crlf_line_ends() {
    let source = fixture();
    let crlf = source.replace('\n', "\r\n");
    assert_wrapped_calls(&crlf);
    let lf = extract(&source);
    let crlf = extract(&crlf);
    let refs = |result: &ExtractionResult| -> Vec<(String, String, i64, i64)> {
        let mut refs: Vec<_> = result
            .unresolved_references
            .iter()
            .map(|r| {
                (
                    r.reference_kind.as_str().to_string(),
                    r.reference_name.clone(),
                    r.line,
                    r.col,
                )
            })
            .collect();
        refs.sort();
        refs
    };
    assert_eq!(refs(&lf), refs(&crlf));
    assert!(lf.nodes.len() >= 5, "{:#?}", lf.nodes);
    assert_eq!(lf.nodes.len(), crlf.nodes.len());
}
