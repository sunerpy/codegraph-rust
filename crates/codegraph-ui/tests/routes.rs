//! A project that IS routed — the `/api/routes` half of upstream
//! `__tests__/ui-server-api.test.ts` (`v1.6.1`). Upstream's fixture is an
//! Express app; this one predates the port's Express resolver and declares the
//! same four routes the way NestJS mints them: a NestJS controller.

mod support;

use axum::http::StatusCode;
use support::{Project, encode};

const PACKAGE_JSON: &str = r#"{ "dependencies": { "@nestjs/common": "^10.0.0" } }"#;

const CONTROLLER: &str = "import { Controller, Get, Post, Delete } from '@nestjs/common';

@Controller('users')
export class UsersController {
  @Get()
  listUsers() {
    return [];
  }

  @Get(':id')
  getUser() {
    return {};
  }

  @Post()
  createUser() {
    return {};
  }

  @Delete(':id')
  deleteUser() {
    return {};
  }
}
";

fn routed() -> Project {
    Project::indexed(&[
        ("package.json", PACKAGE_JSON),
        ("src/users.controller.ts", CONTROLLER),
    ])
}

fn urls(entries: &serde_json::Value) -> Vec<String> {
    entries
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["url"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn maps_each_url_to_its_handler_with_a_node_id_to_navigate_to() {
    let project = routed();
    let viewer = project.viewer();
    let body = viewer.json("/api/routes").await;
    assert_eq!(body["routed"], true);
    assert_eq!(body["routeCount"], 4);
    assert_eq!(body["shown"], 4);
    assert_eq!(body["truncated"], false);
    assert_eq!(body["topHandlerFile"], "src/users.controller.ts");
    assert_eq!(body["topHandlerFileCount"], 4);
    let urls = urls(&body["entries"]);
    for url in [
        "GET /users",
        "GET /users/:id",
        "POST /users",
        "DELETE /users/:id",
    ] {
        assert!(urls.iter().any(|u| u == url), "{url} in {urls:?}");
    }
    let list = body["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["url"] == "GET /users")
        .unwrap()
        .clone();
    assert_eq!(list["method"], "GET");
    assert_eq!(list["path"], "/users");
    assert_eq!(list["handler"], "listUsers");
    assert_eq!(list["handlerKind"], "method");
    assert_eq!(list["file"], "src/users.controller.ts");
    assert!(list["line"].as_i64().unwrap() > 0);
    // The manifest carries no ids of its own; resolving them is what makes a
    // route row clickable, so it has to actually resolve.
    let handler = viewer
        .json(&format!(
            "/api/node/{}",
            encode(list["handlerId"].as_str().unwrap())
        ))
        .await;
    assert_eq!(handler["node"]["name"], "listUsers");
}

#[tokio::test]
async fn offers_its_routes_as_entry_points_ahead_of_anything_derived() {
    let project = routed();
    let body = project.viewer().json("/api/entrypoints").await;
    assert_eq!(body["routes"]["routed"], true);
    assert_eq!(body["routes"]["routeCount"], 4);
    assert_eq!(body["frameworks"], serde_json::json!(["nestjs"]));
    let urls = urls(&body["routes"]["items"]["items"]);
    for url in [
        "GET /users",
        "GET /users/:id",
        "POST /users",
        "DELETE /users/:id",
    ] {
        assert!(urls.iter().any(|u| u == url), "{url}");
    }
    assert!(
        body["routes"]["items"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["handlerId"].is_string())
    );
}

#[tokio::test]
async fn honours_the_limit_and_says_when_it_cut_the_list() {
    let project = routed();
    let body = project.viewer().json("/api/routes?limit=3").await;
    assert_eq!(body["routed"], true);
    assert_eq!(body["entries"].as_array().unwrap().len(), 3);
    assert_eq!(body["shown"], 3);
    assert_eq!(body["truncated"], true);
    // The headline count is the whole graph's, not the page's.
    assert_eq!(body["routeCount"], 4);
}

#[tokio::test]
async fn links_every_route_to_its_handler_however_many_files_the_handlers_live_in_1975() {
    // 70 handlers, one file each: a lookup that stopped at the 60th file would
    // report the rest as "not in the index".
    let mut files: Vec<(String, String)> = vec![("package.json".into(), PACKAGE_JSON.into())];
    for n in 1..=70 {
        files.push((
            format!("src/h{n}.controller.ts"),
            format!(
                "import {{ Controller, Get }} from '@nestjs/common';\n\n@Controller('r{n}')\nexport class H{n}Controller {{\n  @Get()\n  h{n}() {{\n    return {n};\n  }}\n}}\n"
            ),
        ));
    }
    let borrowed: Vec<(&str, &str)> = files
        .iter()
        .map(|(p, t)| (p.as_str(), t.as_str()))
        .collect();
    let project = Project::indexed(&borrowed);
    let body = project.viewer().json("/api/routes?limit=200").await;
    assert_eq!(body["entries"].as_array().unwrap().len(), 70);
    let unlinked: Vec<&str> = body["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["handlerId"].is_null())
        .map(|e| e["url"].as_str().unwrap())
        .collect();
    assert!(unlinked.is_empty(), "{unlinked:?}");
}

#[tokio::test]
async fn a_test_suites_routes_are_not_a_routed_app() {
    // Handlers that live in a test suite are dropped from the manifest, and
    // fewer than three production routes is not a routed app.
    let suite = CONTROLLER.replace("UsersController", "UsersSpecController");
    let project = Project::indexed(&[
        ("package.json", PACKAGE_JSON),
        ("test/users.controller.ts", &suite),
    ]);
    let reply = project.viewer().get("/api/routes").await;
    assert_eq!(reply.status, StatusCode::OK);
    let body = reply.json();
    assert_eq!(body["routed"], false);
    assert_eq!(
        body["routeCount"], 4,
        "the routes exist; they are just not the product's"
    );
}

/// Upstream #2264: the viewer keys the routes list by route id, so a route is
/// one row, and a row says whether its handler is written inline.
#[tokio::test]
async fn lists_each_route_once_and_says_its_handler_is_not_inline() {
    let project = routed();
    let viewer = project.viewer();
    let body = viewer.json("/api/routes").await;
    let entries = body["entries"].as_array().unwrap();
    let mut ids: Vec<&str> = entries
        .iter()
        .map(|e| e["routeId"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), entries.len(), "{entries:#?}");
    assert!(entries.iter().all(|e| e["inline"] == false), "{entries:#?}");
    let entry = viewer.json("/api/entrypoints").await;
    let first = &entry["routes"]["items"]["items"][0];
    assert_eq!(first["inline"], false, "{entry:#}");
}

/// Upstream #2267: a Nuxt page is listed with the component that serves it,
/// its own file's.
#[tokio::test]
async fn lists_a_nuxt_page_with_the_component_that_serves_it() {
    let project = Project::indexed(&[
        (
            "package.json",
            r#"{ "name": "shop", "private": true, "dependencies": { "nuxt": "^3.0.0" } }"#,
        ),
        (
            "pages/index.vue",
            "<template><button @click=\"load\">Load</button></template>\n<script setup lang=\"ts\">\nfunction load() { return 1; }\n</script>\n",
        ),
        ("pages/admin.vue", "<template><div>admin</div></template>\n"),
        (
            "pages/orders/index.vue",
            "<template><div>orders</div></template>\n",
        ),
        (
            "components/index.vue",
            "<template><div>not a page</div></template>\n",
        ),
    ]);
    let body = project.viewer().json("/api/routes").await;
    assert_eq!(body["routed"], true, "{body:#}");
    let mut rows: Vec<String> = body["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            format!(
                "{} {} {} {}",
                e["url"].as_str().unwrap(),
                e["handler"].as_str().unwrap(),
                e["handlerKind"].as_str().unwrap(),
                e["file"].as_str().unwrap()
            )
        })
        .collect();
    rows.sort();
    assert_eq!(
        rows,
        [
            "/ index component pages/index.vue",
            "/admin admin component pages/admin.vue",
            "/orders index component pages/orders/index.vue",
        ],
        "{body:#}"
    );
}

/// An Express app whose first route is an inline handler with 24 calls in its
/// body, then two routes bound to named handlers: 26 manifest rows.
fn dense_app() -> String {
    let tasks: String = (0..24)
        .map(|i| format!("function task{i}() {{ return {i}; }}\n"))
        .collect();
    let calls: String = (0..24).map(|i| format!("task{i}();\n")).collect();
    format!(
        "const express = require('express'); const app = express();\n{tasks}function second(req, res) {{ res.end(); }}\nfunction third(req, res) {{ res.end(); }}\napp.get('/dense', (req, res) => {{\n{calls}}});\napp.get('/second', second);\napp.get('/third', third);\n"
    )
}

/// The routes half of upstream `__tests__/ui-repeated-keys.test.ts`
/// (`33dc2ae7`): an Express app whose first route is an inline handler with 24
/// calls in its body, then two routes bound to named handlers; a second app
/// with an inline route and two bound ones; and the suite's Astro components.
fn repeated_keys() -> Project {
    let dense = dense_app();
    Project::indexed(&[
        (
            "package.json",
            r#"{"name":"app","private":true,"dependencies":{"express":"^4.0.0","astro":"^4.0.0"}}"#,
        ),
        ("dense/app.js", &dense),
        (
            "server/app.js",
            "const express = require('express');
const app = express();

function loadUser(id) { return { id }; }
function audit(id) { return id; }
function render(user) { return user; }
function listUsers(req, res) { res.json([]); }
function showUser(req, res) { res.json(loadUser(req.params.id)); }

app.get('/users/:id/card', async (req, res) => {
  const user = loadUser(req.params.id);
  audit(user.id);
  res.send(render(user));
});

app.get('/users', listUsers);
app.get('/users/:id', showUser);
",
        ),
        (
            "src/components/Card.astro",
            "---
import Badge from './Badge.astro';
import { format } from '../lib/format';
const title = format('card');
---
<div><Badge />{title}</div>
",
        ),
        ("src/components/Badge.astro", "<span>badge</span>\n"),
        (
            "src/lib/format.ts",
            "export function format(s: string): string {\n  return s.trim();\n}\n",
        ),
    ])
}

/// Upstream `33dc2ae7`: the limit counts routes. One inline handler has a
/// manifest row per call in its body, and its 24 rows took the whole window,
/// so `limit=3` listed `GET /dense` alone.
#[tokio::test]
async fn applies_its_limit_to_routes_not_to_the_calls_of_one_inline_handler() {
    let project = repeated_keys();
    let body = project.viewer().json("/api/routes?limit=3").await;
    assert_eq!(
        urls(&body["entries"]),
        ["GET /dense", "GET /second", "GET /third"],
        "{body:#}"
    );
    assert_eq!(body["shown"], 3);
    assert_eq!(body["truncated"], true);
}

/// A project with one inline route that makes three calls is routed: the
/// routed-app floor counts the manifest's rows, not its routes.
#[tokio::test]
async fn still_calls_a_project_routed_when_its_one_inline_route_has_three_calls() {
    let project = Project::indexed(&[
        ("package.json", r#"{"dependencies":{"express":"^4.0.0"}}"#),
        (
            "app.js",
            "const app = require('express')();
function first() {} function second() {} function third() {}
app.get('/one', () => { first(); second(); third(); });
",
        ),
    ]);
    let body = project.viewer().json("/api/routes?limit=3").await;
    assert_eq!(body["routed"], true, "{body:#}");
    assert_eq!(urls(&body["entries"]), ["GET /one"]);
}

/// Routes whose handlers are test code sort first here and are dropped only
/// once their rows are read, so the window is fetched four routes deep per
/// route shown: a window of exactly `limit + 1` routes would hold only them,
/// and the project would read as unrouted.
#[tokio::test]
async fn fills_the_page_past_routes_it_drops_after_reading_them_like_a_test_files() {
    let suite: String = (0..6)
        .map(|i| format!("function t{i}(req, res) {{ res.end(); }}\napp.get('/t{i}', t{i});\n"))
        .collect();
    let project = Project::indexed(&[
        ("package.json", r#"{"dependencies":{"express":"^4.0.0"}}"#),
        (
            "__tests__/routes.test.js",
            &format!("const app = require('express')();\n{suite}"),
        ),
        (
            "src/app.js",
            "const app = require('express')();
function a(req, res) { res.end(); }
function b(req, res) { res.end(); }
function c(req, res) { res.end(); }
app.get('/a', a);
app.get('/b', b);
app.get('/c', c);
",
        ),
    ]);
    let body = project.viewer().json("/api/routes?limit=3").await;
    assert_eq!(body["routed"], true, "{body:#}");
    assert_eq!(urls(&body["entries"]), ["GET /a", "GET /b", "GET /c"]);
    assert_eq!(body["truncated"], false);
}

/// The extra route fetched says whether there were more, also when every route
/// in the window is dropped after reading: inline handlers written in a test
/// whose calls reach production code pass the manifest's filter and are left
/// out only when the rows fold. The window ends before the production routes,
/// so the page is empty.
#[tokio::test]
async fn says_the_list_was_cut_when_its_window_held_only_routes_it_drops() {
    let suite: String = (0..13)
        .map(|i| format!("app.get('/t{i}', (req, res) => {{ helper(); }});\n"))
        .collect();
    let project = Project::indexed(&[
        ("package.json", r#"{"dependencies":{"express":"^4.0.0"}}"#),
        (
            "__tests__/inline.test.js",
            &format!(
                "const app = require('express')();\nconst {{ helper }} = require('../src/helper');\n{suite}"
            ),
        ),
        (
            "src/helper.js",
            "function helper() { return 1; }\nmodule.exports = { helper };\n",
        ),
        (
            "src/app.js",
            "const app = require('express')();
function a(req, res) { res.end(); }
function b(req, res) { res.end(); }
function c(req, res) { res.end(); }
app.get('/a', a);
app.get('/b', b);
app.get('/c', c);
",
        ),
    ]);
    let body = project.viewer().json("/api/routes?limit=3").await;
    assert_eq!(body["routed"], true, "{body:#}");
    assert_eq!(body["truncated"], true, "{body:#}");
    assert_eq!(urls(&body["entries"]), Vec::<String>::new(), "{body:#}");
    assert_eq!(body["shown"], 0, "{body:#}");
}

/// Routes dropped once their rows are read still take their places in the
/// window. Ten routes whose handlers are a test suite's sort first, so the
/// window of 13 routes ends after the third of five production routes, and
/// `truncated` says the two past it went unread. Entry points, which counts
/// on that answer, says the same.
#[tokio::test]
async fn says_the_list_was_cut_when_routes_it_dropped_filled_its_window() {
    let suite: String = (0..10)
        .map(|i| format!("function t{i}(req, res) {{ res.end(); }}\napp.get('/t{i}', t{i});\n"))
        .collect();
    let app: String = (1..=5)
        .map(|i| format!("function p{i}(req, res) {{ res.end(); }}\napp.get('/p{i}', p{i});\n"))
        .collect();
    let project = Project::indexed(&[
        ("package.json", r#"{"dependencies":{"express":"^4.0.0"}}"#),
        (
            "__tests__/routes.test.js",
            &format!("const app = require('express')();\n{suite}"),
        ),
        (
            "src/app.js",
            &format!("const app = require('express')();\n{app}"),
        ),
    ]);
    let viewer = project.viewer();
    let body = viewer.json("/api/routes?limit=3").await;
    assert_eq!(
        urls(&body["entries"]),
        ["GET /p1", "GET /p2", "GET /p3"],
        "{body:#}"
    );
    assert_eq!(body["truncated"], true, "{body:#}");
    let entry = viewer.json("/api/entrypoints?routes=3").await;
    let items = &entry["routes"]["items"];
    assert_eq!(items["truncated"], true, "{entry:#}");
    assert!(items["total"].as_u64().unwrap() > 3, "{entry:#}");
}

/// An Express file with a route `/{prefix}{n}` for each `n`, each bound to
/// a handler of the same name.
fn express_routes(prefix: &str, numbers: std::ops::RangeInclusive<usize>) -> String {
    let routes: String = numbers
        .map(|n| {
            format!("function {prefix}{n}(req, res) {{ res.end(); }}\napp.get('/{prefix}{n}', {prefix}{n});\n")
        })
        .collect();
    format!("const app = require('express')();\n{routes}")
}

/// Three production routes, then nine whose handlers are a test suite's: a
/// window of 12 routes, one short of the 13 that `limit=3` reads, so no
/// route went unread and the list is whole. With the case after it, this
/// pins the window's bound from both sides.
#[tokio::test]
async fn says_the_list_is_whole_when_its_window_is_one_route_short_of_full() {
    let project = Project::indexed(&[
        ("package.json", r#"{"dependencies":{"express":"^4.0.0"}}"#),
        ("app/a.js", &express_routes("p", 1..=3)),
        ("test/routes.test.js", &express_routes("t", 0..=8)),
    ]);
    let body = project.viewer().json("/api/routes?limit=3").await;
    assert_eq!(
        urls(&body["entries"]),
        ["GET /p1", "GET /p2", "GET /p3"],
        "{body:#}"
    );
    assert_eq!(body["truncated"], false, "{body:#}");
}

/// One more test route fills the window of 13: the list then says
/// `truncated` and Entry points counts the index's 13 routes, although all
/// three production routes are shown. This is the conservative answer on
/// purpose: the routes past a full window are not read, so whether one of
/// them would be kept is not known, and finding out would take another
/// window.
#[tokio::test]
async fn says_the_list_may_be_cut_when_its_window_is_full_after_every_kept_route() {
    let project = Project::indexed(&[
        ("package.json", r#"{"dependencies":{"express":"^4.0.0"}}"#),
        ("app/a.js", &express_routes("p", 1..=3)),
        ("test/routes.test.js", &express_routes("t", 0..=9)),
    ]);
    let viewer = project.viewer();
    let body = viewer.json("/api/routes?limit=3").await;
    assert_eq!(
        urls(&body["entries"]),
        ["GET /p1", "GET /p2", "GET /p3"],
        "{body:#}"
    );
    assert_eq!(body["truncated"], true, "{body:#}");
    let entry = viewer.json("/api/entrypoints?routes=3").await;
    let items = &entry["routes"]["items"];
    assert_eq!(items["truncated"], true, "{entry:#}");
    assert_eq!(items["total"], 13, "{entry:#}");
}

/// The window counts routes, not rows: three routes, one of them an inline
/// handler with 24 calls, are 26 manifest rows, and with `limit=3` the list
/// holds all three and is whole.
#[tokio::test]
async fn says_the_list_is_whole_when_its_routes_fit_however_many_rows_they_have() {
    let dense = dense_app();
    let project = Project::indexed(&[
        (
            "package.json",
            r#"{"name":"app","private":true,"dependencies":{"express":"^4.0.0"}}"#,
        ),
        ("dense/app.js", &dense),
    ]);
    let body = project.viewer().json("/api/routes?limit=3").await;
    assert_eq!(
        urls(&body["entries"]),
        ["GET /dense", "GET /second", "GET /third"],
        "{body:#}"
    );
    assert_eq!(body["truncated"], false, "{body:#}");
}

/// Two routes on one line are the window's 13th and 14th; the one with the
/// smaller node id (`/a`) takes the last place, whichever the index wrote
/// first (`/z`, written first here). Ten routes whose handlers are a test
/// suite's sort before them and are dropped, so that route is the third one
/// listed.
#[tokio::test]
async fn breaks_a_tie_of_file_and_line_at_the_windows_edge_by_node_id() {
    let suite: String = (0..10)
        .map(|i| format!("function t{i}(req, res) {{ res.end(); }}\napp.get('/t{i}', t{i});\n"))
        .collect();
    let project = Project::indexed(&[
        ("package.json", r#"{"dependencies":{"express":"^4.0.0"}}"#),
        (
            "__tests__/routes.test.js",
            &format!("const app = require('express')();\n{suite}"),
        ),
        (
            "src/app.js",
            "const app = require('express')();
function p1(req, res) { res.end(); }
function p2(req, res) { res.end(); }
function z(req, res) { res.end(); }
function a(req, res) { res.end(); }
app.get('/p1', p1);
app.get('/p2', p2);
app.get('/z', z); app.get('/a', a);
",
        ),
    ]);
    let body = project.viewer().json("/api/routes?limit=3").await;
    assert_eq!(
        urls(&body["entries"]),
        ["GET /p1", "GET /p2", "GET /a"],
        "{body:#}"
    );
}
