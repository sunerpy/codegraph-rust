//! ASP.NET attribute routes named as ASP.NET Core builds them (upstream
//! `aspnet-attribute-routes.test.ts`, `1a161dc9` #3389, at `461a5d87`): a
//! controller with no `[Route]` of its own takes the nearest base class's,
//! two levels and a file away, and its own `[Route]` replaces its base's.
//! The cases upstream runs on `extract()` alone are the resolver's unit
//! tests (`frameworks/aspnet.rs`). Rust's own: a base class name two C#
//! classes declare names no template, so the route keeps the name its own
//! file gives it (KEEP-RUST), whichever folder comes first.

use super::support::{Graph, Project};

const CSPROJ: &str = "<Project Sdk=\"Microsoft.NET.Sdk.Web\"><PropertyGroup><TargetFramework>net8.0</TargetFramework></PropertyGroup></Project>\n";

const BASE_FILE: &str = "Api/BaseApiController.cs";
const BASE: &str = "using Microsoft.AspNetCore.Mvc;

namespace App.Api;

[ApiController]
[Route(\"[controller]\")]
public class BaseApiController : ControllerBase
{
}

public class VersionedController : BaseApiController
{
}
";

const AUDIO_FILE: &str = "Api/Controllers/AudioController.cs";
const AUDIO: &str = "using Microsoft.AspNetCore.Mvc;

namespace App.Api.Controllers;

public class AudioController : VersionedController
{
    [HttpGet(\"{itemId}/stream\", Name = \"GetAudioStream\")]
    [HttpHead(\"{itemId}/stream\", Name = \"HeadAudioStream\")]
    public IActionResult GetAudioStream(string itemId) => Ok();

    [HttpGet]
    public IActionResult Root() => Ok();

    [HttpGet(\"~/ping\")]
    public IActionResult Ping() => Ok();
}
";

const SYSTEM_FILE: &str = "Api/Controllers/SystemController.cs";
const SYSTEM: &str = "using Microsoft.AspNetCore.Mvc;

namespace App.Api.Controllers;

[Route(\"System/Info\")]
public class SystemController : BaseApiController
{
    [HttpGet(\"Public\")]
    public IActionResult Public() => Ok();
}
";

/// A second class named `VersionedController`, with a template of its own.
const LEGACY: &str = "using Microsoft.AspNetCore.Mvc;

namespace App.Legacy;

[Route(\"legacy/[controller]\")]
public class VersionedController : ControllerBase
{
}
";

/// `<route name> -> <targets>` for every route of `file`, sorted (upstream
/// `routesOf`).
fn routes_of(graph: &Graph, file: &str) -> Vec<String> {
    let mut routes: Vec<String> = graph
        .nodes
        .iter()
        .filter(|node| node.kind == "route" && node.file_path == file)
        .map(|node| {
            let targets: Vec<&str> = graph
                .edges
                .iter()
                .filter(|edge| edge.source == node.id)
                .filter_map(|edge| graph.node(&edge.target))
                .map(|target| target.name.as_str())
                .collect();
            format!("{} -> {}", node.name, targets.join(","))
        })
        .collect();
    routes.sort();
    routes
}

fn upstream_fixture() -> super::support::Indexed {
    Project::new()
        .file("App.csproj", CSPROJ)
        .file(BASE_FILE, BASE)
        .file(AUDIO_FILE, AUDIO)
        .file(SYSTEM_FILE, SYSTEM)
        .index()
}

#[test]
fn names_the_routes_from_the_nearest_bases_template_two_levels_and_a_file_away() {
    let indexed = upstream_fixture();
    assert_eq!(
        routes_of(indexed.graph(), AUDIO_FILE),
        [
            "GET /Audio -> Root",
            "GET /Audio/{itemId}/stream -> GetAudioStream",
            "GET /ping -> Ping",
            "HEAD /Audio/{itemId}/stream -> GetAudioStream",
        ],
        "{}",
        indexed.graph().report()
    );
}

#[test]
fn lets_a_controllers_own_route_replace_its_bases() {
    let indexed = upstream_fixture();
    assert_eq!(
        routes_of(indexed.graph(), SYSTEM_FILE),
        ["GET /System/Info/Public -> Public"],
        "{}",
        indexed.graph().report()
    );
}

/// Two C# classes named `VersionedController`: the base names no template,
/// in either folder order, and the routes keep the names their file gives
/// them (KEEP-RUST: colby takes the first class of the name that gives
/// one).
#[test]
fn a_base_two_classes_declare_leaves_the_routes_their_files_names() {
    for legacy in [
        "A/Legacy/VersionedController.cs",
        "Z/Legacy/VersionedController.cs",
    ] {
        let indexed = Project::new()
            .file("App.csproj", CSPROJ)
            .file(BASE_FILE, BASE)
            .file(AUDIO_FILE, AUDIO)
            .file(legacy, LEGACY)
            .index();
        assert_eq!(
            routes_of(indexed.graph(), AUDIO_FILE),
            [
                "GET / -> Root",
                "GET /ping -> Ping",
                "GET /{itemId}/stream -> GetAudioStream",
                "HEAD /{itemId}/stream -> GetAudioStream",
            ],
            "{legacy}\n{}",
            indexed.graph().report()
        );
    }
}
