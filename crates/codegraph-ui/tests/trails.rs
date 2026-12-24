//! Saved trails — the viewer's one write — a port of upstream
//! `__tests__/ui-trails.test.ts` (`v1.6.1`). Upstream's cases share one server
//! and run in order; here each test owns its project, so a case that depends
//! on an earlier one replays it.

mod support;

use axum::http::StatusCode;
use codegraph_ui::api::trails::MAX_TRAILS;
use serde_json::{Value, json};
use support::{Project, Viewer};

const HANDLER_TS: &str = "import { load } from './service';

export function handleRequest(key: string): string {
  return load(key);
}
";

const SERVICE_TS: &str = "import { read } from './cache';

export function load(key: string): string {
  return read(key);
}

export function retired(): string {
  return 'nothing calls me after the edit';
}
";

const CACHE_TS: &str = "export function read(key: string): string {
  return key;
}
";

fn project() -> Project {
    Project::indexed(&[
        ("src/handler.ts", HANDLER_TS),
        ("src/service.ts", SERVICE_TS),
        ("src/cache.ts", CACHE_TS),
    ])
}

fn trails_dir(project: &Project) -> std::path::PathBuf {
    project.root().join(".codegraph/ui/trails")
}

async fn walk(viewer: &Viewer) -> Value {
    json!([
        { "dir": "start", "id": viewer.id_of("handleRequest", None).await },
        { "dir": "down", "id": viewer.id_of("load", None).await },
        { "dir": "down", "id": viewer.id_of("read", None).await },
    ])
}

async fn save(viewer: &Viewer, body: Value) -> support::Reply {
    viewer.write("POST", "/api/trails", Some(&body)).await
}

#[tokio::test]
async fn is_an_empty_list_not_an_error_before_anything_is_saved() {
    let project = project();
    let viewer = project.viewer();
    let body = viewer.json("/api/trails").await;
    assert_eq!(body["trails"], json!([]));
    assert_eq!(body["readOnly"], false);
    assert_eq!(body["directory"], ".codegraph/ui/trails");
    let index = viewer.json("/api").await;
    assert!(
        index["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["path"] == "/api/trails")
    );
    assert!(
        index["writes"]
            .as_array()
            .unwrap()
            .contains(&Value::from("POST /api/trails"))
    );
}

#[tokio::test]
async fn saves_the_walk_and_answers_with_the_whole_list() {
    let project = project();
    let viewer = project.viewer();
    let hops = walk(&viewer).await;
    let reply = save(
        &viewer,
        json!({ "name": "How a request is served", "note": "the whole path", "hops": hops }),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let body = reply.json();
    assert_eq!(body["saved"], "how-a-request-is-served");
    assert_eq!(body["replaced"], false);
    assert_eq!(body["trails"].as_array().unwrap().len(), 1);
    let trail = &body["trails"][0];
    assert_eq!(trail["name"], "How a request is served");
    assert_eq!(trail["note"], "the whole path");
    assert_eq!(trail["intact"], true);
    assert_eq!(trail["resolved"], 3);
    assert_eq!(trail["openCount"], 3);
    let names: Vec<&str> = trail["hops"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["handleRequest", "load", "read"]);
    assert_eq!(trail["hops"][1]["qualifiedName"], "load");
    assert_eq!(trail["hops"][1]["savedFile"], "src/service.ts");

    // One readable JSON file, and nothing else: no temp file survives the rename.
    let file = trails_dir(&project).join("how-a-request-is-served.json");
    let raw: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(raw["version"], 1);
    assert_eq!(raw["hops"].as_array().unwrap().len(), 3);
    assert_eq!(raw["hops"][0]["qualifiedName"], "handleRequest");
    assert!(raw["createdAt"].is_string());
    let listing: Vec<String> = std::fs::read_dir(trails_dir(&project))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(listing, ["how-a-request-is-served.json"]);
}

#[tokio::test]
async fn replaces_a_trail_saved_under_the_same_name_keeping_its_created_at() {
    let project = project();
    let viewer = project.viewer();
    let hops = walk(&viewer).await;
    let first = save(
        &viewer,
        json!({ "name": "How a request is served", "note": "n", "hops": hops }),
    )
    .await
    .json();
    let before = first["trails"][0].clone();
    let only = json!([{ "dir": "start", "id": viewer.id_of("handleRequest", None).await }]);
    let body = save(
        &viewer,
        json!({ "name": "How a request is served", "hops": only }),
    )
    .await
    .json();
    assert_eq!(body["replaced"], true);
    assert_eq!(body["trails"].as_array().unwrap().len(), 1);
    assert_eq!(body["trails"][0]["createdAt"], before["createdAt"]);
    assert_eq!(body["trails"][0]["hops"].as_array().unwrap().len(), 1);
    assert_eq!(body["trails"][0]["note"], "");
}

#[tokio::test]
async fn gives_a_different_name_its_own_file_rather_than_colliding() {
    let project = project();
    let viewer = project.viewer();
    let hops = walk(&viewer).await;
    save(
        &viewer,
        json!({ "name": "How a request is served", "hops": hops }),
    )
    .await;
    let load = json!([{ "dir": "start", "id": viewer.id_of("load", None).await }]);
    let body = save(
        &viewer,
        json!({ "name": "How a request is served!", "hops": load }),
    )
    .await
    .json();
    assert_eq!(body["saved"], "how-a-request-is-served-2");
    assert_eq!(body["trails"].as_array().unwrap().len(), 2);

    // DELETE: removes the file and answers with the list that is left.
    let deleted = viewer
        .write("DELETE", "/api/trails/how-a-request-is-served-2", None)
        .await;
    assert_eq!(deleted.status, StatusCode::OK);
    assert_eq!(deleted.json()["deleted"], "how-a-request-is-served-2");
    assert_eq!(deleted.json()["trails"].as_array().unwrap().len(), 1);
    assert!(
        !trails_dir(&project)
            .join("how-a-request-is-served-2.json")
            .exists()
    );
}

#[tokio::test]
async fn refuses_a_hop_the_index_does_not_hold() {
    let project = project();
    let reply = save(
        &project.viewer(),
        json!({ "name": "invented", "hops": [{ "dir": "start", "id": "function:not-a-real-id" }] }),
    )
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert!(
        reply.json()["error"]
            .as_str()
            .unwrap()
            .contains("Hop 1 is not in the index")
    );
}

#[tokio::test]
async fn refuses_a_nameless_or_hopless_trail() {
    let project = project();
    let viewer = project.viewer();
    let no_name = save(&viewer, json!({ "name": "  ", "hops": [] })).await;
    assert_eq!(no_name.status, StatusCode::BAD_REQUEST);
    let no_hops = save(&viewer, json!({ "name": "x", "hops": [] })).await;
    assert_eq!(no_hops.status, StatusCode::BAD_REQUEST);
    assert!(
        no_hops.json()["error"]
            .as_str()
            .unwrap()
            .contains("at least one hop")
    );
    let empty = viewer
        .request("POST", "/api/trails", &[("x-codegraph-ui", "1")], None)
        .await;
    assert_eq!(empty.status, StatusCode::BAD_REQUEST);
    assert!(
        empty.json()["error"]
            .as_str()
            .unwrap()
            .contains("needs a JSON body")
    );
    let broken = viewer
        .request(
            "POST",
            "/api/trails",
            &[
                ("x-codegraph-ui", "1"),
                ("content-type", "application/json"),
            ],
            Some(b"{not json"),
        )
        .await;
    assert_eq!(broken.status, StatusCode::BAD_REQUEST);
    assert!(
        broken.json()["error"]
            .as_str()
            .unwrap()
            .contains("not valid JSON")
    );
    let huge = vec![b' '; 64 * 1024 + 1];
    let oversized = viewer
        .request(
            "POST",
            "/api/trails",
            &[
                ("x-codegraph-ui", "1"),
                ("content-type", "application/json"),
            ],
            Some(&huge),
        )
        .await;
    assert_eq!(oversized.status, StatusCode::BAD_REQUEST);
    assert!(
        oversized.json()["error"]
            .as_str()
            .unwrap()
            .contains("too large")
    );
}

#[tokio::test]
async fn is_a_404_for_a_trail_that_is_not_there() {
    let project = project();
    let reply = project
        .viewer()
        .write("DELETE", "/api/trails/never-existed", None)
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn refuses_an_id_shaped_like_a_path_before_it_is_joined_to_anything() {
    let project = project();
    let viewer = project.viewer();
    let reply = viewer
        .write("DELETE", "/api/trails/..%2f..%2fetc%2fpasswd", None)
        .await;
    assert!([StatusCode::BAD_REQUEST, StatusCode::NOT_FOUND].contains(&reply.status));
    assert!(
        reply
            .header("content-type")
            .unwrap()
            .contains("application/json")
    );
    let shaped = viewer.write("DELETE", "/api/trails/Not.A.Slug", None).await;
    assert_eq!(shaped.status, StatusCode::BAD_REQUEST);
    assert!(
        shaped.json()["error"]
            .as_str()
            .unwrap()
            .contains("is not a saved trail id")
    );
    let bare = viewer.write("DELETE", "/api/trails", None).await;
    assert_eq!(bare.status, StatusCode::BAD_REQUEST);
    assert!(
        bare.json()["error"]
            .as_str()
            .unwrap()
            .contains("needs its id")
    );
}

/* ------------------------------------------------------ the write boundary -- */

#[tokio::test]
async fn refuses_a_post_without_the_marker_header() {
    let project = project();
    let body = json!({ "name": "forged", "hops": [] }).to_string();
    let reply = project
        .viewer()
        .request(
            "POST",
            "/api/trails",
            &[("content-type", "application/json")],
            Some(body.as_bytes()),
        )
        .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(reply.json()["code"], "refused");
    assert!(
        reply.json()["error"]
            .as_str()
            .unwrap()
            .contains("x-codegraph-ui")
    );
}

#[tokio::test]
async fn refuses_a_post_whose_body_claims_to_be_a_form() {
    let project = project();
    let body = json!({ "name": "forged", "hops": [] }).to_string();
    let reply = project
        .viewer()
        .request(
            "POST",
            "/api/trails",
            &[
                ("x-codegraph-ui", "1"),
                ("content-type", "application/x-www-form-urlencoded"),
            ],
            Some(body.as_bytes()),
        )
        .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert!(
        reply.json()["error"]
            .as_str()
            .unwrap()
            .contains("application/json")
    );
}

#[tokio::test]
async fn refuses_a_post_from_a_foreign_origin_even_with_the_marker() {
    let project = project();
    let body = json!({ "name": "forged", "hops": [] }).to_string();
    let reply = project
        .viewer()
        .request(
            "POST",
            "/api/trails",
            &[
                ("x-codegraph-ui", "1"),
                ("content-type", "application/json"),
                ("origin", "https://evil.example"),
            ],
            Some(body.as_bytes()),
        )
        .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn refuses_a_write_anywhere_but_api_and_still_serves_the_asset_on_get() {
    let project = project();
    let viewer = project.viewer();
    let post = viewer
        .write("POST", "/index.html", Some(&json!({ "a": 1 })))
        .await;
    assert_eq!(post.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(post.header("allow"), Some("GET, HEAD"));
    assert_eq!(viewer.get("/index.html").await.status, StatusCode::OK);
    let other = viewer.write("POST", "/api/stats", Some(&json!({}))).await;
    assert_eq!(other.status, StatusCode::BAD_REQUEST);
    assert_eq!(other.header("allow"), Some("GET, HEAD"));
}

#[tokio::test]
async fn still_refuses_a_method_it_has_never_answered() {
    let project = project();
    let reply = project
        .viewer()
        .request("PUT", "/api/trails", &[], None)
        .await;
    assert_eq!(reply.status, StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn refuses_every_write_under_read_only_but_still_lists_what_is_there() {
    let project = project();
    let writer = project.viewer();
    let hops = walk(&writer).await;
    save(
        &writer,
        json!({ "name": "How a request is served", "hops": hops }),
    )
    .await;

    let viewer = project.read_only_viewer();
    let list = viewer.json("/api/trails").await;
    assert_eq!(list["readOnly"], true);
    assert!(
        list["readOnlyReason"]
            .as_str()
            .unwrap()
            .contains("--read-only")
    );
    assert!(!list["trails"].as_array().unwrap().is_empty());
    let save_reply = save(
        &viewer,
        json!({ "name": "nope", "hops": [{ "dir": "start", "id": "x" }] }),
    )
    .await;
    assert_eq!(save_reply.status, StatusCode::FORBIDDEN);
    assert_eq!(save_reply.json()["code"], "refused");
    let hint = save_reply.json()["hint"].as_str().unwrap().to_string();
    assert!(
        hint.starts_with("Restart without --read-only to let the viewer write trails into ")
            && !hint.contains("--auth none"),
        "{hint}"
    );
    let remove = viewer
        .write("DELETE", "/api/trails/how-a-request-is-served", None)
        .await;
    assert_eq!(remove.status, StatusCode::FORBIDDEN);
    assert!(
        trails_dir(&project)
            .join("how-a-request-is-served.json")
            .exists()
    );
}

/* ----------------------------------------------- surviving a re-index ---- */

#[tokio::test]
async fn re_resolves_hops_by_qualified_name_once_every_node_id_has_changed() {
    let project = project();
    let viewer = project.viewer();
    let saved = save(
        &viewer,
        json!({
            "name": "The whole walk",
            "hops": [
                { "dir": "start", "id": viewer.id_of("handleRequest", None).await },
                { "dir": "down", "id": viewer.id_of("load", None).await },
                { "dir": "down", "id": viewer.id_of("read", None).await },
                { "dir": "down", "id": viewer.id_of("retired", None).await },
            ],
        }),
    )
    .await
    .json();
    let before = saved["trails"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "the-whole-walk")
        .unwrap()
        .clone();
    assert_eq!(before["intact"], true);
    let ids_before: Vec<String> = before["hops"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["id"].as_str().unwrap().to_string())
        .collect();

    // Move the world underneath it: `handleRequest` shifts down its file (its
    // id contains its line), `read` moves to another file, `retired` goes.
    project.write(
        "src/handler.ts",
        "import { load } from './service';

// A comment inserted above the symbol. This alone renames it.
// Another line.
// And another.

export function handleRequest(key: string): string {
  return load(key);
}
",
    );
    project.write(
        "src/service.ts",
        "import { read } from './store';

export function load(key: string): string {
  return read(key);
}
",
    );
    project.write("src/cache.ts", "export const unused = 1;\n");
    project.write("src/store.ts", CACHE_TS);
    project.index();

    let list = viewer.json("/api/trails").await;
    let after = list["trails"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "the-whole-walk")
        .unwrap()
        .clone();
    let hops = after["hops"].as_array().unwrap();
    assert_ne!(hops[0]["id"].as_str(), Some(ids_before[0].as_str()));
    assert!(hops[0]["id"].is_string());

    assert_eq!(hops[0]["status"], "ok");
    assert_eq!(hops[0]["file"], "src/handler.ts");
    assert!(hops[0]["line"].as_i64().unwrap() > hops[0]["savedLine"].as_i64().unwrap());
    assert_eq!(hops[1]["status"], "ok");
    assert_eq!(hops[2]["status"], "moved");
    assert_eq!(hops[2]["savedFile"], "src/cache.ts");
    assert_eq!(hops[2]["file"], "src/store.ts");
    assert!(hops[2]["note"].as_str().unwrap().contains("src/cache.ts"));
    assert!(hops[2]["note"].as_str().unwrap().contains("src/store.ts"));
    assert_eq!(hops[3]["status"], "missing");
    assert!(hops[3]["id"].is_null());
    assert!(
        hops[3]["note"]
            .as_str()
            .unwrap()
            .contains("moved or renamed")
    );

    assert_eq!(after["intact"], false);
    assert_eq!(after["resolved"], 3);
    assert_eq!(after["openFrom"], 1);
    assert_eq!(after["openCount"], 3);
    assert_eq!(after["openId"], hops[2]["id"]);
    let encoded = after["encoded"].as_str().unwrap();
    assert_eq!(encoded.split(',').count(), 3);
    assert!(encoded.starts_with('s'));
}

/* ------------------------------------------- links in the trails directory -- */

/// The entries of `dir`, sorted, for an "outside the project is untouched"
/// check.
#[cfg(unix)]
fn entries(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// `.codegraph/ui` linked to a directory outside the project that has no
/// `trails` yet: the save is refused and creates nothing out there.
#[cfg(unix)]
#[tokio::test]
async fn never_creates_the_trails_directory_through_a_link_out_of_the_project() {
    let project = project();
    let outside = tempfile::tempdir().unwrap();
    let ui = project.root().join(".codegraph/ui");
    let _ = std::fs::remove_dir_all(&ui);
    std::os::unix::fs::symlink(outside.path(), &ui).unwrap();
    let viewer = project.viewer();
    let hops = walk(&viewer).await;
    let reply = save(&viewer, json!({ "name": "Tour", "hops": hops })).await;
    assert_eq!(
        entries(outside.path()),
        Vec::<String>::new(),
        "the save created entries outside the project (status {}: {})",
        reply.status,
        reply.text()
    );
    assert_ne!(reply.status, StatusCode::OK, "{}", reply.text());
}

/// A link planted at `<id>.json.<pid>.tmp`, the name a save's temp file had
/// before it took a random part, is neither written through nor renamed into
/// place as the trail. A link at a name the save does draw is passed over
/// (`create_temp_file`'s unit test).
#[cfg(unix)]
async fn assert_save_never_follows_its_temp_file(dangling: bool) {
    let project = project();
    let outside = tempfile::tempdir().unwrap();
    let sentinel = outside.path().join("sentinel");
    std::fs::write(&sentinel, "SENTINEL\n").unwrap();
    let missing = outside.path().join("missing");
    let dir = trails_dir(&project);
    std::fs::create_dir_all(&dir).unwrap();
    let temp = dir.join(format!("tour.json.{}.tmp", std::process::id()));
    let target = if dangling { &missing } else { &sentinel };
    std::os::unix::fs::symlink(target, &temp).unwrap();
    let viewer = project.viewer();
    let hops = walk(&viewer).await;
    let reply = save(&viewer, json!({ "name": "Tour", "hops": hops })).await;
    let what = format!("a link to {} at the temp file", target.display());
    assert_eq!(
        std::fs::read_to_string(&sentinel).unwrap(),
        "SENTINEL\n",
        "{what}: the file outside the project changed"
    );
    assert_eq!(
        entries(outside.path()),
        ["sentinel"],
        "{what}: new entries outside the project"
    );
    assert_eq!(reply.status, StatusCode::OK, "{what}: {}", reply.text());
    let saved = dir.join("tour.json");
    assert!(
        std::fs::symlink_metadata(&saved).unwrap().is_file(),
        "{what}: the saved trail is not a regular file"
    );
    let raw: Value = serde_json::from_str(&std::fs::read_to_string(&saved).unwrap()).unwrap();
    assert_eq!(raw["name"], "Tour", "{what}");
}

#[cfg(unix)]
#[tokio::test]
async fn never_writes_a_trail_through_a_link_at_its_temp_file() {
    assert_save_never_follows_its_temp_file(false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn never_creates_the_target_of_a_dangling_link_at_its_temp_file() {
    assert_save_never_follows_its_temp_file(true).await;
}

/// A `<id>.json` in the trails directory that links to a file outside the
/// project is not listed and not read, even when that file parses as a trail.
#[cfg(unix)]
#[tokio::test]
async fn a_trail_file_linked_out_of_the_project_is_neither_listed_nor_read() {
    let project = project();
    let outside = tempfile::tempdir().unwrap();
    let foreign = outside.path().join("foreign.json");
    std::fs::write(
        &foreign,
        r#"{"version":1,"name":"Foreign","note":"a note from outside","hops":[{"dir":"start","name":"read","qualifiedName":"read"}],"createdAt":"2026-01-01T00:00:00.000Z"}"#,
    )
    .unwrap();
    let dir = trails_dir(&project);
    std::fs::create_dir_all(&dir).unwrap();
    std::os::unix::fs::symlink(&foreign, dir.join("foreign.json")).unwrap();
    let body = project.viewer().json("/api/trails").await;
    assert_eq!(body["trails"], json!([]), "listed through the link: {body}");
    assert!(
        !body.to_string().contains("a note from outside"),
        "the linked file was read: {body}"
    );
}

/* ------------------------------------------------- format and temp files -- */

/// A trail file is read only in the format this build writes (upstream
/// `a565f215`): one that declares another `version` is skipped and counted,
/// not guessed at. A trail without a `version` predates the field and reads
/// as the current format.
#[tokio::test]
async fn a_trail_that_declares_another_format_version_is_skipped() {
    let project = project();
    let dir = trails_dir(&project);
    std::fs::create_dir_all(&dir).unwrap();
    let trail = |version: &str, name: &str| {
        format!(
            r#"{{{version}"name":"{name}","hops":[{{"dir":"start","name":"read","qualifiedName":"read","kind":"function","file":"src/cache.ts"}}],"createdAt":"2026-01-01T00:00:00.000Z"}}"#
        )
    };
    std::fs::write(
        dir.join("current.json"),
        trail(r#""version":1,"#, "Current"),
    )
    .unwrap();
    std::fs::write(dir.join("unversioned.json"), trail("", "Unversioned")).unwrap();
    std::fs::write(dir.join("future.json"), trail(r#""version":2,"#, "Future")).unwrap();
    let body = project.viewer().json("/api/trails").await;
    let mut ids: Vec<&str> = body["trails"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, ["current", "unversioned"], "{body:#}");
    assert_eq!(body["skipped"], 1, "{body:#}");
}

/// A `<slug>.json` the list skips, here a trail in another format version, is
/// not the save's to replace: a new trail whose name slugs the same takes the
/// next free id and leaves that file as it was. Saving the name of a trail the
/// list reads still replaces that trail.
#[tokio::test]
async fn gives_a_new_trail_its_own_file_beside_one_it_cannot_read() {
    let project = project();
    let dir = trails_dir(&project);
    std::fs::create_dir_all(&dir).unwrap();
    let future = r#"{"version":2,"name":"Future tour","hops":[{"dir":"start","name":"read","qualifiedName":"read","kind":"function","file":"src/cache.ts"}],"createdAt":"2026-01-01T00:00:00.000Z"}"#;
    std::fs::write(dir.join("tour.json"), future).unwrap();
    let viewer = project.viewer();
    let hops = walk(&viewer).await;
    let reply = save(&viewer, json!({ "name": "Tour", "hops": hops })).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let body = reply.json();
    assert_eq!(body["saved"], "tour-2", "{body:#}");
    assert_eq!(body["replaced"], false, "{body:#}");
    assert_eq!(
        std::fs::read(dir.join("tour.json")).unwrap(),
        future.as_bytes(),
        "the trail in another format version was rewritten"
    );

    let again = save(&viewer, json!({ "name": "Tour", "hops": hops })).await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.text());
    let body = again.json();
    assert_eq!(body["saved"], "tour-2", "{body:#}");
    assert_eq!(body["replaced"], true, "{body:#}");
    assert_eq!(
        std::fs::read(dir.join("tour.json")).unwrap(),
        future.as_bytes(),
        "the trail in another format version was rewritten"
    );
}

/// A trail file's text: a trail named `name`, with `note` and one hop.
fn trail_text(name: &str, note: &str) -> String {
    format!(
        r#"{{"version":1,"name":"{name}","note":"{note}","hops":[{{"dir":"start","name":"read","qualifiedName":"read","kind":"function","file":"src/cache.ts"}}],"createdAt":"2026-01-01T00:00:00.000Z"}}"#
    )
}

/// Readable trails `a000.json`, `a001.json`, …, as many as the list reads
/// ([`MAX_TRAILS`]), so a trail file whose name sorts after theirs is not
/// listed.
fn plant_listed_trails(dir: &std::path::Path) {
    std::fs::create_dir_all(dir).unwrap();
    for i in 0..MAX_TRAILS {
        std::fs::write(
            dir.join(format!("a{i:03}.json")),
            trail_text(&format!("A {i:03}"), ""),
        )
        .unwrap();
    }
}

/// Save a trail named "Tour", whose slug is `tour`, and return the body of
/// the 200 reply.
async fn save_tour(viewer: &Viewer) -> Value {
    let hops = walk(viewer).await;
    let reply = save(viewer, json!({ "name": "Tour", "hops": hops })).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    reply.json()
}

/// What a save answered, without the trail list it sends back.
fn outcome(body: &Value) -> Value {
    json!({ "saved": body["saved"], "replaced": body["replaced"], "skipped": body["skipped"] })
}

/// A link at `<slug>.json`, here to a trail beside it, is skipped by the list
/// and left alone by a save: the new trail takes `<slug>-2`.
#[cfg(unix)]
#[tokio::test]
async fn gives_a_new_trail_its_own_file_beside_a_link_at_its_slug() {
    let project = project();
    let dir = trails_dir(&project);
    std::fs::create_dir_all(&dir).unwrap();
    let real = trail_text("Real", "");
    std::fs::write(dir.join("real.json"), &real).unwrap();
    std::os::unix::fs::symlink("real.json", dir.join("tour.json")).unwrap();
    let body = save_tour(&project.viewer()).await;
    assert_eq!(body["saved"], "tour-2", "{}", outcome(&body));
    let link = dir.join("tour.json");
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink(),
        "the link at tour.json was replaced"
    );
    assert_eq!(
        std::fs::read_link(&link).unwrap(),
        std::path::Path::new("real.json")
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("real.json")).unwrap(),
        real
    );
}

/// A directory at `<slug>.json` is left alone: the new trail takes
/// `<slug>-2`.
#[tokio::test]
async fn gives_a_new_trail_its_own_file_beside_a_directory_at_its_slug() {
    let project = project();
    let dir = trails_dir(&project);
    std::fs::create_dir_all(dir.join("tour.json")).unwrap();
    let body = save_tour(&project.viewer()).await;
    assert_eq!(body["saved"], "tour-2", "{}", outcome(&body));
    assert!(
        dir.join("tour.json").is_dir(),
        "the directory at tour.json was replaced"
    );
}

/// A `<slug>.json` over 64 KiB, too big to be a trail, is skipped by the list
/// and left alone by a save.
#[tokio::test]
async fn gives_a_new_trail_its_own_file_beside_one_too_big_to_list() {
    let project = project();
    let dir = trails_dir(&project);
    std::fs::create_dir_all(&dir).unwrap();
    let big = trail_text("Other", &"x".repeat(70_000));
    std::fs::write(dir.join("tour.json"), &big).unwrap();
    let body = save_tour(&project.viewer()).await;
    assert_eq!(body["saved"], "tour-2", "{}", outcome(&body));
    assert_eq!(
        std::fs::read_to_string(dir.join("tour.json")).unwrap(),
        big,
        "the file too big to list was rewritten"
    );
}

/// The list stops after [`MAX_TRAILS`] trails in file name order. A trail of
/// another name at `<slug>.json` past them is not listed, and a save leaves it
/// alone.
#[tokio::test]
async fn gives_a_new_trail_its_own_file_beside_one_past_the_lists_limit() {
    let project = project();
    let dir = trails_dir(&project);
    plant_listed_trails(&dir);
    let other = trail_text("Other", "past the list");
    std::fs::write(dir.join("tour.json"), &other).unwrap();
    let body = save_tour(&project.viewer()).await;
    assert_eq!(body["bounded"], true, "{}", outcome(&body));
    assert_eq!(body["saved"], "tour-2", "{}", outcome(&body));
    assert_eq!(
        std::fs::read_to_string(dir.join("tour.json")).unwrap(),
        other,
        "the trail past the list was rewritten"
    );
}

/// A trail of the name saved is the one a save replaces also when the list
/// does not reach it: `tour.json`, named "Tour", sorts after the
/// [`MAX_TRAILS`] trails the list reads. Saving "Tour" twice replaces it both
/// times and keeps its creation time, rather than adding a file the list
/// never shows.
#[tokio::test]
async fn replaces_a_trail_of_the_same_name_past_the_lists_limit() {
    let project = project();
    let dir = trails_dir(&project);
    plant_listed_trails(&dir);
    std::fs::write(dir.join("tour.json"), trail_text("Tour", "past the list")).unwrap();
    let viewer = project.viewer();
    for n in 1..=2 {
        let body = save_tour(&viewer).await;
        assert_eq!(body["saved"], "tour", "save {n}: {}", outcome(&body));
        assert_eq!(body["replaced"], true, "save {n}: {}", outcome(&body));
        let raw: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("tour.json")).unwrap()).unwrap();
        assert_eq!(raw["name"], "Tour", "save {n}");
        assert_eq!(raw["createdAt"], "2026-01-01T00:00:00.000Z", "save {n}");
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            MAX_TRAILS + 1,
            "save {n} added a file"
        );
    }
}

/// A trail the list reads under the name saved is replaced where it is, also
/// when an id the save tries before it is free again: "Tour" is at `tour-2`,
/// as a save leaves it while `tour.json` holds another trail, and that trail
/// is then deleted. Saving "Tour" replaces `tour-2` and keeps its creation
/// time, rather than writing a second "Tour" at `tour`.
#[tokio::test]
async fn replaces_a_trail_of_the_same_name_past_its_slug_once_the_slug_is_free() {
    let project = project();
    let dir = trails_dir(&project);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("tour.json"), trail_text("Other", "")).unwrap();
    std::fs::write(dir.join("tour-2.json"), trail_text("Tour", "")).unwrap();
    let viewer = project.viewer();
    let deleted = viewer.write("DELETE", "/api/trails/tour", None).await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.text());
    let body = save_tour(&viewer).await;
    assert_eq!(body["saved"], "tour-2", "{}", outcome(&body));
    assert_eq!(body["replaced"], true, "{}", outcome(&body));
    let raw: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("tour-2.json")).unwrap()).unwrap();
    assert_eq!(raw["createdAt"], "2026-01-01T00:00:00.000Z");
    assert_eq!(
        raw["hops"].as_array().unwrap().len(),
        3,
        "tour-2 was not rewritten"
    );
    assert!(
        !dir.join("tour.json").exists(),
        "a second \"Tour\" was written at tour"
    );
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
}

/// The same where the trail's id is not one the save tries at all: a trail
/// named "Tour" in `custom.json`, a file renamed by hand. Saving "Tour"
/// replaces it there and writes nothing at `tour`.
#[tokio::test]
async fn replaces_a_trail_of_the_same_name_at_an_id_its_name_does_not_slug_to() {
    let project = project();
    let dir = trails_dir(&project);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("custom.json"), trail_text("Tour", "")).unwrap();
    let body = save_tour(&project.viewer()).await;
    assert_eq!(body["saved"], "custom", "{}", outcome(&body));
    assert_eq!(body["replaced"], true, "{}", outcome(&body));
    let raw: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("custom.json")).unwrap()).unwrap();
    assert_eq!(raw["createdAt"], "2026-01-01T00:00:00.000Z");
    assert_eq!(
        raw["hops"].as_array().unwrap().len(),
        3,
        "custom was not rewritten"
    );
    assert!(
        !dir.join("tour.json").exists(),
        "a second \"Tour\" was written at tour"
    );
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
}

/// A trail of the name saved that the list cannot read is not one a save
/// replaces: the save reads `<id>.json` as the list does. Here `tour.json` is
/// a trail named "Tour" in another format version, `tour-2.json` one over 64
/// KiB, and on Unix `tour-3.json` a link to one outside the project. The new
/// trail takes the next id and each of them is left as it was.
#[tokio::test]
async fn never_replaces_a_trail_of_the_same_name_that_the_list_cannot_read() {
    let project = project();
    let dir = trails_dir(&project);
    std::fs::create_dir_all(&dir).unwrap();
    let future = trail_text("Tour", "").replace(r#""version":1"#, r#""version":2"#);
    let big = trail_text("Tour", &"x".repeat(70_000));
    std::fs::write(dir.join("tour.json"), &future).unwrap();
    std::fs::write(dir.join("tour-2.json"), &big).unwrap();
    #[cfg(unix)]
    let outside = {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("tour.json"), trail_text("Tour", "out")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("tour.json"), dir.join("tour-3.json"))
            .unwrap();
        outside
    };
    let body = save_tour(&project.viewer()).await;
    let next = if cfg!(unix) { "tour-4" } else { "tour-3" };
    assert_eq!(body["saved"], next, "{}", outcome(&body));
    assert_eq!(body["replaced"], false, "{}", outcome(&body));
    assert_eq!(
        std::fs::read_to_string(dir.join("tour.json")).unwrap(),
        future
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("tour-2.json")).unwrap(),
        big
    );
    #[cfg(unix)]
    {
        assert!(
            std::fs::symlink_metadata(dir.join("tour-3.json"))
                .unwrap()
                .file_type()
                .is_symlink(),
            "the link at tour-3.json was replaced"
        );
        assert_eq!(
            std::fs::read_to_string(outside.path().join("tour.json")).unwrap(),
            trail_text("Tour", "out")
        );
    }
}

/// A name that differs from `<slug>.json` only in case is the same entry on
/// a volume that ignores case (macOS's and Windows's by default), where a new
/// trail written at `<slug>.json` would replace it. `Tour.json` is no trail
/// id and the list skips it; on every platform a save leaves it alone and
/// takes `tour-2`.
#[tokio::test]
async fn gives_a_new_trail_its_own_file_beside_its_slug_capitalised() {
    let project = project();
    let dir = trails_dir(&project);
    std::fs::create_dir_all(&dir).unwrap();
    let other = trail_text("Other", "");
    std::fs::write(dir.join("Tour.json"), &other).unwrap();
    let body = save_tour(&project.viewer()).await;
    assert_eq!(body["saved"], "tour-2", "{}", outcome(&body));
    assert_eq!(body["replaced"], false, "{}", outcome(&body));
    assert_eq!(
        std::fs::read_to_string(dir.join("Tour.json")).unwrap(),
        other,
        "Tour.json was rewritten"
    );
}

/// The same for `tour.JSON`, which the list does not count at all, here a
/// trail of the very name saved: a name in another case only holds the id,
/// and a save neither takes nor replaces it.
#[tokio::test]
async fn gives_a_new_trail_its_own_file_beside_its_slug_with_the_suffix_in_capitals() {
    let project = project();
    let dir = trails_dir(&project);
    std::fs::create_dir_all(&dir).unwrap();
    let tour = trail_text("Tour", "");
    std::fs::write(dir.join("tour.JSON"), &tour).unwrap();
    let body = save_tour(&project.viewer()).await;
    assert_eq!(body["saved"], "tour-2", "{}", outcome(&body));
    assert_eq!(body["replaced"], false, "{}", outcome(&body));
    assert_eq!(
        std::fs::read_to_string(dir.join("tour.JSON")).unwrap(),
        tour,
        "tour.JSON was rewritten"
    );
}

/// An entry whose name is not UTF-8 (Linux; macOS refuses to create one) is
/// not the entry any `<id>.json` names, so it holds no id and a save goes on
/// beside it. Here `tour\xff.json`, which a reading that dropped the byte
/// would take for `tour.json`: the new trail takes `tour`, and the entry is
/// left as it was.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn saves_beside_an_entry_whose_name_is_not_utf8() {
    use std::os::unix::ffi::OsStrExt;

    let project = project();
    let dir = trails_dir(&project);
    std::fs::create_dir_all(&dir).unwrap();
    let name = std::ffi::OsStr::from_bytes(b"tour\xff.json");
    let other = trail_text("Other", "");
    std::fs::write(dir.join(name), &other).unwrap();
    let body = save_tour(&project.viewer()).await;
    assert_eq!(body["saved"], "tour", "{}", outcome(&body));
    assert_eq!(body["replaced"], false, "{}", outcome(&body));
    assert_eq!(
        std::fs::read(dir.join(name)).unwrap(),
        other.as_bytes(),
        "the entry whose name is not UTF-8 was rewritten"
    );
}

/// Puts a directory's mode back when dropped, so the project's temp dir can
/// be removed whatever the test found.
#[cfg(unix)]
struct RestoreMode {
    path: std::path::PathBuf,
    mode: u32,
}

#[cfg(unix)]
impl Drop for RestoreMode {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(self.mode));
    }
}

/// A trails directory the viewer may write in but not list (mode 0300) hides
/// which ids its entries hold, so a save is refused (HTTP 403, `refused`) and
/// writes nothing rather than take an id one of them may hold: here
/// `tour.json`, a trail of another name.
#[cfg(unix)]
#[tokio::test]
async fn refuses_a_save_when_the_trails_directory_cannot_be_listed() {
    use std::os::unix::fs::PermissionsExt;

    let project = project();
    let dir = trails_dir(&project);
    std::fs::create_dir_all(&dir).unwrap();
    let other = trail_text("Other", "");
    std::fs::write(dir.join("tour.json"), &other).unwrap();
    let viewer = project.viewer();
    let hops = walk(&viewer).await;
    let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o7777;
    let restore = RestoreMode {
        path: dir.clone(),
        mode,
    };
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o300)).unwrap();
    if std::fs::read_dir(&dir).is_ok() {
        // Running as root: the mode does not stop the listing, nothing to prove.
        eprintln!("skipped: a mode 0300 directory can still be listed (running as root)");
        return;
    }
    let reply = save(&viewer, json!({ "name": "Tour", "hops": hops })).await;
    drop(restore);
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.text());
    assert_eq!(reply.json()["code"], "refused", "{}", reply.text());
    assert!(
        reply.json()["error"]
            .as_str()
            .unwrap_or("")
            .contains("Saved trails could not be written"),
        "{}",
        reply.text()
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("tour.json")).unwrap(),
        other,
        "the trail of another name was rewritten"
    );
    let mut left: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["tour.json"], "the refused save left a file behind");
}

/// The save's temp file is named with a random suffix and created
/// exclusively, so an entry the repository holds at a name the save could
/// predict (`<id>.json.<pid>.tmp`, the temp name before) cannot make it fail:
/// here a directory, which can be neither written nor removed as a file.
#[tokio::test]
async fn saves_although_a_directory_holds_the_predictable_temp_file_name() {
    let project = project();
    let dir = trails_dir(&project);
    let planted = dir.join(format!("tour.json.{}.tmp", std::process::id()));
    std::fs::create_dir_all(&planted).unwrap();
    std::fs::write(planted.join("keep"), "KEEP\n").unwrap();
    let viewer = project.viewer();
    let hops = walk(&viewer).await;
    let reply = save(&viewer, json!({ "name": "Tour", "hops": hops })).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let saved = dir.join("tour.json");
    assert!(
        std::fs::symlink_metadata(&saved).unwrap().is_file(),
        "the saved trail is not a regular file"
    );
    assert_eq!(
        std::fs::read_to_string(planted.join("keep")).unwrap(),
        "KEEP\n",
        "the planted directory was touched"
    );
    let mut left: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    let mut expected = vec![
        planted.file_name().unwrap().to_string_lossy().into_owned(),
        "tour.json".to_string(),
    ];
    expected.sort();
    assert_eq!(left, expected, "no temp file is left behind");
}

/// A saved trail names its author, so it is created readable by its owner
/// only (mode 0600, as upstream `a565f215` creates it), whatever the umask,
/// and a save that replaces it leaves it so.
#[cfg(unix)]
#[tokio::test]
async fn a_saved_trail_is_readable_by_its_owner_only() {
    use std::os::unix::fs::PermissionsExt;

    let project = project();
    // The mode a new file gets here by default, which the umask decides: a
    // save that set no mode of its own would get this one.
    let probe = project.root().join("umask-probe");
    std::fs::write(&probe, "").unwrap();
    let default_mode = std::fs::metadata(&probe).unwrap().permissions().mode() & 0o777;
    std::fs::remove_file(&probe).unwrap();
    eprintln!("a new file here gets mode {default_mode:o} by default");

    let viewer = project.viewer();
    let file = trails_dir(&project).join("tour.json");
    for what in ["the first save", "the save that replaces it"] {
        let body = save_tour(&viewer).await;
        assert_eq!(body["saved"], "tour", "{what}: {}", outcome(&body));
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode & 0o077,
            0,
            "{what}: tour.json has mode {mode:o} (a new file gets {default_mode:o} by default)"
        );
    }
}

/// Names that differ but slug alike: each slugs to `race`.
const RACE_NAMES: [&str; 8] = [
    "Race", "RACE", "race!", "Race.", "rAce", "RaCe", "raCE", "RACe",
];

/// The `race*.json` entries in `dir`, sorted.
fn race_files(dir: &std::path::Path) -> Vec<String> {
    let mut files: Vec<String> = match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("race"))
            .collect(),
        Err(_) => Vec::new(),
    };
    files.sort();
    files
}

/// Saves of `names`, all sent at once to one viewer, in the order sent.
async fn save_at_once(
    viewer: &std::sync::Arc<Viewer>,
    names: &[&str],
    hops: &Value,
) -> Vec<support::Reply> {
    let mut tasks = Vec::new();
    for name in names {
        let viewer = viewer.clone();
        let body = json!({ "name": name, "hops": hops });
        tasks.push(tokio::spawn(async move { save(&viewer, body).await }));
    }
    let mut replies = Vec::new();
    for task in tasks {
        replies.push(task.await.expect("a save task"));
    }
    replies
}

/// Saves that arrive together at one viewer, under names that differ but
/// slug alike, each keep a trail of their own: the second to choose an id
/// sees the file the first wrote and takes the next one. Without that, two
/// of them chose the same new id and the later rename overwrote the earlier
/// trail, with both answered 200.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn saves_at_once_under_names_that_slug_alike_keep_every_trail() {
    let project = project();
    let viewer = std::sync::Arc::new(project.viewer());
    let hops = walk(&viewer).await;
    let dir = trails_dir(&project);
    let mut lost = Vec::new();
    for round in 0..20 {
        for file in race_files(&dir) {
            std::fs::remove_file(dir.join(file)).unwrap();
        }
        let replies = save_at_once(&viewer, &RACE_NAMES, &hops).await;
        let mut saved = Vec::new();
        for reply in &replies {
            assert_eq!(
                reply.status,
                StatusCode::OK,
                "round {round}: {}",
                reply.text()
            );
            let body = reply.json();
            assert_eq!(body["replaced"], false, "round {round}: {}", outcome(&body));
            saved.push(body["saved"].as_str().unwrap_or_default().to_string());
        }
        saved.sort();
        let files = race_files(&dir);
        eprintln!("round {round}: {} files, saved {saved:?}", files.len());
        let mut distinct = saved.clone();
        distinct.dedup();
        if files.len() != RACE_NAMES.len() || distinct.len() != RACE_NAMES.len() {
            lost.push((round, files, saved));
        }
    }
    assert_eq!(
        lost,
        Vec::<(i32, Vec<String>, Vec<String>)>::new(),
        "rounds that lost a trail or answered one id twice: (round, files, saved ids)"
    );
}

/// Saves under one name that arrive together leave one trail, and only the
/// first of them to write it answers `replaced: false`: each later one
/// replaces the trail the one before wrote.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn saves_at_once_under_one_name_leave_one_trail_and_replace_it_in_turn() {
    let project = project();
    let viewer = std::sync::Arc::new(project.viewer());
    let hops = walk(&viewer).await;
    let dir = trails_dir(&project);
    for round in 0..5 {
        for file in race_files(&dir) {
            std::fs::remove_file(dir.join(file)).unwrap();
        }
        let replies = save_at_once(&viewer, &["Race"; 8], &hops).await;
        let mut fresh = 0;
        for reply in &replies {
            assert_eq!(
                reply.status,
                StatusCode::OK,
                "round {round}: {}",
                reply.text()
            );
            let body = reply.json();
            assert_eq!(body["saved"], "race", "round {round}: {}", outcome(&body));
            if body["replaced"] == false {
                fresh += 1;
            }
        }
        assert_eq!(race_files(&dir), ["race.json"], "round {round}");
        assert_eq!(
            fresh, 1,
            "round {round}: saves that answered replaced: false"
        );
    }
}

/// A delete that arrives with saves is answered as it would be alone (200
/// when the trail was there, 404 when it was not) and never as an internal
/// error, and neither is any save.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delete_among_saves_is_never_an_internal_error() {
    let project = project();
    let viewer = std::sync::Arc::new(project.viewer());
    let hops = walk(&viewer).await;
    for round in 0..10 {
        let mut tasks = Vec::new();
        for i in 0..6 {
            let viewer = viewer.clone();
            let body = json!({ "name": "Tour", "hops": hops });
            tasks.push(tokio::spawn(async move {
                if i % 2 == 0 {
                    ("save", save(&viewer, body).await)
                } else {
                    (
                        "delete",
                        viewer.write("DELETE", "/api/trails/tour", None).await,
                    )
                }
            }));
        }
        for task in tasks {
            let (what, reply) = task.await.expect("a write task");
            let expected: &[StatusCode] = if what == "save" {
                &[StatusCode::OK]
            } else {
                &[StatusCode::OK, StatusCode::NOT_FOUND]
            };
            assert!(
                expected.contains(&reply.status),
                "round {round}: {what} answered {}: {}",
                reply.status,
                reply.text()
            );
        }
    }
}

/// A trail write that panicked while it held the viewer's write lock leaves
/// the lock poisoned. A later save or delete is then an internal error that
/// says so, not a panic, and writes nothing; reading the list still works.
#[tokio::test]
async fn a_write_after_one_that_panicked_is_an_internal_error() {
    let project = project();
    let viewer = project.viewer();
    let hops = walk(&viewer).await;
    let state = viewer.state.clone();
    let poisoned = std::thread::spawn(move || {
        let _writing = state.trail_writes.lock().unwrap();
        panic!("a trail write that stops partway");
    })
    .join();
    assert!(poisoned.is_err(), "the writer thread was meant to panic");
    assert!(viewer.state.trail_writes.is_poisoned());

    for reply in [
        save(&viewer, json!({ "name": "Tour", "hops": hops })).await,
        viewer.write("DELETE", "/api/trails/tour", None).await,
    ] {
        assert_eq!(
            reply.status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{}",
            reply.text()
        );
        let body = reply.json();
        assert_eq!(body["code"], "internal", "{body}");
        assert!(
            body["error"]
                .as_str()
                .is_some_and(|error| error.contains("stopped partway")),
            "{body}"
        );
    }
    assert!(race_files(&trails_dir(&project)).is_empty());
    assert!(!trails_dir(&project).join("tour.json").exists());
    assert_eq!(viewer.json("/api/trails").await["trails"], json!([]));
}
