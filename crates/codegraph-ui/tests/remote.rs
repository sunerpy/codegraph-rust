//! The viewer served beyond the default: a token on every request, the host
//! names `--allowed-host` lists, other addresses and the frame headers. The
//! token flow runs over a real loopback socket on every platform; binding
//! every interface or `::1` runs on Linux only, where no firewall asks the
//! user about it.

mod support;

use std::net::SocketAddr;
use std::time::Duration;

use axum::http::StatusCode;
use codegraph_ui::{Auth, FrameSource, NetworkPolicy, UiOptions, UiServer};
use support::{PORT, Project};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Only the Linux-only cases list allowed hosts.
#[cfg(target_os = "linux")]
fn allowed(raws: &[&str]) -> Vec<codegraph_ui::AllowedHost> {
    raws.iter()
        .map(|raw| codegraph_ui::security::parse_allowed_host(raw).unwrap())
        .collect()
}

fn frames(raws: &[&str]) -> Vec<FrameSource> {
    raws.iter()
        .map(|raw| codegraph_ui::security::parse_frame_ancestor(raw).unwrap())
        .collect()
}

async fn start(project: &Project, network: NetworkPolicy) -> UiServer {
    codegraph_ui::start(UiOptions {
        project_root: project.root().to_path_buf(),
        port: Some(0),
        read_only: false,
        network,
    })
    .await
    .expect("the viewer starts")
}

/// One HTTP/1.1 answer, as read off the socket.
struct Answer {
    status: u16,
    head: String,
    body: String,
}

impl Answer {
    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().skip(1).find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim().eq_ignore_ascii_case(name).then(|| value.trim())
        })
    }
}

/// One request to `addr` over a fresh connection. `Host` is `addr` unless
/// `headers` names one.
async fn ask(addr: SocketAddr, method: &str, path: &str, headers: &[(&str, &str)]) -> Answer {
    let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
    let mut head = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\n");
    if !headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("host"))
    {
        head.push_str(&format!("Host: {addr}\r\n"));
    }
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(30), stream.read_to_end(&mut raw))
        .await
        .expect("an answer within 30 s")
        .unwrap();
    let raw = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = raw
        .split_once("\r\n\r\n")
        .map(|(h, b)| (h.to_string(), b.to_string()))
        .unwrap_or((raw.clone(), String::new()));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    Answer { status, head, body }
}

const NEEDS_TOKEN: &str = "Refused: this viewer needs its token. Open the URL codegraph ui \
                           printed, or send Authorization: Bearer <token>.";

/// Every way in wants the token; `/?token=` trades it for an HttpOnly cookie,
/// and nowhere else does a `?token=` count.
#[tokio::test]
async fn a_token_viewer_refuses_requests_without_its_token() {
    let project = Project::new(&[("src/auth.ts", "export const token = 1;\n")]);
    let server = start(
        &project,
        NetworkPolicy {
            auth: Auth::Token,
            ..NetworkPolicy::default()
        },
    )
    .await;
    let port = server.port;
    let token = server.token.clone().expect("a token");
    assert_eq!(token.len(), 64);
    assert_eq!(
        server.urls,
        [format!("http://127.0.0.1:{port}/?token={token}")]
    );
    assert_eq!(server.url, server.urls[0]);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));

    for (method, path) in [
        ("GET", "/"),
        ("HEAD", "/"),
        ("GET", "/index.html"),
        ("GET", "/api/stats"),
        ("GET", "/api/events"),
    ] {
        let answer = ask(addr, method, path, &[]).await;
        assert_eq!(answer.status, 401, "{method} {path}: {}", answer.head);
        assert_eq!(answer.header("www-authenticate"), Some("Bearer"), "{path}");
        if method == "HEAD" {
            assert!(answer.body.is_empty());
        } else if path.starts_with("/api/") {
            let body: serde_json::Value = serde_json::from_str(&answer.body).unwrap();
            assert_eq!(body["code"], "unauthorized", "{path}");
            assert_eq!(body["error"], NEEDS_TOKEN, "{path}");
        } else {
            assert_eq!(answer.body, format!("{NEEDS_TOKEN}\n"), "{path}");
        }
    }

    let cookie = format!("codegraph-ui-{port}={token}; HttpOnly; SameSite=Lax");
    for method in ["GET", "HEAD"] {
        let exchanged = ask(addr, method, &format!("/?token={token}"), &[]).await;
        assert_eq!(exchanged.status, 303, "{method}: {}", exchanged.head);
        assert_eq!(exchanged.header("location"), Some("./"));
        assert_eq!(exchanged.header("set-cookie"), Some(cookie.as_str()));
        assert_eq!(exchanged.header("cache-control"), Some("no-store"));
    }

    let with_cookie = format!("codegraph-ui-{port}={token}");
    let page = ask(addr, "GET", "/", &[("cookie", &with_cookie)]).await;
    assert_eq!(page.status, 200, "{}", page.head);
    assert!(page.body.contains(r#"<div id="app">"#));
    let among_others = format!("theme=dark; {with_cookie}; other=1");
    let page = ask(addr, "GET", "/", &[("cookie", &among_others)]).await;
    assert_eq!(page.status, 200, "{}", page.head);
    let bearer = format!("Bearer {token}");
    let api = ask(addr, "GET", "/api", &[("authorization", &bearer)]).await;
    assert_eq!(api.status, 200, "{}", api.head);
    let lower = format!("bearer {token}");
    let api = ask(addr, "GET", "/api", &[("authorization", &lower)]).await;
    assert_eq!(api.status, 200, "{}", api.head);

    let wrong = "0".repeat(64);
    for (path, headers) in [
        (format!("/?token={wrong}"), vec![]),
        (format!("/?token={}", &token[..63]), vec![]),
        (format!("/api/stats?token={token}"), vec![]),
        (format!("/api?token={token}"), vec![]),
        (format!("/s/x?token={token}"), vec![]),
        (format!("/index.html?token={token}"), vec![]),
        (
            "/".to_string(),
            vec![("cookie", format!("codegraph-ui-{port}={wrong}"))],
        ),
        (
            "/".to_string(),
            vec![("cookie", format!("codegraph-ui-1={token}"))],
        ),
        (
            "/".to_string(),
            vec![("authorization", format!("Basic {token}"))],
        ),
        (
            "/".to_string(),
            vec![("authorization", format!("Bearer {wrong}"))],
        ),
    ] {
        let headers: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        let answer = ask(addr, "GET", &path, &headers).await;
        assert_eq!(answer.status, 401, "{path} {headers:?}: {}", answer.head);
        assert!(answer.header("set-cookie").is_none(), "{path}");
    }
    server.close().await;
}

/// Every interface, one allowed host: that name on a port it takes is
/// answered, any other name or port is not, and the refusal lists nothing.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_wildcard_viewer_answers_its_allowed_hosts_only() {
    let project = Project::new(&[("src/auth.ts", "export const token = 1;\n")]);
    let server = start(
        &project,
        NetworkPolicy {
            host: "0.0.0.0".parse().unwrap(),
            allowed_hosts: allowed(&["viewer.test"]),
            auth: Auth::Token,
            ..NetworkPolicy::default()
        },
    )
    .await;
    let port = server.port;
    let token = server.token.clone().unwrap();
    assert_eq!(
        server.urls,
        [format!("http://viewer.test:{port}/?token={token}")]
    );
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let bearer = format!("Bearer {token}");
    let host = format!("viewer.test:{port}");
    let answer = ask(
        addr,
        "GET",
        "/",
        &[("host", &host), ("authorization", &bearer)],
    )
    .await;
    assert_eq!(answer.status, 200, "{}", answer.head);
    for refused_host in ["viewer.test:9", "other.test", "0.0.0.0"] {
        let answer = ask(
            addr,
            "GET",
            "/",
            &[("host", refused_host), ("authorization", &bearer)],
        )
        .await;
        assert_eq!(answer.status, 403, "{refused_host}: {}", answer.head);
        assert_eq!(
            answer.body,
            format!(
                "Refused: this viewer does not answer requests addressed to that host.\n\
                 This request said Host: {refused_host}\n"
            )
        );
    }

    // A write from the allowed host's own page gets past the Origin check
    // (to the trails endpoint's own answer); one from another port does not.
    let own = format!("http://viewer.test:{port}");
    let answer = ask(
        addr,
        "DELETE",
        "/api/trails",
        &[
            ("host", &host),
            ("authorization", &bearer),
            ("origin", &own),
            ("x-codegraph-ui", "1"),
        ],
    )
    .await;
    assert_eq!(answer.status, 400, "{}", answer.body);
    assert!(answer.body.contains("needs its id"), "{}", answer.body);
    let answer = ask(
        addr,
        "DELETE",
        "/api/trails",
        &[
            ("host", &host),
            ("authorization", &bearer),
            ("origin", "http://viewer.test:9"),
            ("x-codegraph-ui", "1"),
        ],
    )
    .await;
    assert_eq!(answer.status, 403, "{}", answer.body);
    assert!(answer.body.contains("cross-origin"), "{}", answer.body);
    server.close().await;

    // An entry on 443 is an HTTPS proxy's: no port, or 443, and only that.
    let server = start(
        &project,
        NetworkPolicy {
            host: "0.0.0.0".parse().unwrap(),
            allowed_hosts: allowed(&["viewer.test:443"]),
            auth: Auth::Token,
            ..NetworkPolicy::default()
        },
    )
    .await;
    let port = server.port;
    let token = server.token.clone().unwrap();
    assert_eq!(server.urls, [format!("https://viewer.test/?token={token}")]);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let bearer = format!("Bearer {token}");
    for (host, status) in [
        ("viewer.test".to_string(), 200),
        ("viewer.test:443".to_string(), 200),
        (format!("viewer.test:{port}"), 403),
    ] {
        let answer = ask(
            addr,
            "GET",
            "/",
            &[("host", &host), ("authorization", &bearer)],
        )
        .await;
        assert_eq!(answer.status, status, "{host}: {}", answer.head);
    }
    server.close().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_viewer_on_ipv6_loopback_prints_a_bracketed_url() {
    let project = Project::new(&[("src/auth.ts", "export const token = 1;\n")]);
    let server = start(
        &project,
        NetworkPolicy {
            host: "::1".parse().unwrap(),
            ..NetworkPolicy::default()
        },
    )
    .await;
    let port = server.port;
    assert_eq!(server.url, format!("http://[::1]:{port}"));
    assert!(server.token.is_none());
    let answer = ask(
        SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], port)),
        "GET",
        "/",
        &[],
    )
    .await;
    assert_eq!(answer.status, 200, "{}", answer.head);
    server.close().await;

    let server = start(
        &project,
        NetworkPolicy {
            host: "::1".parse().unwrap(),
            auth: Auth::Token,
            ..NetworkPolicy::default()
        },
    )
    .await;
    let token = server.token.clone().unwrap();
    assert_eq!(
        server.url,
        format!("http://[::1]:{}/?token={token}", server.port)
    );
    server.close().await;
}

/// A policy the viewer cannot serve is refused before anything binds.
#[tokio::test]
async fn a_policy_that_cannot_be_served_is_refused_before_binding() {
    let project = Project::new(&[("src/auth.ts", "export const token = 1;\n")]);
    for (network, expected) in [
        (
            NetworkPolicy {
                host: "0.0.0.0".parse().unwrap(),
                auth: Auth::Token,
                ..NetworkPolicy::default()
            },
            "listens on every interface",
        ),
        (
            NetworkPolicy {
                host: "192.0.2.10".parse().unwrap(),
                ..NetworkPolicy::default()
            },
            "without a token on a loopback address only",
        ),
        (
            NetworkPolicy {
                frame_ancestors: vec![FrameSource::Origin("https://a.example; x".to_string())],
                auth: Auth::Token,
                ..NetworkPolicy::default()
            },
            "--frame-ancestors takes",
        ),
    ] {
        let err = codegraph_ui::start(UiOptions {
            project_root: project.root().to_path_buf(),
            port: Some(0),
            read_only: false,
            network,
        })
        .await
        .err()
        .expect("refused");
        assert!(err.to_string().contains(expected), "{err}");
    }
}

/* -------------------------------------------- frames, without a socket -- */

fn token_of(viewer: &support::Viewer) -> String {
    viewer.state.policy.token.clone().expect("a token")
}

/// `X-Frame-Options` says what the frame sources say where it can: `DENY`
/// for `'none'`, `SAMEORIGIN` for `'self'`, and nothing for an origin.
#[tokio::test]
async fn the_frame_headers_follow_the_frame_sources() {
    let project = Project::new(&[("src/auth.ts", "export const token = 1;\n")]);
    for (sources, frame_options, ancestors) in [
        (&[][..], Some("DENY"), "frame-ancestors 'none'"),
        (&["'none'"][..], Some("DENY"), "frame-ancestors 'none'"),
        (&["'self'"], Some("SAMEORIGIN"), "frame-ancestors 'self'"),
        (
            &["https://portal.example"],
            None,
            "frame-ancestors https://portal.example",
        ),
        (
            &["'self'", "https://*.example.com"],
            None,
            "frame-ancestors 'self' https://*.example.com",
        ),
    ] {
        let viewer = support::Viewer::open_with(
            project.root(),
            false,
            NetworkPolicy {
                frame_ancestors: frames(sources),
                auth: Auth::Token,
                ..NetworkPolicy::default()
            },
        );
        let bearer = format!("Bearer {}", token_of(&viewer));
        for path in ["/", "/api/nope"] {
            let reply = viewer
                .request("GET", path, &[("authorization", &bearer)], None)
                .await;
            assert_eq!(
                reply.header("x-frame-options"),
                frame_options,
                "{sources:?}"
            );
            let csp = reply.header("content-security-policy").unwrap();
            assert!(csp.ends_with(ancestors), "{sources:?}: {csp}");
            assert!(csp.starts_with("default-src 'none'; script-src 'self'; "));
            assert_eq!(reply.header("x-content-type-options"), Some("nosniff"));
            assert_eq!(reply.header("referrer-policy"), Some("no-referrer"));
        }
    }
}

/// A page allowed to frame the viewer is not thereby allowed to call it: the
/// document in the frame has the viewer's own origin, and a request carrying
/// the portal's is cross-origin.
#[tokio::test]
async fn a_frame_source_is_never_an_allowed_origin() {
    let project = Project::new(&[("src/auth.ts", "export const token = 1;\n")]);
    let viewer = support::Viewer::open_with(
        project.root(),
        false,
        NetworkPolicy {
            frame_ancestors: frames(&["https://portal.example", "'self'"]),
            auth: Auth::Token,
            ..NetworkPolicy::default()
        },
    );
    let bearer = format!("Bearer {}", token_of(&viewer));
    for origin in ["https://portal.example", "https://portal.example:443"] {
        let reply = viewer
            .request(
                "GET",
                "/",
                &[("authorization", &bearer), ("origin", origin)],
                None,
            )
            .await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{origin}");
        assert!(reply.text().contains("cross-origin"), "{origin}");
    }
    let own = format!("http://127.0.0.1:{PORT}");
    let reply = viewer
        .request(
            "GET",
            "/",
            &[("authorization", &bearer), ("origin", &own)],
            None,
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK);
}

/// `--auth none` is read-only whatever `--read-only` says, with its own
/// reason; `--read-only` keeps its reason. A refused save says which flags to
/// drop: restarting without `--read-only` alone would not help.
#[tokio::test]
async fn auth_none_is_read_only_with_its_own_reason() {
    // Indexed: a save reaches the read-only check only once an index answers.
    let project = Project::indexed(&[("src/auth.ts", "export const token = 1;\n")]);
    for (read_only, reason, restart) in [
        (
            false,
            codegraph_ui::AUTH_NONE_READ_ONLY_REASON,
            "Restart without --auth none to let the viewer write trails into ",
        ),
        (
            true,
            codegraph_ui::READ_ONLY_REASON,
            "Restart without --read-only and --auth none to let the viewer write trails into ",
        ),
    ] {
        let viewer = support::Viewer::open_with(
            project.root(),
            read_only,
            NetworkPolicy {
                auth: Auth::ExplicitNone,
                ..NetworkPolicy::default()
            },
        );
        assert!(viewer.state.read_only);
        assert_eq!(viewer.state.read_only_reason.as_deref(), Some(reason));
        assert!(viewer.state.policy.token.is_none());
        assert_eq!(viewer.get("/").await.status, StatusCode::OK);
        let save = viewer
            .write(
                "POST",
                "/api/trails",
                Some(
                    &serde_json::json!({ "name": "nope", "hops": [{ "dir": "start", "id": "x" }] }),
                ),
            )
            .await;
        assert_eq!(save.status, StatusCode::FORBIDDEN, "{}", save.text());
        let refusal = save.json();
        assert_eq!(refusal["code"], "refused");
        assert_eq!(refusal["error"], reason);
        let hint = refusal["hint"].as_str().unwrap();
        assert!(hint.starts_with(restart), "{hint}");
        assert!(
            hint.ends_with("; wherever other machines can reach it, requests then need its token."),
            "{hint}"
        );
    }
}
