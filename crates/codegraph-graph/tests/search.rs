use std::collections::HashSet;
use std::sync::Arc;

use codegraph_core::deprioritize::DeprioritizeMatcher;
use codegraph_core::types::{Language, Node, NodeKind};
use codegraph_graph::query::{SearchOptions, parse_query, search_nodes};
use codegraph_store::Store;

fn temp_db_path(test_name: &str) -> std::path::PathBuf {
    let mut path = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    path.push(format!(
        "codegraph-graph-search-{test_name}-{}-{nanos}.db",
        std::process::id()
    ));
    path
}

#[allow(clippy::too_many_arguments)]
fn node(
    id: &str,
    kind: NodeKind,
    name: &str,
    qualified_name: &str,
    file_path: &str,
    language: Language,
    start_line: i64,
    end_line: i64,
    signature: Option<&str>,
    visibility: Option<&str>,
    is_exported: bool,
) -> Node {
    Node {
        id: id.to_string(),
        kind,
        name: name.to_string(),
        qualified_name: qualified_name.to_string(),
        file_path: file_path.to_string(),
        language,
        start_line,
        end_line,
        start_column: 0,
        end_column: 0,
        docstring: None,
        signature: signature.map(str::to_string),
        visibility: visibility.map(str::to_string),
        is_exported,
        is_async: false,
        is_static: false,
        is_abstract: false,
        decorators: Vec::new(),
        type_parameters: Vec::new(),
        return_type: None,
        updated_at: 1,
    }
}

/// The 13-node mini corpus byte-mirrored from `reference/golden/mini/colby.nodes.json`.
/// File nodes use the literal `file:{relpath}` id; symbols use the hashed ids.
fn mini_corpus() -> Vec<Node> {
    use Language::{Python, TypeScript};
    use NodeKind::{Class, File, Function, Import, Method};
    vec![
        node(
            "file:src/app.ts",
            File,
            "app.ts",
            "src/app.ts",
            "src/app.ts",
            TypeScript,
            1,
            10,
            None,
            None,
            false,
        ),
        node(
            "import:4ec14e7f870d20bf811e565c9993468c",
            Import,
            "./math",
            "./math",
            "src/app.ts",
            TypeScript,
            1,
            1,
            Some("import { Counter, add } from './math';"),
            None,
            false,
        ),
        node(
            "function:60629aa3876961b8bd3c07c43bbe6a37",
            Function,
            "runDemo",
            "runDemo",
            "src/app.ts",
            TypeScript,
            3,
            7,
            Some("(): number"),
            None,
            true,
        ),
        node(
            "file:src/math.ts",
            File,
            "math.ts",
            "src/math.ts",
            "src/math.ts",
            TypeScript,
            1,
            13,
            None,
            None,
            false,
        ),
        node(
            "function:cce15011e0125d59f6bef014ae79c04f",
            Function,
            "add",
            "add",
            "src/math.ts",
            TypeScript,
            1,
            3,
            Some("(left: number, right: number): number"),
            None,
            true,
        ),
        node(
            "class:7ac92ae0dce4208dfad9148e025726c4",
            Class,
            "Counter",
            "Counter",
            "src/math.ts",
            TypeScript,
            5,
            12,
            None,
            None,
            true,
        ),
        node(
            "method:89ae38f0afd5d9ed9a7eb3286a91a590",
            Method,
            "value",
            "Counter::value",
            "src/math.ts",
            TypeScript,
            6,
            6,
            None,
            Some("private"),
            false,
        ),
        node(
            "method:f501ba98441869bd251c636e30d31e3d",
            Method,
            "increment",
            "Counter::increment",
            "src/math.ts",
            TypeScript,
            8,
            11,
            Some("(step: number = 1): number"),
            None,
            false,
        ),
        node(
            "file:tools/greeter.py",
            File,
            "greeter.py",
            "tools/greeter.py",
            "tools/greeter.py",
            Python,
            1,
            12,
            None,
            None,
            false,
        ),
        node(
            "class:7ea38da25781893f519b36a80bfe6fb6",
            Class,
            "Greeter",
            "Greeter",
            "tools/greeter.py",
            Python,
            1,
            6,
            None,
            None,
            false,
        ),
        node(
            "method:d9785bc27131eb51e96712a75cf8b935",
            Method,
            "__init__",
            "Greeter::__init__",
            "tools/greeter.py",
            Python,
            2,
            3,
            Some("(self, prefix: str) -> None"),
            None,
            false,
        ),
        node(
            "method:3c01f33894e563f457be2f29fffca19c",
            Method,
            "greet",
            "Greeter::greet",
            "tools/greeter.py",
            Python,
            5,
            6,
            Some("(self, name: str) -> str"),
            None,
            false,
        ),
        node(
            "function:8a6f7270b7e9d62aee91dd9e70f126f3",
            Function,
            "make_greeting",
            "make_greeting",
            "tools/greeter.py",
            Python,
            9,
            11,
            Some("(name: str) -> str"),
            None,
            false,
        ),
    ]
}

fn corpus_store(test_name: &str) -> Store {
    let mut store = Store::open(&temp_db_path(test_name)).expect("open temp store");
    store.upsert_nodes(&mini_corpus()).expect("insert corpus");
    store
}

#[derive(serde::Deserialize)]
struct GoldenCase {
    query: String,
    #[serde(default)]
    options: GoldenOptions,
    results: Vec<GoldenResult>,
}

#[derive(serde::Deserialize, Default)]
struct GoldenOptions {
    #[serde(default)]
    kinds: Vec<String>,
    #[serde(default)]
    limit: Option<i64>,
}

#[derive(serde::Deserialize)]
struct GoldenResult {
    id: String,
    name: String,
    kind: String,
    score: f64,
}

fn load_golden() -> std::collections::BTreeMap<String, GoldenCase> {
    let raw = include_str!("../../../reference/golden/mini/search.golden.json");
    serde_json::from_str(raw).expect("parse golden")
}

fn options_from_golden(opts: &GoldenOptions) -> SearchOptions {
    let kinds = opts
        .kinds
        .iter()
        .map(|k| {
            NodeKind::ALL
                .into_iter()
                .find(|nk| nk.as_str() == k)
                .unwrap_or_else(|| panic!("unknown golden kind {k}"))
        })
        .collect();
    SearchOptions {
        kinds,
        languages: Vec::new(),
        limit: opts.limit,
        offset: None,
        seed_names: Vec::new(),
        deprioritize: None,
    }
}

fn assert_case(store: &Store, case_name: &str, case: &GoldenCase) {
    let options = options_from_golden(&case.options);
    let project_tokens: HashSet<String> = HashSet::new();
    let results = search_nodes(store, &case.query, &options, &project_tokens)
        .unwrap_or_else(|e| panic!("search '{}' failed: {e}", case.query));

    let got_ids: Vec<&str> = results.iter().map(|r| r.node.id.as_str()).collect();
    let want_ids: Vec<&str> = case.results.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        got_ids, want_ids,
        "case `{case_name}` query `{}`: id ordering mismatch\n got:  {got_ids:?}\n want: {want_ids:?}",
        case.query
    );

    for (got, want) in results.iter().zip(case.results.iter()) {
        assert_eq!(got.node.name, want.name, "case `{case_name}` name mismatch");
        assert_eq!(
            got.node.kind.as_str(),
            want.kind,
            "case `{case_name}` kind mismatch"
        );
        let diff = (got.score - want.score).abs();
        assert!(
            diff < 1e-6,
            "case `{case_name}` query `{}` node `{}`: score mismatch got {} want {}",
            case.query,
            want.name,
            got.score,
            want.score
        );
    }
}

#[test]
fn search_reproduces_all_golden_cases() {
    let store = corpus_store("golden-all");
    let golden = load_golden();
    for (name, case) in &golden {
        assert_case(&store, name, case);
    }
}

#[test]
fn search_single_term_counter_orders_class_first() {
    let store = corpus_store("single-term");
    let project_tokens: HashSet<String> = HashSet::new();
    let results = search_nodes(
        &store,
        "Counter",
        &SearchOptions::default(),
        &project_tokens,
    )
    .unwrap();
    assert_eq!(results[0].node.id, "class:7ac92ae0dce4208dfad9148e025726c4");
    assert_eq!(results.len(), 4);
}

#[test]
fn search_kind_filter_function_restricts_results() {
    let store = corpus_store("kind-filter");
    let project_tokens: HashSet<String> = HashSet::new();
    let opts = SearchOptions {
        kinds: vec![NodeKind::Function],
        ..SearchOptions::default()
    };
    let results = search_nodes(&store, "add", &opts, &project_tokens).unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].node.kind, NodeKind::Function);
    assert_eq!(results[0].node.name, "add");
}

#[test]
fn search_limit_is_applied_after_rescoring() {
    let store = corpus_store("limit");
    let project_tokens: HashSet<String> = HashSet::new();
    let opts = SearchOptions {
        limit: Some(2),
        ..SearchOptions::default()
    };
    let results = search_nodes(&store, "greet", &opts, &project_tokens).unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].node.name, "greet");
    assert_eq!(results[1].node.name, "Greeter");
}

#[test]
fn search_no_results_for_unmatched_query() {
    let store = corpus_store("no-results");
    let project_tokens: HashSet<String> = HashSet::new();
    let results = search_nodes(
        &store,
        "zzzzqqqq",
        &SearchOptions::default(),
        &project_tokens,
    )
    .unwrap();
    assert!(results.is_empty());
}

#[test]
fn search_field_kind_filter_in_query_string() {
    let store = corpus_store("field-kind");
    let project_tokens: HashSet<String> = HashSet::new();
    let results = search_nodes(
        &store,
        "kind:method increment",
        &SearchOptions::default(),
        &project_tokens,
    )
    .unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].node.name, "increment");
    assert_eq!(results[0].node.kind, NodeKind::Method);
}

#[test]
fn search_parse_query_tokenizes_fields_and_text() {
    let parsed = parse_query("kind:function name:auth path:src/api authenticate");
    assert_eq!(parsed.kinds, vec![NodeKind::Function]);
    assert_eq!(parsed.name_filters, vec!["auth".to_string()]);
    assert_eq!(parsed.path_filters, vec!["src/api".to_string()]);
    assert_eq!(parsed.text, "authenticate");
}

#[test]
fn search_parse_query_strips_quotes_in_path_filter() {
    let parsed = parse_query("path:\"src/some path/with spaces\" authenticate");
    assert_eq!(
        parsed.path_filters,
        vec!["src/some path/with spaces".to_string()]
    );
    assert_eq!(parsed.text, "authenticate");
}

#[test]
fn search_parse_query_unknown_field_falls_through_to_text() {
    let parsed = parse_query("TODO: fixme");
    assert!(parsed.kinds.is_empty());
    assert!(parsed.name_filters.is_empty());
    assert_eq!(parsed.text, "TODO: fixme");
}

#[test]
fn search_parse_query_lang_alias_and_language() {
    let parsed = parse_query("lang:python language:typescript greet");
    assert_eq!(
        parsed.languages,
        vec![Language::Python, Language::TypeScript]
    );
    assert_eq!(parsed.text, "greet");
}

#[test]
fn search_parse_query_unterminated_quote_is_forgiving() {
    let parsed = parse_query("path:\"unterminated rest");
    assert_eq!(parsed.path_filters, vec!["\"unterminated rest".to_string()]);
    assert_eq!(parsed.text, "");
}

#[test]
fn search_parse_query_invalid_kind_value_falls_through() {
    let parsed = parse_query("kind:notakind real");
    assert!(parsed.kinds.is_empty());
    assert_eq!(parsed.text, "kind:notakind real");
}

#[test]
fn search_parse_query_rust_qualifier_stays_in_text() {
    let parsed = parse_query("Counter::increment");
    assert_eq!(parsed.text, "Counter::increment");
    assert!(parsed.kinds.is_empty());
}

#[test]
fn search_exact_long_name_ranks_first_deterministically() {
    let mut store = Store::open(&temp_db_path("exact-long-name-rank")).expect("open temp store");
    store
        .upsert_nodes(&[
            node(
                "parameter:exact",
                NodeKind::Parameter,
                "LoadProjectSettingsFromConfiguredGodotResourceIdentifierLookup",
                "Runtime::parameter",
                "tests/runtime.rs",
                Language::Rust,
                1,
                1,
                None,
                None,
                false,
            ),
            node(
                "function:competing",
                NodeKind::Function,
                "LoadProjectSettingsFromConfiguredGodotResourceIdentifierLookupX",
                "LoadProjectSettingsFromConfiguredGodotResourceIdentifierLookupX::function",
                "loadprojectsettingsfromconfiguredgodotresourceidentifierlookup/loadprojectsettingsfromconfiguredgodotresourceidentifierlookup.rs",
                Language::Rust,
                1,
                1,
                None,
                None,
                false,
            ),
        ])
        .expect("insert ranking corpus");

    let project_tokens = HashSet::new();
    let query = "LoadProjectSettingsFromConfiguredGodotResourceIdentifierLookup";
    let first = search_nodes(&store, query, &SearchOptions::default(), &project_tokens)
        .expect("first search");
    let second = search_nodes(&store, query, &SearchOptions::default(), &project_tokens)
        .expect("second search");

    let ordered = |results: &[codegraph_store::queries::SearchResult]| {
        results
            .iter()
            .map(|result| (result.node.id.clone(), result.score.to_bits()))
            .collect::<Vec<_>>()
    };
    assert_eq!(ordered(&first), ordered(&second), "search ordering changed");

    let exact_rank = first
        .iter()
        .position(|result| result.node.id == "parameter:exact")
        .expect("exact symbol returned")
        + 1;
    let exact_score = first[exact_rank - 1].score;
    let competing_score = first
        .iter()
        .find(|result| result.node.id == "function:competing")
        .expect("competing symbol returned")
        .score;
    assert_eq!(
        exact_rank, 1,
        "exact symbol ranked {exact_rank} with score {exact_score}; competing row scored {competing_score}"
    );
}

#[test]
fn search_multiple_exact_matches_preserve_score_order_deterministically() {
    let mut store =
        Store::open(&temp_db_path("multiple-exact-score-order")).expect("open temp store");
    let query = "LoadProjectSettingsFromConfiguredGodotResourceIdentifierLookup";
    let scoring_path = format!("{query}/{query}.rs");
    store
        .upsert_nodes(&[
            node(
                "function:strong-exact",
                NodeKind::Function,
                query,
                "Runtime::strong_exact",
                &scoring_path,
                Language::Rust,
                1,
                1,
                None,
                None,
                false,
            ),
            node(
                "parameter:weak-exact",
                NodeKind::Parameter,
                &query.to_lowercase(),
                "Runtime::weak_exact",
                "tests/runtime.rs",
                Language::Rust,
                2,
                2,
                None,
                None,
                false,
            ),
            node(
                "function:competing",
                NodeKind::Function,
                &format!("{query}X"),
                "Runtime::competing",
                &scoring_path,
                Language::Rust,
                3,
                3,
                None,
                None,
                false,
            ),
        ])
        .expect("insert ranking corpus");

    let project_tokens = HashSet::new();
    let first = search_nodes(&store, query, &SearchOptions::default(), &project_tokens)
        .expect("first search");
    let second = search_nodes(&store, query, &SearchOptions::default(), &project_tokens)
        .expect("second search");
    let ordered = |results: &[codegraph_store::queries::SearchResult]| {
        results
            .iter()
            .map(|result| (result.node.id.clone(), result.score.to_bits()))
            .collect::<Vec<_>>()
    };
    assert_eq!(ordered(&first), ordered(&second), "search ordering changed");

    let exact = first
        .iter()
        .filter(|result| result.node.name.eq_ignore_ascii_case(query))
        .collect::<Vec<_>>();
    assert_eq!(exact.len(), 2, "expected both exact-name rows");
    assert_eq!(exact[0].node.id, "function:strong-exact");
    assert_eq!(exact[1].node.id, "parameter:weak-exact");
    assert!(
        exact[0].score > exact[1].score,
        "strong exact score {} must remain above weak exact score {}",
        exact[0].score,
        exact[1].score
    );

    let limited = search_nodes(
        &store,
        query,
        &SearchOptions {
            limit: Some(2),
            ..SearchOptions::default()
        },
        &project_tokens,
    )
    .expect("limited search");
    let limited_ids = limited
        .iter()
        .map(|result| result.node.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        limited_ids,
        ["function:strong-exact", "parameter:weak-exact"],
        "limit must retain exact rows in score order"
    );
}

#[test]
fn search_deprioritize_damps_ranking_without_hiding_results() {
    let mut store = Store::open(&temp_db_path("deprioritize-ranking")).expect("open temp store");
    store
        .upsert_nodes(&[
            node(
                "function:product",
                NodeKind::Function,
                "usage",
                "product::usage",
                "src/product/usage.rs",
                Language::Rust,
                1,
                2,
                None,
                None,
                true,
            ),
            node(
                "function:vendor",
                NodeKind::Function,
                "usage",
                "vendor::usage",
                "vendor/sdk/usage.rs",
                Language::Rust,
                1,
                2,
                None,
                None,
                true,
            ),
            node(
                "function:prefix",
                NodeKind::Function,
                "usageHelper",
                "product::usageHelper",
                "src/product/usage_helper.rs",
                Language::Rust,
                1,
                2,
                None,
                None,
                true,
            ),
        ])
        .expect("insert ranking corpus");
    let opts = SearchOptions {
        deprioritize: Some(Arc::new(DeprioritizeMatcher::from_patterns([
            "vendor/**".to_string()
        ]))),
        ..SearchOptions::default()
    };
    let results = search_nodes(&store, "usage", &opts, &HashSet::new()).unwrap();
    assert_eq!(results.len(), 3, "deprioritized source remains findable");
    assert_eq!(results[0].node.id, "function:product");
    assert_eq!(results[1].node.id, "function:vendor");
    assert_eq!(results[2].node.id, "function:prefix");
    assert!(
        (results[0].score - results[1].score - 35.0).abs() < f64::EPSILON,
        "-15 path penalty plus 0.75x exact-name bonus must produce a 35-point discount"
    );
    assert!(
        results[1].score > results[2].score,
        "discount must not erase an exact match behind a mere prefix"
    );
}

#[test]
fn search_accepts_variable_and_constant_seed_names() {
    let mut store = Store::open(&temp_db_path("camel-variable-seed")).expect("open temp store");
    let mut variable = node(
        "variable:bottom",
        NodeKind::Variable,
        "feedAtBottom",
        "feedAtBottom",
        "src/feed.ts",
        Language::TypeScript,
        1,
        1,
        None,
        None,
        false,
    );
    variable.signature = Some("let feedAtBottom = false".to_string());
    let constant = node(
        "constant:pin",
        NodeKind::Constant,
        "PIN_FEED_IF_NEAR_BOTTOM",
        "PIN_FEED_IF_NEAR_BOTTOM",
        "src/feed.ts",
        Language::TypeScript,
        2,
        2,
        None,
        None,
        false,
    );
    store
        .upsert_nodes(&[variable, constant])
        .expect("insert camel corpus");

    let results = search_nodes(
        &store,
        "atBottom",
        &SearchOptions {
            seed_names: vec!["feedAtBottom".to_string()],
            ..SearchOptions::default()
        },
        &HashSet::new(),
    )
    .unwrap();
    assert!(
        results
            .iter()
            .any(|result| result.node.id == "variable:bottom"),
        "multi-hump variable must be a seed candidate"
    );

    let results = search_nodes(
        &store,
        "pinFeedNearBottom",
        &SearchOptions {
            seed_names: vec!["PIN_FEED_IF_NEAR_BOTTOM".to_string()],
            ..SearchOptions::default()
        },
        &HashSet::new(),
    )
    .unwrap();
    assert!(
        results
            .iter()
            .any(|result| result.node.id == "constant:pin"),
        "multi-hump constant must be a seed candidate"
    );
}

/// A tree of `files` indexed through the real extractor (nodes only, all that
/// search reads). The store closes before its directory goes.
struct ExtractedTree {
    store: Store,
    _dir: tempfile::TempDir,
}

fn extracted_tree(files: &[(&str, &str)]) -> ExtractedTree {
    let dir = tempfile::tempdir().expect("temp project");
    for (relative, source) in files {
        let path = dir.path().join(relative);
        std::fs::create_dir_all(path.parent().expect("a file has a parent")).expect("mkdir");
        std::fs::write(&path, source).expect("write fixture");
    }
    let mut store = Store::open(&dir.path().join("index.db")).expect("open temp store");
    for (relative, _) in files {
        let result =
            codegraph_extract::engine::extract_file(dir.path(), relative).expect("extract fixture");
        store.upsert_nodes(&result.nodes).expect("insert nodes");
    }
    ExtractedTree { store, _dir: dir }
}

fn searched_names(
    store: &Store,
    query: &str,
    limit: Option<i64>,
    offset: Option<i64>,
) -> Vec<String> {
    search_nodes(
        store,
        query,
        &SearchOptions {
            limit,
            offset,
            ..SearchOptions::default()
        },
        &HashSet::new(),
    )
    .unwrap_or_else(|e| panic!("search {query:?} failed: {e}"))
    .into_iter()
    .map(|result| result.node.name)
    .collect()
}

/// The distinct names a default search finds, sorted (upstream's `names`).
fn distinct_names(store: &Store, query: &str) -> Vec<String> {
    let mut names = searched_names(store, query, None, None);
    names.sort();
    names.dedup();
    names
}

/// Upstream `search-special-characters.test.ts` (f67eafcb, #3069).
fn special_characters_tree() -> ExtractedTree {
    extracted_tree(&[(
        "src/a.ts",
        "export function entry() { mid1(); mid2(); }\nexport function leaf() { return 1; }\nfunction mid1() { return leaf(); }\nfunction mid2() { return 2; }\nexport function render(props: { title: string }) { return props.title; }\n",
    )])
}

/// Upstream #3069: a character full-text search can't take literally
/// separates the words on either side of it, as the index separates them.
#[test]
fn search_fts_syntax_characters_separate_the_words_around_them() {
    let tree = special_characters_tree();
    let mut glued = Vec::new();
    for query in [
        "leaf(entry)",
        "leaf^entry",
        "leaf\"entry",
        "leaf'entry",
        "leaf*entry",
        "leaf:entry",
    ] {
        let names = distinct_names(&tree.store, query);
        if !(names.iter().any(|n| n == "entry") && names.iter().any(|n| n == "leaf")) {
            glued.push(format!("{query} -> {names:?}"));
        }
    }
    assert!(
        glued.is_empty(),
        "queries that did not find both words: {glued:?}"
    );
}

/// Upstream #3069: a pasted call finds the function it names.
#[test]
fn search_a_pasted_call_finds_the_function_it_names() {
    let tree = special_characters_tree();
    let names = distinct_names(&tree.store, "render(props)");
    assert!(
        names.iter().any(|n| n == "render"),
        "render(props) -> {names:?}"
    );
    let names = distinct_names(&tree.store, "mid1()");
    assert!(names.iter().any(|n| n == "mid1"), "mid1() -> {names:?}");
}

/// Upstream #3069: a call reads as its words alone, and a query of nothing
/// but the characters finds nothing.
#[test]
fn search_a_pasted_call_reads_as_its_words_alone() {
    let tree = special_characters_tree();
    assert_eq!(
        distinct_names(&tree.store, "leaf(entry)"),
        distinct_names(&tree.store, "leaf entry")
    );
    assert_eq!(
        distinct_names(&tree.store, "leaf()"),
        distinct_names(&tree.store, "leaf")
    );
    assert!(distinct_names(&tree.store, "()").is_empty());
}

/// Guard for #3069: queries with no such character between two words find
/// what they found before, in the same order.
#[test]
fn search_queries_without_a_character_between_words_are_unchanged() {
    let tree = special_characters_tree();
    for (query, want) in [
        ("mid1()", vec!["mid1"]),
        ("leaf()", vec!["leaf"]),
        ("()", vec![]),
        ("leaf entry", vec!["entry", "leaf"]),
        ("leaf", vec!["leaf"]),
    ] {
        assert_eq!(
            searched_names(&tree.store, query, None, None),
            want,
            "{query}"
        );
    }
}

/// Upstream `search-field-filters.test.ts` (57dc7ae4, #3018): more symbols
/// outside `product/` than any limit below, each ranked ahead of
/// `product/`'s by the source that finds it.
fn field_filters_tree() -> ExtractedTree {
    let mut noise: Vec<String> = Vec::new();
    noise.extend(
        (0..120).map(|i| format!("export function authenticate{i}(): number {{ return {i}; }}")),
    );
    noise.push("export function authenticate(): void {}".to_string());
    noise.extend(
        (0..120).map(|i| format!("export function aaaNeedle{i}(): number {{ return {i}; }}")),
    );
    // 64 spellings of `getUser`, each as far from `getUsar` as `getUser` is,
    // which the typo fallback meets before `getUser` itself.
    noise.extend((0..64u32).map(|mask| {
        let tail: String = "etUser"
            .chars()
            .enumerate()
            .map(|(i, c)| {
                if mask & (1 << i) != 0 {
                    c.to_ascii_uppercase()
                } else {
                    c.to_ascii_lowercase()
                }
            })
            .collect();
        format!("export function G{tail}(): void {{}}")
    }));
    // Non-ASCII names reach the Rust check whatever the filter says; ordered
    // by name, they come ahead of the Kelvin sign below.
    noise.extend((0..6).map(|i| format!("export function \u{c4}rger{i}(): void {{}}")));
    let noise = noise.join("\n") + "\n";
    extracted_tree(&[
        ("aaa/noise.ts", noise.as_str()),
        (
            "product/handler.ts",
            "export function authenticateUserHandler(): void {}\nexport function zzNeedleHandler(): void {}\nexport function zzzRareHandler(): void {}\nexport function getUser(): void {}\n",
        ),
        // Non-ASCII case, which SQLite's lower() does not fold. The Kelvin
        // sign (U+212A) lowercases to an ASCII `k`.
        (
            "\u{dc}nicode/stra\u{df}e.ts",
            "export function \u{d6}ffnen(): void {}\n",
        ),
        (
            "\u{dc}nicode/kelvin.ts",
            "export function \u{212a}elvin(): void {}\n",
        ),
        // `%` and `_` are literal in a filter: LIKE would let these decoys in.
        (
            "percent%/under_score/literal.ts",
            "export function percent_name(): void {}\n",
        ),
        (
            "percentX/underXscore/decoy.ts",
            "export function percentXname(): void {}\n",
        ),
    ])
}

/// Upstream #3018: `path:` and `name:` narrow the set before each source
/// cuts it to the limit, whichever source finds the match.
#[test]
fn search_filters_find_their_match_at_any_limit_whichever_source_finds_it() {
    let tree = field_filters_tree();
    let mut wrong = Vec::new();
    for limit in [1, 2, 10] {
        for (query, want) in [
            // Full-text search.
            ("authenticate path:product/", "authenticateUserHandler"),
            ("authenticate name:userhandler", "authenticateUserHandler"),
            // Substring search, when the full-text search finds nothing.
            ("needle path:product/", "zzNeedleHandler"),
            // The typo fallback.
            ("getUsar path:product/", "getUser"),
            // Filters alone, with no words to search for.
            ("kind:function name:zzzRareHandler", "zzzRareHandler"),
        ] {
            let got = searched_names(&tree.store, query, Some(limit), None);
            if got != [want] {
                wrong.push(format!("{query} limit={limit} -> {got:?}"));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of 15 queries wrong: {wrong:#?}",
        wrong.len()
    );
}

/// Upstream #3018: an offset pages through what the filters let through,
/// and a search by kind alone pages too.
#[test]
fn search_filters_page_with_an_offset_through_what_they_let_through() {
    let tree = field_filters_tree();
    let query = "kind:function path:product/";
    let mut all = searched_names(&tree.store, query, Some(10), None);
    all.sort();
    assert_eq!(
        all,
        [
            "authenticateUserHandler",
            "getUser",
            "zzNeedleHandler",
            "zzzRareHandler"
        ]
    );
    let pages: Vec<Vec<String>> = (0..4)
        .map(|offset| searched_names(&tree.store, query, Some(1), Some(offset)))
        .collect();
    assert!(pages.iter().all(|page| page.len() == 1), "{pages:?}");
    let mut paged: Vec<String> = pages.concat();
    paged.sort();
    assert_eq!(paged, all);
    assert!(searched_names(&tree.store, query, Some(1), Some(4)).is_empty());
    assert_ne!(
        searched_names(&tree.store, "kind:function", Some(1), Some(1)),
        searched_names(&tree.store, "kind:function", Some(1), Some(0)),
        "a search by kind alone gave the first page at every offset"
    );
}

/// Upstream #3018: filters fold non-ASCII case as Rust's `to_lowercase`
/// does and take `%` and `_` literally.
#[test]
fn search_filters_fold_non_ascii_case_and_take_percent_and_underscore_literally() {
    let tree = field_filters_tree();
    let mut wrong = Vec::new();
    for (query, limit, want) in [
        (
            "kind:function path:\u{fc}nicode/ name:\u{f6}ffnen",
            10,
            "\u{d6}ffnen",
        ),
        ("kind:function name:kelvin", 1, "\u{212a}elvin"),
        ("kind:function path:percent%/", 10, "percent_name"),
        ("kind:function path:under_score/", 10, "percent_name"),
        ("kind:function name:percent_", 10, "percent_name"),
    ] {
        let got = searched_names(&tree.store, query, Some(limit), None);
        if got != [want] {
            wrong.push(format!("{query} limit={limit} -> {got:?}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of 5 queries wrong: {wrong:#?}",
        wrong.len()
    );
}

/// Upstream #3018: the values of one filter are OR'd, `path:` and `name:`
/// are AND'd.
#[test]
fn search_filters_or_within_a_filter_and_across_path_and_name() {
    let tree = field_filters_tree();
    let mut got = searched_names(
        &tree.store,
        "kind:function path:product/ path:\u{fc}nicode/ name:zzzrare name:\u{f6}ffnen",
        Some(10),
        None,
    );
    got.sort();
    assert_eq!(got, ["zzzRareHandler", "\u{d6}ffnen"]);
    assert!(
        searched_names(
            &tree.store,
            "kind:function path:product/ name:\u{f6}ffnen",
            Some(10),
            None
        )
        .is_empty()
    );
}

/// Guard for #3018: nothing comes back when nothing passes the filters, and
/// a search without these filters is as it was.
#[test]
fn search_filters_that_nothing_passes_find_nothing_and_unfiltered_search_is_unchanged() {
    let tree = field_filters_tree();
    for query in [
        "authenticate path:absent/",
        "authenticate name:nosuchhandler",
        "kind:function path:absent/",
        "authenticate path:\u{fc}nicode/",
        "authenticate name:\u{f6}ffnen",
        "needle path:percent%/",
        "getUsar path:percent%/",
    ] {
        assert!(
            searched_names(&tree.store, query, Some(100), None).is_empty(),
            "{query}"
        );
    }
    assert_eq!(
        searched_names(&tree.store, "authenticate", Some(3), None),
        ["authenticate", "authenticate0", "authenticate1"]
    );
}

/// A settings table in C, TypeScript and Python.
fn settings_tables_tree() -> ExtractedTree {
    extracted_tree(&[
        (
            "config.c",
            "struct settings_table { int rows; };\nint load_settings_table(struct settings_table *table) { return table->rows; }\n",
        ),
        (
            "src/config.ts",
            "export interface SettingsTable { rows: number }\nexport function loadSettingsTable(table: SettingsTable): number { return table.rows; }\n",
        ),
        (
            "config.py",
            "class SettingsTable:\n    rows = 0\n\ndef load_settings_table(table):\n    return table.rows\n",
        ),
    ])
}

/// The files a default search finds, sorted, once each.
fn searched_files(store: &Store, query: &str) -> Vec<String> {
    let mut files: Vec<String> =
        search_nodes(store, query, &SearchOptions::default(), &HashSet::new())
            .unwrap_or_else(|e| panic!("search {query:?} failed: {e}"))
            .into_iter()
            .map(|result| result.node.file_path)
            .collect();
    files.sort();
    files.dedup();
    files
}

/// A word of several segments that names no symbol (`loadSettings`) seeds
/// the definers whose names hold its segments; `lang:` narrows those seeds
/// as it narrows every other source.
#[test]
fn search_a_language_filter_narrows_the_definers_a_multi_segment_word_seeds() {
    let tree = settings_tables_tree();
    assert_eq!(
        searched_files(&tree.store, "loadSettings"),
        ["config.c", "config.py", "src/config.ts"]
    );
    let mut wrong = Vec::new();
    for (query, file) in [
        ("loadSettings lang:c", "config.c"),
        ("how does loadSettings work lang:python", "config.py"),
        ("load(settings) table lang:c", "config.c"),
        ("settings*table lang:c", "config.c"),
        ("loadSettings language:typescript", "src/config.ts"),
    ] {
        let files = searched_files(&tree.store, query);
        if files != [file] {
            wrong.push(format!("{query}: {files:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
