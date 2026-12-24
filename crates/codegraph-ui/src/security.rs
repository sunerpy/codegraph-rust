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
//!
//! Served to other machines (`--host`, `--allowed-host`), the same checks also
//! answer the bound address and the host names the user listed
//! ([`HostPolicy`]); the loopback rules above stay as they are. A `Host` check
//! stops a browser being pointed at the viewer under another name, not a
//! client that writes any `Host` it likes, so outside loopback the viewer
//! wants its token as well (`server`).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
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

/// The port a URL scheme means when none is written.
const HTTP_PORT: u16 = 80;
const HTTPS_PORT: u16 = 443;

/// A host name compared the way the checks compare one: an IP literal in its
/// canonical spelling (IPv6 without brackets), anything else lower-cased.
/// `bracketed` says the name came out of `[…]`, which only an IPv6 literal
/// may.
fn canonical_name(name: &str, bracketed: bool) -> Option<String> {
    if let Ok(v6) = name.parse::<Ipv6Addr>() {
        return Some(v6.to_string());
    }
    if bracketed {
        return None;
    }
    if let Ok(v4) = name.parse::<Ipv4Addr>() {
        return Some(v4.to_string());
    }
    Some(name.to_ascii_lowercase())
}

/// [`split_host_port`] with the name in [`canonical_name`]'s spelling.
fn split_canonical(authority: &str) -> Option<(String, Option<u16>)> {
    let (name, port) = split_host_port(authority)?;
    let bracketed = authority.trim().starts_with('[');
    Some((canonical_name(&name, bracketed)?, port))
}

/// Whether `name` is a DNS host name `--allowed-host` and `--frame-ancestors`
/// accept: dot-separated labels of ASCII letters, digits, `-` and `_`.
fn is_host_name(name: &str) -> bool {
    !name.is_empty()
        && name.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
}

/// A name in a URL: an IPv6 literal goes in brackets.
fn url_host(name: &str) -> String {
    if name.contains(':') {
        format!("[{name}]")
    } else {
        name.to_string()
    }
}

/// `--host`: the address the viewer listens on. An IP literal (`::1` and
/// `[::1]` both), or `localhost` for `127.0.0.1`; nothing is looked up. An
/// IPv4-mapped address (`::ffff:0.0.0.0`) is its IPv4 address, so the
/// every-interface and loopback rules see what the socket binds.
pub fn parse_host(raw: &str) -> Result<IpAddr, String> {
    let refused = || {
        format!(
            "--host must be an IP address such as 127.0.0.1, 0.0.0.0 or ::1, or localhost (got \"{raw}\")."
        )
    };
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("localhost") {
        return Ok(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    let parsed = match trimmed
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        Some(inner) => inner.parse::<Ipv6Addr>().map(IpAddr::V6),
        None => trimmed.parse::<IpAddr>(),
    };
    parsed.map(|ip| ip.to_canonical()).map_err(|_| refused())
}

/// One `--allowed-host`: a name clients reach the viewer by, and the one port
/// they use when the entry names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowedHost {
    name: String,
    port: Option<u16>,
}

impl AllowedHost {
    /// The name, in [`canonical_name`]'s spelling.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn port(&self) -> Option<u16> {
        self.port
    }

    /// The URL a client opens for this entry on a viewer bound to
    /// `bound_port`, with `suffix` (a path and query, or nothing) after it.
    /// An entry on 443 is an HTTPS proxy's, on 80 plain HTTP's, so neither
    /// writes the port; with no port the client comes straight to the viewer.
    pub fn url(&self, bound_port: u16, suffix: &str) -> String {
        let host = url_host(&self.name);
        match self.port {
            None => format!("http://{host}:{bound_port}{suffix}"),
            Some(HTTPS_PORT) => format!("https://{host}{suffix}"),
            Some(HTTP_PORT) => format!("http://{host}{suffix}"),
            Some(port) => format!("http://{host}:{port}{suffix}"),
        }
    }

    /// Whether a `Host` port (none, or the one written) reaches this entry
    /// on a viewer bound to `bound_port`. Without a port of its own the entry
    /// takes the request straight (the bound port) or through a proxy on a
    /// default port; with one it takes that port only, and none when that is
    /// a default port.
    fn takes_host_port(&self, host_port: Option<u16>, bound_port: u16) -> bool {
        match (self.port, host_port) {
            (None, None) => true,
            (None, Some(p)) => p == HTTP_PORT || p == HTTPS_PORT || p == bound_port,
            (Some(p), None) => p == HTTP_PORT || p == HTTPS_PORT,
            (Some(p), Some(q)) => p == q,
        }
    }

    /// Whether an `Origin` on `effective` (its written port, or its scheme's
    /// when none is written) reaches this entry: without a port of its own,
    /// the scheme's port or the bound one; with one, that port.
    fn takes_origin_port(&self, effective: u16, scheme_port: u16, bound_port: u16) -> bool {
        match self.port {
            None => effective == scheme_port || effective == bound_port,
            Some(p) => effective == p,
        }
    }
}

/// `--allowed-host`: `HOST[:PORT]`, a host name or an IP address, without a
/// scheme, a path or a wildcard.
pub fn parse_allowed_host(raw: &str) -> Result<AllowedHost, String> {
    let refused = || {
        format!(
            "--allowed-host takes a host name or IP address with an optional :port, without a \
             scheme or path (got \"{raw}\")."
        )
    };
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains(['/', '?', '#', '@', '*', '\\'])
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(refused());
    }
    if let Ok(v6) = trimmed.parse::<Ipv6Addr>() {
        return Ok(AllowedHost {
            name: v6.to_string(),
            port: None,
        });
    }
    let (name, port) = split_canonical(trimmed).ok_or_else(refused)?;
    if port == Some(0) || !(name.contains(':') || is_host_name(&name)) {
        return Err(refused());
    }
    Ok(AllowedHost { name, port })
}

/// Which names a server answers beyond loopback: the address it is bound to,
/// when that is one address rather than every interface, and the
/// `--allowed-host` entries. The default (bound to `127.0.0.1`, nothing
/// listed) answers loopback names only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostPolicy {
    bound: Option<IpAddr>,
    allowed: Vec<AllowedHost>,
}

impl HostPolicy {
    pub fn new(bound: IpAddr, allowed: Vec<AllowedHost>) -> Self {
        let own = !bound.is_unspecified() && bound != IpAddr::V4(Ipv4Addr::LOCALHOST);
        Self {
            bound: own.then_some(bound),
            allowed,
        }
    }

    /// Whether this is the loopback-only default, whose refusals keep their
    /// words.
    pub fn is_default(&self) -> bool {
        self.bound.is_none() && self.allowed.is_empty()
    }

    fn names_bound(&self, name: &str) -> bool {
        self.bound.is_some_and(|ip| ip.to_string() == name)
    }
}

/// Whether a request's `Host` header names this loopback server. A missing
/// `Host` is rejected: HTTP/1.1 requires it.
pub fn is_allowed_host(host: Option<&str>, port: u16) -> bool {
    host_allowed(host, port, &HostPolicy::default())
}

/// Whether a request's `Host` header names this server under `policy`: a
/// loopback name on our port or none, as by default; the bound address on
/// our port; or an allowed host on a port it takes
/// ([`AllowedHost::takes_host_port`]). A missing `Host` is rejected.
pub fn host_allowed(host: Option<&str>, port: u16, policy: &HostPolicy) -> bool {
    let Some(host) = host else {
        return false;
    };
    let Some((hostname, host_port)) = split_host_port(host) else {
        return false;
    };
    if is_loopback_name(&hostname) && host_port.is_none_or(|p| p == port) {
        return true;
    }
    let Some((name, _)) = split_canonical(host) else {
        return false;
    };
    if policy.names_bound(&name)
        && (host_port == Some(port) || (host_port.is_none() && port == HTTP_PORT))
    {
        return true;
    }
    policy
        .allowed
        .iter()
        .any(|entry| entry.name == name && entry.takes_host_port(host_port, port))
}

/// Whether a request's `Origin` header is acceptable. Absent or empty is fine
/// (same-origin GETs omit it); the literal `null` origin is refused; otherwise it
/// must be http(s) loopback on our port.
pub fn is_allowed_origin(origin: Option<&str>, port: u16) -> bool {
    origin_allowed(origin, port, &HostPolicy::default())
}

/// [`is_allowed_origin`] under `policy`: a loopback origin as by default, or
/// one on the bound address or an allowed host whose effective port (written,
/// or the scheme's) that name takes ([`AllowedHost::takes_origin_port`]; the
/// bound address takes our port only).
pub fn origin_allowed(origin: Option<&str>, port: u16, policy: &HostPolicy) -> bool {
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
    let (rest, scheme_port) = if let Some(rest) = strip_prefix_ignore_case(trimmed, "http://") {
        (rest, HTTP_PORT)
    } else if let Some(rest) = strip_prefix_ignore_case(trimmed, "https://") {
        (rest, HTTPS_PORT)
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
    if is_loopback_name(&hostname) && origin_port.is_none_or(|p| p == port) {
        return true;
    }
    let Some((name, _)) = split_canonical(authority) else {
        return false;
    };
    let effective = origin_port.unwrap_or(scheme_port);
    if policy.names_bound(&name) && effective == port {
        return true;
    }
    policy
        .allowed
        .iter()
        .any(|entry| entry.name == name && entry.takes_origin_port(effective, scheme_port, port))
}

/// One `--frame-ancestors` source: who may show the viewer in a frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameSource {
    /// `'none'`, the default: nobody.
    None,
    /// `'self'`: the viewer's own pages.
    SelfOrigin,
    /// An origin, `http(s)://host[:port]` or `https://*.domain`, as the CSP
    /// spells it.
    Origin(String),
}

impl FrameSource {
    /// The source as it stands in `frame-ancestors`.
    pub fn as_csp(&self) -> &str {
        match self {
            Self::None => "'none'",
            Self::SelfOrigin => "'self'",
            Self::Origin(origin) => origin,
        }
    }
}

/// `--frame-ancestors`: `'self'`, `'none'`, an `http(s)://host[:port]` origin
/// or `https://*.domain`. Anything that could end the directive or add a
/// source of its own (`;`, `,`, white space, quotes, `*`) is refused, as is a
/// scheme with no host.
pub fn parse_frame_ancestor(raw: &str) -> Result<FrameSource, String> {
    let refused = || {
        format!(
            "--frame-ancestors takes 'self', 'none', or an http(s) origin such as \
             https://portal.example (got \"{raw}\")."
        )
    };
    if raw.eq_ignore_ascii_case("'self'") {
        return Ok(FrameSource::SelfOrigin);
    }
    if raw.eq_ignore_ascii_case("'none'") {
        return Ok(FrameSource::None);
    }
    if raw
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, ';' | ',' | '\'' | '"'))
    {
        return Err(refused());
    }
    let lower = raw.to_ascii_lowercase();
    let (scheme, rest) = if let Some(rest) = lower.strip_prefix("https://") {
        ("https", rest)
    } else if let Some(rest) = lower.strip_prefix("http://") {
        ("http", rest)
    } else {
        return Err(refused());
    };
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    if authority.is_empty() || authority.contains(['/', '?', '#', '@', '\\']) {
        return Err(refused());
    }
    let (wildcard, authority) = match authority.strip_prefix("*.") {
        Some(domain) if scheme == "https" => ("*.", domain),
        Some(_) => return Err(refused()),
        None => ("", authority),
    };
    if authority.contains('*') {
        return Err(refused());
    }
    let (name, port) = split_canonical(authority).ok_or_else(refused)?;
    let ip = name.contains(':') || name.parse::<Ipv4Addr>().is_ok();
    if port == Some(0) || (!ip && !is_host_name(&name)) || (ip && !wildcard.is_empty()) {
        return Err(refused());
    }
    let port = port.map(|p| format!(":{p}")).unwrap_or_default();
    Ok(FrameSource::Origin(format!(
        "{scheme}://{wildcard}{}{port}",
        url_host(&name)
    )))
}

/// `'none'` means nobody, so it stands alone.
pub fn check_frame_ancestors(sources: &[FrameSource]) -> Result<(), String> {
    if sources.len() > 1 && sources.contains(&FrameSource::None) {
        return Err("--frame-ancestors 'none' cannot be combined with other sources.".to_string());
    }
    Ok(())
}

/// Every directive of the viewer's content security policy but
/// `frame-ancestors`.
const CSP_BASE: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
     img-src 'self' data:; font-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'";

/// The content security policy for `frames` (none given is `'none'`).
pub fn content_security_policy(frames: &[FrameSource]) -> String {
    let sources: Vec<&str> = if frames.is_empty() {
        vec![FrameSource::None.as_csp()]
    } else {
        frames.iter().map(FrameSource::as_csp).collect()
    };
    format!("{CSP_BASE}; frame-ancestors {}", sources.join(" "))
}

/// The `X-Frame-Options` that says what `frames` says, for a browser that
/// reads no CSP: `DENY` for `'none'`, `SAMEORIGIN` for `'self'` alone, and
/// none for a list it cannot spell (the CSP then speaks alone).
pub fn frame_options(frames: &[FrameSource]) -> Option<&'static str> {
    match frames {
        [] | [FrameSource::None] => Some("DENY"),
        [FrameSource::SelfOrigin] => Some("SAMEORIGIN"),
        _ => None,
    }
}

/// Whether a presented token is the viewer's, in time that does not depend on
/// where the two first differ. Different lengths differ at once: the length
/// of the token is no secret (64 hex digits).
pub(crate) fn tokens_match(given: &[u8], token: &[u8]) -> bool {
    if given.len() != token.len() {
        return false;
    }
    let difference = given
        .iter()
        .zip(token)
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    std::hint::black_box(difference) == 0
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

    fn allowed(entries: &[&str]) -> Vec<AllowedHost> {
        entries
            .iter()
            .map(|raw| parse_allowed_host(raw).unwrap())
            .collect()
    }

    fn policy(bound: &str, entries: &[&str]) -> HostPolicy {
        HostPolicy::new(parse_host(bound).unwrap(), allowed(entries))
    }

    #[test]
    fn host_takes_an_ip_literal_or_localhost_and_nothing_else() {
        for (raw, expected) in [
            ("127.0.0.1", "127.0.0.1"),
            ("localhost", "127.0.0.1"),
            ("LocalHost", "127.0.0.1"),
            ("0.0.0.0", "0.0.0.0"),
            ("::", "::"),
            ("::1", "::1"),
            ("[::1]", "::1"),
            (" 192.0.2.10 ", "192.0.2.10"),
            ("2001:DB8::1", "2001:db8::1"),
            // An IPv4-mapped address is its IPv4 address: the wildcard and
            // loopback rules then see what the socket really binds.
            ("::ffff:0.0.0.0", "0.0.0.0"),
            ("::ffff:127.0.0.1", "127.0.0.1"),
            ("[::ffff:127.0.0.1]", "127.0.0.1"),
            ("::FFFF:192.0.2.10", "192.0.2.10"),
        ] {
            assert_eq!(parse_host(raw).unwrap().to_string(), expected, "{raw}");
        }
        for raw in [
            "",
            "example.com",
            "127.0.0.1:4747",
            "[127.0.0.1]",
            "[::1",
            "::1]",
            "fe80::1%eth0",
            "http://127.0.0.1",
        ] {
            assert_eq!(
                parse_host(raw),
                Err(format!(
                    "--host must be an IP address such as 127.0.0.1, 0.0.0.0 or ::1, or localhost (got \"{raw}\")."
                )),
                "{raw}"
            );
        }
    }

    #[test]
    fn an_allowed_host_is_a_name_or_address_with_an_optional_port() {
        for (raw, name, port) in [
            ("viewer.test", "viewer.test", None),
            ("Viewer.TEST:8080", "viewer.test", Some(8080)),
            ("my_box", "my_box", None),
            ("192.0.2.10:4747", "192.0.2.10", Some(4747)),
            ("[::1]", "::1", None),
            ("::1", "::1", None),
            ("[2001:DB8:0::1]:443", "2001:db8::1", Some(443)),
        ] {
            let entry = parse_allowed_host(raw).unwrap();
            assert_eq!((entry.name(), entry.port()), (name, port), "{raw}");
        }
        for raw in [
            "",
            " ",
            "http://viewer.test",
            "viewer.test/ui",
            "viewer.test?x",
            "user@viewer.test",
            "*",
            "*.viewer.test",
            "viewer.test:",
            "viewer.test:0",
            "viewer.test:65536",
            "viewer.test:http",
            "viewer test",
            "viewer..test",
            "viewer.test.",
            "[viewer.test]",
            "1:2:3",
            "café.test",
        ] {
            assert_eq!(
                parse_allowed_host(raw),
                Err(format!(
                    "--allowed-host takes a host name or IP address with an optional :port, \
                     without a scheme or path (got \"{raw}\")."
                )),
                "{raw:?}"
            );
        }
    }

    #[test]
    fn an_allowed_hosts_url_says_how_a_client_reaches_it() {
        for (raw, url) in [
            ("viewer.test", "http://viewer.test:4747/?token=ab"),
            ("viewer.test:443", "https://viewer.test/?token=ab"),
            ("viewer.test:80", "http://viewer.test/?token=ab"),
            ("viewer.test:9000", "http://viewer.test:9000/?token=ab"),
            ("::1", "http://[::1]:4747/?token=ab"),
        ] {
            assert_eq!(
                parse_allowed_host(raw).unwrap().url(4747, "/?token=ab"),
                url,
                "{raw}"
            );
        }
    }

    /// The loopback rules answer exactly as before under the default policy
    /// and under any other.
    #[test]
    fn the_loopback_rules_do_not_move() {
        let hosts = [
            "localhost",
            "127.0.0.1:4747",
            "[::1]:4747",
            "LOCALHOST:4747",
            "127.0.0.1:4748",
            "evil.example",
            "::1",
            "127.0.0.1:47a7",
            "",
        ];
        let origins = [
            "",
            "http://127.0.0.1:4747",
            "http://localhost",
            "https://[::1]:4747",
            "null",
            "http://evil.example",
            "http://127.0.0.1:9999",
            "file://",
            "http://user@127.0.0.1:4747",
        ];
        let remote = policy("0.0.0.0", &["viewer.test"]);
        for host in hosts {
            let before = is_allowed_host(Some(host), 4747);
            assert_eq!(
                host_allowed(Some(host), 4747, &HostPolicy::default()),
                before,
                "{host}"
            );
            assert_eq!(host_allowed(Some(host), 4747, &remote), before, "{host}");
        }
        for origin in origins {
            let before = is_allowed_origin(Some(origin), 4747);
            assert_eq!(
                origin_allowed(Some(origin), 4747, &HostPolicy::default()),
                before,
                "{origin}"
            );
            assert_eq!(
                origin_allowed(Some(origin), 4747, &remote),
                before,
                "{origin}"
            );
        }
        assert!(HostPolicy::default().is_default());
        assert!(policy("127.0.0.1", &[]).is_default());
        assert!(!policy("::1", &[]).is_default());
        assert!(!policy("127.0.0.1", &["viewer.test"]).is_default());
    }

    #[test]
    fn a_host_entry_without_a_port_takes_the_default_ports_and_ours() {
        let policy = policy("0.0.0.0", &["viewer.test"]);
        for host in [
            "viewer.test",
            "viewer.test:80",
            "viewer.test:443",
            "viewer.test:4747",
            "VIEWER.test:4747",
        ] {
            assert!(host_allowed(Some(host), 4747, &policy), "{host}");
        }
        for host in [
            "viewer.test:9",
            "viewer.test:4748",
            "other.test",
            "other.test:4747",
            "[viewer.test]:4747",
            "sub.viewer.test:4747",
        ] {
            assert!(!host_allowed(Some(host), 4747, &policy), "{host}");
        }
    }

    #[test]
    fn a_host_entry_with_a_port_takes_that_port_only() {
        let https = policy("0.0.0.0", &["viewer.test:443"]);
        assert!(host_allowed(Some("viewer.test"), 4747, &https));
        assert!(host_allowed(Some("viewer.test:443"), 4747, &https));
        assert!(!host_allowed(Some("viewer.test:4747"), 4747, &https));
        assert!(!host_allowed(Some("viewer.test:80"), 4747, &https));
        let tunnel = policy("127.0.0.1", &["localhost:9000"]);
        assert!(host_allowed(Some("localhost:9000"), 4747, &tunnel));
        assert!(!host_allowed(Some("localhost:9001"), 4747, &tunnel));
        assert!(!host_allowed(Some("viewer.test:9000"), 4747, &tunnel));
        let custom = policy("0.0.0.0", &["viewer.test:9000"]);
        assert!(!host_allowed(Some("viewer.test"), 4747, &custom));
        assert!(host_allowed(Some("viewer.test:9000"), 4747, &custom));
    }

    #[test]
    fn the_bound_address_answers_on_our_port() {
        let bound = policy("192.0.2.10", &[]);
        assert!(host_allowed(Some("192.0.2.10:4747"), 4747, &bound));
        assert!(!host_allowed(Some("192.0.2.10:9"), 4747, &bound));
        assert!(!host_allowed(Some("192.0.2.10"), 4747, &bound));
        assert!(!host_allowed(Some("192.0.2.11:4747"), 4747, &bound));
        assert!(host_allowed(Some("192.0.2.10"), 80, &bound));
        let v6 = policy("2001:db8::1", &[]);
        assert!(host_allowed(Some("[2001:DB8:0::1]:4747"), 4747, &v6));
        assert!(!host_allowed(Some("[2001:db8::2]:4747"), 4747, &v6));
        // Every interface is no address of its own.
        let wildcard = policy("0.0.0.0", &["viewer.test"]);
        assert!(!host_allowed(Some("0.0.0.0:4747"), 4747, &wildcard));
    }

    #[test]
    fn an_origin_is_matched_on_its_effective_port() {
        let bare = policy("0.0.0.0", &["viewer.test"]);
        for origin in [
            "http://viewer.test",
            "https://viewer.test",
            "http://viewer.test:80",
            "https://viewer.test:443/",
            "http://viewer.test:4747",
            "https://viewer.test:4747",
        ] {
            assert!(origin_allowed(Some(origin), 4747, &bare), "{origin}");
        }
        for origin in [
            "http://viewer.test:9",
            "http://viewer.test:443",
            "https://viewer.test:80",
            "http://other.test:4747",
            "http://viewer.test:4747/path",
            "ws://viewer.test:4747",
        ] {
            assert!(!origin_allowed(Some(origin), 4747, &bare), "{origin}");
        }
        let https = policy("0.0.0.0", &["viewer.test:443"]);
        assert!(origin_allowed(Some("https://viewer.test"), 4747, &https));
        assert!(origin_allowed(
            Some("https://viewer.test:443"),
            4747,
            &https
        ));
        assert!(!origin_allowed(Some("http://viewer.test"), 4747, &https));
        assert!(!origin_allowed(
            Some("http://viewer.test:4747"),
            4747,
            &https
        ));
        let bound = policy("192.0.2.10", &[]);
        assert!(origin_allowed(Some("http://192.0.2.10:4747"), 4747, &bound));
        assert!(!origin_allowed(Some("http://192.0.2.10"), 4747, &bound));
        assert!(!origin_allowed(Some("http://192.0.2.10:9"), 4747, &bound));
    }

    #[test]
    fn a_frame_source_is_a_keyword_or_an_origin_and_nothing_more() {
        for (raw, csp) in [
            ("'self'", "'self'"),
            ("'SELF'", "'self'"),
            ("'none'", "'none'"),
            ("https://portal.example", "https://portal.example"),
            ("HTTPS://Portal.Example/", "https://portal.example"),
            ("http://portal.example:8080", "http://portal.example:8080"),
            ("https://*.example.com", "https://*.example.com"),
            ("https://[::1]:8443", "https://[::1]:8443"),
            ("http://192.0.2.10:4747", "http://192.0.2.10:4747"),
        ] {
            assert_eq!(parse_frame_ancestor(raw).unwrap().as_csp(), csp, "{raw}");
        }
        for raw in [
            "*",
            "",
            "self",
            "none",
            "\"self\"",
            "'unsafe-inline'",
            "https:",
            "https://",
            "http://",
            "data:",
            "ftp://portal.example",
            "https://portal.example; script-src *",
            "https://portal.example;",
            "https://a.example,https://b.example",
            "'self' https://portal.example",
            "https://portal.example/path",
            "https://user@portal.example",
            "http://*.example.com",
            "https://*",
            "https://*.",
            "https://a*b.example",
            "https://*.192.0.2.10",
            "https://portal.example:0",
            "https://portal.example\n",
        ] {
            assert_eq!(
                parse_frame_ancestor(raw),
                Err(format!(
                    "--frame-ancestors takes 'self', 'none', or an http(s) origin such as \
                     https://portal.example (got \"{raw}\")."
                )),
                "{raw:?}"
            );
        }
    }

    #[test]
    fn none_stands_alone_and_the_policy_spells_the_list() {
        let parse = |raws: &[&str]| -> Vec<FrameSource> {
            raws.iter()
                .map(|raw| parse_frame_ancestor(raw).unwrap())
                .collect()
        };
        assert_eq!(check_frame_ancestors(&[]), Ok(()));
        assert_eq!(check_frame_ancestors(&parse(&["'none'"])), Ok(()));
        assert_eq!(
            check_frame_ancestors(&parse(&["'self'", "https://portal.example"])),
            Ok(())
        );
        assert_eq!(
            check_frame_ancestors(&parse(&["'none'", "'self'"])),
            Err("--frame-ancestors 'none' cannot be combined with other sources.".to_string())
        );
        let upstream = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
                        img-src 'self' data:; font-src 'self'; connect-src 'self'; base-uri 'none'; \
                        form-action 'none'; frame-ancestors 'none'";
        assert_eq!(content_security_policy(&[]), upstream);
        assert_eq!(content_security_policy(&parse(&["'none'"])), upstream);
        assert!(
            content_security_policy(&parse(&["'self'", "https://portal.example"]))
                .ends_with("; frame-ancestors 'self' https://portal.example")
        );
        assert_eq!(frame_options(&[]), Some("DENY"));
        assert_eq!(frame_options(&parse(&["'none'"])), Some("DENY"));
        assert_eq!(frame_options(&parse(&["'self'"])), Some("SAMEORIGIN"));
        assert_eq!(frame_options(&parse(&["https://portal.example"])), None);
        assert_eq!(
            frame_options(&parse(&["'self'", "https://portal.example"])),
            None
        );
    }

    #[test]
    fn tokens_match_only_byte_for_byte() {
        assert!(tokens_match(b"0123abcd", b"0123abcd"));
        assert!(!tokens_match(b"0123abce", b"0123abcd"));
        assert!(!tokens_match(b"1123abcd", b"0123abcd"));
        assert!(!tokens_match(b"0123abc", b"0123abcd"));
        assert!(!tokens_match(b"0123abcdd", b"0123abcd"));
        assert!(!tokens_match(b"", b"0123abcd"));
        assert!(!tokens_match(b"0123ABCD", b"0123abcd"));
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
