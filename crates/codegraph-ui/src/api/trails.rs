//! `GET/POST/DELETE /api/trails` — saved trails, the reader's own tours through
//! the graph, and the only thing `codegraph ui` ever writes. Upstream
//! `src/ui-server/api/trails.ts` + `trail-store.ts`.
//!
//! Trails live in `<index root>/ui/trails/<slug>.json` — inside the index
//! directory `IndexPaths` resolved, so a `CODEGRAPH_DIR` override moves them
//! with the index — and every path goes through the same containment check a
//! source read does. A write is a temp file beside the target, then a rename.
//!
//! **A trail must survive a re-index.** A node id carries its start line, so a
//! hop is stored as what it IS (qualified name, kind, file) with the id only as
//! a fast path, and every hop is re-resolved on the way out: `ok`, `moved`,
//! `ambiguous` (best guess, labelled as one) or `missing`. Nothing is silently
//! dropped and nothing is silently guessed.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use codegraph_core::source_file::read_regular_file_nofollow;
use codegraph_core::types::Node;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Serialize;
use serde_json::{Value, json};

use super::Ctx;
use super::wire::{locale_compare, to_node_ref};
use crate::respond::{ApiError, ApiErrorCode, ApiResult};
use crate::security::resolve_project_file;

/// The only `version` this build writes.
pub const TRAIL_FORMAT_VERSION: i64 = 1;
/// Trail files read from the directory before the list stops looking.
pub const MAX_TRAILS: usize = 200;
/// Hops one trail may carry. Past this it is a history, not a tour.
pub const MAX_TRAIL_HOPS: usize = 64;
pub const MAX_TRAIL_NAME: usize = 120;
pub const MAX_TRAIL_NOTE: usize = 600;
/// Bytes a trail file may be before it is skipped as not-ours.
pub const MAX_TRAIL_FILE_BYTES: u64 = 64 * 1024;
const MAX_SLUG: usize = 60;
const MAX_AUTHOR: usize = 120;

/// `encodeURIComponent`'s unreserved set.
const URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

/// One hop, described by what it is rather than by the id it had.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StoredHop {
    pub dir: String,
    pub name: String,
    pub qualified_name: String,
    pub kind: String,
    /// Project-relative, forward slashes.
    pub file: String,
    pub line: i64,
    /// The node id at save time. A fast path, never the identity.
    pub id: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StoredTrail {
    pub version: serde_json::Number,
    /// Slug, and the file's basename.
    pub id: String,
    pub name: String,
    pub note: String,
    pub author: String,
    pub created_at: String,
    pub updated_at: String,
    pub hops: Vec<StoredHop>,
}

/* ------------------------------------------------------------------ text -- */

/// JavaScript's `.length` for a string.
fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `text.slice(0, max)` in UTF-16 units, never splitting a character.
fn slice_utf16(text: &str, max: usize) -> String {
    let mut units = 0;
    let mut out = String::new();
    for c in text.chars() {
        units += c.len_utf16();
        if units > max {
            break;
        }
        out.push(c);
    }
    out
}

/// `new Date().toISOString()`: `2026-10-02T09:15:42.123Z`.
pub fn iso_timestamp(at: SystemTime) -> String {
    let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    let millis = since.subsec_millis();
    let secs = since.as_secs() as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's civil-from-days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/* ------------------------------------------------------------------ paths -- */

/// Whether a string is a trail id we would have written: a lowercase slug, so
/// `<id>.json` is a filename rather than a path expression.
pub fn is_trail_id(value: &str) -> bool {
    let b = value.as_bytes();
    let ok = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    !b.is_empty() && b.len() <= 80 && ok(b[0]) && b[1..].iter().all(|&c| ok(c) || c == b'-')
}

/// `Read a file with these lines` → `read-a-file-with-these-lines`; a name with
/// no ASCII letters or digits at all slugs to `trail`.
pub fn slugify(name: &str) -> String {
    let lower = name.to_lowercase();
    let mut slug = String::new();
    let mut gap = false;
    for c in lower.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if gap && !slug.is_empty() {
                slug.push('-');
            }
            gap = false;
            slug.push(c);
        } else {
            gap = true;
        }
    }
    let cut: String = slug.chars().take(MAX_SLUG).collect();
    let cut = cut.trim_end_matches('-');
    if cut.is_empty() {
        "trail".to_string()
    } else {
        cut.to_string()
    }
}

/// The trails directory relative to the project, forward slashes: the index
/// root's own name plus `ui/trails`.
pub fn trails_relative_dir(ctx: &Ctx<'_>) -> String {
    let index_root = ctx.state.paths.current_root();
    let relative = index_root
        .strip_prefix(ctx.project_root())
        .ok()
        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
        .filter(|rel| !rel.is_empty())
        .unwrap_or_else(|| ".codegraph".to_string());
    format!("{relative}/ui/trails")
}

fn refused(reason: crate::security::PathRefusal) -> ApiError {
    ApiError::refused(reason.0)
}

fn trails_directory(ctx: &Ctx<'_>) -> ApiResult<PathBuf> {
    resolve_project_file(ctx.project_root(), &trails_relative_dir(ctx)).map_err(refused)
}

fn trail_path(ctx: &Ctx<'_>, id: &str) -> ApiResult<PathBuf> {
    if !is_trail_id(id) {
        return Err(ApiError::bad_request(format!("\"{id}\" is not a saved trail id."))
            .with_hint("Trail ids are the lowercase slug in the file name, e.g. \"how-a-request-is-served\"."));
    }
    resolve_project_file(
        ctx.project_root(),
        &format!("{}/{id}.json", trails_relative_dir(ctx)),
    )
    .map_err(refused)
}

/* ------------------------------------------------------------------- read -- */

/// Parse a file into a trail, or `None` if it is not one. Everything is
/// re-validated: a hand-edited or dropped-in file that half-parsed would draw a
/// row with holes in it.
pub fn parse_trail(id: &str, text: &str) -> Option<StoredTrail> {
    let raw: Value = serde_json::from_str(text).ok()?;
    let value = raw.as_object()?;
    // A trail with no `version` predates the field and is read as the current
    // format; one that declares another format is not guessed at (upstream
    // `a565f215`).
    if let Some(version) = value.get("version")
        && !is_this_format(version)
    {
        tracing::debug!(id, %version, "skipped a saved trail in another format version");
        return None;
    }
    let name = value.get("name")?.as_str()?;
    if name.trim().is_empty() {
        return None;
    }
    let entries = value.get("hops")?.as_array()?;
    if entries.is_empty() {
        return None;
    }
    let text_field = |hop: &serde_json::Map<String, Value>, key: &str| -> String {
        hop.get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let mut hops = Vec::new();
    for entry in entries.iter().take(MAX_TRAIL_HOPS) {
        let hop = entry.as_object()?;
        let qualified_name = text_field(hop, "qualifiedName");
        let name = text_field(hop, "name");
        if qualified_name.is_empty() && name.is_empty() {
            return None;
        }
        let dir = match hop.get("dir").and_then(Value::as_str) {
            Some("up") => "up",
            Some("down") => "down",
            _ => "start",
        };
        let line = hop
            .get("line")
            .and_then(Value::as_f64)
            .filter(|l| *l > 0.0)
            .map(|l| l.floor() as i64)
            .unwrap_or(0);
        hops.push(StoredHop {
            dir: dir.to_string(),
            name: if name.is_empty() {
                qualified_name.clone()
            } else {
                name.clone()
            },
            qualified_name: if qualified_name.is_empty() {
                name
            } else {
                qualified_name
            },
            kind: text_field(hop, "kind"),
            file: text_field(hop, "file"),
            line,
            id: text_field(hop, "id"),
        });
    }
    let created = value
        .get("createdAt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Some(StoredTrail {
        version: value
            .get("version")
            .and_then(Value::as_number)
            .cloned()
            .unwrap_or_else(|| TRAIL_FORMAT_VERSION.into()),
        // The FILE's name wins over any `id` inside it: the basename is what the
        // delete route addresses.
        id: id.to_string(),
        name: slice_utf16(name, MAX_TRAIL_NAME),
        note: value
            .get("note")
            .and_then(Value::as_str)
            .map(|n| slice_utf16(n, MAX_TRAIL_NOTE))
            .unwrap_or_default(),
        author: value
            .get("author")
            .and_then(Value::as_str)
            .map(|a| slice_utf16(a, MAX_AUTHOR))
            .unwrap_or_default(),
        updated_at: value
            .get("updatedAt")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| created.clone()),
        created_at: created,
        hops,
    })
}

/// Whether a declared `version` is [`TRAIL_FORMAT_VERSION`], compared as
/// upstream compares a JavaScript number: `1`, `1.0` and `1e0` are one value,
/// and `"1"` is not a number.
fn is_this_format(version: &Value) -> bool {
    version.as_f64() == Some(TRAIL_FORMAT_VERSION as f64)
}

/// A trail file is the regular file itself: a link (which could name a file
/// outside the project), FIFO or anything else in the trails directory is
/// skipped, never followed or read. Too big to be a trail: skipped as well,
/// without reading past the limit.
fn read_trail_file(path: &Path, id: &str) -> Option<StoredTrail> {
    let bytes = read_regular_file_nofollow(path, MAX_TRAIL_FILE_BYTES).ok()?;
    parse_trail(id, &String::from_utf8_lossy(&bytes))
}

/// Every trail in the project, newest save first, plus how many files in the
/// directory were not readable trails. A missing directory is the ordinary
/// state of a project nobody saved a trail in.
pub fn list_stored_trails(ctx: &Ctx<'_>) -> ApiResult<(Vec<StoredTrail>, usize)> {
    let dir = trails_directory(ctx)?;
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok((Vec::new(), 0));
    };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let mut trails = Vec::new();
    let mut skipped = 0;
    for name in names {
        let Some(id) = name.strip_suffix(".json") else {
            continue;
        };
        if trails.len() >= MAX_TRAILS {
            break;
        }
        if !is_trail_id(id) {
            skipped += 1;
            continue;
        }
        match read_trail_file(&dir.join(&name), id) {
            Some(trail) => trails.push(trail),
            None => skipped += 1,
        }
    }
    trails.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| locale_compare(&a.name, &b.name))
    });
    Ok((trails, skipped))
}

/* ------------------------------------------------------------------ write -- */

fn write_failure(err: &std::io::Error) -> ApiError {
    let detail = err.to_string();
    if matches!(
        err.kind(),
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
    ) {
        return ApiError::refused(format!("Saved trails could not be written: {detail}"));
    }
    ApiError::internal(format!("Saved trails could not be written: {detail}"))
}

fn write_failure_with_hint(ctx: &Ctx<'_>, err: &std::io::Error) -> ApiError {
    let failure = write_failure(err);
    if failure.code == ApiErrorCode::Refused {
        return failure.with_hint(format!(
            "The viewer writes only to {} inside this project. Check that it is writable.",
            trails_relative_dir(ctx)
        ));
    }
    failure
}

/// Further names a save tries for its temp file when the one it drew is taken.
const TEMP_NAME_RETRIES: usize = 3;

/// A sibling name for a save's temp file: `<target>.<pid>.<random>.tmp`. The
/// random part comes from std's `RandomState`, which is keyed from the
/// operating system's random source (as the daemon's `writer.pid` staging
/// name is), so neither another viewer's save nor an entry planted in the
/// repository can sit at a name a save is about to use.
fn temp_name(target: &Path) -> PathBuf {
    use std::hash::{BuildHasher as _, Hasher as _};

    let random = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    let mut name = target.as_os_str().to_os_string();
    name.push(format!(".{}.{random:016x}.tmp", std::process::id()));
    PathBuf::from(name)
}

/// A new temp file under the first name from `names` that nothing holds,
/// created exclusively, so the create neither follows a link nor reuses a
/// file. A name already taken is left as it is and the next one is tried, up
/// to [`TEMP_NAME_RETRIES`] times; any other failure is the answer. On Unix
/// it is created with mode `0600`, as upstream (`a565f215`) creates it: a
/// trail names its author, and the rename keeps the mode.
fn create_temp_file(mut names: impl FnMut() -> PathBuf) -> std::io::Result<(PathBuf, File)> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut retries = 0;
    loop {
        let temp = names();
        match options.open(&temp) {
            Ok(file) => return Ok((temp, file)),
            Err(err)
                if err.kind() == std::io::ErrorKind::AlreadyExists
                    && retries < TEMP_NAME_RETRIES =>
            {
                retries += 1;
            }
            Err(err) => return Err(err),
        }
    }
}

/// Write a trail atomically: a temp file beside the target, created
/// exclusively under a name with a random part ([`temp_name`]), then a
/// rename.
pub fn write_stored_trail(ctx: &Ctx<'_>, trail: &StoredTrail) -> ApiResult<()> {
    let dir = trails_directory(ctx)?;
    std::fs::create_dir_all(&dir).map_err(|e| write_failure_with_hint(ctx, &e))?;
    let target = trail_path(ctx, &trail.id)?;
    let text = format!(
        "{}\n",
        serde_json::to_string_pretty(trail).map_err(|e| ApiError::internal(e.to_string()))?
    );
    let (temp, file) =
        create_temp_file(|| temp_name(&target)).map_err(|e| write_failure_with_hint(ctx, &e))?;
    let written = write_and_close(file, &text).and_then(|()| std::fs::rename(&temp, &target));
    if let Err(err) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(write_failure_with_hint(ctx, &err));
    }
    Ok(())
}

/// Write `text` and close the file, so no handle is open on the temp file
/// when it is renamed into place.
fn write_and_close(mut file: File, text: &str) -> std::io::Result<()> {
    file.write_all(text.as_bytes())
}

/// Remove a trail. `false` when there was nothing there.
pub fn delete_stored_trail(ctx: &Ctx<'_>, id: &str) -> ApiResult<bool> {
    match std::fs::remove_file(trail_path(ctx, id)?) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(write_failure_with_hint(ctx, &err)),
    }
}

/// The ids the entries of the trails directory hold (`trail_file_ids`).
#[derive(Debug, Default)]
struct TrailFileIds {
    /// Those of entries named exactly `<id>.json`, the names the list reads.
    exact: HashSet<String>,
    /// Those and the ids of names that are `<id>.json` once lowercased, once
    /// uppercased and then lowercased, or once lowercased, uppercased and
    /// lowercased again (`Tour.json`, `tour.JSON`, the long s for `s`, the
    /// capital sharp s for `ss`). These readings are chosen for the volumes
    /// macOS and Windows format by default, APFS and NTFS, which ignore case
    /// and may then make such a name the entry `<id>.json` names.
    held: HashSet<String>,
}

/// The ids the entries of the trails directory hold: an entry whose name
/// reads as `<id>.json` in one of the ways [`TrailFileIds::held`] lists holds
/// that id, whether or not it reads as a trail (another format version, a
/// file that does not parse, a link, a name in another case) and past the
/// list's [`MAX_TRAILS`] too. A missing directory holds none. One that cannot
/// be listed, or an entry in it that cannot be read, fails the save before it
/// writes anything: which ids are free is then unknown.
fn trail_file_ids(ctx: &Ctx<'_>) -> ApiResult<TrailFileIds> {
    let dir = trails_directory(ctx)?;
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(TrailFileIds::default());
        }
        Err(err) => return Err(write_failure_with_hint(ctx, &err)),
    };
    trail_ids_of(entries.map(|entry| entry.map(|e| e.file_name())))
        .map_err(|err| write_failure_with_hint(ctx, &err))
}

/// The ids the entry names `names` hold (see [`trail_file_ids`]), or the
/// first error among them.
fn trail_ids_of(
    names: impl IntoIterator<Item = std::io::Result<OsString>>,
) -> std::io::Result<TrailFileIds> {
    let id_of = |folded: &str| {
        folded
            .strip_suffix(".json")
            .filter(|id| is_trail_id(id))
            .map(str::to_string)
    };
    let mut ids = TrailFileIds::default();
    for name in names {
        let name = name?;
        let Some(name) = name.to_str() else {
            continue;
        };
        let lower = name.to_lowercase();
        if let Some(id) = id_of(&lower) {
            if lower == name {
                ids.exact.insert(id.clone());
            }
            ids.held.insert(id);
        }
        // Uppercased first as well: a letter that lowercases to itself can
        // capitalise to an ASCII one (the long s to `S`), and a volume that
        // compares names by their capitals or by their folded case may take
        // the two names for one.
        if let Some(id) = id_of(&name.to_uppercase().to_lowercase()) {
            ids.held.insert(id);
        }
        // And the lowercased name uppercased and lowercased again: the
        // capital sharp s (U+1E9E) lowercases to the small one and
        // capitalises to itself, and only the small one capitalises to `SS`,
        // so a volume that compares names by their folded case may take it
        // for `ss`.
        if let Some(id) = id_of(&lower.to_uppercase().to_lowercase()) {
            ids.held.insert(id);
        }
    }
    Ok(ids)
}

/// `<base>`, `<base>-2`, … `<base>-999`: the ids a save may take, in the
/// order it tries them.
fn trail_id_candidates(base: &str) -> impl Iterator<Item = String> + '_ {
    std::iter::once(base.to_string()).chain((2..1000).map(move |n| format!("{base}-{n}")))
}

fn too_many_named_like(base: &str) -> ApiError {
    ApiError::bad_request(format!(
        "Too many saved trails are already named like \"{base}\"."
    ))
}

/// An id nothing in `taken` uses, preferring the plain slug, in the order a
/// save tries ids (`trail_id_candidates`).
pub fn unique_trail_id(base: &str, taken: &HashSet<String>) -> ApiResult<String> {
    trail_id_candidates(base)
        .find(|candidate| !taken.contains(candidate))
        .ok_or_else(|| too_many_named_like(base))
}

/// Where a save of a trail named `name` goes when no trail the list reads
/// has that name, `base` being the name's slug. The ids of
/// `trail_id_candidates` are tried in order: the first that no entry holds
/// takes a new trail, unless an earlier one is held by an entry named
/// exactly `<id>.json` that reads (`read`, the list's reading) as a trail of
/// that name, one the list did not reach, which the save then replaces. An
/// id held only by a name in another case is passed over, since on a volume
/// that ignores case that name may be the entry `<id>.json` names, which the
/// list does not read.
fn unlisted_save_target(
    base: &str,
    name: &str,
    ids: &TrailFileIds,
    mut read: impl FnMut(&str) -> Option<StoredTrail>,
) -> ApiResult<(String, Option<StoredTrail>)> {
    for candidate in trail_id_candidates(base) {
        if !ids.held.contains(&candidate) {
            return Ok((candidate, None));
        }
        if ids.exact.contains(&candidate)
            && let Some(trail) = read(&candidate).filter(|trail| trail.name == name)
        {
            return Ok((candidate, Some(trail)));
        }
    }
    Err(too_many_named_like(base))
}

/* -------------------------------------------------------------- resolution -- */

fn hop_matches(node: &Node, hop: &StoredHop) -> bool {
    if !hop.kind.is_empty() && node.kind.as_str() != hop.kind {
        return false;
    }
    node.qualified_name == hop.qualified_name || node.name == hop.name
}

/// Re-resolve one saved hop against the index as it is now: the recorded id
/// first (verified against the name — a recycled id must not put a stranger
/// in the middle of an explanation), then the qualified name.
pub fn resolve_hop(ctx: &Ctx<'_>, hop: &StoredHop) -> ApiResult<Value> {
    let mut out = json!({
        "dir": hop.dir,
        "name": hop.name,
        "qualifiedName": hop.qualified_name,
        "kind": hop.kind,
        "savedFile": hop.file,
        "savedLine": hop.line,
    });
    let mut settle = |status: &str, node: Option<&Node>, note: Option<String>| {
        out["status"] = json!(status);
        out["id"] = json!(node.map(|n| n.id.clone()));
        out["file"] = json!(node.map(|n| n.file_path.clone()));
        out["line"] = json!(node.map(|n| n.start_line));
        out["note"] = json!(note);
    };
    if !hop.id.is_empty()
        && let Some(node) = ctx.store.node_by_id(&hop.id)?
        && hop_matches(&node, hop)
    {
        settle("ok", Some(&node), None);
        return Ok(out);
    }
    let mut candidates: Vec<Node> = ctx
        .store
        .nodes_by_qualified_name(&hop.qualified_name)?
        .into_iter()
        .filter(|n| hop.kind.is_empty() || n.kind.as_str() == hop.kind)
        .collect();
    candidates.sort_by(|a, b| {
        a.file_path
            .cmp(&b.file_path)
            .then_with(|| a.start_line.cmp(&b.start_line))
            .then_with(|| a.id.cmp(&b.id))
    });
    if candidates.is_empty() {
        settle(
            "missing",
            None,
            Some(
                "no longer in the index — moved or renamed since this trail was saved".to_string(),
            ),
        );
        return Ok(out);
    }
    let same_file: Vec<&Node> = candidates
        .iter()
        .filter(|n| n.file_path == hop.file)
        .collect();
    if same_file.len() == 1 {
        settle("ok", Some(same_file[0]), None);
        return Ok(out);
    }
    if candidates.len() == 1 {
        let node = &candidates[0];
        let from = if hop.file.is_empty() {
            "an unrecorded file"
        } else {
            hop.file.as_str()
        };
        settle(
            "moved",
            Some(node),
            Some(format!("moved from {from} to {}", node.file_path)),
        );
        return Ok(out);
    }
    // Several symbols carry the name and none is where it used to be: the best
    // guess is offered, labelled as one.
    let pick = same_file.first().copied().unwrap_or(&candidates[0]);
    settle(
        "ambiguous",
        Some(pick),
        Some(format!(
            "{} symbols now carry this name — showing the one in {}",
            candidates.len(),
            pick.file_path
        )),
    );
    Ok(out)
}

/// The longest CONSECUTIVE run of resolved hops, as the viewer's `t` param.
/// Never stitched across a hole; the run's first hop is always `start`.
pub fn encode_resolved_run(hops: &[Value]) -> Value {
    let resolved = |hop: &Value| hop.get("id").and_then(Value::as_str).is_some();
    let (mut best_start, mut best_len) = (0, 0);
    let mut start: Option<usize> = None;
    for i in 0..=hops.len() {
        if i < hops.len() && resolved(&hops[i]) {
            start.get_or_insert(i);
            continue;
        }
        if let Some(s) = start.take()
            && i - s > best_len
        {
            best_start = s;
            best_len = i - s;
        }
    }
    if best_len == 0 {
        return json!({ "encoded": Value::Null, "openFrom": 0, "openCount": 0, "openId": Value::Null });
    }
    let run = &hops[best_start..best_start + best_len];
    let encoded: Vec<String> = run
        .iter()
        .enumerate()
        .map(|(index, hop)| {
            let dir = if index == 0 {
                "s"
            } else {
                match hop.get("dir").and_then(Value::as_str) {
                    Some("up") => "u",
                    Some("down") => "d",
                    _ => "s",
                }
            };
            let id = hop.get("id").and_then(Value::as_str).unwrap_or("");
            format!("{dir}{}", utf8_percent_encode(id, URI_COMPONENT))
        })
        .collect();
    json!({
        "encoded": encoded.join(","),
        "openFrom": best_start + 1,
        "openCount": best_len,
        "openId": run.last().and_then(|h| h.get("id")).cloned().unwrap_or(Value::Null),
    })
}

fn resolve_trail(ctx: &Ctx<'_>, stored: &StoredTrail) -> ApiResult<Value> {
    let hops: Vec<Value> = stored
        .hops
        .iter()
        .map(|hop| resolve_hop(ctx, hop))
        .collect::<ApiResult<_>>()?;
    let run = encode_resolved_run(&hops);
    let resolved = hops
        .iter()
        .filter(|h| h.get("id").and_then(Value::as_str).is_some())
        .count();
    let intact = hops
        .iter()
        .all(|h| h.get("status").and_then(Value::as_str) == Some("ok"));
    let mut out = json!({
        "id": stored.id,
        "name": stored.name,
        "note": stored.note,
        "author": stored.author,
        "createdAt": stored.created_at,
        "updatedAt": stored.updated_at,
        "hops": hops,
        "resolved": resolved,
        "intact": intact,
    });
    if let (Some(target), Some(fields)) = (out.as_object_mut(), run.as_object()) {
        for (key, value) in fields {
            target.insert(key.clone(), value.clone());
        }
    }
    Ok(out)
}

/// `GET /api/trails`: every saved trail, re-resolved.
pub fn build_list(ctx: &Ctx<'_>) -> ApiResult<Value> {
    let (trails, skipped) = list_stored_trails(ctx)?;
    let bounded = trails.len() >= MAX_TRAILS;
    let resolved: Vec<Value> = trails
        .iter()
        .map(|stored| resolve_trail(ctx, stored))
        .collect::<ApiResult<_>>()?;
    Ok(json!({
        "trails": resolved,
        "readOnly": ctx.state.read_only,
        "readOnlyReason": ctx.state.read_only_reason,
        "directory": trails_relative_dir(ctx),
        "skipped": skipped,
        "bounded": bounded,
    }))
}

/// The refusal of a write on a read-only viewer, with a hint naming the flags
/// that made it so: `--read-only`, `--auth none` (whose reason is its own
/// unless `--read-only` was given too), or both.
fn read_only_refusal(ctx: &Ctx<'_>) -> ApiError {
    let state = ctx.state;
    let directory = trails_relative_dir(ctx);
    let hint = if state.policy.auth != crate::Auth::ExplicitNone {
        format!("Restart without --read-only to let the viewer write trails into {directory}.")
    } else {
        let flags = if state.read_only_reason.as_deref() == Some(crate::READ_ONLY_REASON) {
            "--read-only and --auth none"
        } else {
            "--auth none"
        };
        format!(
            "Restart without {flags} to let the viewer write trails into {directory}; wherever \
             other machines can reach it, requests then need its token."
        )
    };
    ApiError::refused(state.read_only_reason.clone().unwrap_or_else(|| {
        "This viewer is running read-only, so trails cannot be saved.".to_string()
    }))
    .with_hint(hint)
}

/// A POST body as JSON, with upstream's refusals for an empty or malformed one.
pub fn parse_json_body(body: &[u8]) -> ApiResult<Value> {
    if body.is_empty() {
        return Err(ApiError::bad_request("That request needs a JSON body."));
    }
    serde_json::from_str(&String::from_utf8_lossy(body))
        .map_err(|_| ApiError::bad_request("That request body is not valid JSON."))
}

struct SaveRequest {
    name: String,
    note: String,
    hops: Vec<(String, Option<String>)>,
}

fn parse_save_request(body: &Value) -> ApiResult<SaveRequest> {
    let Some(value) = body.as_object() else {
        return Err(ApiError::bad_request(
            "A trail is saved from a JSON object: { name, hops }.",
        ));
    };
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .map(|n| n.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    if name.is_empty() {
        return Err(ApiError::bad_request("A saved trail needs a name."));
    }
    if utf16_len(&name) > MAX_TRAIL_NAME {
        return Err(ApiError::bad_request(format!(
            "That name is too long (max {MAX_TRAIL_NAME} characters)."
        )));
    }
    let note = value
        .get("note")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    if utf16_len(&note) > MAX_TRAIL_NOTE {
        return Err(ApiError::bad_request(format!(
            "That note is too long (max {MAX_TRAIL_NOTE} characters)."
        )));
    }
    let entries = match value.get("hops").and_then(Value::as_array) {
        Some(entries) if !entries.is_empty() => entries,
        _ => {
            return Err(ApiError::bad_request(
                "A saved trail needs at least one hop.",
            ));
        }
    };
    if entries.len() > MAX_TRAIL_HOPS {
        return Err(ApiError::bad_request(format!(
            "A saved trail can hold at most {MAX_TRAIL_HOPS} hops."
        )));
    }
    let mut hops = Vec::new();
    for entry in entries {
        let Some(hop) = entry.as_object() else {
            return Err(ApiError::bad_request("Each hop is { dir, id }."));
        };
        let id = match hop.get("id").and_then(Value::as_str) {
            Some(id) if !id.is_empty() => id.to_string(),
            _ => return Err(ApiError::bad_request("Each hop needs an id.")),
        };
        hops.push((
            id,
            hop.get("dir").and_then(Value::as_str).map(str::to_string),
        ));
    }
    Ok(SaveRequest { name, note, hops })
}

/// This viewer's trail writes, one at a time: a save or a delete holds this
/// from the listing to the answer, so a save that arrives with another sees
/// the file the other wrote before it chooses an id. A poisoned lock (a write
/// that panicked) is an internal error, not a panic. Two viewer processes do
/// not share it.
fn hold_trail_writes<'s>(ctx: &Ctx<'s>) -> ApiResult<std::sync::MutexGuard<'s, ()>> {
    ctx.state.trail_writes.lock().map_err(|_| {
        ApiError::internal(
            "An earlier trail save or delete in this viewer stopped partway, so it writes no more trails.",
        )
        .with_hint("Restart codegraph ui to save and delete trails again.")
    })
}

/// `POST /api/trails`. The client sends ids and directions only; every hop's
/// name, kind, file and line is read from the index here, so a trail is always
/// a claim the index can re-check. A save under the name of a trail the list
/// reads replaces it, keeping its `createdAt`. Any other save tries the ids
/// its name slugs to (`unlisted_save_target`): it replaces a trail of its
/// name the list did not reach, or takes an id no entry in the directory
/// holds (`trail_file_ids`), and fails when the directory cannot be listed.
/// Saves and deletes in one viewer run one at a time ([`hold_trail_writes`]).
pub fn save(ctx: &Ctx<'_>, body: &[u8]) -> ApiResult<Value> {
    let value = parse_json_body(body)?;
    if ctx.state.read_only {
        return Err(read_only_refusal(ctx));
    }
    let request = parse_save_request(&value)?;
    let mut hops: Vec<StoredHop> = Vec::new();
    for (index, (id, dir)) in request.hops.iter().enumerate() {
        let Some(node) = ctx.store.node_by_id(id)? else {
            return Err(ApiError::bad_request(format!("Hop {} is not in the index: {id}", index + 1)).with_hint(
                "Trails are saved from symbols the index holds. Reload the page and walk the trail again.",
            ));
        };
        let wire = to_node_ref(&node);
        hops.push(StoredHop {
            dir: match dir.as_deref() {
                Some("up") => "up",
                Some("down") => "down",
                _ => "start",
            }
            .to_string(),
            name: wire.name,
            qualified_name: wire.qualified_name,
            kind: wire.kind.to_string(),
            file: wire.file,
            line: wire.line,
            id: wire.id,
        });
    }
    // The first hop is where the walk began, whatever the client called it.
    if let Some(first) = hops.first_mut() {
        first.dir = "start".to_string();
    }

    let author = trail_author(ctx);
    let _writing = hold_trail_writes(ctx)?;
    let (existing, _) = list_stored_trails(ctx)?;
    let (id, same_name) = match existing.into_iter().find(|t| t.name == request.name) {
        Some(trail) => (trail.id.clone(), Some(trail)),
        None => {
            let ids = trail_file_ids(ctx)?;
            let dir = trails_directory(ctx)?;
            unlisted_save_target(&slugify(&request.name), &request.name, &ids, |id| {
                read_trail_file(&dir.join(format!("{id}.json")), id)
            })?
        }
    };
    let now = iso_timestamp(SystemTime::now());
    let created_at = same_name
        .as_ref()
        .map(|t| t.created_at.clone())
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| now.clone());
    write_stored_trail(
        ctx,
        &StoredTrail {
            version: TRAIL_FORMAT_VERSION.into(),
            id: id.clone(),
            name: request.name,
            note: request.note,
            author,
            created_at,
            updated_at: now,
            hops,
        },
    )?;
    let mut out = build_list(ctx)?;
    out["saved"] = json!(id);
    out["replaced"] = json!(same_name.is_some());
    Ok(out)
}

/// `DELETE /api/trails/<id>`.
pub fn delete(ctx: &Ctx<'_>, id: &str) -> ApiResult<Value> {
    if ctx.state.read_only {
        return Err(read_only_refusal(ctx));
    }
    let _writing = hold_trail_writes(ctx)?;
    if !delete_stored_trail(ctx, id)? {
        return Err(ApiError::not_found(
            format!("There is no saved trail called \"{id}\"."),
            None,
        ));
    }
    let mut out = build_list(ctx)?;
    out["deleted"] = json!(id);
    Ok(out)
}

/* ---------------------------------------------------------------- author -- */

/// Who to record as the author: git's `user.name` in the project, else the OS
/// user. Read once per server — `git config` is a subprocess — and never sent
/// anywhere: it goes into a file inside the user's own index directory.
fn trail_author(ctx: &Ctx<'_>) -> String {
    ctx.state
        .trail_author
        .get_or_init(|| {
            git_user_name(ctx.project_root())
                .or_else(os_user_name)
                .unwrap_or_default()
        })
        .clone()
}

/// The variables that point git at a repository other than the one `cwd` is
/// in (a hook exports them); the project's own configuration should answer.
const GIT_LOCATION_VARS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_PREFIX",
];

fn git_user_name(project_root: &Path) -> Option<String> {
    let mut command = Command::new("git");
    command
        .args(["config", "user.name"])
        .current_dir(project_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for var in GIT_LOCATION_VARS {
        command.env_remove(var);
    }
    codegraph_watch::hide_console_window(&mut command);
    let mut child = command.spawn().ok()?;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return None,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    let name = out.trim();
    (!name.is_empty()).then(|| slice_utf16(name, MAX_AUTHOR))
}

fn os_user_name() -> Option<String> {
    ["USER", "LOGNAME", "USERNAME"]
        .iter()
        .filter_map(|var| std::env::var(var).ok())
        .map(|name| name.trim().to_string())
        .find(|name| !name.is_empty())
        .map(|name| slice_utf16(&name, MAX_AUTHOR))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trail_ids_are_slugs() {
        assert!(is_trail_id("how-a-request-is-served"));
        assert!(is_trail_id("a"));
        assert!(!is_trail_id("-a"));
        assert!(!is_trail_id("A"));
        assert!(!is_trail_id("a.json"));
        assert!(!is_trail_id("../x"));
        assert!(!is_trail_id(""));
        assert!(!is_trail_id(&"a".repeat(81)));
        assert!(is_trail_id(&"a".repeat(80)));
    }

    #[test]
    fn names_slugify_like_upstream() {
        assert_eq!(
            slugify("Read a file with these lines"),
            "read-a-file-with-these-lines"
        );
        assert_eq!(slugify("  --Hello, World!--  "), "hello-world");
        assert_eq!(slugify("请求如何被处理"), "trail");
        assert_eq!(slugify(&format!("{}-tail", "a".repeat(59))), "a".repeat(59));
        assert_eq!(slugify("x1 2y"), "x1-2y");
    }

    #[test]
    fn a_trail_file_is_revalidated_on_read() {
        let text = r#"{"version":1,"id":"other","name":"Tour","hops":[{"dir":"down","name":"run","line":12.7},{"qualifiedName":"a::b"}],"createdAt":"2026-01-01T00:00:00.000Z"}"#;
        let trail = parse_trail("tour", text).expect("a trail");
        assert_eq!(trail.id, "tour");
        assert_eq!(trail.updated_at, "2026-01-01T00:00:00.000Z");
        assert_eq!(trail.hops[0].dir, "down");
        assert_eq!(trail.hops[0].qualified_name, "run");
        assert_eq!(trail.hops[0].line, 12);
        assert_eq!(trail.hops[1].dir, "start");
        assert_eq!(trail.hops[1].name, "a::b");
        assert!(parse_trail("x", r#"{"name":"","hops":[{"name":"a"}]}"#).is_none());
        assert!(parse_trail("x", r#"{"name":"n","hops":[]}"#).is_none());
        assert!(parse_trail("x", r#"{"name":"n","hops":[{"kind":"function"}]}"#).is_none());
        assert!(parse_trail("x", "not json").is_none());
    }

    /// Upstream `a565f215`: a declared format version other than the one
    /// this build writes is not guessed at; no `version` at all is the
    /// current format, and a number is read as JavaScript reads it.
    #[test]
    fn a_trail_is_read_only_in_the_format_this_build_writes() {
        let trail = |version: &str| {
            format!(r#"{{{version}"name":"Tour","hops":[{{"qualifiedName":"a::b"}}]}}"#)
        };
        for accepted in ["", r#""version":1,"#, r#""version":1.0,"#] {
            assert!(parse_trail("t", &trail(accepted)).is_some(), "{accepted}");
        }
        for refused in [
            r#""version":2,"#,
            r#""version":0,"#,
            r#""version":1.5,"#,
            r#""version":"1","#,
            r#""version":null,"#,
        ] {
            assert!(parse_trail("t", &trail(refused)).is_none(), "{refused}");
        }
    }

    /// Each save draws its own temp name: the target's name, the pid, then
    /// 16 hex digits that differ from one name to the next.
    #[test]
    fn a_temp_name_carries_the_pid_and_a_random_part() {
        let target = Path::new("trails").join("tour.json");
        let prefix = format!("tour.json.{}.", std::process::id());
        let names: Vec<String> = (0..2)
            .map(|_| {
                let name = temp_name(&target);
                assert_eq!(name.parent(), target.parent());
                name.file_name().unwrap().to_string_lossy().into_owned()
            })
            .collect();
        for name in &names {
            let random = name
                .strip_prefix(&prefix)
                .and_then(|rest| rest.strip_suffix(".tmp"))
                .unwrap_or_else(|| panic!("{name}"));
            assert!(
                random.len() == 16 && random.bytes().all(|b| b.is_ascii_hexdigit()),
                "{name}"
            );
        }
        assert_ne!(names[0], names[1]);
    }

    /// What a save may find at a temp name it drew: a file another save
    /// holds, and on Unix a directory, a link and a dangling link the
    /// repository put there.
    fn taken_names(dir: &Path) -> Vec<PathBuf> {
        let file = dir.join("file.tmp");
        std::fs::write(&file, "OTHER\n").unwrap();
        #[cfg(unix)]
        {
            let directory = dir.join("directory.tmp");
            std::fs::create_dir(&directory).unwrap();
            std::fs::write(dir.join("sentinel"), "SENTINEL\n").unwrap();
            let link = dir.join("link.tmp");
            std::os::unix::fs::symlink(dir.join("sentinel"), &link).unwrap();
            let dangling = dir.join("dangling.tmp");
            std::os::unix::fs::symlink(dir.join("missing"), &dangling).unwrap();
            vec![file, directory, link, dangling]
        }
        #[cfg(not(unix))]
        {
            let more: Vec<PathBuf> = (1..4)
                .map(|n| {
                    let path = dir.join(format!("file{n}.tmp"));
                    std::fs::write(&path, "OTHER\n").unwrap();
                    path
                })
                .collect();
            std::iter::once(file).chain(more).collect()
        }
    }

    /// Every entry [`taken_names`] planted is as it was.
    fn assert_untouched(dir: &Path) {
        assert_eq!(
            std::fs::read_to_string(dir.join("file.tmp")).unwrap(),
            "OTHER\n"
        );
        #[cfg(unix)]
        {
            assert!(dir.join("directory.tmp").is_dir());
            assert_eq!(
                std::fs::read_link(dir.join("link.tmp")).unwrap(),
                dir.join("sentinel")
            );
            assert_eq!(
                std::fs::read_to_string(dir.join("sentinel")).unwrap(),
                "SENTINEL\n"
            );
            assert_eq!(
                std::fs::read_link(dir.join("dangling.tmp")).unwrap(),
                dir.join("missing")
            );
            assert!(
                !dir.join("missing").exists(),
                "the dangling link was followed"
            );
        }
    }

    /// A taken name is passed over and left as it is, three times over;
    /// the fourth name the save draws is its last.
    #[test]
    fn a_taken_temp_name_is_passed_over_three_times_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let taken = taken_names(dir.path());
        assert_eq!(taken.len(), 4);
        let free = dir.path().join("free.tmp");

        let mut names = taken[..3].iter().cloned().chain([free.clone()]);
        let (temp, file) = create_temp_file(|| names.next().expect("asked for a fifth name"))
            .expect("the fourth name is free");
        drop(file);
        assert_eq!(temp, free);
        let created = std::fs::symlink_metadata(&free).unwrap();
        assert!(created.is_file() && created.len() == 0);
        assert_untouched(dir.path());

        let mut names = taken.iter().cloned().chain([dir.path().join("never.tmp")]);
        let err = create_temp_file(|| names.next().expect("asked for a sixth name"))
            .expect_err("four taken names are the end of it");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(
            !dir.path().join("never.tmp").exists(),
            "a fifth name was tried"
        );
        assert_untouched(dir.path());
    }

    #[test]
    fn unique_ids_step_aside_for_other_names_only() {
        let taken: HashSet<String> = ["tour".to_string(), "tour-2".to_string()]
            .into_iter()
            .collect();
        assert_eq!(unique_trail_id("tour", &taken).unwrap(), "tour-3");
        assert_eq!(unique_trail_id("fresh", &taken).unwrap(), "fresh");
    }

    fn sorted(ids: &HashSet<String>) -> Vec<&str> {
        let mut out: Vec<&str> = ids.iter().map(String::as_str).collect();
        out.sort_unstable();
        out
    }

    /// An entry holds the id its name reads as once lowercased, so a name in
    /// another case holds it too; only a name that already was `<id>.json`,
    /// one the list reads, is exact.
    #[test]
    fn a_trail_file_name_in_another_case_holds_its_id_but_is_not_exact() {
        let names = [
            "tour.json",
            "Tour-2.json",
            "tour-3.JSON",
            "TOUR-4.Json",
            "Bad Name.json",
            "notes.txt",
            "tour.json.12.0123456789abcdef.tmp",
        ];
        let ids = trail_ids_of(names.map(|name| Ok(OsString::from(name)))).unwrap();
        assert_eq!(sorted(&ids.exact), ["tour"]);
        assert_eq!(sorted(&ids.held), ["tour", "tour-2", "tour-3", "tour-4"]);
    }

    /// A letter that lowercases to itself can still capitalise to an ASCII
    /// one: the long s (U+017F) to `S`, the dotless i (U+0131) to `I`. A
    /// volume that compares names by their capitals or by their folded case
    /// may take such a name for the ASCII one, so it holds that id too,
    /// though it is never exact.
    #[test]
    fn a_name_that_capitalises_like_a_trail_file_holds_its_id() {
        for (name, id) in [("\u{17f}.json", "s"), ("\u{131}.json", "i")] {
            let ids = trail_ids_of([Ok(OsString::from(name))]).unwrap();
            assert_eq!(sorted(&ids.held), [id], "{name}");
            assert!(ids.exact.is_empty(), "{name}");
        }
    }

    /// The capital sharp s (U+1E9E) lowercases to `ß` and capitalises to
    /// itself, so the name read lowercased, or uppercased and then
    /// lowercased, still holds a `ß`; only `ß` capitalises to `SS`. A volume
    /// that compares names by their folded case (APFS) takes `ẞ` for `ss`, so
    /// a name with it holds the id spelled with `ss` too, though it is never
    /// exact.
    #[test]
    fn a_capital_sharp_s_holds_the_id_spelled_with_ss() {
        for (name, id) in [("se\u{1e9e}ion.json", "session"), ("\u{1e9e}.json", "ss")] {
            assert!(is_trail_id(id), "{id}");
            let ids = trail_ids_of([Ok(OsString::from(name))]).unwrap();
            assert_eq!(sorted(&ids.held), [id], "{name}");
            assert!(ids.exact.is_empty(), "{name}");
        }
    }

    /// An entry the directory listing could not read fails the ids: which
    /// ids are free is then unknown.
    #[test]
    fn an_entry_that_cannot_be_read_fails_the_trail_ids() {
        let names = [
            Ok(OsString::from("a.json")),
            Err(std::io::Error::other("unreadable entry")),
            Ok(OsString::from("b.json")),
        ];
        let err = trail_ids_of(names).expect_err("an entry error is the answer");
        assert_eq!(err.to_string(), "unreadable entry");
    }

    /// A trail named `name` as its file `<id>.json` would read.
    fn stored(id: &str, name: &str) -> StoredTrail {
        parse_trail(
            id,
            &format!(r#"{{"name":"{name}","hops":[{{"qualifiedName":"a::b"}}]}}"#),
        )
        .unwrap()
    }

    fn file_ids(exact: &[&str], variants: &[&str]) -> TrailFileIds {
        TrailFileIds {
            exact: exact.iter().map(|id| id.to_string()).collect(),
            held: exact
                .iter()
                .chain(variants)
                .map(|id| id.to_string())
                .collect(),
        }
    }

    /// Where a save of "Tour" goes when no listed trail has the name, and
    /// which trail it replaces, if any.
    fn target(
        ids: &TrailFileIds,
        read: impl FnMut(&str) -> Option<StoredTrail>,
    ) -> (String, Option<String>) {
        let (id, trail) = unlisted_save_target("tour", "Tour", ids, read).unwrap();
        (id, trail.map(|t| t.id))
    }

    /// The ids are tried in order: a free one takes a new trail, an exact
    /// `<id>.json` that reads as a trail of the name is replaced, and the rest
    /// are passed over, a name in another case even where the volume opens
    /// it as `<id>.json`, as one that ignores case does.
    #[test]
    fn an_unlisted_save_replaces_only_an_exact_trail_of_its_name() {
        let tour = |id: &str| Some(stored(id, "Tour"));
        let fresh = |id: &str| (id.to_string(), None);
        let replaced = |id: &str| (id.to_string(), Some(id.to_string()));
        assert_eq!(target(&file_ids(&[], &[]), tour), fresh("tour"));
        assert_eq!(target(&file_ids(&["tour"], &[]), tour), replaced("tour"));
        assert_eq!(target(&file_ids(&[], &["tour"]), tour), fresh("tour-2"));
        assert_eq!(
            target(&file_ids(&["tour-2"], &["tour"]), tour),
            replaced("tour-2")
        );
        let other_then_none_then_tour = |id: &str| match id {
            "tour" => Some(stored(id, "Other")),
            "tour-2" => None,
            _ => Some(stored(id, "Tour")),
        };
        assert_eq!(
            target(
                &file_ids(&["tour", "tour-2", "tour-3"], &[]),
                other_then_none_then_tour
            ),
            replaced("tour-3")
        );
        // A free id before a trail of the name: the free one.
        assert_eq!(
            target(
                &file_ids(&["tour", "tour-3"], &[]),
                other_then_none_then_tour
            ),
            fresh("tour-2")
        );
        let every: Vec<String> = trail_id_candidates("tour").collect();
        assert_eq!(every.len(), 999);
        let all = TrailFileIds {
            exact: every.iter().cloned().collect(),
            held: every.iter().cloned().collect(),
        };
        let err = unlisted_save_target("tour", "Tour", &all, |id| Some(stored(id, "Other")))
            .expect_err("every id held by another name");
        assert!(
            err.message.contains("named like \"tour\""),
            "{}",
            err.message
        );
    }

    #[test]
    fn the_run_is_consecutive_and_starts_at_start() {
        let hop = |id: Option<&str>, dir: &str| json!({ "id": id, "dir": dir });
        let hops = vec![
            hop(Some("a"), "start"),
            hop(None, "down"),
            hop(Some("b c"), "up"),
            hop(Some("d/e"), "down"),
        ];
        let run = encode_resolved_run(&hops);
        assert_eq!(run["encoded"], "sb%20c,dd%2Fe");
        assert_eq!(run["openFrom"], 3);
        assert_eq!(run["openCount"], 2);
        assert_eq!(run["openId"], "d/e");
        let none = encode_resolved_run(&[hop(None, "start")]);
        assert_eq!(none["encoded"], Value::Null);
    }

    #[test]
    fn timestamps_match_to_iso_string() {
        let at = UNIX_EPOCH + Duration::from_millis(1_790_000_000_123);
        assert_eq!(iso_timestamp(at), "2026-09-21T14:13:20.123Z");
        assert_eq!(iso_timestamp(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        let leap = UNIX_EPOCH + Duration::from_secs(951_782_400); // 2000-02-29
        assert_eq!(iso_timestamp(leap), "2000-02-29T00:00:00.000Z");
    }
}
