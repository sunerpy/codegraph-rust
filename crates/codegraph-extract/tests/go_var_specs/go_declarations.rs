//! What a Go declaration says about itself: the types a struct's fields and
//! an interface method's signature name (upstream #2655, #2659), the doc
//! comment go doc shows (#2678, #2679), and which methods and package-level
//! values another package can name (`90c5dc6f`, #3043). The sources are
//! upstream's own fixtures, each run with LF and with CRLF line ends.

use codegraph_core::types::{EdgeKind, ExtractionResult, Language, NodeKind};
use codegraph_extract::extract_source;

/// Upstream `go-struct-field-refs.test.ts`'s `FIELDS_SOURCE`.
const FIELDS_SOURCE: &str = r#"package etcdserverpb

import (
	"context"
	"sync"

	mvccpb "go.etcd.io/etcd/api/v3/mvccpb"
	"go.uber.org/zap"
	"k8s.io/client-go/gentype"
)

type ResponseHeader struct {
	ClusterId uint64
	Revision  int64
}

// PutResponse is etcd's: a header and the previous key-value.
type PutResponse struct {
	Header *ResponseHeader `protobuf:"bytes,1,opt,name=header,proto3" json:"header,omitempty"`
	PrevKv *mvccpb.KeyValue
}

type Server struct {
	mu       sync.RWMutex
	lg       *zap.Logger
	ctx      context.Context
	handlers HandlersChain
	byKey    map[Key][]*Watcher
	events   <-chan Event
	grid     [4][4]Cell
	cb       func(ctx context.Context, req *Request) (*Response, error)
	wrapped  (Cell)
	a, b     Pair
	cache    *List[Item]
	boxed    mvccpb.Box[Item]
	conf     struct {
		inner Inner
		*Base
	}
	codec interface {
		Encode(Message) ([]byte, error)
	}
	err  error
	n    int
	opts []any
}

// Embedded fields are its supertypes, not references; the type arguments of
// an embedded generic are references, as client-go's typed clients name the
// resource they serve.
type Embedder struct {
	*Base
	Queryable
	mvccpb.Embedded
	*mvccpb.Pointer `json:"-"`
	List[int]
	*gentype.ClientWithList[*Pod, *mvccpb.PodList]
	error
	name string
}

type Node struct {
	next     *Node
	children map[string]*Node
	build    func(*Node) error
	remote   *mvccpb.Node
}

type List[T any] struct {
	items []T
	head  *elem[T]
	next  *List[T]
	extra Extra
}

type Pairs[K comparable, V any] struct {
	byKey map[K]V
	list  List[V]
	List[K]
	*Box[Pairs[K, V]]
}

type Anon = struct {
	w Widget
}

type Empty struct{}
"#;

/// Upstream `go-interface-method-types.test.ts`'s `IFACE_SOURCE`.
const IFACE_SOURCE: &str = r#"package clientv3

import (
	"context"

	pb "go.etcd.io/etcd/api/v3/etcdserverpb"
)

type KV interface {
	// Put puts a key-value pair into etcd.
	Put(ctx context.Context, key, val string, opts ...OpOption) (*PutResponse, error)
	Get(ctx context.Context, key string, opts ...OpOption) (*GetResponse, error)
	Do(ctx context.Context, op Op) (OpResponse, error)
	Txn(ctx context.Context) Txn
	Close() error
	Header() *pb.ResponseHeader
	Watch(fn func(Event) bool, ch chan<- []Event, filters map[string]Filter) (<-chan WatchResponse, int64)
}

type Store[T any, K comparable] interface {
	Get(key K) (T, bool)
	Put(key K, value T) Store[T, K]
	Fetch(item Item[T]) any
}

type Node interface {
	Children() []Node
	Name() string
}

type Embedding interface {
	KV
	Lease
}
"#;

/// Upstream `go-detached-doc-comments.test.ts`'s `SOURCE`.
const DETACHED_SOURCE: &str = r#"// Copyright 2026 The Shapes Authors.

// Package shapes is documented.
package shapes

/*** CONTENT NEGOTIATION ***/

// Negotiate is documented right above, under a banner.
func Negotiate() {}

// TODO: a note a blank line separates from the function below.

func Detached() {}

// ====  Shapes START ====

type Bare struct{}

// An orphaned copy of another declaration's doc.

// Point is documented right above.
type Point struct{ X, Y int }

// IsSafe is a hack, documented for something else.

type ReadTx interface{}

// Lengths.

// Len is documented right above a method.
func (p Point) Len() int { return 0 }

// interfaces for sorting

func (p Point) Less() bool { return false }

// Joined starts with a line comment,
/*
continues in a block comment
*/
// and ends right above.
func Joined() {}

/*
Box is documented in a block comment

with a blank line inside it.
*/
type Box struct{}

// Para is documented in two paragraphs.
//
// The second paragraph.
func Para() {}

/* Inline is written on the declaration's own line. */ func Inline() {}

// Limits.

// maxItems is documented right above.
const maxItems = 10

// A note about the registry.

var registry = map[string]int{}

type (
	// Circle is documented a blank line above.

	Circle struct{}
	// Square is documented right above.
	Square struct{}
)

var origin = Point{} // the origin.
// Polygon is documented right below a commented line.
type Polygon struct{}
"#;

/// Upstream `go-doc-directives.test.ts`'s `SOURCE`.
const DIRECTIVES_SOURCE: &str = r#"// Package shapes is documented.
package shapes

import "embed"

//go:embed testdata
var testsFs embed.FS

//nolint:gosec
const secret = "x"

//go:generate stringer -type=Kind
type Kind int

// Area is documented above a directive.
//go:noinline
func Area() int { return 0 }

// Perimeter is documented above a lint directive.
//
//nolint:gocyclo // a long switch
func Perimeter() int { return 0 }

// Join keeps the comments on either side of a directive.
//go:generate stringer -type=Kind
// They are one doc comment.
func Join() {}

//revive:disable:var-naming
func JsonStats() {}

// Inline is documented a blank line above its directive.

//go:noinline
func Inline() {}

//line shapes.go:1
func Line() {}

//export Exported
func Exported() {}

// nolint:errcheck is not a directive when a space follows the slashes.
func Spaced() {}

//TODO: an uppercase word before the colon is not a directive.
func Todo() {}

//https://go.dev/doc/comment is not a directive either.
func Link() {}

/*nolint:all*/
func Block() {}
"#;

/// Upstream `go-package-value-exported.test.ts`'s `PACKAGE_A`.
const PACKAGE_A: &str = r#"package a

// Hook is a package-level function value.
var Hook = func() int { return 1 }

var (
	// GroupedHook sits in a var group.
	GroupedHook = func() int { return 2 }
	grouped     = 0
)

var hidden = func() int { return 3 }

var Typed, second int

const Limit = 3

const (
	ModeA = iota
	modeB
)

type Client struct{}

func (c *Client) Do() int { return 4 }

func helper() int { return Hook() + hidden() + grouped }
"#;

/// The shapes of upstream's kernel-parity `torture.go` these rules read.
const TORTURE_SOURCE: &str = r#"// Go torture fixture — receivers, embedding, interfaces, composite literals.
package torture

import (
	"fmt"
	pkga "example.com/other/pkga"
)

const MAX_ITEMS = 128 // the line's own comment, not DefaultRegistry's doc

// Limits: the group's comment, for a member without its own.
const (
	// MinItems is documented inside its group.
	MinItems = 1
	MaxSlots = 64
)

var DefaultRegistry = NewRegistry()

var handlerTable = map[string]func(int){
	"recv": TargetCb,
}

// Registries: the group's comment, for a member without its own.
var (
	// handlersByName is documented inside its group.
	handlersByName = map[string]func(int){"recv": TargetCb}
	DefaultWidget  = NewRegistry()
)

// Widget is documented above its own type declaration.
type Widget struct {
	*Base
	Queryable
	pkga.Embedded
	*pkga.Pointer `json:"-"`
	Stack[int]
	error
	name string
}

// Containers: a banner a blank line separates from Stack, not its doc.

type Stack[T any] struct {
	items []T
}

// A struct references the types its fields are declared with, but the types
// it embeds (supertypes), its own type parameters, predeclared types and its
// own name written bare.
type Server struct {
	handlers HandlersChain
	byKey    map[Dur][]*Widget `json:"by_key"`
	events   <-chan pkga.Item
	grid     [MAX_ITEMS]Widget
	cb       func(ctx pkga.Context, w *Widget) (*Stack[int], error)
	a, b     Widget
	nested   struct {
		w Widget
		*Base
	}
	codec interface {
		Encode(pkga.Item) ([]byte, error)
	}
	*pkga.Lister[*Widget, pkga.Item]
	next *Server
	n    int
}

type Pool[T any] struct {
	items []T
	next  *Pool[T]
	Stack[T]
	extra Widget
}

type AnonFields = struct {
	w Widget
}

// Units of time: the group's comment, no member's doc.
type (
	Seconds int
	// Minutes is documented inside its group.
	Minutes int
)

type Core interface {
	Reader
	pkga.Closer // qualified
	Lister[int]
	error
	Marshal(v any) ([]byte, error)
	Unmarshal(data []byte) error
}

// An interface method references the types its signature names, but the
// interface's own type parameters and the predeclared types.
type Repo[T any] interface {
	Find(ctx pkga.Context, id Dur) (*Widget, error)
	Each(fn func(T, *Stack[int]) bool) []pkga.Item
	Self() Repo[T]
}

type Number interface {
	~int | ~float64
}

type Exact interface{ int64 }

type Dur int

// Aliases (`=`): the types they name are references; a literal makes a struct or interface.
type Alias = pkga.Widget

type (
	LocalAlias = Widget
	PtrAlias   = *Stack[int]
	FnAlias    = func(w Widget) error
	MapAlias   = map[string][]pkga.Item
	Defined    Widget
)

type AnonAlias = struct {
	*Base
	n int
}

type IfaceAlias = interface {
	Render() string
}

type WordAlias = uint

// Defined types reference what they are defined from, but their own type
// parameters, predeclared types and their own name written bare.
type HandlerFunc func(*Widget, pkga.Item) error

type HandlersChain []HandlerFunc

type WatchChan <-chan *Stack[int]

type (
	Lookup  map[Dur][]*pkga.Widget
	Grid    [MAX_ITEMS]Widget
	Wrapped (Widget)
	Item    pkga.Item
	Nested  map[string]struct {
		w Widget
		*Base
	}
)

type Tree[T any] []*Tree[T]

type stateFn func(*Widget) stateFn

func useAlias(a *Alias) LocalAlias {
	return LocalAlias{}
}

func NewRegistry() *Registry {
	w := Widget{name: "w"}
	q := pkga.Widget{}
	fmt.Println(w, q, MAX_ITEMS)
	cfg := loadConfig()
	cfg.conn.Exec("x")
	return New().Init()
}

func (s *Stack[T]) Push(item T) {
	s.items = append(s.items, item)
}

func (w Widget) Render() string {
	return w.name
}

// Callbacks: a section comment above TargetCb's own doc.

// TargetCb is documented right above.
func TargetCb(n int) {}

func shadowed() {
	MAX_ITEMS := 5
	fmt.Println(MAX_ITEMS)
}

// reads is documented above a directive, which is no part of its doc.
//go:noinline
func reads() int {
	return MAX_ITEMS
}
"#;

/// Each LF source as written, then with CRLF line ends.
fn with_line_ends(source: &str) -> [(&'static str, String); 2] {
    [
        ("LF", source.to_string()),
        ("CRLF", source.replace('\n', "\r\n")),
    ]
}

fn extract(file: &str, source: &str) -> ExtractionResult {
    let result = extract_source(file, source, Some(Language::Go));
    assert!(result.errors.is_empty(), "errors: {:?}", result.errors);
    result
}

/// `<owner> <name>` of every `references` ref out of a node of `kind`,
/// sorted: the owner by its qualified name (upstream's `fieldRefs` and
/// `methodRefs`).
fn refs_out_of(result: &ExtractionResult, kind: NodeKind) -> Vec<String> {
    let mut out: Vec<String> = result
        .unresolved_references
        .iter()
        .filter(|r| r.reference_kind == EdgeKind::References)
        .filter_map(|r| {
            let from = result.nodes.iter().find(|n| n.id == r.from_node_id)?;
            (from.kind == kind).then(|| format!("{} {}", from.qualified_name, r.reference_name))
        })
        .collect();
    out.sort();
    out
}

/// `<kind> <name>` of every ref out of the one node of `kind` named `name`,
/// sorted.
#[track_caller]
fn refs_of(result: &ExtractionResult, kind: NodeKind, name: &str) -> Vec<String> {
    let id = node_of(result, kind, name).id.clone();
    let mut out: Vec<String> = result
        .unresolved_references
        .iter()
        .filter(|r| r.from_node_id == id)
        .map(|r| format!("{} {}", r.reference_kind.as_str(), r.reference_name))
        .collect();
    out.sort();
    out
}

#[track_caller]
fn node_of<'r>(
    result: &'r ExtractionResult,
    kind: NodeKind,
    name: &str,
) -> &'r codegraph_core::types::Node {
    let found: Vec<_> = result
        .nodes
        .iter()
        .filter(|n| n.kind == kind && n.name == name)
        .collect();
    assert_eq!(found.len(), 1, "{kind:?} {name}: {:#?}", result.nodes);
    found[0]
}

/// Every `references` ref out of a node of `kind` sits on its name: the
/// line it is on holds the name at its column (upstream's "each sits on its
/// name").
#[track_caller]
fn assert_on_their_names(result: &ExtractionResult, kind: NodeKind, source: &str) {
    assert_on_their_names_from(result, kind, "", source);
}

/// [`assert_on_their_names`] for the nodes whose qualified name starts with
/// `owner`: a method body's value reads are references too.
#[track_caller]
fn assert_on_their_names_from(
    result: &ExtractionResult,
    kind: NodeKind,
    owner: &str,
    source: &str,
) {
    let lines: Vec<&str> = source.split('\n').collect();
    for r in &result.unresolved_references {
        let from = result.nodes.iter().find(|n| n.id == r.from_node_id);
        if r.reference_kind != EdgeKind::References
            || from.map(|n| n.kind) != Some(kind)
            || !from.is_some_and(|n| n.qualified_name.starts_with(owner))
        {
            continue;
        }
        let line = lines[usize::try_from(r.line - 1).unwrap()];
        let column = usize::try_from(r.col).unwrap();
        assert!(
            line.get(column..)
                .is_some_and(|rest| rest.starts_with(&r.reference_name)),
            "{} at {}:{}",
            r.reference_name,
            r.line,
            r.col
        );
    }
}

/// `<kind> <name>` of every node but the file and its imports, in source
/// order (upstream's `declarations`).
fn declarations(result: &ExtractionResult) -> Vec<String> {
    result
        .nodes
        .iter()
        .filter(|n| !matches!(n.kind, NodeKind::File | NodeKind::Import))
        .map(|n| format!("{} {}", n.kind.as_str(), n.name))
        .collect()
}

// ----- a struct references its fields' types (#2655) -----------------------

/// Upstream "a field mints no node of its own".
#[test]
fn pr2655_a_go_field_mints_no_node_of_its_own() {
    for (label, source) in with_line_ends(FIELDS_SOURCE) {
        let result = extract("rpc.pb.go", &source);
        assert_eq!(
            declarations(&result),
            [
                "struct ResponseHeader",
                "struct PutResponse",
                "struct Server",
                "struct Embedder",
                "struct Node",
                "struct List",
                "struct Pairs",
                "struct Anon",
                "struct Empty",
            ],
            "{label}"
        );
    }
}

/// Upstream "a struct references each type its named fields name": not the
/// predeclared types, the type parameters, a struct's own name written bare,
/// or the type an embedded field embeds; an anonymous struct's or
/// interface's types in a field are the struct's. Each on its name, a
/// qualified one after its package.
#[test]
fn pr2655_a_go_struct_references_each_type_its_named_fields_name() {
    for (label, source) in with_line_ends(FIELDS_SOURCE) {
        let result = extract("rpc.pb.go", &source);
        assert_eq!(
            refs_out_of(&result, NodeKind::Struct),
            [
                "Anon Widget",
                "Embedder Pod",
                "Embedder PodList",
                "List Extra",
                "List elem",
                "Node Node",
                "Pairs List",
                "PutResponse KeyValue",
                "PutResponse ResponseHeader",
                "Server Base",
                "Server Box",
                "Server Cell",
                "Server Cell",
                "Server Context",
                "Server Context",
                "Server Event",
                "Server HandlersChain",
                "Server Inner",
                "Server Item",
                "Server Item",
                "Server Key",
                "Server List",
                "Server Logger",
                "Server Message",
                "Server Pair",
                "Server RWMutex",
                "Server Request",
                "Server Response",
                "Server Watcher",
            ],
            "{label}"
        );
        assert_on_their_names(&result, NodeKind::Struct, &source);
        let node = node_of(&result, NodeKind::Struct, "Node").id.clone();
        let remote = result
            .unresolved_references
            .iter()
            .find(|r| r.from_node_id == node && r.reference_kind == EdgeKind::References)
            .expect("Node's reference");
        let line = source
            .split('\n')
            .nth(usize::try_from(remote.line - 1).unwrap())
            .unwrap();
        assert_eq!(
            line[..usize::try_from(remote.col).unwrap()].trim_start(),
            "remote   *mvccpb.",
            "{label}"
        );
    }
}

/// Upstream "an embedded field is still a supertype, and its type arguments
/// references": an embedded `error` too.
#[test]
fn pr2655_an_embedded_go_field_is_a_supertype_and_its_type_arguments_references() {
    for (label, source) in with_line_ends(FIELDS_SOURCE) {
        let result = extract("rpc.pb.go", &source);
        assert_eq!(
            refs_of(&result, NodeKind::Struct, "Embedder"),
            [
                "extends Base",
                "extends ClientWithList",
                "extends Embedded",
                "extends List",
                "extends Pointer",
                "extends Queryable",
                "extends error",
                "references Pod",
                "references PodList",
            ],
            "{label}"
        );
        assert_eq!(
            refs_of(&result, NodeKind::Struct, "Pairs"),
            ["extends Box", "extends List", "references List"],
            "{label}"
        );
    }
}

// ----- an interface method references its signature's types (#2659) --------

/// Upstream "each method references the types of its parameters and
/// results": not the predeclared types, the interface's own type parameters,
/// or its embeddings; its own name is kept. Each on its name.
#[test]
fn pr2659_a_go_interface_method_references_the_types_its_signature_names() {
    for (label, source) in with_line_ends(IFACE_SOURCE) {
        let result = extract("kv.go", &source);
        assert_eq!(
            refs_out_of(&result, NodeKind::Method),
            [
                "KV::Do Context",
                "KV::Do Op",
                "KV::Do OpResponse",
                "KV::Get Context",
                "KV::Get GetResponse",
                "KV::Get OpOption",
                "KV::Header ResponseHeader",
                "KV::Put Context",
                "KV::Put OpOption",
                "KV::Put PutResponse",
                "KV::Txn Context",
                "KV::Txn Txn",
                "KV::Watch Event",
                "KV::Watch Event",
                "KV::Watch Filter",
                "KV::Watch WatchResponse",
                "Node::Children Node",
                "Store::Fetch Item",
                "Store::Put Store",
            ],
            "{label}"
        );
        assert_on_their_names(&result, NodeKind::Method, &source);
    }
}

/// Upstream "the methods are still the interface's, and embeddings still its
/// supertypes".
#[test]
fn pr2659_go_interface_methods_stay_the_interfaces_and_embeddings_its_supertypes() {
    for (label, source) in with_line_ends(IFACE_SOURCE) {
        let result = extract("kv.go", &source);
        let methods: Vec<&str> = result
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Method)
            .map(|n| n.qualified_name.as_str())
            .collect();
        assert_eq!(
            methods,
            [
                "KV::Put",
                "KV::Get",
                "KV::Do",
                "KV::Txn",
                "KV::Close",
                "KV::Header",
                "KV::Watch",
                "Store::Get",
                "Store::Put",
                "Store::Fetch",
                "Node::Children",
                "Node::Name",
            ],
            "{label}"
        );
        assert_eq!(
            refs_of(&result, NodeKind::Interface, "Embedding"),
            ["extends KV", "extends Lease"],
            "{label}"
        );
    }
}

// ----- the doc comment go doc shows (#2678, #2679) --------------------------

#[track_caller]
fn doc(result: &ExtractionResult, kind: NodeKind, name: &str) -> Option<String> {
    node_of(result, kind, name).docstring.clone()
}

/// Upstream `go-detached-doc-comments.test.ts`: only the comment group that
/// ends on the line right above a declaration documents it; a blank line
/// ends a group, a block comment keeps the line breaks inside it, and a
/// comment that ends on the declaration's own line or after code on its line
/// documents nothing.
#[test]
fn pr2678_a_go_doc_comment_ends_at_a_blank_line() {
    for (label, source) in with_line_ends(DETACHED_SOURCE) {
        let result = extract("shapes/shapes.go", &source);
        let eol = |text: &str| {
            if label == "CRLF" {
                text.replace('\n', "\r\n")
            } else {
                text.to_string()
            }
        };
        let got = [
            ("Negotiate", doc(&result, NodeKind::Function, "Negotiate")),
            ("Detached", doc(&result, NodeKind::Function, "Detached")),
            ("Bare", doc(&result, NodeKind::Struct, "Bare")),
            ("Point", doc(&result, NodeKind::Struct, "Point")),
            ("ReadTx", doc(&result, NodeKind::Interface, "ReadTx")),
            ("Len", doc(&result, NodeKind::Method, "Len")),
            ("Less", doc(&result, NodeKind::Method, "Less")),
            ("maxItems", doc(&result, NodeKind::Constant, "maxItems")),
            ("registry", doc(&result, NodeKind::Variable, "registry")),
            ("Circle", doc(&result, NodeKind::Struct, "Circle")),
            ("Square", doc(&result, NodeKind::Struct, "Square")),
            ("Joined", doc(&result, NodeKind::Function, "Joined")),
            ("Box", doc(&result, NodeKind::Struct, "Box")),
            ("Para", doc(&result, NodeKind::Function, "Para")),
            ("Inline", doc(&result, NodeKind::Function, "Inline")),
            ("Polygon", doc(&result, NodeKind::Struct, "Polygon")),
        ];
        let want = [
            (
                "Negotiate",
                Some("Negotiate is documented right above, under a banner.".to_string()),
            ),
            ("Detached", None),
            ("Bare", None),
            ("Point", Some("Point is documented right above.".to_string())),
            ("ReadTx", None),
            (
                "Len",
                Some("Len is documented right above a method.".to_string()),
            ),
            ("Less", None),
            (
                "maxItems",
                Some("maxItems is documented right above.".to_string()),
            ),
            ("registry", None),
            ("Circle", None),
            ("Square", Some("Square is documented right above.".to_string())),
            (
                "Joined",
                Some(
                    "Joined starts with a line comment,\ncontinues in a block comment\nand ends right above."
                        .to_string(),
                ),
            ),
            (
                "Box",
                Some(eol(
                    "Box is documented in a block comment\n\nwith a blank line inside it.",
                )),
            ),
            (
                "Para",
                Some("Para is documented in two paragraphs.\n\nThe second paragraph.".to_string()),
            ),
            ("Inline", None),
            (
                "Polygon",
                Some("Polygon is documented right below a commented line.".to_string()),
            ),
        ];
        assert_eq!(got, want, "{label}");
    }
}

/// Upstream `go-doc-directives.test.ts`: a comment directive Go tools read
/// (`//go:embed`, `//nolint:x`, `//line `, `//export `) is left out of the
/// doc comment, still bounds where the group starts, and a declaration whose
/// only comment is one has no doc.
#[test]
fn pr2679_a_go_doc_comment_leaves_out_comment_directives() {
    for (label, source) in with_line_ends(DIRECTIVES_SOURCE) {
        let result = extract("shapes/shapes.go", &source);
        let got = [
            ("testsFs", doc(&result, NodeKind::Variable, "testsFs")),
            ("secret", doc(&result, NodeKind::Constant, "secret")),
            ("Kind", doc(&result, NodeKind::TypeAlias, "Kind")),
            ("JsonStats", doc(&result, NodeKind::Function, "JsonStats")),
            ("Line", doc(&result, NodeKind::Function, "Line")),
            ("Exported", doc(&result, NodeKind::Function, "Exported")),
            ("Area", doc(&result, NodeKind::Function, "Area")),
            ("Perimeter", doc(&result, NodeKind::Function, "Perimeter")),
            ("Join", doc(&result, NodeKind::Function, "Join")),
            ("Inline", doc(&result, NodeKind::Function, "Inline")),
            ("Spaced", doc(&result, NodeKind::Function, "Spaced")),
            ("Todo", doc(&result, NodeKind::Function, "Todo")),
            ("Link", doc(&result, NodeKind::Function, "Link")),
            ("Block", doc(&result, NodeKind::Function, "Block")),
        ];
        let some = |text: &str| Some(text.to_string());
        let want = [
            ("testsFs", None),
            ("secret", None),
            ("Kind", None),
            ("JsonStats", None),
            ("Line", None),
            ("Exported", None),
            ("Area", some("Area is documented above a directive.")),
            (
                "Perimeter",
                some("Perimeter is documented above a lint directive."),
            ),
            (
                "Join",
                some(
                    "Join keeps the comments on either side of a directive.\nThey are one doc comment.",
                ),
            ),
            ("Inline", None),
            (
                "Spaced",
                some("nolint:errcheck is not a directive when a space follows the slashes."),
            ),
            (
                "Todo",
                some("TODO: an uppercase word before the colon is not a directive."),
            ),
            (
                "Link",
                some("https://go.dev/doc/comment is not a directive either."),
            ),
            ("Block", some("nolint:all")),
        ];
        assert_eq!(got, want, "{label}");
    }
}

// ----- exported by its name's case (90c5dc6f, #3043) ------------------------

/// Upstream `extraction.test.ts` "Go: a method carries the exportedness of
/// its name, like a function".
#[test]
fn n48_a_go_method_carries_the_exportedness_of_its_name() {
    let source = "package log\n\ntype writer struct{}\n\nfunc (w *writer) Close() error { return nil }\n\nfunc (w *writer) flush() {}\n\nfunc Open() *writer { return &writer{} }\n\nfunc helper() {}\n";
    let result = extract("log.go", source);
    assert!(node_of(&result, NodeKind::Method, "Close").is_exported);
    assert!(!node_of(&result, NodeKind::Method, "flush").is_exported);
    assert!(node_of(&result, NodeKind::Function, "Open").is_exported);
    assert!(!node_of(&result, NodeKind::Function, "helper").is_exported);
}

/// Upstream `go-package-value-exported.test.ts`'s extraction half: every
/// package-level var or const spec's node is exported by its own name's
/// case; functions, methods and types keep theirs.
#[test]
fn pr3043_a_go_package_level_value_is_exported_by_its_name() {
    for (label, source) in with_line_ends(PACKAGE_A) {
        let result = extract("a/a.go", &source);
        let exported: Vec<(String, bool)> = result
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Variable | NodeKind::Constant))
            .map(|n| (format!("{} {}", n.kind.as_str(), n.name), n.is_exported))
            .collect();
        let want: Vec<(String, bool)> = [
            ("variable Hook", true),
            ("variable GroupedHook", true),
            ("variable grouped", false),
            ("variable hidden", false),
            ("variable Typed", true),
            ("constant Limit", true),
            ("constant ModeA", true),
            ("constant modeB", false),
        ]
        .into_iter()
        .map(|(name, flag)| (name.to_string(), flag))
        .collect();
        assert_eq!(exported, want, "{label}");
        assert!(
            node_of(&result, NodeKind::Struct, "Client").is_exported,
            "{label}"
        );
        assert!(
            node_of(&result, NodeKind::Method, "Do").is_exported,
            "{label}"
        );
        assert!(
            !node_of(&result, NodeKind::Function, "helper").is_exported,
            "{label}"
        );
    }
}

/// An interface's methods keep no exportedness of their own: a call through
/// the interface reaches them, never a package (upstream sets the flag on
/// top-level methods alone).
#[test]
fn n48_a_go_interface_method_keeps_no_exportedness() {
    let result = extract("kv.go", IFACE_SOURCE);
    assert!(
        result
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Method)
            .all(|n| !n.is_exported)
    );
}

// ----- upstream's kernel-parity torture.go shapes ---------------------------

/// The struct, generic struct, anonymous struct and generic interface of
/// upstream's `torture.go` that #2655 and #2659 added, and the doc comments
/// #2678 and #2679 added: an array length is no type, an embedded generic's
/// type arguments are references, and the interface keeps its own name.
#[test]
fn torture_go_declaration_shapes() {
    for (label, source) in with_line_ends(TORTURE_SOURCE) {
        let result = extract("torture.go", &source);
        assert_eq!(
            refs_of(&result, NodeKind::Struct, "Server"),
            [
                "extends Lister",
                "references Base",
                "references Context",
                "references Dur",
                "references HandlersChain",
                "references Item",
                "references Item",
                "references Item",
                "references Stack",
                "references Widget",
                "references Widget",
                "references Widget",
                "references Widget",
                "references Widget",
                "references Widget",
            ],
            "{label}"
        );
        assert_eq!(
            refs_of(&result, NodeKind::Struct, "Pool"),
            ["extends Stack", "references Widget"],
            "{label}"
        );
        assert_eq!(
            refs_of(&result, NodeKind::Struct, "AnonFields"),
            ["references Widget"],
            "{label}"
        );
        let repo: Vec<String> = refs_out_of(&result, NodeKind::Method)
            .into_iter()
            .filter(|r| r.starts_with("Repo::"))
            .collect();
        assert_eq!(
            repo,
            [
                "Repo::Each Item",
                "Repo::Each Stack",
                "Repo::Find Context",
                "Repo::Find Dur",
                "Repo::Find Widget",
                "Repo::Self Repo",
            ],
            "{label}"
        );
        assert_on_their_names(&result, NodeKind::Struct, &source);
        assert_on_their_names_from(&result, NodeKind::Method, "Repo::", &source);
        assert_eq!(doc(&result, NodeKind::Struct, "Stack"), None, "{label}");
        assert_eq!(
            doc(&result, NodeKind::Function, "TargetCb").as_deref(),
            Some("TargetCb is documented right above."),
            "{label}"
        );
        assert_eq!(
            doc(&result, NodeKind::Function, "reads").as_deref(),
            Some("reads is documented above a directive, which is no part of its doc."),
            "{label}"
        );
    }
}
