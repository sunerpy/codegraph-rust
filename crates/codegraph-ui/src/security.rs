//! The viewer server's security boundary — a port of upstream
//! `src/ui-server/security.ts` (`v1.6.1`).
//!
//! Threat model, as upstream states it: this process serves a browser-readable
//! view of the user's source code from a loopback port. Nothing on the network
//! can reach it, which leaves DNS rebinding — a page the user visits points a
//! name at `127.0.0.1` and has the browser issue same-origin requests. The `Host`
//! header is what tells those apart, so:
//!
//! - `Host` must be a loopback name and, if it carries a port, ours;
//! - `Origin`, when present, must be loopback on our port too;
//! - no CORS header is ever sent;
//! - GET/HEAD answer anywhere, POST/DELETE only under `/api/` and only for a
//!   request a form could not have made (a custom header, JSON or no body type);
//! - every project read resolves through [`resolve_project_file`].

use std::path::{Component, Path, PathBuf};

use codegraph_core::root_guard::{self, Refused};

/// Host names that mean "this machine", stored without IPv6 brackets.
const LOOPBACK_HOSTNAMES: [&str; 3] = ["localhost", "127.0.0.1", "::1"];

/// Methods that answer anywhere: the bundle and every read endpoint.
pub const READ_METHODS: [&str; 2] = ["GET", "HEAD"];

/// Methods that answer under `/api/` only, and only with [`WRITE_HEADER`].
pub const WRITE_METHODS: [&str; 2] = ["POST", "DELETE"];

/// Every method the server answers at all; anything else is a 405.
pub const ALLOWED_METHODS: [&str; 4] = ["GET", "HEAD", "POST", "DELETE"];

/// The header a write must carry. A custom header cannot be sent cross-origin
/// without a CORS preflight, which this server never answers.
pub const WRITE_HEADER: &str = "x-codegraph-ui";

/// The only content type a write body may declare (a form can send none of these).
const WRITE_CONTENT_TYPE: &str = "application/json";

pub fn is_write_method(method: &str) -> bool {
    WRITE_METHODS.contains(&method)
}

/// Whether a mutating request is one the viewer could have made. `Err` carries
/// the reason shown to the caller.
pub fn is_write_request(
    pathname: &str,
    marker: Option<&str>,
    content_type: Option<&str>,
) -> Result<(), String> {
    if pathname != "/api" && !pathname.starts_with("/api/") {
        return Err("Only the /api/ endpoints accept writes.".to_string());
    }
    if marker.is_none_or(|m| m.trim().is_empty()) {
        return Err(format!("A write must carry the {WRITE_HEADER} header."));
    }
    if let Some(content_type) = content_type {
        let kind = content_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if !kind.is_empty() && kind != WRITE_CONTENT_TYPE {
            return Err(format!("A write body must be {WRITE_CONTENT_TYPE}."));
        }
    }
    Ok(())
}

/// `Some(port)` for a `:1234` suffix, `Some(None)` for an empty suffix, `None`
/// when a suffix is present but is not a plain port number.
fn parse_port_suffix(suffix: &str) -> Option<Option<u16>> {
    if suffix.is_empty() {
        return Some(None);
    }
    let digits = suffix.strip_prefix(':')?;
    if digits.is_empty() || digits.len() > 5 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value: u32 = digits.parse().ok()?;
    u16::try_from(value).ok().map(Some)
}

/// Split a `Host` header into hostname and optional port; `None` when malformed.
/// An unbracketed IPv6 literal is malformed (RFC 7230) and rejected.
fn split_host_port(host: &str) -> Option<(String, Option<u16>)> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let end = rest.find(']')?;
        let port = parse_port_suffix(&rest[end + 1..])?;
        return Some((rest[..end].to_string(), port));
    }
    match trimmed.find(':') {
        None => Some((trimmed.to_string(), None)),
        Some(colon) => {
            if trimmed[colon + 1..].contains(':') {
                return None;
            }
            let port = parse_port_suffix(&trimmed[colon..])?;
            Some((trimmed[..colon].to_string(), port))
        }
    }
}

fn is_loopback_name(hostname: &str) -> bool {
    let lower = hostname.to_ascii_lowercase();
    LOOPBACK_HOSTNAMES.contains(&lower.as_str())
}

/// Whether a request's `Host` header names this loopback server. A missing
/// `Host` is rejected: HTTP/1.1 requires it.
pub fn is_allowed_host(host: Option<&str>, port: u16) -> bool {
    let Some(host) = host else {
        return false;
    };
    let Some((hostname, host_port)) = split_host_port(host) else {
        return false;
    };
    if !is_loopback_name(&hostname) {
        return false;
    }
    host_port.is_none_or(|p| p == port)
}

/// Whether a request's `Origin` header is acceptable. Absent or empty is fine
/// (same-origin GETs omit it); the literal `null` origin is refused; otherwise it
/// must be http(s) loopback on our port.
pub fn is_allowed_origin(origin: Option<&str>, port: u16) -> bool {
    let Some(origin) = origin else {
        return true;
    };
    let trimmed = origin.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed == "null" {
        return false;
    }
    let rest = if let Some(rest) = strip_prefix_ignore_case(trimmed, "http://") {
        rest
    } else if let Some(rest) = strip_prefix_ignore_case(trimmed, "https://") {
        rest
    } else {
        return false;
    };
    // An origin is scheme://host[:port] with no path, query or credentials.
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    if authority.is_empty() || authority.contains(['/', '?', '#', '@']) {
        return false;
    }
    let Some((hostname, origin_port)) = split_host_port(authority) else {
        return false;
    };
    if !is_loopback_name(&hostname) {
        return false;
    }
    origin_port.is_none_or(|p| p == port)
}

fn strip_prefix_ignore_case<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    if value.len() >= prefix.len() && value[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&value[prefix.len()..])
    } else {
        None
    }
}

/// A character no path the viewer serves may hold: a C0 control character (a
/// NUL cuts a path short in some system calls), DEL, or a backslash, which no
/// stored name holds and Windows reads as a separator.
fn is_unusable_char(c: char) -> bool {
    c <= '\u{1f}' || c == '\u{7f}' || c == '\\'
}

/// Percent-decode a RAW URL path, rejecting what only ever shows up in an
/// attack: malformed escapes, invalid UTF-8, and the characters
/// [`is_unusable_char`] names. A path handed to [`resolve_project_file`] has
/// been decoded already and is never decoded again.
pub fn decode_path(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3)?;
            let hi = (hex[0] as char).to_digit(16)?;
            let lo = (hex[1] as char).to_digit(16)?;
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).ok()?;
    if decoded.chars().any(is_unusable_char) {
        return None;
    }
    Some(decoded)
}

/// Whether a RAW request path is worth resolving at all: decodable, and free of
/// any `..` segment (checked before anything folds `..` away).
pub fn is_safe_request_path(raw: &str) -> bool {
    match decode_path(raw) {
        Some(decoded) => !decoded.split('/').any(|segment| segment == ".."),
        None => false,
    }
}

/// Why a project read was refused; the API answers these as 403 `refused`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathRefusal(pub String);

impl std::fmt::Display for PathRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PathRefusal {}

/// Which folders the viewer refuses as a root; handed in so a test can answer.
type Guard = fn(&Path) -> Option<Refused>;

/// Upstream `validateProjectPath`: `Err` when the root is, or is inside, a
/// folder CodeGraph never opens as a project, or is not an accessible
/// directory. The first half is the guard the MCP entry points use
/// ([`root_guard::sensitive_refusal`]), and the refusal is in their words: a
/// system folder itself, or a credential folder in the home directory or
/// anything below it, whether the path names it directly, through a link, under
/// a `\\?\` prefix or in another case where the file system ignores case; and on
/// Windows a network or device path, refused before anything asks the share.
pub fn validate_project_path(root: &Path) -> Result<(), PathRefusal> {
    validate_project_path_with(root, root_guard::sensitive_refusal)
}

fn validate_project_path_with(root: &Path, guard: Guard) -> Result<(), PathRefusal> {
    if let Some(refused) = guard(root) {
        return Err(PathRefusal(codegraph_mcp::refusal_message(&refused)));
    }
    let resolved = absolute_lexical(root);
    let shown = resolved.display().to_string();
    match std::fs::metadata(&resolved) {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(PathRefusal(format!("Path is not a directory: {shown}"))),
        Err(_) => Err(PathRefusal(format!(
            "Path does not exist or is not accessible: {shown}"
        ))),
    }
}

/// `path` made absolute against the current directory and lexically normalised
/// (`.` dropped, `..` folded), without touching the filesystem.
fn absolute_lexical(path: &Path) -> PathBuf {
    let base = if path.is_absolute() {
        PathBuf::new()
    } else {
        std::env::current_dir().unwrap_or_default()
    };
    let mut out = PathBuf::new();
    for component in base.join(path).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Whether `child` is `parent` or below it; case-insensitive on Windows, where
/// canonicalisation can return a different case than the lexical root.
fn is_within_dir(child: &Path, parent: &Path) -> bool {
    if cfg!(windows) {
        let child = child.to_string_lossy().to_lowercase();
        let parent = parent.to_string_lossy().to_lowercase();
        let parent = parent.trim_end_matches(['\\', '/']);
        child == parent
            || child
                .strip_prefix(parent)
                .is_some_and(|rest| rest.starts_with(['\\', '/']))
    } else {
        child.starts_with(parent)
    }
}

/// Where a project-relative path lies, as far as the file system lets the
/// viewer check it.
enum Placement {
    /// Inside the root: its real path, or for a path that does not exist yet
    /// the lexical one.
    Inside(PathBuf),
    /// Outside the root, or not inside it once links are followed.
    Outside,
    /// Resolving it failed for a reason other than its absence (a directory
    /// on the way that cannot be searched, say), so where a link in it leads
    /// is unknown.
    Unchecked(std::io::Error),
}

/// Upstream `validatePathWithinRoot` without `allowSymlinkEscape`: lexical
/// containment, then real-path containment on both sides, so an in-tree symlink
/// whose target escapes the root is refused. A path that does not exist yet
/// passes when its nearest existing ancestor is inside; any other resolution
/// failure is unsafe, and is told apart from a path known to be outside.
fn path_within_root(root: &Path, relative: &str) -> Placement {
    let root = absolute_lexical(root);
    let joined = absolute_lexical(&root.join(relative));
    if !joined.starts_with(&root) {
        return Placement::Outside;
    }
    let real_root = match std::fs::canonicalize(&root) {
        Ok(real) => real,
        Err(err) => return Placement::Unchecked(err),
    };
    match std::fs::canonicalize(&joined) {
        Ok(real) if is_within_dir(&real, &real_root) => Placement::Inside(real),
        Ok(_) => Placement::Outside,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if existing_ancestor_within(&joined, &real_root) {
                Placement::Inside(joined)
            } else {
                Placement::Outside
            }
        }
        Err(err) => Placement::Unchecked(err),
    }
}

/// Whether the nearest entry that exists on the way up from the missing
/// `path` resolves inside `real_root`, so that creating what is missing below
/// it stays inside the project. The components below that entry are plain
/// names (the lexical check rules out `..`). An entry that exists but does not
/// resolve, such as a dangling link, is refused: creating through it would
/// create its target, wherever that is.
fn existing_ancestor_within(path: &Path, real_root: &Path) -> bool {
    let Some(existing) = path
        .ancestors()
        .find(|ancestor| std::fs::symlink_metadata(ancestor).is_ok())
    else {
        return false;
    };
    std::fs::canonicalize(existing).is_ok_and(|real| is_within_dir(&real, real_root))
}

/// Resolve a project-relative source path to an absolute path that is safe to
/// read and hand to the browser. The single read chokepoint for anything served
/// out of the user's repository.
///
/// The path is taken as the index stores it, or as a request value the HTTP
/// layer has decoded once, and is never decoded again (upstream `2afee00c`):
/// a second decode refused `100%.ts` and read `a b.ts` for `a%20b.ts`. What
/// the decode used to refuse on the way is refused here on the path as given
/// ([`is_unusable_char`]), so a stored name with a control character is not
/// served either.
///
/// A path whose real location cannot be resolved, as when a directory on the
/// way cannot be searched, is refused too, since a link in it could lead
/// anywhere; the refusal says its place could not be checked rather than that
/// it lies outside the project.
pub fn resolve_project_file(project_root: &Path, relative: &str) -> Result<PathBuf, PathRefusal> {
    if relative.trim().is_empty() {
        return Err(PathRefusal("No file path was given.".to_string()));
    }
    if relative.chars().any(is_unusable_char) {
        return Err(PathRefusal(format!(
            "Refusing to read an unusable path: {relative}"
        )));
    }
    validate_project_path(project_root)?;
    if Path::new(relative).is_absolute() || relative.starts_with('/') {
        return Err(PathRefusal(format!(
            "Refusing to read an absolute path: {relative}"
        )));
    }
    match path_within_root(project_root, relative) {
        Placement::Inside(path) => Ok(path),
        Placement::Outside => Err(PathRefusal(format!(
            "Refusing to read a path outside the project: {relative}"
        ))),
        Placement::Unchecked(err) => Err(PathRefusal(format!(
            "Refusing to read {relative}: whether it lies inside the project could not be \
             checked ({err})"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_must_be_loopback_on_our_port() {
        assert!(is_allowed_host(Some("localhost"), 4747));
        assert!(is_allowed_host(Some("127.0.0.1:4747"), 4747));
        assert!(is_allowed_host(Some("[::1]:4747"), 4747));
        assert!(is_allowed_host(Some("LOCALHOST:4747"), 4747));
        assert!(!is_allowed_host(Some("127.0.0.1:4748"), 4747));
        assert!(!is_allowed_host(Some("evil.example"), 4747));
        assert!(!is_allowed_host(Some("evil.example:4747"), 4747));
        assert!(
            !is_allowed_host(Some("::1"), 4747),
            "unbracketed IPv6 is malformed"
        );
        assert!(!is_allowed_host(Some("127.0.0.1:47a7"), 4747));
        assert!(!is_allowed_host(Some(""), 4747));
        assert!(!is_allowed_host(None, 4747));
    }

    #[test]
    fn origin_absent_or_loopback_on_our_port() {
        assert!(is_allowed_origin(None, 4747));
        assert!(is_allowed_origin(Some(""), 4747));
        assert!(is_allowed_origin(Some("http://127.0.0.1:4747"), 4747));
        assert!(is_allowed_origin(Some("http://localhost"), 4747));
        assert!(is_allowed_origin(Some("https://[::1]:4747"), 4747));
        assert!(!is_allowed_origin(Some("null"), 4747));
        assert!(!is_allowed_origin(Some("http://evil.example"), 4747));
        assert!(!is_allowed_origin(Some("http://127.0.0.1:9999"), 4747));
        assert!(!is_allowed_origin(Some("file://"), 4747));
        assert!(!is_allowed_origin(Some("http://user@127.0.0.1:4747"), 4747));
    }

    #[test]
    fn writes_need_the_marker_and_json() {
        assert!(is_write_request("/api/trails", Some("1"), Some("application/json")).is_ok());
        assert!(is_write_request("/api/trails", Some("1"), None).is_ok());
        assert!(
            is_write_request(
                "/api/trails",
                Some("1"),
                Some("application/json; charset=utf-8")
            )
            .is_ok()
        );
        assert!(is_write_request("/api/trails", None, None).is_err());
        assert!(is_write_request("/api/trails", Some("  "), None).is_err());
        assert!(is_write_request("/api/trails", Some("1"), Some("text/plain")).is_err());
        assert!(is_write_request("/index.html", Some("1"), None).is_err());
    }

    #[test]
    fn raw_paths_refuse_traversal_and_control_bytes() {
        assert!(is_safe_request_path("/assets/index.js"));
        assert!(!is_safe_request_path("/../etc/passwd"));
        assert!(!is_safe_request_path("/a/%2e%2e/b"));
        assert!(!is_safe_request_path("/a%00b"));
        assert!(!is_safe_request_path("/a%5cb"));
        assert!(!is_safe_request_path("/a%zz"));
        assert!(!is_safe_request_path("/a%ff"));
    }

    #[test]
    fn project_reads_stay_inside_the_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("a.rs"), "fn a() {}").unwrap();
        assert!(resolve_project_file(root, "a.rs").is_ok());
        assert!(
            resolve_project_file(root, "missing.rs").is_ok(),
            "a not-yet-existing path passes lexically"
        );
        assert!(resolve_project_file(root, "").is_err());
        assert!(resolve_project_file(root, "../outside.rs").is_err());
        assert!(resolve_project_file(root, "/etc/passwd").is_err());
        // `a%00.rs` is a name like any other: the chokepoint decodes nothing
        // (upstream `2afee00c`). A path that really holds a control
        // character, DEL or a backslash is refused, however it got here.
        assert!(resolve_project_file(root, "a%00.rs").is_ok());
        for unusable in ["a\0.rs", "a\n.rs", "a\u{1f}.rs", "a\u{7f}.rs", "src\\a.rs"] {
            assert!(
                resolve_project_file(root, unusable).is_err(),
                "{unusable:?}"
            );
        }
    }

    /// Upstream `2afee00c` (#2933): a project path is never decoded again,
    /// so a `%` in a name is part of the name. Decoding it a second time
    /// refused `100%.ts` and read `a b.ts` for `a%20b.ts`, and a literal
    /// `%2f` stays in the name rather than becoming a separator.
    #[test]
    fn a_name_with_a_percent_sign_resolves_to_that_file() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir(&src).unwrap();
        let names = ["a%20b.ts", "a b.ts", "100%.ts", "..%2fsecret.txt"];
        for name in names {
            std::fs::write(src.join(name), format!("// {name}\n")).unwrap();
        }
        for name in names {
            assert_eq!(
                resolve_project_file(dir.path(), &format!("src/{name}")),
                Ok(std::fs::canonicalize(src.join(name)).unwrap()),
                "{name}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_in_tree_symlink_escaping_the_root_is_refused() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "x").unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
        let refusal = resolve_project_file(dir.path(), "link/secret.txt").unwrap_err();
        assert!(refusal.0.contains("outside the project"), "{refusal}");
    }

    /// A path that does not exist yet passes only when its nearest existing
    /// ancestor is inside the real root: below a link out of the root, or
    /// below a dangling link, creating it would make directories outside the
    /// project.
    #[cfg(unix)]
    #[test]
    fn a_missing_path_below_a_link_out_of_the_root_is_refused() {
        let outside = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join(".codegraph")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join(".codegraph/ui")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("missing"),
            root.join(".codegraph/dangling"),
        )
        .unwrap();
        let accepted: Vec<&str> = [
            ".codegraph/ui/trails",
            ".codegraph/ui/trails/tour.json",
            ".codegraph/dangling",
            ".codegraph/dangling/trails/tour.json",
        ]
        .into_iter()
        .filter(|relative| match resolve_project_file(root, relative) {
            Ok(_) => true,
            Err(refusal) => {
                assert!(
                    refusal.0.contains("outside the project"),
                    "{relative}: {refusal}"
                );
                false
            }
        })
        .collect();
        assert_eq!(accepted, Vec::<&str>::new(), "these must be refused");
        assert!(
            resolve_project_file(root, ".codegraph/other/trails/tour.json").is_ok(),
            "a missing path below real directories still passes"
        );
    }

    // POSIX only, as upstream gates it: on Windows `/` resolves to the root of
    // the current drive and `/etc` to `<drive>:\etc`, neither of which is on the
    // list. The Windows entries have their own test below.
    #[cfg(not(windows))]
    #[test]
    fn blocks_posix_system_directories_exact_match() {
        for root in ["/", "/etc"] {
            let refusal = validate_project_path(Path::new(root)).unwrap_err();
            assert!(
                refusal.0.contains("sensitive system directory"),
                "{root}: {}",
                refusal.0
            );
        }
    }

    #[test]
    fn allows_a_normal_existing_directory() {
        let dir = tempfile::tempdir().unwrap();
        assert!(validate_project_path(dir.path()).is_ok());
    }

    // The guard ignores case on Windows, so any spelling is refused.
    #[cfg(windows)]
    #[test]
    fn blocks_windows_system_directories_regardless_of_case() {
        for root in ["C:\\Windows", "c:\\windows", "C:\\WINDOWS\\System32"] {
            let refusal = validate_project_path(Path::new(root)).unwrap_err();
            assert!(
                refusal.0.contains("sensitive system directory"),
                "{root}: {}",
                refusal.0
            );
        }
    }

    /// A root that is a link to a system folder is that folder: refused when
    /// the viewer opens it and on every read, naming what the link resolves to.
    #[cfg(unix)]
    #[test]
    fn a_link_to_a_system_folder_is_refused_as_that_folder() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("settings");
        std::os::unix::fs::symlink("/etc", &link).unwrap();
        let refusal = validate_project_path(&link).expect_err("a link to /etc is /etc");
        let named = format!(
            "Refusing to operate on sensitive system directory: {} (resolves to ",
            link.display()
        );
        assert!(refusal.0.starts_with(&named), "{}", refusal.0);
        let read = resolve_project_file(&link, "hosts").expect_err("every read checks the root");
        assert_eq!(read, refusal);
    }

    /// macOS keeps `/etc`, `/tmp` and `/var` under `/private`, and APFS
    /// ignores case: those spellings of a system folder are refused too.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_system_folder_is_refused_by_its_real_path_in_any_case() {
        for root in [
            "/private/etc",
            "/PRIVATE/ETC",
            "/private/tmp",
            "/Private/Var",
        ] {
            let refusal = validate_project_path(Path::new(root)).expect_err(root);
            assert!(
                refusal.0.contains("sensitive system directory"),
                "{root}: {}",
                refusal.0
            );
        }
    }

    /// `\\?\` and `\\.\` spell a drive path as well, in any case.
    #[cfg(windows)]
    #[test]
    fn verbatim_and_device_spellings_of_a_system_folder_are_refused() {
        for root in [
            r"\\?\C:\Windows",
            r"\\?\c:\WINDOWS\system32",
            r"\\.\C:\Windows",
            r"\\?\C:\",
        ] {
            let refusal = validate_project_path(Path::new(root)).expect_err(root);
            assert!(
                refusal.0.contains("sensitive system directory"),
                "{root}: {}",
                refusal.0
            );
        }
    }

    /// A UNC or device path is refused when the viewer opens it and on every
    /// read, before anything asks the share whether it exists.
    #[cfg(windows)]
    #[test]
    fn a_network_or_device_path_is_refused() {
        for root in [
            r"\\127.0.0.1\cg-no-such-share\cg-unc-probe",
            r"\\?\UNC\127.0.0.1\cg-no-such-share\cg-unc-probe",
            "//127.0.0.1/cg-no-such-share/cg-unc-probe",
            r"\\?\GLOBALROOT\Device\Mup\127.0.0.1\cg-no-such-share",
        ] {
            let refusal = validate_project_path(Path::new(root)).expect_err(root);
            assert!(
                refusal
                    .0
                    .starts_with("Refusing to operate on a network or device path: "),
                "{root}: {}",
                refusal.0
            );
            let read = resolve_project_file(Path::new(root), "a.rs").expect_err(root);
            assert_eq!(read, refusal, "{root}");
        }
    }

    /// The viewer refuses whatever the guard refuses, in the words of the MCP
    /// entry points, before it asks whether the root exists.
    #[test]
    fn the_viewer_refuses_what_the_guard_refuses_in_the_mcp_words() {
        use codegraph_core::root_guard::RootRefusal;

        fn refused(path: &Path, kind: RootRefusal, resolved: Option<PathBuf>) -> Option<Refused> {
            Some(Refused {
                kind,
                spelled: path.to_path_buf(),
                resolved,
            })
        }
        fn credential(path: &Path) -> Option<Refused> {
            let real = PathBuf::from("real").join(".ssh");
            refused(path, RootRefusal::SensitiveHome, Some(real))
        }
        fn system(path: &Path) -> Option<Refused> {
            refused(path, RootRefusal::SensitiveSystem, None)
        }
        fn network(path: &Path) -> Option<Refused> {
            refused(path, RootRefusal::NetworkPath, None)
        }
        fn nothing(_: &Path) -> Option<Refused> {
            None
        }

        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        let shown = missing.display();
        let real = PathBuf::from("real").join(".ssh");
        let cases: [(Guard, String); 4] = [
            (
                credential,
                format!(
                    "Refusing to operate on sensitive directory: {shown} (resolves to {})",
                    real.display()
                ),
            ),
            (
                system,
                format!("Refusing to operate on sensitive system directory: {shown}"),
            ),
            (
                network,
                format!("Refusing to operate on a network or device path: {shown}"),
            ),
            (
                nothing,
                format!("Path does not exist or is not accessible: {shown}"),
            ),
        ];
        for (guard, expected) in cases {
            assert_eq!(
                validate_project_path_with(&missing, guard),
                Err(PathRefusal(expected))
            );
        }
        assert_eq!(validate_project_path_with(dir.path(), nothing), Ok(()));
    }
}
