//! A qualified symbol name selects the definition it writes, on the CLI's
//! `callers`, `callees` and `impact` and on the MCP tools, through one
//! matcher (upstream `qualified-lookup-boundary.test.ts` and
//! `symbol-lookup-go-packages.test.ts`):
//!
//! - the written scope ends the definition's qualified name on a scope
//!   boundary, so `Format.Price` is not `LegacyFormat::Price`;
//! - a Go name may lead with its package, `uyuni.Discovery.refresh`, and a
//!   module's root package, which has no directory, is the one its files'
//!   `package` clause declares (`gin.Context.Next`);
//! - a definition the full-text search ranks below its cut is still found by
//!   its name (`binding.Default`);
//! - a name holding a single colon is matched as written first (an
//!   Objective-C selector, Kong's admin routes), and when that names
//!   nothing its single colons read as `::` in every language
//!   (`Account:deposit`, `pkg.mod:main`, `my_server:start/0`);
//! - a node whose qualified name is the whole name is named by it, so an
//!   Express or Go route is found by its own qualified name;
//! - a Lua or Luau module's file and folders name its functions.
//!
//! The `package` clause is read only from a file inside the project that is
//! unchanged since it was indexed; any other is judged by its path.
//!
//! Every `codegraph` here runs with a private `HOME`, registries of its own,
//! no daemon and no watcher.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

static NEXT_FIXTURE: AtomicU32 = AtomicU32::new(0);

/// Upstream's #2908 repro: `Format::Price` is declared on line 3,
/// `LegacyFormat::Price` on line 8.
const PRICING_CS: &str = "public static class Format
{
    public static string Price(decimal value) => value.ToString(\"0.00\");
}

public static class LegacyFormat
{
    public static string Price(decimal value) => value.ToString();
}

public class Invoice
{
    public string Total(decimal value) => Format.Price(value);

    public string OldTotal(decimal value) => LegacyFormat.Price(value);
}
";

/// The same shape in TypeScript: a class whose name ends with the other's.
const LOGGER_TS: &str = "export class Logger {
  static log(message: string): void {
    console.info(message);
  }
}

export class AuditLogger {
  static log(message: string): void {
    console.warn(message);
  }
}

export function report(): void {
  Logger.log(\"done\");
}

export function audit(): void {
  AuditLogger.log(\"checked\");
}
";

/// Upstream's Go fixture: a module whose root package is `gin`.
const GO_FILES: &[(&str, &str)] = &[
    ("go.mod", "module example.com/gin\n\ngo 1.22\n"),
    (
        "context.go",
        "// Package gin is the root.\npackage gin\n\ntype Context struct{}\n\nfunc (c *Context) Next() {}\n",
    ),
    (
        "binding/binding.go",
        "package binding\n\ntype Binding interface {\n\tBind(req string) error\n}\n\nfunc Default(method string) Binding {\n\treturn nil\n}\n",
    ),
    (
        "binding/default_validator.go",
        "package binding\n\ntype defaultValidator struct{}\n\nfunc (v *defaultValidator) ValidateStruct(obj any) error {\n\treturn nil\n}\n",
    ),
    (
        "discovery/refresh/refresh.go",
        "package refresh\n\ntype Discovery struct {\n\trefreshf func() error\n}\n\nfunc (d *Discovery) refresh() error {\n\treturn d.refreshf()\n}\n",
    ),
    (
        "discovery/uyuni/uyuni.go",
        "package uyuni\n\ntype Discovery struct{}\n\nfunc (d *Discovery) refresh() error {\n\treturn nil\n}\n",
    ),
];

const GODOT_PROJECT: (&str, &str) = (
    "project.godot",
    "config_version=5\n\n[application]\n\nconfig/name=\"Qualified Lookup\"\n",
);

/// A GDScript `class_name Goblin` in a folder named for it, beside a helper
/// script that defines an `attack` of its own.
const GOBLIN_FILES: &[(&str, &str)] = &[
    GODOT_PROJECT,
    (
        "enemies/Goblin/goblin.gd",
        "extends Node\nclass_name Goblin\n\nfunc attack() -> void:\n\tpass\n",
    ),
    (
        "enemies/Goblin/goblin_ai.gd",
        "extends Node\n\nfunc attack() -> void:\n\tpass\n\nfunc think() -> void:\n\tattack()\n",
    ),
    (
        "player/player.gd",
        "extends Node\n\nfunc hit() -> void:\n\tGoblin.attack()\n",
    ),
];

/// A GDScript `class_name DamageCalculator` in a file named for it.
const DAMAGE_CALCULATOR_FILES: &[(&str, &str)] = &[
    GODOT_PROJECT,
    (
        "DamageCalculator.gd",
        "class_name DamageCalculator\n\nfunc calc_skill_damage(base: int) -> int:\n\treturn base * 2\n",
    ),
    (
        "combat.gd",
        "extends Node\n\nfunc process_skill_hit(amount: int) -> int:\n\treturn DamageCalculator.calc_skill_damage(amount)\n",
    ),
];

/// Kong's shape: each module is a file holding a module table `_M`, written
/// `kong.request.get_raw_path` by its users.
const KONG_FILES: &[(&str, &str)] = &[
    (
        "kong/pdk/request.lua",
        "local _M = {}\n\nfunction _M.get_raw_path()\n  return ngx.var.request_uri\nend\n\nreturn _M\n",
    ),
    (
        "kong/tools/http.lua",
        "local _M = {}\n\nfunction _M.validate_http_token(token)\n  return token ~= nil\nend\n\nreturn _M\n",
    ),
    (
        "kong/router.lua",
        "local request = require(\"kong.pdk.request\")\nlocal http = require(\"kong.tools.http\")\n\nlocal function check(token)\n  return http.validate_http_token(token)\nend\n\nlocal function route(token)\n  if check(token) then\n    return request.get_raw_path()\n  end\nend\n\nreturn { route = route }\n",
    ),
];

/// Lua classes whose methods are written `Class:method`: `Account:new` on
/// line 4 and `Account:deposit` on line 8, beside an `OldAccount:deposit`
/// whose class name ends with `Account`; `pay` calls `Account:new`.
const LUA_ACCOUNT_FILES: &[(&str, &str)] = &[
    (
        "lib/account.lua",
        "local Account = {}\nAccount.__index = Account\n\nfunction Account:new(balance)\n  return setmetatable({ balance = balance }, Account)\nend\n\nfunction Account:deposit(v)\n  self.balance = self.balance + v\nend\n\nreturn Account\n",
    ),
    (
        "lib/old_account.lua",
        "local OldAccount = {}\n\nfunction OldAccount:deposit(v)\n  self.total = (self.total or 0) + v\nend\n\nreturn OldAccount\n",
    ),
    (
        "lib/bank.lua",
        "local Account = require(\"lib.account\")\n\nlocal function pay()\n  local a = Account:new(0)\n  a:deposit(1)\nend\n\nreturn { pay = pay }\n",
    ),
];

/// A Luau module table `M` in `src/net/http.luau`: `M.fetch` on line 3 and
/// `M:close` on line 7.
const LUAU_HTTP_FILES: &[(&str, &str)] = &[
    (
        "src/net/http.luau",
        "local M = {}\n\nfunction M.fetch(url: string): string\n  return url\nend\n\nfunction M:close()\nend\n\nreturn M\n",
    ),
    (
        "src/app.luau",
        "local http = require(\"./net/http\")\n\nlocal function main()\n  return http.fetch(\"x\")\nend\n\nreturn main\n",
    ),
];

/// An Objective-C `View` whose selector `initWithFrame:style:` (line 4)
/// holds colons of its own, and whose `layout` is on line 9.
const OBJC_VIEW_FILES: &[(&str, &str)] = &[
    (
        "View.h",
        "#import <Foundation/Foundation.h>\n\n@interface View : NSObject\n- (instancetype)initWithFrame:(int)frame style:(int)style;\n- (void)layout;\n@end\n",
    ),
    (
        "View.m",
        "#import \"View.h\"\n\n@implementation View\n- (instancetype)initWithFrame:(int)frame style:(int)style {\n  [self layout];\n  return self;\n}\n\n- (void)layout {\n}\n@end\n",
    ),
    (
        "Panel.m",
        "#import \"View.h\"\n\n@implementation Panel\n- (void)build {\n  View *v = [[View alloc] initWithFrame:1 style:2];\n}\n@end\n",
    ),
];

/// Names other languages write with a single colon: a Python entry point
/// `pkg.mod:main` (line 1) or `http.client:HTTPResponse` (line 1), a C++
/// `Account:deposit` (line 4) beside `OldAccount:deposit` (line 10), a
/// TypeScript `utils:formatDate` (line 1).
const COLON_FILES: &[(&str, &str)] = &[
    (
        "pkg/mod.py",
        "def main():\n    return App().run()\n\n\nclass App:\n    def run(self):\n        return 1\n",
    ),
    (
        "http/client.py",
        "class HTTPResponse:\n    def read(self):\n        return b\"\"\n",
    ),
    (
        "src/account.cpp",
        "namespace bank {\nclass Account {\npublic:\n  void deposit(int v) { total += v; }\n  int total = 0;\n};\n\nclass OldAccount {\npublic:\n  void deposit(int v) { total += v; }\n  int total = 0;\n};\n\nvoid pay(Account &a) { a.deposit(1); }\n}\n",
    ),
    (
        "src/utils.ts",
        "export function formatDate(d: Date): string {\n  return d.toISOString();\n}\n",
    ),
    (
        "src/app.ts",
        "import { formatDate } from \"./utils\";\n\nexport function show(): string {\n  return formatDate(new Date());\n}\n",
    ),
];

/// Kong's admin routes are methods of a table keyed by a path that holds
/// colons: `api_routes./upstreams/:upstreams/targets/:targets/healthy::PUT`
/// on line 4. A TypeScript event key `'user:created'` (line 2 of
/// `src/events.ts`) beside a function `created` in `src/user.ts`.
const COLON_NAME_FILES: &[(&str, &str)] = &[
    (
        "kong/api/routes/upstreams.lua",
        "local api_routes = {}\n\napi_routes[\"/upstreams/:upstreams/targets/:targets/healthy\"] = {\n  PUT = function(self, db)\n    return true\n  end,\n}\n\nreturn api_routes\n",
    ),
    (
        "src/events.ts",
        "export const handlers = {\n  'user:created': (id: string) => id,\n};\n",
    ),
    (
        "src/user.ts",
        "export function created(id: string): string {\n  return id;\n}\n",
    ),
];

/// The admin route's own qualified name.
const KONG_ROUTE: &str = "api_routes./upstreams/:upstreams/targets/:targets/healthy::PUT";

/// Kong's `Schema:validate` (line 4 of `kong/db/schema/init.lua`) beside 64
/// plugin schemas whose own `validate` the search ranks above it.
fn kong_schema_files() -> Vec<(String, String)> {
    let mut files = vec![(
        "kong/db/schema/init.lua".to_string(),
        "local Schema = {}\nSchema.__index = Schema\n\nfunction Schema:validate(input)\n  return input ~= nil\nend\n\nreturn Schema\n"
            .to_string(),
    )];
    for i in 0..64 {
        files.push((
            format!("kong/plugins/p{i:02}/schema.lua"),
            "local schema = {}\n\nfunction schema.validate(conf)\n  return conf ~= nil\nend\n\nreturn schema\n"
                .to_string(),
        ));
    }
    files
}

/// Routes whose names are not the last part of their qualified names: an
/// Express `GET /login` (line 4 of `examples/auth/index.js`, stored as
/// `examples/auth/index.js::GET:/login`) beside `POST /login` (line 8), an
/// Express `GET /` (line 4 of `test/res.jsonp.js`), and a Go `ANY /flags`
/// (line 10 of `http/triv.go`, stored as `http/triv.go::route:/flags`).
const ROUTE_FILES: &[(&str, &str)] = &[
    (
        "package.json",
        "{ \"name\": \"routes\", \"dependencies\": { \"express\": \"^4.0.0\" } }\n",
    ),
    (
        "examples/auth/index.js",
        "var express = require('express');\nvar app = express();\n\napp.get('/login', function (req, res) {\n  res.send('login');\n});\n\napp.post('/login', function (req, res) {\n  res.redirect('/');\n});\n\nmodule.exports = app;\n",
    ),
    (
        "test/res.jsonp.js",
        "var express = require('express');\nvar app = express();\n\napp.get('/', function (req, res) {\n  res.jsonp({ count: 1 });\n});\n",
    ),
    ("go.mod", "module example.com/triv\n\ngo 1.22\n"),
    (
        "http/triv.go",
        "package main\n\nimport \"net/http\"\n\nfunc FlagServer(w http.ResponseWriter, req *http.Request) {\n\tw.Write([]byte(\"flags\"))\n}\n\nfunc main() {\n\thttp.HandleFunc(\"/flags\", FlagServer)\n\thttp.ListenAndServe(\":8080\", nil)\n}\n",
    ),
];

/// Erlang modules `my_server` and `old_my_server`, each with `start/0` on
/// line 4, and `client:run/0`, which calls `my_server:start()`.
const ERLANG_FILES: &[(&str, &str)] = &[
    (
        "src/my_server.erl",
        "-module(my_server).\n-export([start/0]).\n\nstart() ->\n    ok.\n",
    ),
    (
        "src/old_my_server.erl",
        "-module(old_my_server).\n-export([start/0]).\n\nstart() ->\n    ok.\n",
    ),
    (
        "src/client.erl",
        "-module(client).\n-export([run/0]).\n\nrun() ->\n    my_server:start().\n",
    ),
];

/// An indexed project in a scratch directory of its own.
struct Fixture {
    base: PathBuf,
    project: PathBuf,
}

impl Fixture {
    fn new(files: &[(&str, &str)]) -> Self {
        let base = std::env::temp_dir().join(format!(
            "cg-qualified-lookup-{}-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let project = base.join("project");
        let fixture = Self { base, project };
        fs::create_dir_all(fixture.base.join("home")).unwrap();
        for (relative, contents) in files {
            let path = fixture.project.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, contents).unwrap();
        }
        let init = fixture.run(&["init", fixture.path()]);
        assert!(init.status.success(), "init: {}", describe(&init));
        fixture
    }

    fn go() -> Self {
        Self::new(GO_FILES)
    }

    fn path(&self) -> &str {
        self.project.to_str().expect("a UTF-8 temp path")
    }

    /// `codegraph <args>` with the private home, registries of its own, no
    /// daemon and no watcher.
    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_codegraph"))
            .args(args)
            .current_dir(&self.base)
            .env("HOME", self.base.join("home"))
            .env("USERPROFILE", self.base.join("home"))
            .env("XDG_CONFIG_HOME", self.base.join("xdg"))
            .env("HERMES_HOME", self.base.join("hermes"))
            .env("CODEGRAPH_MCP_REGISTRY_DIR", self.base.join("mcp-registry"))
            .env(
                "CODEGRAPH_HTTP_REGISTRY_DIR",
                self.base.join("http-registry"),
            )
            .env("CODEGRAPH_NO_DAEMON", "1")
            .env("CODEGRAPH_NO_WATCH", "1")
            .env("NO_COLOR", "1")
            .env_remove("CODEGRAPH_DIR")
            .env_remove("CODEGRAPH_DEBUG")
            .env_remove("CODEGRAPH_MCP_TOOLS")
            .env_remove("APP_CONFIG")
            .env_remove("RUST_LOG")
            .stdin(Stdio::null())
            .output()
            .expect("run the codegraph binary")
    }

    /// `codegraph <verb> --json -p <project> -- <symbol>`, which must succeed.
    #[track_caller]
    fn json(&self, verb: &str, symbol: &str) -> Value {
        let output = self.run(&[verb, "--json", "-p", self.path(), "--", symbol]);
        assert!(
            output.status.success(),
            "{verb} {symbol}: {}",
            describe(&output)
        );
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("{verb} {symbol}: {error}: {}", describe(&output)))
    }

    /// Whether `codegraph <verb> <symbol>` reports the symbol not found.
    fn not_found(&self, verb: &str, symbol: &str) -> bool {
        let output = self.run(&[verb, "--json", "-p", self.path(), "--", symbol]);
        !output.status.success() && String::from_utf8_lossy(&output.stderr).contains("not found")
    }

    /// The MCP engine's answer to `tool` with `args`, in process.
    fn mcp(&self, tool: &str, args: Value) -> String {
        let engine = codegraph_mcp::CodeGraphEngine::open(&self.project).expect("open the engine");
        let result = engine.execute(tool, &args);
        result
            .content
            .iter()
            .map(|content| content.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn write(&self, relative: &str, contents: &str) {
        fs::write(self.project.join(relative), contents).unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn describe(output: &Output) -> String {
    format!(
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// `qualifiedName@filePath:startLine` of every target, sorted.
fn targets(answer: &Value) -> Vec<String> {
    let mut out: Vec<String> = answer["targets"]
        .as_array()
        .expect("a targets array")
        .iter()
        .map(|target| {
            format!(
                "{}@{}:{}",
                target["qualifiedName"].as_str().unwrap_or_default(),
                target["filePath"].as_str().unwrap_or_default(),
                target["startLine"]
            )
        })
        .collect();
    out.sort();
    out
}

/// The names of the callers, sorted.
fn caller_names(answer: &Value) -> Vec<String> {
    let mut out: Vec<String> = answer["callers"]
        .as_array()
        .expect("a callers array")
        .iter()
        .map(|caller| caller["name"].as_str().unwrap_or_default().to_string())
        .collect();
    out.sort();
    out
}

#[test]
fn callers_of_a_dotted_member_name_one_definition_and_its_callers() {
    let fixture = Fixture::new(&[("Pricing.cs", PRICING_CS), ("logger.ts", LOGGER_TS)]);
    for symbol in ["Format.Price", "Format::Price"] {
        let answer = fixture.json("callers", symbol);
        assert_eq!(targets(&answer), ["Format::Price@Pricing.cs:3"], "{answer}");
        assert_eq!(caller_names(&answer), ["Total"], "{answer}");
    }
    let answer = fixture.json("callers", "Logger.log");
    assert_eq!(targets(&answer), ["Logger::log@logger.ts:2"], "{answer}");
    assert_eq!(caller_names(&answer), ["report"], "{answer}");
    let answer = fixture.json("impact", "Format.Price");
    assert_eq!(targets(&answer), ["Format::Price@Pricing.cs:3"], "{answer}");
}

#[test]
fn codegraph_node_on_a_qualified_member_returns_that_member_alone() {
    let fixture = Fixture::new(&[("Pricing.cs", PRICING_CS)]);
    for symbol in ["Format.Price", "Format::Price"] {
        let text = fixture.mcp("codegraph_node", json!({ "symbol": symbol }));
        assert!(text.contains("Pricing.cs:3"), "{symbol}: {text}");
        assert!(!text.contains("Pricing.cs:8"), "{symbol}: {text}");
        assert!(!text.contains("OldTotal"), "{symbol}: {text}");
    }
}

#[test]
fn a_go_name_written_with_its_package_resolves_on_the_cli_and_the_mcp_tools() {
    let fixture = Fixture::go();
    assert_eq!(
        targets(&fixture.json("callers", "refresh.Discovery.refresh")),
        ["Discovery::refresh@discovery/refresh/refresh.go:7"]
    );
    assert_eq!(
        targets(&fixture.json("callers", "uyuni.Discovery.refresh")),
        ["Discovery::refresh@discovery/uyuni/uyuni.go:5"]
    );
    assert!(fixture.not_found("callers", "nope.Discovery.refresh"));
    // The root package's name is only in the files' `package` clause.
    assert_eq!(
        targets(&fixture.json("impact", "gin.Context.Next")),
        ["Context::Next@context.go:6"]
    );
    assert!(fixture.not_found("impact", "echo.Context.Next"));
    // The search's top hits for `binding.Default` are not the function.
    assert_eq!(
        targets(&fixture.json("callees", "binding.Default")),
        ["Default@binding/binding.go:7"]
    );

    let text = fixture.mcp(
        "codegraph_node",
        json!({ "symbol": "uyuni.Discovery.refresh" }),
    );
    assert!(text.contains("discovery/uyuni/uyuni.go"), "{text}");
    assert!(!text.contains("discovery/refresh/refresh.go"), "{text}");
    for (symbol, location) in [
        ("gin.Context.Next", "context.go:6"),
        ("binding.Default", "binding/binding.go:7"),
    ] {
        let text = fixture.mcp("codegraph_node", json!({ "symbol": symbol }));
        assert!(text.contains(location), "{symbol}: {text}");
        let text = fixture.mcp("codegraph_callers", json!({ "symbol": symbol }));
        assert!(!text.contains("not found"), "{symbol}: {text}");
    }
}

/// A GDScript `Class.member` whose `Class` is a `class_name` names the member
/// in that class's file alone, written `Class.member`, even where the shared
/// matcher also reads the folder `Goblin` as a path qualifier and takes the
/// helper script's `attack` with it.
#[test]
fn a_gdscript_class_member_names_the_member_of_its_class_name_file() {
    let fixture = Fixture::new(GOBLIN_FILES);
    for verb in ["callers", "impact"] {
        let answer = fixture.json(verb, "Goblin.attack");
        assert_eq!(
            targets(&answer),
            ["Goblin.attack@enemies/Goblin/goblin.gd:4"],
            "{verb}: {answer}"
        );
        assert_eq!(answer["ambiguous"], false, "{verb}: {answer}");
    }
    assert_eq!(
        caller_names(&fixture.json("callers", "Goblin.attack")),
        ["hit"]
    );

    // A file named for its class: the shared matcher reads the file name as
    // the qualifier and finds the same function, which keeps its
    // `Class.member` name.
    let fixture = Fixture::new(DAMAGE_CALCULATOR_FILES);
    let answer = fixture.json("callers", "DamageCalculator.calc_skill_damage");
    assert_eq!(
        targets(&answer),
        ["DamageCalculator.calc_skill_damage@DamageCalculator.gd:3"],
        "{answer}"
    );
    assert_eq!(caller_names(&answer), ["process_skill_hit"], "{answer}");
}

/// A Lua module-table function is named by its module's file and folders on
/// the MCP tools, explore and the CLI, as a Rust, Python or Go member is.
#[test]
fn a_lua_module_function_is_named_by_its_module_path_on_every_surface() {
    let fixture = Fixture::new(KONG_FILES);
    for (symbol, location) in [
        ("kong.request.get_raw_path", "kong/pdk/request.lua:3"),
        ("request.get_raw_path", "kong/pdk/request.lua:3"),
        ("http.validate_http_token", "kong/tools/http.lua:3"),
        (
            "kong.tools.http.validate_http_token",
            "kong/tools/http.lua:3",
        ),
    ] {
        let text = fixture.mcp("codegraph_node", json!({ "symbol": symbol }));
        assert!(text.contains(location), "{symbol}: {text}");
        for tool in ["codegraph_callers", "codegraph_impact"] {
            let text = fixture.mcp(tool, json!({ "symbol": symbol }));
            assert!(!text.contains("not found"), "{tool} {symbol}: {text}");
        }
    }
    let text = fixture.mcp(
        "codegraph_callers",
        json!({ "symbol": "http.validate_http_token" }),
    );
    assert!(text.contains("check (function)"), "{text}");
    let text = fixture.mcp(
        "codegraph_node",
        json!({ "symbol": "response.get_raw_path" }),
    );
    assert!(text.contains("not found"), "{text}");

    // Explore's Flow runs from `route` to the function the token names.
    let text = fixture.mcp(
        "codegraph_explore",
        json!({ "query": "how does route reach http.validate_http_token" }),
    );
    assert!(
        text.contains("**Flow (call path among the symbols you queried)**"),
        "{text}"
    );

    let answer = fixture.json("callers", "http.validate_http_token");
    assert_eq!(
        targets(&answer),
        ["_M::validate_http_token@kong/tools/http.lua:3"],
        "{answer}"
    );
    assert_eq!(caller_names(&answer), ["check"], "{answer}");
}

/// Lua and Luau write a method `Class:method`, and the MCP tools and the CLI
/// take that spelling: the colon reads as a scope, and the name still ends on
/// a scope boundary, so `Account:deposit` is not `OldAccount:deposit`.
#[test]
fn a_lua_method_written_with_its_colon_resolves_on_the_mcp_tools_and_the_cli() {
    let fixture = Fixture::new(LUA_ACCOUNT_FILES);
    for (symbol, location, other) in [
        (
            "Account:deposit",
            "lib/account.lua:8",
            "lib/old_account.lua",
        ),
        (
            "OldAccount:deposit",
            "lib/old_account.lua:3",
            "lib/account.lua",
        ),
        // The module's file names it, as in `account.deposit`.
        (
            "account:deposit",
            "lib/account.lua:8",
            "lib/old_account.lua",
        ),
        ("Account:new", "lib/account.lua:4", "lib/old_account.lua"),
    ] {
        let text = fixture.mcp("codegraph_node", json!({ "symbol": symbol }));
        assert!(text.contains(location), "{symbol}: {text}");
        assert!(!text.contains(other), "{symbol}: {text}");
        for tool in ["codegraph_callers", "codegraph_callees", "codegraph_impact"] {
            let text = fixture.mcp(tool, json!({ "symbol": symbol }));
            assert!(!text.contains("not found"), "{tool} {symbol}: {text}");
            assert!(!text.contains(other), "{tool} {symbol}: {text}");
        }
    }
    let text = fixture.mcp("codegraph_callers", json!({ "symbol": "Account:new" }));
    assert!(text.contains("pay (function)"), "{text}");

    for verb in ["callers", "callees", "impact"] {
        let answer = fixture.json(verb, "Account:deposit");
        assert_eq!(
            targets(&answer),
            ["Account::deposit@lib/account.lua:8"],
            "{verb}: {answer}"
        );
    }
    let answer = fixture.json("callers", "Account:new");
    assert_eq!(
        targets(&answer),
        ["Account::new@lib/account.lua:4"],
        "{answer}"
    );
    assert_eq!(caller_names(&answer), ["pay"], "{answer}");

    let fixture = Fixture::new(LUAU_HTTP_FILES);
    let text = fixture.mcp("codegraph_node", json!({ "symbol": "M:close" }));
    assert!(text.contains("src/net/http.luau:7"), "{text}");
    for tool in ["codegraph_callers", "codegraph_callees", "codegraph_impact"] {
        let text = fixture.mcp(tool, json!({ "symbol": "M:close" }));
        assert!(!text.contains("not found"), "{tool}: {text}");
    }
    assert_eq!(
        targets(&fixture.json("impact", "M:close")),
        ["M::close@src/net/http.luau:7"]
    );
}

/// A Luau module-table function is named by its module's file and folders,
/// as a Lua one is.
#[test]
fn a_luau_module_function_is_named_by_its_module_path_on_every_surface() {
    let fixture = Fixture::new(LUAU_HTTP_FILES);
    for (symbol, location) in [
        ("net.http.fetch", "src/net/http.luau:3"),
        ("http.fetch", "src/net/http.luau:3"),
        ("net.fetch", "src/net/http.luau:3"),
        ("http.close", "src/net/http.luau:7"),
    ] {
        let text = fixture.mcp("codegraph_node", json!({ "symbol": symbol }));
        assert!(text.contains(location), "{symbol}: {text}");
        for tool in ["codegraph_callers", "codegraph_callees", "codegraph_impact"] {
            let text = fixture.mcp(tool, json!({ "symbol": symbol }));
            assert!(!text.contains("not found"), "{tool} {symbol}: {text}");
        }
    }
    let text = fixture.mcp("codegraph_node", json!({ "symbol": "tcp.fetch" }));
    assert!(text.contains("not found"), "{text}");

    for (verb, symbol) in [("callers", "http.fetch"), ("impact", "net.http.fetch")] {
        assert_eq!(
            targets(&fixture.json(verb, symbol)),
            ["M::fetch@src/net/http.luau:3"],
            "{verb} {symbol}"
        );
    }
}

/// `symbol` names the definition at `location` and not the one at `other`
/// on `codegraph_node`, `codegraph_callers`, `codegraph_callees` and
/// `codegraph_impact`, and the CLI's `callers`, `callees` and `impact` take
/// `target` alone.
#[track_caller]
fn names_on_every_surface(
    fixture: &Fixture,
    symbol: &str,
    location: &str,
    other: Option<&str>,
    target: &str,
) {
    let text = fixture.mcp("codegraph_node", json!({ "symbol": symbol }));
    assert!(text.contains(location), "codegraph_node {symbol}: {text}");
    for tool in ["codegraph_callers", "codegraph_callees", "codegraph_impact"] {
        let text = fixture.mcp(tool, json!({ "symbol": symbol }));
        assert!(!text.contains("not found"), "{tool} {symbol}: {text}");
    }
    if let Some(other) = other {
        for tool in [
            "codegraph_node",
            "codegraph_callers",
            "codegraph_callees",
            "codegraph_impact",
        ] {
            let text = fixture.mcp(tool, json!({ "symbol": symbol }));
            assert!(!text.contains(other), "{tool} {symbol}: {text}");
        }
    }
    for verb in ["callers", "callees", "impact"] {
        assert_eq!(
            targets(&fixture.json(verb, symbol)),
            [target],
            "{verb} {symbol}"
        );
    }
}

/// A single colon written where the name holds none reads as `::` in every
/// language, on the MCP tools and the CLI alike: a Python entry point, a
/// `Type:method` in C#, C++ or Objective-C, a TypeScript `utils:formatDate`.
/// The name still ends on a scope boundary.
#[test]
fn a_single_colon_reads_as_a_scope_in_every_language_on_the_mcp_tools_and_the_cli() {
    let mut files: Vec<(&str, &str)> = COLON_FILES.to_vec();
    files.push(("Pricing.cs", PRICING_CS));
    files.extend_from_slice(OBJC_VIEW_FILES);
    let fixture = Fixture::new(&files);
    for (symbol, location, other, target) in [
        ("pkg.mod:main", "pkg/mod.py:1", None, "main@pkg/mod.py:1"),
        (
            "http.client:HTTPResponse",
            "http/client.py:1",
            None,
            "HTTPResponse@http/client.py:1",
        ),
        (
            "pkg.mod:App.run",
            "pkg/mod.py:6",
            None,
            "App::run@pkg/mod.py:6",
        ),
        (
            "Format:Price",
            "Pricing.cs:3",
            Some("Pricing.cs:8"),
            "Format::Price@Pricing.cs:3",
        ),
        (
            "utils:formatDate",
            "src/utils.ts:1",
            None,
            "formatDate@src/utils.ts:1",
        ),
        (
            "Account:deposit",
            "src/account.cpp:4",
            Some("src/account.cpp:10"),
            "bank::Account::deposit@src/account.cpp:4",
        ),
        (
            "OldAccount:deposit",
            "src/account.cpp:10",
            Some("src/account.cpp:4"),
            "bank::OldAccount::deposit@src/account.cpp:10",
        ),
        ("View:layout", "View.m:9", None, "View::layout@View.m:9"),
    ] {
        names_on_every_surface(&fixture, symbol, location, other, target);
    }
    // The end of a longer type name is not that type.
    let text = fixture.mcp("codegraph_node", json!({ "symbol": "ccount:deposit" }));
    assert!(text.contains("not found"), "{text}");
    assert!(fixture.not_found("callers", "ccount:deposit"));
}

/// A name or qualified name that holds a colon of its own is matched as
/// written before its colons read as `::`, on the MCP tools and the CLI
/// alike: Kong's admin route by its qualified name, an Objective-C selector,
/// and a TypeScript event key `user:created`, which then names the key alone
/// and not also the function `created` of `src/user.ts`.
#[test]
fn a_name_holding_a_colon_is_matched_as_written_first_on_the_mcp_tools_and_the_cli() {
    let mut files: Vec<(&str, &str)> = COLON_NAME_FILES.to_vec();
    files.extend_from_slice(OBJC_VIEW_FILES);
    let fixture = Fixture::new(&files);
    names_on_every_surface(
        &fixture,
        KONG_ROUTE,
        "kong/api/routes/upstreams.lua:4",
        None,
        &format!("{KONG_ROUTE}@kong/api/routes/upstreams.lua:4"),
    );
    for symbol in ["initWithFrame:style:", "View.initWithFrame:style:"] {
        names_on_every_surface(
            &fixture,
            symbol,
            "View.m:4",
            None,
            "View::initWithFrame:style:@View.m:4",
        );
    }
    names_on_every_surface(
        &fixture,
        "user:created",
        "src/events.ts:2",
        Some("src/user.ts"),
        "handlers::user:created@src/events.ts:2",
    );
}

/// A route is named by its own qualified name on the MCP tools and the CLI
/// alike, though its name (`GET /login`) is not that name's last part.
#[test]
fn a_route_is_named_by_its_qualified_name_on_the_mcp_tools_and_the_cli() {
    let fixture = Fixture::new(ROUTE_FILES);
    for (symbol, location, other) in [
        (
            "examples/auth/index.js::GET:/login",
            "examples/auth/index.js:4",
            Some("examples/auth/index.js:8"),
        ),
        ("test/res.jsonp.js::GET:/", "test/res.jsonp.js:4", None),
        ("http/triv.go::route:/flags", "http/triv.go:10", None),
    ] {
        names_on_every_surface(
            &fixture,
            symbol,
            location,
            other,
            &format!("{symbol}@{location}"),
        );
    }
}

/// A name whose last part holds a single colon and no arity is found by the
/// name after its last colon when the search ranks its definition below the
/// top 50: Kong's `Schema:validate` behind 64 plugin schemas' `validate`.
#[test]
fn a_colon_spelling_the_search_leaves_out_is_found_by_the_name_after_its_colon() {
    let owned = kong_schema_files();
    let files: Vec<(&str, &str)> = owned
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect();
    let fixture = Fixture::new(&files);
    for symbol in [
        "Schema:validate",
        "schema.Schema:validate",
        "db.schema.Schema:validate",
        "Schema.validate",
    ] {
        names_on_every_surface(
            &fixture,
            symbol,
            "kong/db/schema/init.lua:4",
            Some("kong/plugins/"),
            "Schema::validate@kong/db/schema/init.lua:4",
        );
    }
}

/// An Erlang remote call keeps its answers: `my_server:start/0` and
/// `my_server:start` name `my_server`'s `start/0` alone, and `start/0` both
/// modules'.
#[test]
fn an_erlang_remote_call_names_its_module_function_on_the_mcp_tools_and_the_cli() {
    let fixture = Fixture::new(ERLANG_FILES);
    for symbol in ["my_server:start/0", "my_server:start", "my_server::start"] {
        names_on_every_surface(
            &fixture,
            symbol,
            "src/my_server.erl:4",
            Some("old_my_server"),
            "my_server::start/0@src/my_server.erl:4",
        );
        assert_eq!(
            caller_names(&fixture.json("callers", symbol)),
            ["run"],
            "{symbol}"
        );
    }
    names_on_every_surface(
        &fixture,
        "old_my_server:start/0",
        "src/old_my_server.erl:4",
        Some("src/my_server.erl"),
        "old_my_server::start/0@src/old_my_server.erl:4",
    );
    let answer = fixture.json("callers", "start/0");
    assert_eq!(
        targets(&answer),
        [
            "my_server::start/0@src/my_server.erl:4",
            "old_my_server::start/0@src/old_my_server.erl:4"
        ],
        "{answer}"
    );
}

/// A Go file that changed on disk after it was indexed, or that can no longer
/// be read, is judged by its path, which names no `gin`.
#[test]
fn the_cli_reads_a_package_clause_only_from_the_file_the_index_holds() {
    let drifted = Fixture::go();
    drifted.write(
        "context.go",
        &format!("// Edited since it was indexed.\n{}", GO_FILES[1].1),
    );
    assert!(drifted.not_found("callers", "gin.Context.Next"));

    let unreadable = Fixture::go();
    let path = unreadable.project.join("context.go");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(unreadable.not_found("callers", "gin.Context.Next"));
}

/// A Go file that leads out of the project through a link is never read,
/// even when its size and mtime are the ones the index holds.
#[cfg(unix)]
#[test]
fn the_cli_does_not_read_a_package_clause_behind_a_link_out_of_the_project() {
    let fixture = Fixture::go();
    let inside = fixture.project.join("context.go");
    let outside = fixture.base.join("outside.go");
    fs::copy(&inside, &outside).unwrap();
    let modified = fs::metadata(&inside).unwrap().modified().unwrap();
    fs::File::options()
        .write(true)
        .open(&outside)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    fs::remove_file(&inside).unwrap();
    std::os::unix::fs::symlink(&outside, &inside).unwrap();
    assert!(fixture.not_found("callers", "gin.Context.Next"));
}

/// [`the_cli_does_not_read_a_package_clause_behind_a_link_out_of_the_project`]
/// through a directory junction, which Windows follows without a
/// symbolic-link privilege.
#[cfg(windows)]
#[test]
fn the_cli_does_not_read_a_package_clause_behind_a_junction_out_of_the_project() {
    let fixture = Fixture::new(&[("go.mod", GO_FILES[0].1), ("lib/context.go", GO_FILES[1].1)]);
    assert_eq!(
        targets(&fixture.json("callers", "gin.Context.Next")),
        ["Context::Next@lib/context.go:6"]
    );
    let lib = fixture.project.join("lib");
    let outside = fixture.base.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let inside = lib.join("context.go");
    fs::copy(&inside, outside.join("context.go")).unwrap();
    let modified = fs::metadata(&inside).unwrap().modified().unwrap();
    fs::File::options()
        .write(true)
        .open(outside.join("context.go"))
        .unwrap()
        .set_modified(modified)
        .unwrap();
    fs::remove_dir_all(&lib).unwrap();
    let mklink = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&lib)
        .arg(&outside)
        .output()
        .expect("run mklink");
    assert!(mklink.status.success(), "mklink /J: {}", describe(&mklink));
    assert!(fixture.not_found("callers", "gin.Context.Next"));
    // The junction goes first: removing the project through it would empty
    // the outside directory before the fixture's own cleanup.
    fs::remove_dir(&lib).unwrap();
}
