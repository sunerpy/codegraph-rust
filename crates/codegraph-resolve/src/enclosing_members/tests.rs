use std::collections::HashMap;

use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};
use regex::Regex;

use super::*;
use crate::name_matcher::NameMatcherTables;
use crate::types::ImportMapping;

fn steps() -> usize {
    STEPS.with(std::cell::Cell::get)
}

fn reset_steps() {
    STEPS.with(|steps| steps.set(0));
}

// ---- the receiver read back from the line -----------------------------------

fn receiver(line: &str, name: &str, column: usize, language: Language) -> Option<Receiver> {
    receiver_on_line(line, name, column as i64, language)
}

#[test]
fn the_receiver_words_of_each_language() {
    use Language::{Java, JavaScript, Python, Scala, TypeScript};
    let cases: &[(&str, Language, Option<Receiver>)] = &[
        (
            "  int show() { return render(); }",
            Java,
            Some(Receiver::Bare),
        ),
        ("  def show() = render()", Scala, Some(Receiver::Bare)),
        (
            "  show() { return this.render(); }",
            TypeScript,
            Some(Receiver::Own),
        ),
        (
            "  show() { return this?.render(); }",
            TypeScript,
            Some(Receiver::Own),
        ),
        (
            "  show() { return this ?. render(); }",
            TypeScript,
            Some(Receiver::Own),
        ),
        ("        return self.render()", Python, Some(Receiver::Own)),
        ("        return cls.render()", Python, Some(Receiver::Own)),
        (
            "        return super().render()",
            Python,
            Some(Receiver::Super),
        ),
        (
            "        return super(Kid, self).render()",
            Python,
            Some(Receiver::Super),
        ),
        (
            "  String render() { return super.render(); }",
            Java,
            Some(Receiver::Super),
        ),
        ("  def r = super[Base].render()", Scala, None),
        ("  x = super<T>.render();", Java, Some(Receiver::Super)),
        ("  x = super(f(a)).render();", Java, None),
        // Another language's words are a variable here.
        ("  return parent.render();", Java, None),
        ("  return base.render();", Java, None),
        ("  return cls.render();", Java, None),
        ("  return static.render();", Python, None),
        // A JS `self` is the browser's global unless the file binds it.
        ("  return self.render();", JavaScript, None),
        ("  return self.render();", Java, Some(Receiver::Own)),
        // Any other receiver.
        ("  return make().render();", Scala, None),
        ("  return a.this.render();", Java, None),
        ("  return $this.render();", JavaScript, None),
        ("  return x->render();", Java, None),
        ("  return A::render();", Java, None),
        ("  return thisrender();", Java, None),
        // White space, Unicode's included, and a CRLF line end.
        (
            "  return this\u{a0}.\u{feff}render();\r",
            TypeScript,
            Some(Receiver::Own),
        ),
        (
            "  return super\u{2028}.render();\r",
            Java,
            Some(Receiver::Super),
        ),
        ("\u{3000}render();", Java, Some(Receiver::Bare)),
        // `é` is no `[\w$]`, so it ends no word before `this`.
        ("  é.this.render();", Java, None),
        ("  éthis.render();", Java, Some(Receiver::Own)),
    ];
    for &(line, language, want) in cases {
        let column = line.rfind("render").map_or(0, |at| {
            line[..at]
                .rfind([' ', '\u{3000}'])
                .map_or(0, |space| space + 1)
        });
        assert_eq!(
            receiver(line, "render", column, language),
            want,
            "{line:?} ({language:?}, column {column})"
        );
    }
}

#[test]
fn the_name_is_read_where_the_column_points() {
    let line = "  render(); this.render(); super.render();";
    assert_eq!(
        receiver(line, "render", 0, Language::Java),
        Some(Receiver::Bare)
    );
    assert_eq!(
        receiver(line, "render", 13, Language::Java),
        Some(Receiver::Own)
    );
    assert_eq!(
        receiver(line, "render", 27, Language::Java),
        Some(Receiver::Super)
    );
    // Past every occurrence: the last one before the column.
    assert_eq!(
        receiver(line, "render", 99, Language::Java),
        Some(Receiver::Super)
    );
    // A longer word holds no occurrence of the name.
    assert_eq!(
        receiver("  renders(); xrender();", "render", 0, Language::Java),
        None
    );
    assert_eq!(receiver("  $render();", "render", 0, Language::Java), None);
    assert_eq!(receiver("  render$();", "render", 0, Language::Java), None);
    // A name the walk does not read.
    assert_eq!(receiver("  a.b();", "a.b", 0, Language::Java), None);
    assert_eq!(receiver("  é();", "é", 0, Language::Java), None);
}

#[test]
fn a_line_too_long_around_the_column_names_no_receiver() {
    let far = " ".repeat(RECEIVER_WINDOW + 1);
    // The name past the window after the column, with more line after it.
    let line = format!("x{far}render();{far}");
    assert_eq!(receiver(&line, "render", 0, Language::Java), None);
    // Within the window, a long line is read as any other.
    let line = format!("  this.render();{far}");
    assert_eq!(
        receiver(&line, "render", 2, Language::Java),
        Some(Receiver::Own)
    );
    // A run of white space longer than the window before the `.`.
    let line = format!("this{far}.render();");
    let at = line.find("render").unwrap_or_default();
    assert_eq!(receiver(&line, "render", at, Language::Java), None);
    // A `super(…)` argument list longer than the window.
    let args = "a".repeat(RECEIVER_WINDOW + 1);
    let line = format!("super({args}).render();");
    let at = line.find("render").unwrap_or_default();
    assert_eq!(receiver(&line, "render", at, Language::Python), None);
}

#[test]
fn reading_a_receiver_takes_steps_bounded_by_the_window() {
    // A minified line of a megabyte: each call's reading is bounded by the
    // window, not by the line.
    let line = "this.render();".repeat(80_000);
    for column in [0, 400_000, line.len() - 14] {
        reset_steps();
        assert_eq!(
            receiver(&line, "render", column, Language::TypeScript),
            Some(Receiver::Own)
        );
        assert!(steps() <= 5 * RECEIVER_WINDOW, "{} steps", steps());
    }
    let line = " ".repeat(1 << 20) + ".render();";
    reset_steps();
    assert_eq!(receiver(&line, "render", 1 << 20, Language::Java), None);
    assert!(steps() <= 5 * RECEIVER_WINDOW, "{} steps", steps());
}

/// Upstream's `callReceiverKind` (`name-matcher.ts` at `461a5d87`), read
/// with its own regular expressions over a JS string's semantics (`\w` is
/// ASCII, `\s` the JS white space), against which [`receiver_on_line`] is
/// compared.
struct Oracle {
    super_: Regex,
    this: Regex,
    self_: Regex,
    cls: Regex,
    other: Regex,
}

const JS_SPACE: &str = r"[\t\n\x0B\x0C\r \u{A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}]";

impl Oracle {
    fn new() -> Self {
        let s = JS_SPACE;
        let pattern = |text: String| Regex::new(&text).expect("oracle pattern");
        Self {
            super_: pattern(format!(
                r"(?:^|[^A-Za-z0-9_$.])super(?:{s}*\([^()]*\)|<[^<>]*>)?{s}*\.{s}*$"
            )),
            this: pattern(format!(r"(?:^|[^A-Za-z0-9_$.])this{s}*\??\.{s}*$")),
            self_: pattern(format!(r"(?:^|[^A-Za-z0-9_$.])self{s}*\??\.{s}*$")),
            cls: pattern(format!(r"(?:^|[^A-Za-z0-9_$.])cls{s}*\.{s}*$")),
            other: pattern(format!(r"(?:\.|->|::){s}*$")),
        }
    }

    fn read(&self, line: &str, name: &str, column: usize, language: Language) -> Option<Receiver> {
        let word =
            |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
        // `(?<![\w$])name(?![\w$])` over the whole line, in order.
        let mut at = None;
        for (start, _) in line.char_indices() {
            if !line[start..].starts_with(name)
                || word(line[..start].chars().next_back())
                || word(line[start + name.len()..].chars().next())
            {
                continue;
            }
            at = Some(start);
            if start >= column {
                break;
            }
        }
        let before = &line[..at?];
        if self.super_.is_match(before) {
            return Some(Receiver::Super);
        }
        if self.this.is_match(before) {
            return Some(Receiver::Own);
        }
        if self.self_.is_match(before) {
            return (!is_js_family(language)).then_some(Receiver::Own);
        }
        if language == Language::Python && self.cls.is_match(before) {
            return Some(Receiver::Own);
        }
        if self.other.is_match(before) {
            return None;
        }
        Some(Receiver::Bare)
    }
}

/// A deterministic xorshift, so the differential cases are the same on every
/// run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[test]
fn the_receiver_reading_agrees_with_upstreams_patterns() {
    const TOKENS: &[&str] = &[
        "this",
        "self",
        "super",
        "cls",
        "parent",
        "base",
        "static",
        "Self",
        "render",
        "renders",
        "xrender",
        "render_",
        "$render",
        "render$",
        "describe",
        "get",
        ".",
        ".",
        ".",
        "?.",
        "?",
        "->",
        "::",
        "(",
        ")",
        "()",
        "(a, b)",
        "(Kid, self)",
        "<",
        ">",
        "<T>",
        " ",
        " ",
        " ",
        "\t",
        "\u{a0}",
        "\u{2028}",
        "\u{feff}",
        "\u{3000}",
        "\u{85}",
        "\r",
        "//",
        "/*",
        "*/",
        "#",
        "\"",
        "'",
        "`",
        "=",
        ",",
        ";",
        "é",
        "日本",
        "return ",
        "new ",
        "a",
        "_",
        "0",
        "{",
        "}",
        "[",
        "]",
        "!",
        "$",
        "@",
        "\\",
    ];
    const NAMES: &[&str] = &["render", "describe", "get", "_x", "$y", "a1"];
    const LANGUAGES: &[Language] = &[
        Language::Java,
        Language::Scala,
        Language::Python,
        Language::TypeScript,
        Language::JavaScript,
    ];
    let oracle = Oracle::new();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut cases = 0;
    let mut read = [0usize; 4];
    while cases < 200_000 {
        let name = NAMES[rng.below(NAMES.len())];
        let language = LANGUAGES[rng.below(LANGUAGES.len())];
        let mut line = String::new();
        let mut word_at = None;
        let junk = |line: &mut String, rng: &mut Rng, most: usize| {
            for _ in 0..rng.below(most) {
                let token = if rng.below(4) == 0 {
                    name
                } else {
                    TOKENS[rng.below(TOKENS.len())]
                };
                line.push_str(token);
            }
        };
        if rng.below(2) == 0 {
            junk(&mut line, &mut rng, 24);
        } else {
            // A receiver word, white space, an optional `?` or argument
            // list, a `.` and the name, among other tokens.
            const WORDS: &[&str] = &[
                "this", "self", "super", "cls", "parent", "a.this", "$this", "éthis",
            ];
            const SPACE: &[&str] = &[
                "", "", " ", "\t", "\u{a0}", "\u{feff}", "\u{2028}", "\r", "\u{85}",
            ];
            const BETWEEN: &[&str] = &[
                "",
                "",
                "",
                "?",
                "()",
                "(Kid, self)",
                "(f(a))",
                "<T>",
                "<A<B>>",
                "[T]",
                " (x)",
            ];
            junk(&mut line, &mut rng, 6);
            word_at = Some(line.len());
            line.push_str(WORDS[rng.below(WORDS.len())]);
            line.push_str(SPACE[rng.below(SPACE.len())]);
            line.push_str(BETWEEN[rng.below(BETWEEN.len())]);
            line.push_str(SPACE[rng.below(SPACE.len())]);
            line.push_str(if rng.below(5) == 0 { "?." } else { "." });
            line.push_str(SPACE[rng.below(SPACE.len())]);
            line.push_str(name);
            junk(&mut line, &mut rng, 6);
        }
        // A column at a char boundary, sometimes past the line's end.
        let mut column = match word_at {
            Some(at) if rng.below(2) == 0 => at,
            _ => rng.below(line.len() + 3),
        };
        while column < line.len() && !line.is_char_boundary(column) {
            column += 1;
        }
        let got = receiver_on_line(&line, name, column as i64, language);
        let want = oracle.read(&line, name, column, language);
        assert_eq!(
            got, want,
            "{line:?} name {name} column {column} {language:?}"
        );
        read[match got {
            None => 0,
            Some(Receiver::Bare) => 1,
            Some(Receiver::Own) => 2,
            Some(Receiver::Super) => 3,
        }] += 1;
        cases += 1;
    }
    // Every answer is exercised, each many times.
    assert!(read.iter().all(|&count| count > 1_000), "{read:?}");
}

// ---- the walk ---------------------------------------------------------------

/// A context of nodes, file texts and supertype edges, whose pass tables
/// last as long as it does.
#[derive(Default)]
struct Ctx {
    nodes: Vec<Node>,
    files: HashMap<String, String>,
    supertypes: HashMap<String, Vec<String>>,
    tables: std::sync::OnceLock<Arc<NameMatcherTables>>,
    supertype_reads: std::cell::Cell<usize>,
}

fn node(
    kind: NodeKind,
    qualified: &str,
    file: &str,
    lines: (i64, i64),
    language: Language,
) -> Node {
    let name = qualified
        .rsplit("::")
        .next()
        .unwrap_or(qualified)
        .to_string();
    Node {
        id: format!("{}:{qualified}@{file}:{}", kind.as_str(), lines.0),
        kind,
        name,
        qualified_name: qualified.to_string(),
        file_path: file.to_string(),
        language,
        start_line: lines.0,
        end_line: lines.1,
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

impl Ctx {
    fn with(mut self, node: Node) -> Self {
        self.nodes.push(node);
        self
    }

    fn file(mut self, path: &str, text: &str) -> Self {
        self.files.insert(path.to_string(), text.to_string());
        self
    }

    fn extends(mut self, from: &str, to: &str) -> Self {
        let id = |qualified: &str| {
            self.nodes
                .iter()
                .find(|node| node.qualified_name == qualified && owns_members(node.kind))
                .map(|node| node.id.clone())
                .unwrap_or_else(|| panic!("no type {qualified}"))
        };
        let (from, to) = (id(from), id(to));
        self.supertypes.entry(from).or_default().push(to);
        self
    }

    fn named(&self, qualified: &str) -> Arc<Node> {
        Arc::new(
            self.nodes
                .iter()
                .find(|node| node.qualified_name == qualified)
                .unwrap_or_else(|| panic!("no node {qualified}"))
                .clone(),
        )
    }
}

impl ResolutionContext for Ctx {
    fn get_nodes_in_file(&self, file_path: &str) -> Vec<Node> {
        self.nodes
            .iter()
            .filter(|node| node.file_path == file_path)
            .cloned()
            .collect()
    }
    fn get_nodes_by_name(&self, name: &str) -> Vec<Node> {
        self.nodes
            .iter()
            .filter(|node| node.name == name)
            .cloned()
            .collect()
    }
    fn get_nodes_by_qualified_name(&self, qualified_name: &str) -> Vec<Node> {
        self.nodes
            .iter()
            .filter(|node| node.qualified_name == qualified_name)
            .cloned()
            .collect()
    }
    fn get_nodes_by_kind(&self, kind: NodeKind) -> Vec<Node> {
        self.nodes
            .iter()
            .filter(|node| node.kind == kind)
            .cloned()
            .collect()
    }
    fn file_exists(&self, file_path: &str) -> bool {
        self.files.contains_key(file_path)
    }
    fn read_file(&self, file_path: &str) -> Option<String> {
        self.files.get(file_path).cloned()
    }
    fn get_project_root(&self) -> &str {
        "/proj"
    }
    fn get_all_files(&self) -> Vec<String> {
        self.files.keys().cloned().collect()
    }
    fn get_nodes_by_lower_name(&self, _lower_name: &str) -> Vec<Node> {
        Vec::new()
    }
    fn get_node_by_id(&self, id: &str) -> Option<Node> {
        self.nodes.iter().find(|node| node.id == id).cloned()
    }
    fn get_import_mappings(&self, _file_path: &str, _language: Language) -> Vec<ImportMapping> {
        Vec::new()
    }
    fn reads_supertype_nodes(&self) -> bool {
        true
    }
    fn get_supertype_nodes(&self, id: &str) -> Vec<Arc<Node>> {
        self.supertype_reads.set(self.supertype_reads.get() + 1);
        self.supertypes
            .get(id)
            .into_iter()
            .flatten()
            .filter_map(|target| self.get_node_by_id(target).map(Arc::new))
            .collect()
    }
    fn name_matcher_tables(&self) -> Arc<NameMatcherTables> {
        Arc::clone(
            self.tables
                .get_or_init(|| Arc::new(NameMatcherTables::new())),
        )
    }
}

fn call(ctx: &Ctx, caller: &str, name: &str, line: i64, column: i64) -> RefView {
    let caller = ctx.named(caller);
    RefView {
        row_id: None,
        from_node_id: caller.id.clone(),
        reference_name: name.to_string(),
        reference_kind: EdgeKind::Calls,
        line,
        column,
        file_path: caller.file_path.clone(),
        language: caller.language,
        is_function_ref: false,
        reference_subkind: None,
    }
}

/// The candidates named `name`, in node order, then reversed: the answer
/// must not depend on which comes first.
fn both_orders(ctx: &Ctx, name: &str) -> [Vec<Arc<Node>>; 2] {
    let forward: Vec<Arc<Node>> = ctx
        .nodes
        .iter()
        .filter(|node| node.name == name && node.kind == NodeKind::Method)
        .cloned()
        .map(Arc::new)
        .collect();
    let mut backward = forward.clone();
    backward.reverse();
    [forward, backward]
}

fn walk_answer(ctx: &Ctx, reference: &RefView) -> Vec<Option<String>> {
    both_orders(ctx, &reference.reference_name)
        .iter()
        .map(|candidates| {
            match_enclosing_scope_member(reference, candidates, ctx)
                .map(|node| node.qualified_name.clone())
        })
        .collect()
}

/// `class Kid extends Base implements Face`, `Base extends Root`, and a
/// sibling `Sib`, all declaring `render`; `Kid` declares `show` calling it.
fn hierarchy(kid_body: &str) -> Ctx {
    let text = format!(
        "interface Face {{ String render(); }}\nclass Root {{ String render() {{ return \"r\"; }} }}\nclass Base extends Root {{ }}\nclass Kid extends Base implements Face {{\n  String show() {{ return {kid_body}; }}\n}}\nclass Sib {{ String render() {{ return \"s\"; }} }}\n"
    );
    let j = Language::Java;
    let mut face_render = node(NodeKind::Method, "Face::render", "K.java", (1, 1), j);
    face_render.is_abstract = true;
    Ctx::default()
        .file("K.java", &text)
        .with(node(NodeKind::Interface, "Face", "K.java", (1, 1), j))
        .with(face_render)
        .with(node(NodeKind::Class, "Root", "K.java", (2, 2), j))
        .with(node(NodeKind::Method, "Root::render", "K.java", (2, 2), j))
        .with(node(NodeKind::Class, "Base", "K.java", (3, 3), j))
        .with(node(NodeKind::Class, "Kid", "K.java", (4, 6), j))
        .with(node(NodeKind::Method, "Kid::show", "K.java", (5, 5), j))
        .with(node(NodeKind::Class, "Sib", "K.java", (7, 7), j))
        .with(node(NodeKind::Method, "Sib::render", "K.java", (7, 7), j))
        .extends("Kid", "Base")
        .extends("Kid", "Face")
        .extends("Base", "Root")
}

#[test]
fn a_class_further_up_answers_before_an_interface_in_either_order() {
    let ctx = hierarchy("render()");
    let reference = call(&ctx, "Kid::show", "render", 5, 25);
    assert_eq!(
        walk_answer(&ctx, &reference),
        [
            Some("Root::render".to_string()),
            Some("Root::render".to_string())
        ]
    );
    // A `super.` call never reaches an interface's declaration either.
    let ctx = hierarchy("super.render()");
    let reference = call(&ctx, "Kid::show", "render", 5, 25);
    assert_eq!(
        walk_answer(&ctx, &reference),
        [
            Some("Root::render".to_string()),
            Some("Root::render".to_string())
        ]
    );
}

#[test]
fn an_interface_answers_when_no_class_up_the_chain_implements_the_member() {
    let mut ctx = hierarchy("render()");
    ctx.nodes
        .retain(|node| node.qualified_name != "Root::render");
    let reference = call(&ctx, "Kid::show", "render", 5, 25);
    assert_eq!(
        walk_answer(&ctx, &reference),
        [
            Some("Face::render".to_string()),
            Some("Face::render".to_string())
        ]
    );
    let mut ctx = hierarchy("super.render()");
    ctx.nodes
        .retain(|node| node.qualified_name != "Root::render");
    let reference = call(&ctx, "Kid::show", "render", 5, 25);
    assert_eq!(walk_answer(&ctx, &reference), [None, None]);
}

#[test]
fn the_walk_reads_each_types_supertypes_once_a_pass() {
    let ctx = hierarchy("render()");
    let reference = call(&ctx, "Kid::show", "render", 5, 25);
    let [candidates, _] = both_orders(&ctx, "render");
    for _ in 0..100 {
        assert!(match_enclosing_scope_member(&reference, &candidates, &ctx).is_some());
    }
    // Kid's, Base's, Face's and Root's supertypes, read once each.
    assert_eq!(ctx.supertype_reads.get(), 4);
}

/// `class Kid` implementing `n` interfaces, each declaring `render`, the
/// last also implemented by a class it extends; `calls` calls of `render()`
/// in `Kid::show`.
fn wide(n: usize) -> Ctx {
    let j = Language::Java;
    let mut ctx = Ctx::default()
        .file(
            "W.java",
            "class Kid {\n  String show() { return render(); }\n}\n",
        )
        .with(node(NodeKind::Class, "Kid", "W.java", (1, 3), j))
        .with(node(NodeKind::Method, "Kid::show", "W.java", (2, 2), j));
    for i in 0..n {
        let face = format!("Face{i}");
        let mut member = node(
            NodeKind::Method,
            &format!("{face}::render"),
            &format!("F{i}.java"),
            (1, 1),
            j,
        );
        member.is_abstract = true;
        ctx = ctx
            .with(node(
                NodeKind::Interface,
                &face,
                &format!("F{i}.java"),
                (1, 1),
                j,
            ))
            .with(member)
            .extends("Kid", &face);
    }
    ctx
}

#[test]
fn a_wide_implements_list_is_walked_in_steps_bounded_by_the_budget() {
    for n in [100, 400, 1600, 6400] {
        let ctx = wide(n);
        let reference = call(&ctx, "Kid::show", "render", 2, 25);
        let [candidates, _] = both_orders(&ctx, "render");
        let walked = n.min(WALK_BUDGET);
        for first in [true, false] {
            reset_steps();
            let answer = match_enclosing_scope_member(&reference, &candidates, &ctx);
            let taken = steps();
            // Within the budget the first interface declaring it answers;
            // past it the call is left to the ranking.
            if n <= WALK_BUDGET {
                assert_eq!(
                    answer.map(|node| node.qualified_name.clone()),
                    Some("Face0::render".to_string())
                );
            } else {
                assert!(answer.is_none(), "{n}");
            }
            // The first call climbs the supertypes (each read once, every
            // level's types visited once); every call reads the candidates
            // a few times (scans, then chains), its short line, its scopes
            // and the supertypes walked, at most the budget.
            let climb = if first { 2 * walked + 2 } else { 0 };
            assert!(
                taken <= (SCANS + 2) * candidates.len() + walked + climb + 128,
                "{n} (first call {first}): {taken} steps"
            );
        }
    }
}

/// A chain of `n` classes, `C0 extends C1 extends …`, the last declaring
/// `render`; `C0::show` calls it.
fn deep(n: usize) -> Ctx {
    let j = Language::Java;
    let mut ctx = Ctx::default()
        .file(
            "D.java",
            "class C0 {\n  String show() { return render(); }\n}\n",
        )
        .with(node(NodeKind::Method, "C0::show", "D.java", (2, 2), j));
    for i in 0..n {
        ctx = ctx.with(node(
            NodeKind::Class,
            &format!("C{i}"),
            if i == 0 { "D.java" } else { "E.java" },
            if i == 0 { (1, 3) } else { (i as i64, i as i64) },
            j,
        ));
    }
    ctx = ctx.with(node(
        NodeKind::Method,
        &format!("C{}::render", n - 1),
        "E.java",
        ((n - 1) as i64, (n - 1) as i64),
        j,
    ));
    for i in 1..n {
        ctx = ctx.extends(&format!("C{}", i - 1), &format!("C{i}"));
    }
    ctx
}

#[test]
fn a_deep_chain_is_climbed_four_levels() {
    for (n, reaches) in [(4, true), (5, true), (6, false), (1000, false)] {
        let ctx = deep(n);
        let reference = call(&ctx, "C0::show", "render", 2, 25);
        let [candidates, _] = both_orders(&ctx, "render");
        reset_steps();
        let answer = match_enclosing_scope_member(&reference, &candidates, &ctx);
        assert_eq!(answer.is_some(), reaches, "{n}");
        assert!(
            steps() <= (SCANS + 2) * candidates.len() + SUPERTYPE_LEVELS + 5 * RECEIVER_WINDOW + 16,
            "{n}: {} steps",
            steps()
        );
        assert!(ctx.supertype_reads.get() <= SUPERTYPE_LEVELS + 1, "{n}");
    }
}

#[test]
fn many_namesakes_are_read_once_into_the_map() {
    for n in [500, 1000, 2000, 4000] {
        let j = Language::Java;
        let mut ctx = Ctx::default()
            .file("N.java", "class Own {\n  String show() { return render(); }\n  String render() { return \"o\"; }\n}\n")
            .with(node(NodeKind::Class, "Own", "N.java", (1, 4), j))
            .with(node(NodeKind::Method, "Own::show", "N.java", (2, 2), j))
            .with(node(NodeKind::Method, "Own::render", "N.java", (3, 3), j));
        for i in 0..n {
            ctx = ctx
                .with(node(
                    NodeKind::Class,
                    &format!("S{i}"),
                    "S.java",
                    (i as i64 + 1, i as i64 + 1),
                    j,
                ))
                .with(node(
                    NodeKind::Method,
                    &format!("S{i}::render"),
                    "S.java",
                    (i as i64 + 1, i as i64 + 1),
                    j,
                ));
        }
        let reference = call(&ctx, "Own::show", "render", 2, 25);
        for candidates in both_orders(&ctx, "render") {
            reset_steps();
            let answer = match_enclosing_scope_member(&reference, &candidates, &ctx);
            assert_eq!(
                answer.map(|node| node.qualified_name.clone()),
                Some("Own::render".to_string())
            );
            assert!(
                steps() <= (SCANS + 2) * candidates.len() + 5 * RECEIVER_WINDOW + 16,
                "{n}: {} steps",
                steps()
            );
        }
    }
}

#[test]
fn c_c_plus_plus_and_objective_c_take_no_part() {
    for language in [Language::C, Language::Cpp, Language::ObjC] {
        assert!(!walks_language(language));
        let mut ctx = hierarchy("render()");
        for node in &mut ctx.nodes {
            node.language = language;
        }
        let reference = call(&ctx, "Kid::show", "render", 5, 25);
        assert_eq!(walk_answer(&ctx, &reference), [None, None], "{language:?}");
    }
    for language in WALK_LANGUAGES {
        assert!(walks_language(language));
    }
}

#[test]
fn a_long_qualified_name_is_walked_at_most_the_scope_budget_deep() {
    let j = Language::Java;
    for segments in [10, 100, 1000] {
        let package = (0..segments)
            .map(|i| format!("p{i}"))
            .collect::<Vec<_>>()
            .join("::");
        let kid = format!("{package}::Kid");
        let ctx = Ctx::default()
            .file(
                "K.java",
                "class Kid {\n  String show() { return render(); }\n}\n",
            )
            .with(node(NodeKind::Class, &kid, "K.java", (1, 3), j))
            .with(node(
                NodeKind::Method,
                &format!("{kid}::show"),
                "K.java",
                (2, 2),
                j,
            ))
            .with(node(NodeKind::Class, "q::Util", "Q.java", (1, 1), j))
            .with(node(
                NodeKind::Method,
                "q::Util::render",
                "Q.java",
                (1, 1),
                j,
            ))
            .with(node(NodeKind::Class, "r::Util", "R.java", (1, 1), j))
            .with(node(
                NodeKind::Method,
                "r::Util::render",
                "R.java",
                (1, 1),
                j,
            ));
        let reference = call(&ctx, &format!("{kid}::show"), "render", 2, 25);
        for candidates in both_orders(&ctx, "render") {
            reset_steps();
            assert!(match_enclosing_scope_member(&reference, &candidates, &ctx).is_none());
            assert!(
                steps() <= (SCANS + 2) * candidates.len() + SCOPE_BUDGET + 128,
                "{segments}: {} steps",
                steps()
            );
        }
    }
}

/// Random hierarchies (cycles, namesakes in other files, interfaces,
/// abstract members, types named like the call): reading the supertypes'
/// members from the supertypes' side and from the candidates' side gives
/// the same answer for a bare, `this.` and `super.` call.
#[test]
fn both_readings_of_the_supertypes_agree() {
    let j = Language::Java;
    let mut rng = Rng(0xD1B5_4A32_D192_ED03);
    let mut compared = 0;
    let mut answered = 0;
    for _ in 0..1500 {
        let types = 2 + rng.below(30);
        let mut ctx = Ctx::default();
        for t in 0..types {
            let kind = if rng.below(3) == 0 {
                NodeKind::Interface
            } else {
                NodeKind::Class
            };
            // A few namesakes: the same qualified name in another file.
            let qualified = if rng.below(6) == 0 {
                format!("T{}", rng.below(types))
            } else {
                format!("T{t}")
            };
            let name = if rng.below(15) == 0 {
                "render".to_string()
            } else {
                qualified.clone()
            };
            let file = format!("F{t}.java");
            let mut declared = node(kind, &name, &file, (1, 1), j);
            declared.id = format!("type:{t}");
            declared.qualified_name = qualified.clone();
            ctx = ctx.with(declared);
            if rng.below(2) == 0 {
                let mut member = node(
                    NodeKind::Method,
                    &format!("{qualified}::render"),
                    &file,
                    (1, 1),
                    j,
                );
                member.id = format!("member:{t}");
                member.is_abstract = rng.below(3) == 0;
                ctx = ctx.with(member);
            }
        }
        for t in 0..types {
            for _ in 0..rng.below(4) {
                let to = rng.below(types);
                ctx.supertypes
                    .entry(format!("type:{t}"))
                    .or_default()
                    .push(format!("type:{to}"));
            }
        }
        let line = [
            "  String show() { return render(); }",
            "  String show() { return this.render(); }",
            "  String show() { return super.render(); }",
        ][rng.below(3)];
        let caller_type = rng.below(types);
        let owner = ctx
            .nodes
            .iter()
            .find(|n| n.id == format!("type:{caller_type}"))
            .map(|n| n.qualified_name.clone())
            .unwrap_or_default();
        let file = format!("F{caller_type}.java");
        ctx = ctx.file(&file, &format!("x\n{line}\n"));
        let mut show = node(
            NodeKind::Method,
            &format!("{owner}::show"),
            &file,
            (2, 2),
            j,
        );
        show.id = "caller".to_string();
        ctx = ctx.with(show);
        for node in &mut ctx.nodes {
            if node.id == format!("type:{caller_type}") {
                node.start_line = 1;
                node.end_line = 3;
            }
        }
        let reference = RefView {
            row_id: None,
            from_node_id: "caller".to_string(),
            reference_name: "render".to_string(),
            reference_kind: EdgeKind::Calls,
            line: 2,
            column: 25,
            file_path: file.clone(),
            language: j,
            is_function_ref: false,
            reference_subkind: None,
        };
        for candidates in both_orders(&ctx, "render") {
            let mut answers = Vec::new();
            for forced in [false, true] {
                FORCE_MEMBER_SIDE.with(|force| force.set(Some(forced)));
                answers.push(
                    match_enclosing_scope_member(&reference, &candidates, &ctx)
                        .map(|n| n.id.clone()),
                );
            }
            FORCE_MEMBER_SIDE.with(|force| force.set(None));
            assert_eq!(answers[0], answers[1], "{line} in {owner}");
            compared += 1;
            answered += usize::from(answers[0].is_some());
        }
    }
    assert!(
        answered > 300 && compared - answered > 300,
        "{answered} of {compared}"
    );
}

/// An owner's members read by a scan and through the chains are the same,
/// in the same order: callables first, each kind in the candidates' order;
/// a constructor's owner none.
#[test]
fn an_owners_members_read_by_scan_and_by_chain_agree() {
    let j = Language::Java;
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    for _ in 0..500 {
        let owners = ["A", "B", "p::A", "A::B", "render", "x::render", "Ab"];
        let candidates: Vec<Arc<Node>> = (0..rng.below(40))
            .map(|i| {
                let owner = owners[rng.below(owners.len())];
                let name = if rng.below(8) == 0 { "other" } else { "render" };
                let kind = [
                    NodeKind::Method,
                    NodeKind::Function,
                    NodeKind::Field,
                    NodeKind::Class,
                ][rng.below(4)];
                let mut n = node(
                    kind,
                    &format!("{owner}::{name}"),
                    &format!("f{}.java", rng.below(3)),
                    (i as i64, i as i64),
                    j,
                );
                n.id = format!("n{i}");
                Arc::new(n)
            })
            .collect();
        for owner in owners {
            let scanned: Vec<&str> = Members::of("render", &candidates)
                .of_owner(owner)
                .map(|n| n.id.as_str())
                .collect();
            let members = Members::of("render", &candidates);
            let _ = members.owners();
            let chained: Vec<&str> = members.of_owner(owner).map(|n| n.id.as_str()).collect();
            assert_eq!(scanned, chained, "{owner}");
            let mut want: Vec<&Arc<Node>> = candidates
                .iter()
                .filter(|n| n.qualified_name == format!("{owner}::render"))
                .collect();
            want.sort_by_key(|n| !matches!(n.kind, NodeKind::Method | NodeKind::Function));
            let want: Vec<&str> = if owner == "render" || owner.ends_with("::render") {
                Vec::new()
            } else {
                want.iter().map(|n| n.id.as_str()).collect()
            };
            assert_eq!(scanned, want, "{owner}");
        }
    }
}

// ---- Python's method resolution order ---------------------------------------

/// The line of `Caller::run`, the call `self.m()` at column 31.
const PY_RUN: &str = "    def run(self): return self.m()";

/// Python classes in `M.py`, each with its bases in the order its head
/// writes them (edges by qualified name); `declaring` declare `m`, each in
/// its class's line; `Caller` has `bases` and its `run` calls `self.m()`.
fn python_mro(classes: &[(&str, &[&str])], declaring: &[&str], bases: &[&str]) -> Ctx {
    let p = Language::Python;
    let mut text = String::new();
    let mut ctx = Ctx::default();
    for (line, (name, _)) in classes.iter().enumerate() {
        let line = line as i64 + 1;
        text.push_str(&format!("class {name}: pass\n"));
        ctx = ctx.with(node(NodeKind::Class, name, "M.py", (line, line), p));
        if declaring.contains(name) {
            ctx = ctx.with(node(
                NodeKind::Method,
                &format!("{name}::m"),
                "M.py",
                (line, line),
                p,
            ));
        }
    }
    let at = classes.len() as i64 + 1;
    text.push_str(&format!("class Caller:\n{PY_RUN}\n"));
    ctx = ctx
        .file("M.py", &text)
        .with(node(NodeKind::Class, "Caller", "M.py", (at, at + 1), p))
        .with(node(
            NodeKind::Method,
            "Caller::run",
            "M.py",
            (at + 1, at + 1),
            p,
        ));
    for (name, supers) in classes {
        for base in *supers {
            ctx = ctx.extends(name, base);
        }
    }
    for base in bases {
        ctx = ctx.extends("Caller", base);
    }
    ctx
}

fn python_answer(ctx: &Ctx) -> Vec<Option<String>> {
    let line = ctx.named("Caller::run").start_line;
    let reference = call(ctx, "Caller::run", "m", line, 31);
    walk_answer(ctx, &reference)
}

fn both(answer: &str) -> Vec<Option<String>> {
    vec![Some(answer.to_string()); 2]
}

#[test]
fn python_climbs_its_bases_in_method_resolution_order() {
    // `Caller(A, B)` with `A(X)`: Caller, A, X, B.
    let ctx = python_mro(
        &[("B", &[]), ("X", &[]), ("A", &["X"])],
        &["B", "X"],
        &["A", "B"],
    );
    assert_eq!(python_answer(&ctx), both("X::m"));
    // The diamond `Caller(B, C)`, `B(A)`, `C(A)`: Caller, B, C, A.
    let ctx = python_mro(
        &[("A", &[]), ("B", &["A"]), ("C", &["A"])],
        &["A", "C"],
        &["B", "C"],
    );
    assert_eq!(python_answer(&ctx), both("C::m"));
    // The shared base answers when no override comes before it.
    let ctx = python_mro(
        &[("A", &[]), ("B", &["A"]), ("C", &["A"])],
        &["A"],
        &["B", "C"],
    );
    assert_eq!(python_answer(&ctx), both("A::m"));
    // Java keeps the breadth-first walk: the interface's class one level
    // nearer answers first.
    let mut ctx = python_mro(
        &[("B", &[]), ("X", &[]), ("A", &["X"])],
        &["B", "X"],
        &["A", "B"],
    );
    for node in &mut ctx.nodes {
        node.language = Language::Java;
    }
    let line = ctx.named("Caller::run").start_line;
    let reference = call(&ctx, "Caller::run", "m", line, 31);
    assert_eq!(walk_answer(&ctx, &reference), both("B::m"));
}

#[test]
fn a_python_order_that_cannot_be_formed_leaves_the_call_to_the_ranking() {
    // `Caller(X, Y)` with `Y(X)`: X must come before and after Y.
    let ctx = python_mro(&[("X", &[]), ("Y", &["X"])], &["X"], &["X", "Y"]);
    assert_eq!(python_answer(&ctx), [None, None]);
    // A cycle above the class: `A(B)`, `B(A)`.
    let ctx = python_mro(&[("A", &["B"]), ("B", &["A"])], &["B"], &["A"]);
    assert_eq!(python_answer(&ctx), [None, None]);
    // The class's own member answers whatever its bases are.
    let mut ctx = python_mro(&[("X", &[]), ("Y", &["X"])], &["X"], &["X", "Y"]);
    ctx = ctx.with(node(
        NodeKind::Method,
        "Caller::m",
        "M.py",
        (3, 3),
        Language::Python,
    ));
    assert_eq!(python_answer(&ctx), both("Caller::m"));
}

/// How many levels up a Python class's walk reads its supertypes, as a call
/// through a class name does (`python_globals`): five, one more than the
/// breadth-first walk of the other languages.
const PYTHON_LEVELS: usize = 5;

/// `Caller(A, B)`, `A(Y)`, `B(P)`, `P(Q)`, `Q(D4)`, `D4(Y)`, `B` and `Y`
/// declaring `m`: Python's order is `Caller A B P Q D4 Y`, so `self.m()` is
/// `B.m`. A Python walk reads five levels, `D4 < Y` among them, and forms
/// that order (netbox's test classes are as deep). With `R` between `Q` and
/// `D5`, `D5` is five levels up and `D5 < Y` lies past what the walk reads;
/// formed without it, the order would put `Y` before `B`. The walk leaves
/// the call to the ranking instead; with `D5` declaring no base the order
/// is formed.
#[test]
fn a_python_order_with_bases_past_the_last_level_leaves_the_call_to_the_ranking() {
    let five: [(&str, &[&str]); 6] = [
        ("Y", &[]),
        ("D4", &["Y"]),
        ("Q", &["D4"]),
        ("P", &["Q"]),
        ("B", &["P"]),
        ("A", &["Y"]),
    ];
    let ctx = python_mro(&five, &["B", "Y"], &["A", "B"]);
    assert_eq!(python_answer(&ctx), both("B::m"));
    let classes: [(&str, &[&str]); 7] = [
        ("Y", &[]),
        ("D5", &["Y"]),
        ("R", &["D5"]),
        ("Q", &["R"]),
        ("P", &["Q"]),
        ("B", &["P"]),
        ("A", &["Y"]),
    ];
    let ctx = python_mro(&classes, &["B", "Y"], &["A", "B"]);
    assert_eq!(python_answer(&ctx), [None, None]);
    let mut short = classes;
    short[1] = ("D5", &[]);
    let ctx = python_mro(&short, &["B", "Y"], &["A", "B"]);
    // `Caller A Y B P Q R D5`: the order of the types the walk reads.
    assert_eq!(python_answer(&ctx), both("Y::m"));
    // Five levels of single bases, the last with none: answered there.
    let chain: [(&str, &[&str]); 5] = [
        ("E", &[]),
        ("D", &["E"]),
        ("C", &["D"]),
        ("B", &["C"]),
        ("A", &["B"]),
    ];
    let ctx = python_mro(&chain, &["E"], &["A"]);
    assert_eq!(python_answer(&ctx), both("E::m"));
    // One more level above the last: not read, so not answered.
    let longer: [(&str, &[&str]); 6] = [
        ("F", &[]),
        ("E", &["F"]),
        ("D", &["E"]),
        ("C", &["D"]),
        ("B", &["C"]),
        ("A", &["B"]),
    ];
    let ctx = python_mro(&longer, &["E"], &["A"]);
    assert_eq!(python_answer(&ctx), [None, None]);
    // Java keeps the breadth-first walk of the four levels it reads: the
    // member five levels up is past it.
    let mut ctx = python_mro(&classes, &["B", "Y"], &["A", "B"]);
    for node in &mut ctx.nodes {
        node.language = Language::Java;
    }
    let line = ctx.named("Caller::run").start_line;
    let reference = call(&ctx, "Caller::run", "m", line, 31);
    assert_eq!(walk_answer(&ctx, &reference), both("B::m"));
    let mut ctx = python_mro(&chain, &["E"], &["A"]);
    for node in &mut ctx.nodes {
        node.language = Language::Java;
    }
    let line = ctx.named("Caller::run").start_line;
    let reference = call(&ctx, "Caller::run", "m", line, 31);
    assert_eq!(walk_answer(&ctx, &reference), [None, None]);
}

#[test]
fn python_bases_past_the_budget_leave_the_call_to_the_ranking() {
    for (n, answers) in [(WALK_BUDGET, true), (WALK_BUDGET + 1, false)] {
        let names: Vec<String> = (0..n).map(|i| format!("B{i}")).collect();
        let classes: Vec<(&str, &[&str])> =
            names.iter().map(|name| (name.as_str(), &[][..])).collect();
        let bases: Vec<&str> = names.iter().map(String::as_str).collect();
        let ctx = python_mro(&classes, &["B0"], &bases);
        let expected = if answers {
            both("B0::m")
        } else {
            vec![None, None]
        };
        assert_eq!(python_answer(&ctx), expected, "{n} bases");
    }
}

/// Textbook C3 over every supertype the edges lead to, however far up:
/// `None` for no consistent order or a cycle.
fn oracle_mro(ctx: &Ctx, start: &str) -> Option<Vec<String>> {
    fn linearize(ctx: &Ctx, id: &str, active: &mut Vec<String>) -> Option<Vec<String>> {
        if active.iter().any(|seen| seen == id) {
            return None;
        }
        let mut bases: Vec<String> = Vec::new();
        for to in ctx.supertypes.get(id).into_iter().flatten() {
            if !bases.contains(to) {
                bases.push(to.clone());
            }
        }
        active.push(id.to_string());
        let mut seqs: Vec<Vec<String>> = Vec::new();
        for base in &bases {
            seqs.push(linearize(ctx, base, active)?);
        }
        active.pop();
        seqs.push(bases);
        let mut out = vec![id.to_string()];
        loop {
            seqs.retain(|seq| !seq.is_empty());
            if seqs.is_empty() {
                return Some(out);
            }
            let head = seqs
                .iter()
                .map(|seq| seq[0].clone())
                .find(|head| !seqs.iter().any(|seq| seq[1..].contains(head)))?;
            for seq in &mut seqs {
                if seq[0] == head {
                    seq.remove(0);
                }
            }
            out.push(head);
        }
    }
    linearize(ctx, start, &mut Vec::new())
}

/// Whether a Python walk from `start` reads only part of its supertypes: a
/// type first reached [`PYTHON_LEVELS`] edges up has supertypes of its own.
fn walk_is_cut_short(ctx: &Ctx, start: &str) -> bool {
    let mut seen: Vec<String> = vec![start.to_string()];
    let mut frontier = vec![start.to_string()];
    for _ in 0..PYTHON_LEVELS {
        let mut next = Vec::new();
        for id in &frontier {
            for to in ctx.supertypes.get(id).into_iter().flatten() {
                if !seen.contains(to) {
                    seen.push(to.clone());
                    next.push(to.clone());
                }
            }
        }
        frontier = next;
    }
    frontier
        .iter()
        .any(|id| ctx.supertypes.get(id).is_some_and(|to| !to.is_empty()))
}

#[test]
fn the_python_order_agrees_with_textbook_c3() {
    let p = Language::Python;
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let (mut answered, mut declined, mut differs_from_breadth) = (0, 0, 0);
    for _ in 0..3000 {
        let types = 2 + rng.below(14);
        let mut ctx = Ctx::default().file("M.py", &format!("class Caller:\n{PY_RUN}\n"));
        ctx = ctx
            .with(node(NodeKind::Class, "Caller", "M.py", (1, 2), p))
            .with(node(NodeKind::Method, "Caller::run", "M.py", (2, 2), p));
        let caller = ctx.named("Caller").id.clone();
        for t in 0..types {
            let mut class = node(NodeKind::Class, &format!("T{t}"), "N.py", (1, 1), p);
            class.id = format!("type:{t}");
            ctx = ctx.with(class);
            if rng.below(2) == 0 {
                let mut member = node(NodeKind::Method, &format!("T{t}::m"), "N.py", (1, 1), p);
                member.id = format!("member:{t}");
                member.is_abstract = rng.below(5) == 0;
                ctx = ctx.with(member);
            }
        }
        // Mostly edges to later types, so most orders can be formed; a few
        // back edges make cycles and conflicts.
        let mut from: Vec<String> = vec![caller.clone()];
        from.extend((0..types).map(|t| format!("type:{t}")));
        for (at, id) in from.iter().enumerate() {
            let mut bases: Vec<String> = Vec::new();
            for _ in 0..rng.below(5) {
                let to = if at > 0 && rng.below(12) == 0 {
                    rng.below(types)
                } else {
                    (at + rng.below(types)).min(types - 1)
                };
                let to = format!("type:{to}");
                if &to != id && !bases.contains(&to) {
                    bases.push(to);
                }
            }
            if !bases.is_empty() {
                ctx.supertypes.insert(id.clone(), bases);
            }
        }
        // Past the levels the walk reads, Python's order may put the types
        // it read otherwise: the walk answers only within them.
        let cut_short = walk_is_cut_short(&ctx, &caller);
        let expected = oracle_mro(&ctx, &caller)
            .filter(|_| !cut_short)
            .and_then(|order| {
                let members: Vec<&Node> = order[1..]
                    .iter()
                    .filter_map(|id| {
                        let t = id.strip_prefix("type:")?;
                        ctx.nodes.iter().find(|n| n.id == format!("member:{t}"))
                    })
                    .collect();
                members
                    .iter()
                    .find(|member| !member.is_abstract)
                    .or(members.first())
                    .map(|member| member.qualified_name.clone())
            });
        let breadth_first = {
            // What the breadth-first order of the same types would take.
            let mut seen = vec![caller.clone()];
            let mut frontier = vec![caller.clone()];
            for _ in 0..PYTHON_LEVELS {
                let mut next = Vec::new();
                for id in &frontier {
                    for to in ctx.supertypes.get(id).into_iter().flatten() {
                        if !seen.contains(to) {
                            seen.push(to.clone());
                            next.push(to.clone());
                        }
                    }
                }
                frontier = next;
            }
            let members: Vec<&Node> = seen[1..]
                .iter()
                .filter_map(|id| {
                    let t = id.strip_prefix("type:")?;
                    ctx.nodes.iter().find(|n| n.id == format!("member:{t}"))
                })
                .collect();
            members
                .iter()
                .find(|member| !member.is_abstract)
                .or(members.first())
                .map(|member| member.qualified_name.clone())
        };
        let reference = call(&ctx, "Caller::run", "m", 2, 31);
        for candidates in both_orders(&ctx, "m") {
            for forced in [false, true] {
                FORCE_MEMBER_SIDE.with(|force| force.set(Some(forced)));
                let answer = match_enclosing_scope_member(&reference, &candidates, &ctx)
                    .map(|n| n.qualified_name.clone());
                assert_eq!(answer, expected, "{:?}", ctx.supertypes);
            }
            FORCE_MEMBER_SIDE.with(|force| force.set(None));
        }
        if expected.is_some() {
            answered += 1;
        } else {
            declined += 1;
        }
        differs_from_breadth += usize::from(expected.is_some() && expected != breadth_first);
    }
    assert!(
        answered > 600 && declined > 300 && differs_from_breadth > 30,
        "{answered} answered, {declined} declined, {differs_from_breadth} differ from breadth first"
    );
}

/// Layers of `width` classes, each extending every class of the next
/// layer up, under a caller extending the first layer; the last class of
/// the top layer declares `m`.
fn layers(width: usize) -> Ctx {
    let p = Language::Python;
    let mut ctx = Ctx::default().file("L.py", &format!("class Caller:\n{PY_RUN}\n"));
    ctx = ctx
        .with(node(NodeKind::Class, "Caller", "L.py", (1, 2), p))
        .with(node(NodeKind::Method, "Caller::run", "L.py", (2, 2), p));
    for level in 0..SUPERTYPE_LEVELS {
        for i in 0..width {
            ctx = ctx.with(node(
                NodeKind::Class,
                &format!("L{level}x{i}"),
                "N.py",
                (1, 1),
                p,
            ));
        }
    }
    let last = SUPERTYPE_LEVELS - 1;
    ctx = ctx.with(node(
        NodeKind::Method,
        &format!("L{last}x{}::m", width - 1),
        "N.py",
        (1, 1),
        p,
    ));
    for i in 0..width {
        ctx = ctx.extends("Caller", &format!("L0x{i}"));
    }
    for level in 1..SUPERTYPE_LEVELS {
        for i in 0..width {
            for j in 0..width {
                ctx = ctx.extends(&format!("L{}x{i}", level - 1), &format!("L{level}x{j}"));
            }
        }
    }
    ctx
}

/// Forming an order whose merges take more than [`ORDER_BUDGET`] steps
/// stops: the call keeps the ranking's answer. Layers of 128 classes take
/// several times the budget; layers of 16 a small part of it.
#[test]
fn a_python_order_past_its_budget_leaves_the_call_to_the_ranking() {
    for (width, answers) in [(16, true), (128, false)] {
        let ctx = layers(width);
        let reference = call(&ctx, "Caller::run", "m", 2, 31);
        let [candidates, _] = both_orders(&ctx, "m");
        let answer = match_enclosing_scope_member(&reference, &candidates, &ctx);
        assert_eq!(answer.is_some(), answers, "width {width}");
    }
}

/// The layers of [`layers`]: the order is formed in steps bounded by the
/// types and edges read.
#[test]
fn the_python_order_is_formed_in_steps_bounded_by_its_input() {
    for width in [4, 8, 16, 32] {
        let ctx = layers(width);
        let last = SUPERTYPE_LEVELS - 1;
        let reference = call(&ctx, "Caller::run", "m", 2, 31);
        let [candidates, _] = both_orders(&ctx, "m");
        reset_steps();
        let answer = match_enclosing_scope_member(&reference, &candidates, &ctx);
        assert_eq!(
            answer.map(|node| node.qualified_name.clone()),
            Some(format!("L{last}x{}::m", width - 1))
        );
        let types = SUPERTYPE_LEVELS * width;
        let edges = width + (SUPERTYPE_LEVELS - 1) * width * width;
        // Each type's order is merged from its bases' once: the merge reads
        // each base's order and its own list a bounded number of times.
        let bound = 8 * types * (edges + types) + 5 * RECEIVER_WINDOW + 256;
        assert!(
            steps() <= bound,
            "width {width}: {} steps, bound {bound}",
            steps()
        );
    }
}
