//! Bounded, local-only media and filesystem metadata extraction for Workshop items.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_SCENE_JSON_BYTES: u64 = 4 * 1024 * 1024;
const MAX_PKGV_ENTRIES: u32 = 100_000;
const MAX_PKGV_NAME_BYTES: u32 = 65_536;
const MAX_PKGV_TABLE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_MP4_BOXES_PER_LEVEL: usize = 256;
const MAX_TREE_ENTRIES: usize = 100_000;
const MAX_TREE_DEPTH: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Resolution {
    Fixed {
        width: u32,
        height: u32,
    },
    Dynamic,
    #[default]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TreeStats {
    pub size: u64,
    pub updated: Option<i64>,
    pub added: Option<i64>,
}

/// Opens a regular file inside `root` by relative path without following any
/// symlink component (including intermediate directories) or blocking on FIFOs.
pub fn open_contained_file(root: &Path, rel: &str) -> Result<fs::File> {
    let parts = split_safe_rel_path(rel)?;
    open_contained_components(root, &parts)
}

fn split_safe_rel_path(rel: &str) -> Result<Vec<String>> {
    ensure!(
        !rel.is_empty() && !rel.contains('\0'),
        "empty or NUL-containing relative path"
    );
    ensure!(
        !rel.starts_with('/') && !rel.starts_with('\\'),
        "absolute path is not allowed"
    );
    // Reject Windows drive-letter prefixes such as "C:foo".
    if rel.as_bytes().get(1) == Some(&b':') {
        anyhow::bail!("drive-prefixed path is not allowed");
    }
    let mut parts = Vec::new();
    for segment in rel.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        ensure!(segment != "..", "parent directory traversal is not allowed");
        parts.push(segment.to_owned());
    }
    ensure!(!parts.is_empty(), "empty relative path");
    Ok(parts)
}

#[cfg(unix)]
fn open_contained_components(root: &Path, parts: &[String]) -> Result<fs::File> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    let root_c = CString::new(root.as_os_str().as_bytes()).context("invalid root path")?;
    let root_fd = unsafe {
        libc::open(
            root_c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if root_fd < 0 {
        return Err(std::io::Error::last_os_error()).context("open item root");
    }
    let mut dir_fd = unsafe { OwnedFd::from_raw_fd(root_fd) };

    for segment in &parts[..parts.len() - 1] {
        let seg_c = CString::new(segment.as_str()).context("invalid path segment")?;
        let next = unsafe {
            libc::openat(
                dir_fd.as_raw_fd(),
                seg_c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if next < 0 {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("open directory segment {segment}"));
        }
        dir_fd = unsafe { OwnedFd::from_raw_fd(next) };
    }

    let leaf = &parts[parts.len() - 1];
    let leaf_c = CString::new(leaf.as_str()).context("invalid file name")?;
    let file_fd = unsafe {
        libc::openat(
            dir_fd.as_raw_fd(),
            leaf_c.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if file_fd < 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| format!("open {leaf}"));
    }
    let file = fs::File::from(unsafe { OwnedFd::from_raw_fd(file_fd) });
    ensure!(file.metadata()?.is_file(), "target must be a regular file");
    Ok(file)
}

#[cfg(not(unix))]
fn open_contained_components(root: &Path, parts: &[String]) -> Result<fs::File> {
    let canon_root = root.canonicalize()?;
    let mut path = root.to_path_buf();
    for segment in parts {
        path.push(segment);
    }
    let canon = path.canonicalize()?;
    ensure!(canon.starts_with(&canon_root), "path escapes item root");
    let file = fs::File::open(&canon)?;
    ensure!(file.metadata()?.is_file(), "target must be a regular file");
    Ok(file)
}

/// The SceneScript cursor events Wallpaper Engine documents.
pub const CURSOR_EVENTS: &[&str] = &[
    "cursorDown",
    "cursorUp",
    "cursorClick",
    "cursorMove",
    "cursorEnter",
    "cursorLeave",
];

/// What a wallpaper's local files say about how it renders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Probe {
    pub resolution: Resolution,
    pub pointer: Pointer,
}

/// How a scene's scripts use the pointer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pointer {
    /// A script exports a cursor event handler.
    pub handlers: bool,
    /// A script reads `input.cursorLeftDown`, the button state.
    pub button: bool,
}

/// Probes local files only, reading a scene's `scene.json` once.
pub fn probe(root: &Path, kind: &str, entry_file: Option<&str>) -> Probe {
    if !kind.eq_ignore_ascii_case("scene") {
        return Probe {
            resolution: probe_resolution(root, kind, entry_file),
            pointer: Pointer::default(),
        };
    }
    let scene = read_scene_json(root, entry_file);
    Probe {
        resolution: scene
            .as_deref()
            .and_then(|scene| parse_scene_json_resolution(scene).ok())
            .unwrap_or(Resolution::Unknown),
        pointer: scene.as_deref().map(scene_pointer).unwrap_or_default(),
    }
}

/// How the scene's `script` values use the pointer, ignoring their comments
/// and string literals.
pub fn scene_pointer(raw: &[u8]) -> Pointer {
    let mut pointer = Pointer::default();
    // Most scenes never mention the cursor; skip parsing them again.
    if !raw.windows(6).any(|window| window == b"cursor") {
        return pointer;
    }
    let bytes = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
    let Ok(doc) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return pointer;
    };
    let mut values = vec![&doc];
    while let Some(value) = values.pop() {
        match value {
            serde_json::Value::Object(fields) => {
                for (key, value) in fields {
                    if key.eq_ignore_ascii_case("script")
                        && let Some(source) = value.as_str()
                    {
                        let code = code_only(source);
                        pointer.handlers |= exports_cursor_handler(&code);
                        pointer.button |= reads_cursor_button(&code);
                    }
                    values.push(value);
                }
            }
            serde_json::Value::Array(items) => values.extend(items),
            _ => {}
        }
    }
    pointer
}

/// `source` with comments and string literals blanked, keeping line breaks.
/// Template literals are blanked whole, `${…}` included. Regex literals are
/// read as code.
fn code_only(source: &str) -> String {
    let mut code = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        code.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut star = false;
                for c in chars.by_ref() {
                    if star && c == '/' {
                        break;
                    }
                    star = c == '*';
                }
                code.push(' ');
            }
            '\'' | '"' | '`' => {
                while let Some(next) = chars.next() {
                    if next == '\\' {
                        chars.next();
                    } else if next == c {
                        break;
                    } else if next == '\n' && c != '`' {
                        // Only template literals span lines, so a stray
                        // quote, as in a regex, spoils one line at most.
                        code.push('\n');
                        break;
                    }
                }
                code.push(' ');
            }
            _ => code.push(c),
        }
    }
    code
}

fn joins_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// `text` without a trailing whole `word`.
fn strip_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let rest = text.strip_suffix(word)?;
    (!rest.chars().next_back().is_some_and(joins_word)).then_some(rest)
}

/// Matches `export function <event>(` with any whitespace between tokens.
fn exports_cursor_handler(code: &str) -> bool {
    CURSOR_EVENTS.iter().any(|event| {
        code.match_indices(event).any(|(at, _)| {
            let before = &code[..at];
            code[at + event.len()..].trim_start().starts_with('(')
                && before.ends_with(char::is_whitespace)
                && strip_word(before.trim_end(), "function")
                    .filter(|rest| rest.ends_with(char::is_whitespace))
                    .and_then(|rest| strip_word(rest.trim_end(), "export"))
                    .is_some()
        })
    })
}

/// Matches a `.cursorLeftDown` property read.
fn reads_cursor_button(code: &str) -> bool {
    const BUTTON: &str = "cursorLeftDown";
    code.match_indices(BUTTON).any(|(at, _)| {
        !code[at + BUTTON.len()..].starts_with(joins_word) && code[..at].trim_end().ends_with('.')
    })
}

/// Probes wallpaper resolution from local files only. Any failure returns `Resolution::Unknown`.
pub fn probe_resolution(root: &Path, kind: &str, entry_file: Option<&str>) -> Resolution {
    match kind.to_ascii_lowercase().as_str() {
        "web" | "application" => Resolution::Dynamic,
        "scene" => probe_scene_resolution(root, entry_file).unwrap_or(Resolution::Unknown),
        "video" => probe_video_resolution(root, entry_file).unwrap_or(Resolution::Unknown),
        _ => Resolution::Unknown,
    }
}

fn probe_scene_resolution(root: &Path, entry_file: Option<&str>) -> Result<Resolution> {
    match read_scene_json(root, entry_file) {
        Some(scene) => parse_scene_json_resolution(&scene),
        None => Ok(Resolution::Unknown),
    }
}

/// The scene's `scene.json`, from the declared package, `scene.pkg` or the
/// declared file, in that order.
fn read_scene_json(root: &Path, entry_file: Option<&str>) -> Option<Vec<u8>> {
    let entry_trimmed = entry_file.map(str::trim).filter(|s| !s.is_empty());
    let is_pkg_entry = entry_trimmed.is_some_and(|f| f.to_ascii_lowercase().ends_with(".pkg"));
    let pkg_target = match entry_trimmed {
        Some(f) if !is_pkg_entry => f,
        _ => "scene.json",
    };

    if is_pkg_entry
        && let Some(pkg_name) = entry_trimmed
        && !pkg_name.eq_ignore_ascii_case("scene.pkg")
        && let Ok(mut pkg) = open_contained_file(root, pkg_name)
        && let Ok(bytes) = read_pkgv_entry(&mut pkg, pkg_target)
    {
        return Some(bytes);
    }

    if let Ok(mut pkg) = open_contained_file(root, "scene.pkg")
        && let Ok(bytes) = read_pkgv_entry(&mut pkg, pkg_target)
    {
        return Some(bytes);
    }

    if let Some(file_name) = entry_trimmed
        && !is_pkg_entry
        && let Ok(file) = open_contained_file(root, file_name)
    {
        return read_bounded(file, MAX_SCENE_JSON_BYTES).ok();
    }

    None
}

fn read_bounded(file: fs::File, max_bytes: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= max_bytes, "file exceeds size limit");
    Ok(bytes)
}

fn normalize_pkg_path(path: &str) -> String {
    path.replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_ascii_lowercase()
}

/// Streams a PKGV table in O(1) memory, returning the bytes of `target_entry` if found.
pub fn read_pkgv_entry<R: Read + Seek>(reader: &mut R, target_entry: &str) -> Result<Vec<u8>> {
    let entry = pkgv_entry_range(reader, target_entry)?;
    let length = entry.end - entry.start;
    ensure!(length <= MAX_SCENE_JSON_BYTES, "PKGV entry too large");
    reader.seek(SeekFrom::Start(entry.start))?;
    let mut data = vec![0u8; length as usize];
    reader.read_exact(&mut data)?;
    Ok(data)
}

pub(crate) fn pkgv_entry_range<R: Read + Seek>(
    reader: &mut R,
    target_entry: &str,
) -> Result<std::ops::Range<u64>> {
    let file_len = reader.seek(SeekFrom::End(0))?;
    reader.seek(SeekFrom::Start(0))?;

    let mut table_bytes_read: u64 = 0;
    let read_u32 = |r: &mut R, budget: &mut u64| -> Result<u32> {
        *budget = budget
            .checked_add(4)
            .filter(|b| *b <= MAX_PKGV_TABLE_BYTES)
            .context("PKGV table exceeds byte limit")?;
        let mut buf = [0u8; 4];
        r.read_exact(&mut buf)?;
        Ok(u32::from_le_bytes(buf))
    };
    let read_bytes = |r: &mut R, budget: &mut u64| -> Result<Vec<u8>> {
        let len = read_u32(r, budget)?;
        ensure!(len <= MAX_PKGV_NAME_BYTES, "oversized PKGV string");
        *budget = budget
            .checked_add(u64::from(len))
            .filter(|b| *b <= MAX_PKGV_TABLE_BYTES)
            .context("PKGV table exceeds byte limit")?;
        let mut buf = vec![0u8; len as usize];
        r.read_exact(&mut buf)?;
        Ok(buf)
    };

    let version_bytes = read_bytes(reader, &mut table_bytes_read)?;
    let version = std::str::from_utf8(&version_bytes).context("non-UTF-8 PKGV version")?;
    ensure!(
        version.len() == 8
            && version.starts_with("PKGV00")
            && version.as_bytes()[6..].iter().all(u8::is_ascii_digit),
        "unknown PKGV version"
    );

    let count = read_u32(reader, &mut table_bytes_read)?;
    ensure!(count <= MAX_PKGV_ENTRIES, "oversized PKGV table");

    let target_norm = normalize_pkg_path(target_entry);
    let mut matched: Option<(u64, u64)> = None;

    for _ in 0..count {
        let raw_name = read_bytes(reader, &mut table_bytes_read)?;
        let name = String::from_utf8_lossy(&raw_name);
        let offset = u64::from(read_u32(reader, &mut table_bytes_read)?);
        let length = u64::from(read_u32(reader, &mut table_bytes_read)?);
        if matched.is_none() && normalize_pkg_path(&name) == target_norm {
            matched = Some((offset, length));
        }
    }

    let base = reader.stream_position()?;
    let (offset, length) = matched.context("entry not found in PKGV")?;
    let start = base.checked_add(offset).context("PKGV offset overflow")?;
    let end = start.checked_add(length).context("PKGV end overflow")?;
    ensure!(end <= file_len, "PKGV entry extends past EOF");

    Ok(start..end)
}

#[derive(Deserialize)]
struct SceneDoc {
    general: Option<SceneGeneral>,
}

#[derive(Deserialize)]
struct SceneGeneral {
    orthogonalprojection: Option<OrthoProjection>,
}

#[derive(Deserialize)]
struct OrthoProjection {
    width: Option<f64>,
    height: Option<f64>,
    auto: Option<bool>,
}

pub fn parse_scene_json_resolution(raw: &[u8]) -> Result<Resolution> {
    // Windows-authored Wallpaper Engine scene.json files frequently begin with a UTF-8 BOM.
    let bytes = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
    let doc: SceneDoc = serde_json::from_slice(bytes)?;
    let Some(ortho) = doc.general.and_then(|g| g.orthogonalprojection) else {
        return Ok(Resolution::Unknown);
    };
    if ortho.auto == Some(true) {
        return Ok(Resolution::Dynamic);
    }
    let (Some(w), Some(h)) = (ortho.width, ortho.height) else {
        return Ok(Resolution::Unknown);
    };
    if !w.is_finite() || !h.is_finite() || w < 1.0 || h < 1.0 || w > 65535.0 || h > 65535.0 {
        return Ok(Resolution::Unknown);
    }
    let width = w.round() as u32;
    let height = h.round() as u32;
    if width == 0 || height == 0 {
        return Ok(Resolution::Unknown);
    }
    Ok(Resolution::Fixed { width, height })
}

fn probe_video_resolution(root: &Path, entry_file: Option<&str>) -> Result<Resolution> {
    let Some(file_name) = entry_file.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(Resolution::Unknown);
    };
    let lower = file_name.to_ascii_lowercase();
    if !(lower.ends_with(".mp4") || lower.ends_with(".mov") || lower.ends_with(".m4v")) {
        return Ok(Resolution::Unknown);
    }
    let mut file = open_contained_file(root, file_name)?;
    parse_mp4_resolution(&mut file)
}

struct BoxHeader {
    kind: [u8; 4],
    payload_start: u64,
    end: u64,
    to_eof: bool,
}

fn next_box<R: Read + Seek>(
    reader: &mut R,
    pos: u64,
    parent_end: u64,
) -> Result<Option<BoxHeader>> {
    if pos >= parent_end || parent_end - pos < 8 {
        return Ok(None);
    }
    reader.seek(SeekFrom::Start(pos))?;
    let mut header = [0u8; 8];
    reader.read_exact(&mut header)?;
    let size32 = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
    let kind = [header[4], header[5], header[6], header[7]];
    let (payload_start, end, to_eof) = match size32 {
        0 => (pos + 8, parent_end, true),
        1 => {
            ensure!(parent_end - pos >= 16, "truncated 64-bit box header");
            let mut ext = [0u8; 8];
            reader.read_exact(&mut ext)?;
            let size64 = u64::from_be_bytes(ext);
            ensure!(size64 >= 16, "invalid 64-bit box size");
            let end = pos.checked_add(size64).context("box end overflow")?;
            ensure!(end <= parent_end, "box extends past parent");
            (pos + 16, end, false)
        }
        2..=7 => anyhow::bail!("invalid box size {size32}"),
        _ => {
            let end = pos
                .checked_add(u64::from(size32))
                .context("box end overflow")?;
            ensure!(end <= parent_end, "box extends past parent");
            (pos + 8, end, false)
        }
    };
    Ok(Some(BoxHeader {
        kind,
        payload_start,
        end,
        to_eof,
    }))
}

/// Walks ISO BMFF (`mp4`/`mov`/`m4v`) box headers with seeks (never reading `mdat`)
/// to read video dimensions from `moov/trak/tkhd`, respecting `mdia/hdlr == "vide"`
/// and 90°/270° display rotation matrices.
pub fn parse_mp4_resolution<R: Read + Seek>(reader: &mut R) -> Result<Resolution> {
    let file_len = reader.seek(SeekFrom::End(0))?;
    let mut pos = 0u64;
    for _ in 0..MAX_MP4_BOXES_PER_LEVEL {
        let Some(b) = next_box(reader, pos, file_len)? else {
            break;
        };
        if &b.kind == b"moov" {
            return parse_moov(reader, b.payload_start, b.end);
        }
        if b.to_eof || b.end <= pos {
            break;
        }
        pos = b.end;
    }
    Ok(Resolution::Unknown)
}

fn parse_moov<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Result<Resolution> {
    let mut pos = start;
    let mut fallback: Option<(u32, u32)> = None;
    for _ in 0..MAX_MP4_BOXES_PER_LEVEL {
        let Some(b) = next_box(reader, pos, end)? else {
            break;
        };
        if &b.kind == b"trak"
            && let Ok((is_video, dims)) = parse_trak(reader, b.payload_start, b.end)
            && let Some((w, h)) = dims
        {
            if is_video {
                return Ok(Resolution::Fixed {
                    width: w,
                    height: h,
                });
            }
            if fallback.is_none() {
                fallback = Some((w, h));
            }
        }
        if b.to_eof || b.end <= pos {
            break;
        }
        pos = b.end;
    }
    Ok(match fallback {
        Some((width, height)) => Resolution::Fixed { width, height },
        None => Resolution::Unknown,
    })
}

fn parse_trak<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
) -> Result<(bool, Option<(u32, u32)>)> {
    let mut pos = start;
    let mut dims = None;
    let mut is_video = false;
    for _ in 0..MAX_MP4_BOXES_PER_LEVEL {
        let Some(b) = next_box(reader, pos, end)? else {
            break;
        };
        if &b.kind == b"tkhd" && dims.is_none() {
            dims = parse_tkhd(reader, b.payload_start, b.end).ok().flatten();
        } else if &b.kind == b"mdia" && !is_video {
            is_video = parse_mdia_is_video(reader, b.payload_start, b.end).unwrap_or(false);
        }
        if b.to_eof || b.end <= pos {
            break;
        }
        pos = b.end;
    }
    Ok((is_video, dims))
}

fn parse_mdia_is_video<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Result<bool> {
    let mut pos = start;
    for _ in 0..MAX_MP4_BOXES_PER_LEVEL {
        let Some(b) = next_box(reader, pos, end)? else {
            break;
        };
        if &b.kind == b"hdlr" {
            let payload_len = b.end.saturating_sub(b.payload_start);
            if payload_len >= 12 {
                reader.seek(SeekFrom::Start(b.payload_start))?;
                let mut buf = [0u8; 12];
                reader.read_exact(&mut buf)?;
                return Ok(&buf[8..12] == b"vide");
            }
            return Ok(false);
        }
        if b.to_eof || b.end <= pos {
            break;
        }
        pos = b.end;
    }
    Ok(false)
}

fn parse_tkhd<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Result<Option<(u32, u32)>> {
    let payload_len = end.saturating_sub(start);
    if payload_len < 84 {
        return Ok(None);
    }
    reader.seek(SeekFrom::Start(start))?;
    let mut ver_flags = [0u8; 4];
    reader.read_exact(&mut ver_flags)?;
    let version = ver_flags[0];
    let (matrix_off, needed) = match version {
        0 => (40u64, 84u64),
        1 => (52u64, 96u64),
        _ => return Ok(None),
    };
    if payload_len < needed {
        return Ok(None);
    }
    reader.seek(SeekFrom::Start(start + matrix_off))?;
    // 36-byte display matrix + 4-byte width (16.16) + 4-byte height (16.16) = 44 bytes.
    let mut buf = [0u8; 44];
    reader.read_exact(&mut buf)?;
    let a = i32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let b = i32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
    let c = i32::from_be_bytes([buf[12], buf[13], buf[14], buf[15]]);
    let d = i32::from_be_bytes([buf[16], buf[17], buf[18], buf[19]]);
    let mut width = u32::from_be_bytes([buf[36], buf[37], buf[38], buf[39]]) >> 16;
    let mut height = u32::from_be_bytes([buf[40], buf[41], buf[42], buf[43]]) >> 16;
    if width == 0 || height == 0 {
        return Ok(None);
    }
    if a == 0 && d == 0 && b != 0 && c != 0 {
        std::mem::swap(&mut width, &mut height);
    }
    Ok(Some((width, height)))
}

fn system_time_to_epoch_secs(time: Option<SystemTime>) -> Option<i64> {
    let time = time?;
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).ok(),
        Err(e) => {
            let secs = e.duration().as_secs();
            let sub = e.duration().subsec_nanos();
            let rounded = if sub > 0 { secs.checked_add(1)? } else { secs };
            i64::try_from(rounded).ok().and_then(i64::checked_neg)
        }
    }
}

/// Computes total regular-file byte size, newest mtime, and directory birth time
/// via a bounded iterative `lstat` walk that never follows symlinks.
pub fn tree_stats(root: &Path) -> TreeStats {
    let Ok(root_meta) = fs::symlink_metadata(root) else {
        return TreeStats::default();
    };
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return TreeStats::default();
    }
    let added = system_time_to_epoch_secs(root_meta.created().ok());
    let mut updated = system_time_to_epoch_secs(root_meta.modified().ok());
    let mut size: u64 = 0;
    let mut seen: usize = 0;
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];

    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > MAX_TREE_ENTRIES {
                return TreeStats {
                    size,
                    updated,
                    added,
                };
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_file() {
                size = size.saturating_add(meta.len());
                if let Some(m) = system_time_to_epoch_secs(meta.modified().ok()) {
                    updated = Some(updated.map_or(m, |cur| cur.max(m)));
                }
            } else if meta.is_dir() {
                if let Some(m) = system_time_to_epoch_secs(meta.modified().ok()) {
                    updated = Some(updated.map_or(m, |cur| cur.max(m)));
                }
                if depth < MAX_TREE_DEPTH {
                    stack.push((path, depth + 1));
                }
            }
        }
    }
    TreeStats {
        size,
        updated,
        added,
    }
}

/// Formats a Unix epoch timestamp (seconds) as a UTC `YYYY-MM-DD` date string.
/// Uses Howard Hinnant's civil-from-days algorithm (zero external dependencies).
pub fn format_date(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Formats a byte count using compact IEC binary units (`B`, `KiB`, `MiB`, `GiB`, `TiB`).
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Formats a resolution for inspector display (`"3840 × 2160"`, `"Dynamic"`, `"Unknown"`).
pub fn format_resolution(res: Resolution) -> String {
    match res {
        Resolution::Fixed { width, height } => format!("{width} × {height}"),
        Resolution::Dynamic => "Dynamic".into(),
        Resolution::Unknown => "Unknown".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn pkgv_str(s: &[u8]) -> Vec<u8> {
        let mut out = (s.len() as u32).to_le_bytes().to_vec();
        out.extend_from_slice(s);
        out
    }

    fn build_pkgv(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut header = pkgv_str(b"PKGV0023");
        header.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        let mut data = Vec::new();
        for (name, bytes) in entries {
            header.extend_from_slice(&pkgv_str(name.as_bytes()));
            header.extend_from_slice(&(data.len() as u32).to_le_bytes());
            header.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            data.extend_from_slice(bytes);
        }
        header.extend_from_slice(&data);
        header
    }

    fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    fn mp4_box_64(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = 1u32.to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(&((payload.len() + 16) as u64).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn tkhd_payload(version: u8, width: u32, height: u32, rotated_90: bool) -> Vec<u8> {
        let (matrix_off, total) = if version == 0 { (40, 84) } else { (52, 96) };
        let mut buf = vec![0u8; total];
        buf[0] = version;
        let (a, b, c, d): (i32, i32, i32, i32) = if rotated_90 {
            (0, 0x0001_0000, -0x0001_0000, 0)
        } else {
            (0x0001_0000, 0, 0, 0x0001_0000)
        };
        buf[matrix_off..matrix_off + 4].copy_from_slice(&a.to_be_bytes());
        buf[matrix_off + 4..matrix_off + 8].copy_from_slice(&b.to_be_bytes());
        buf[matrix_off + 12..matrix_off + 16].copy_from_slice(&c.to_be_bytes());
        buf[matrix_off + 16..matrix_off + 20].copy_from_slice(&d.to_be_bytes());
        buf[matrix_off + 36..matrix_off + 40].copy_from_slice(&(width << 16).to_be_bytes());
        buf[matrix_off + 40..matrix_off + 44].copy_from_slice(&(height << 16).to_be_bytes());
        buf
    }

    fn hdlr_payload(handler: &[u8; 4]) -> Vec<u8> {
        let mut buf = vec![0u8; 16];
        buf[8..12].copy_from_slice(handler);
        buf
    }

    #[test]
    fn pkgv_extracts_scene_json_with_bom_and_case_variants() {
        let mut scene = vec![0xEF, 0xBB, 0xBF];
        scene.extend_from_slice(
            br#"{"general":{"orthogonalprojection":{"width":3840.0,"height":2160}}}"#,
        );
        let bytes = build_pkgv(&[("other.txt", b"hi"), ("Scene.JSON", &scene)]);
        let extracted = read_pkgv_entry(&mut Cursor::new(&bytes), "scene.json").unwrap();
        assert_eq!(
            parse_scene_json_resolution(&extracted).unwrap(),
            Resolution::Fixed {
                width: 3840,
                height: 2160
            }
        );

        let auto_scene =
            br#"{"general":{"orthogonalprojection":{"auto":true,"width":1920,"height":1080}}}"#;
        assert_eq!(
            parse_scene_json_resolution(auto_scene).unwrap(),
            Resolution::Dynamic
        );

        // Non-UTF-8 unrelated entry before scene.json does not abort extraction
        let mut raw_pkg = pkgv_str(b"PKGV0023");
        raw_pkg.extend_from_slice(&2u32.to_le_bytes());
        raw_pkg.extend_from_slice(&pkgv_str(b"legacy_\xff_asset.tex"));
        raw_pkg.extend_from_slice(&0u32.to_le_bytes());
        raw_pkg.extend_from_slice(&2u32.to_le_bytes());
        raw_pkg.extend_from_slice(&pkgv_str(b"scene.json"));
        raw_pkg.extend_from_slice(&2u32.to_le_bytes());
        raw_pkg.extend_from_slice(&(scene.len() as u32).to_le_bytes());
        raw_pkg.extend_from_slice(b"xx");
        raw_pkg.extend_from_slice(&scene);
        let extracted = read_pkgv_entry(&mut Cursor::new(&raw_pkg), "scene.json").unwrap();
        assert_eq!(
            parse_scene_json_resolution(&extracted).unwrap(),
            Resolution::Fixed {
                width: 3840,
                height: 2160
            }
        );

        // Custom .pkg filename declared by project.json "file"
        let d = tempfile::tempdir().unwrap();
        let item = d.path().join("100");
        fs::create_dir(&item).unwrap();
        fs::write(
            item.join("custom.pkg"),
            build_pkgv(&[("scene.json", &scene)]),
        )
        .unwrap();
        assert_eq!(
            probe_resolution(&item, "scene", Some("custom.pkg")),
            Resolution::Fixed {
                width: 3840,
                height: 2160
            }
        );
    }

    #[test]
    fn pkgv_rejects_hostile_truncated_and_oversized_tables() {
        // Truncated header
        assert!(read_pkgv_entry(&mut Cursor::new(b"short"), "scene.json").is_err());

        // Oversized entry count (u32::MAX) must fail immediately without allocating
        let mut hostile = pkgv_str(b"PKGV0023");
        hostile.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(read_pkgv_entry(&mut Cursor::new(&hostile), "scene.json").is_err());

        // Entry extending past EOF
        let mut oob = pkgv_str(b"PKGV0023");
        oob.extend_from_slice(&1u32.to_le_bytes());
        oob.extend_from_slice(&pkgv_str(b"scene.json"));
        oob.extend_from_slice(&0u32.to_le_bytes());
        oob.extend_from_slice(&999u32.to_le_bytes());
        assert!(read_pkgv_entry(&mut Cursor::new(&oob), "scene.json").is_err());

        // Unknown version
        let mut bad_ver = pkgv_str(b"PKGV9999");
        bad_ver.extend_from_slice(&0u32.to_le_bytes());
        assert!(read_pkgv_entry(&mut Cursor::new(&bad_ver), "scene.json").is_err());
    }

    #[test]
    fn mp4_parses_v0_v1_rotation_64bit_boxes_and_prefers_video_track() {
        // Audio track first (nonzero dims shouldn't beat video track), then rotated v1 video track,
        // placed after a 64-bit mdat box.
        let mut trak_soun = mp4_box(b"tkhd", &tkhd_payload(0, 100, 100, false));
        trak_soun.extend_from_slice(&mp4_box(b"mdia", &mp4_box(b"hdlr", &hdlr_payload(b"soun"))));

        let mut trak_vide = mp4_box(b"tkhd", &tkhd_payload(1, 1920, 1080, true));
        trak_vide.extend_from_slice(&mp4_box(b"mdia", &mp4_box(b"hdlr", &hdlr_payload(b"vide"))));

        let mut moov_body = mp4_box(b"trak", &trak_soun);
        moov_body.extend_from_slice(&mp4_box(b"trak", &trak_vide));

        let mut file = mp4_box(b"ftyp", b"isom\0\0\0\0");
        file.extend_from_slice(&mp4_box_64(b"mdat", &[0u8; 32]));
        file.extend_from_slice(&mp4_box(b"moov", &moov_body));

        assert_eq!(
            parse_mp4_resolution(&mut Cursor::new(&file)).unwrap(),
            Resolution::Fixed {
                width: 1080,
                height: 1920
            }
        );
    }

    #[test]
    fn mp4_handles_size_zero_and_rejects_invalid_box_sizes() {
        // size == 0 box ("to EOF") containing moov
        let trak = mp4_box(b"tkhd", &tkhd_payload(0, 2560, 1440, false));
        let mut moov_eof = 0u32.to_be_bytes().to_vec();
        moov_eof.extend_from_slice(b"moov");
        moov_eof.extend_from_slice(&mp4_box(b"trak", &trak));
        assert_eq!(
            parse_mp4_resolution(&mut Cursor::new(&moov_eof)).unwrap(),
            Resolution::Fixed {
                width: 2560,
                height: 1440
            }
        );

        // size == 4 (invalid < 8) must error cleanly rather than underflowing or looping
        let mut bad = 4u32.to_be_bytes().to_vec();
        bad.extend_from_slice(b"free");
        assert!(parse_mp4_resolution(&mut Cursor::new(&bad)).is_err());

        // size == 1 with largesize < 16 must error cleanly
        let mut bad64 = 1u32.to_be_bytes().to_vec();
        bad64.extend_from_slice(b"mdat");
        bad64.extend_from_slice(&8u64.to_be_bytes());
        assert!(parse_mp4_resolution(&mut Cursor::new(&bad64)).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn contained_open_rejects_traversal_intermediate_symlinks_and_fifos() {
        let d = tempfile::tempdir().unwrap();
        let outside = d.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("secret.json"), b"{}").unwrap();

        let item = d.path().join("123");
        fs::create_dir(&item).unwrap();
        std::os::unix::fs::symlink(&outside, item.join("sub")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.json"), item.join("link.json")).unwrap();

        let fifo_path = std::ffi::CString::new(item.join("scene.pkg").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo_path.as_ptr(), 0o600) }, 0);

        assert!(open_contained_file(&item, "../outside/secret.json").is_err());
        assert!(open_contained_file(&item, "/etc/passwd").is_err());
        assert!(open_contained_file(&item, "sub/secret.json").is_err());
        assert!(open_contained_file(&item, "link.json").is_err());
        assert!(open_contained_file(&item, "scene.pkg").is_err());
        assert_eq!(
            probe_resolution(&item, "scene", Some("scene.json")),
            Resolution::Unknown
        );
    }

    fn scene_with_script(source: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "general": {"orthogonalprojection": {"width": 1920, "height": 1080}},
            "objects": [{"name": "tile", "alpha": {"script": source, "value": 1.0}}],
        }))
        .unwrap()
    }

    #[test]
    fn scenes_exporting_cursor_handlers_are_detected() {
        let handlers = |source: &str| scene_pointer(&scene_with_script(source)).handlers;
        for source in [
            "export function cursorDown(event) { }",
            "export function cursorUp(event) { }",
            "export function cursorClick() { }",
            "export function cursorMove(e) { }",
            "export function cursorEnter() { }",
            "export function cursorLeave() { }",
            "'use strict';\nexport  function\n\tcursorClick (event) { }",
            "export function update(value) { return value; }\nexport function cursorMove() {}",
            // Escapes and comment-like text inside strings hide nothing.
            "let a = 'it\\'s // not a comment'; export function cursorUp() {}",
            "let a = \"/*\"; export function cursorUp() {}",
        ] {
            assert!(handlers(source), "{source}");
        }
        for source in [
            "export function update(value) { return input.cursorLeftDown ? 1 : 0; }",
            "// export function cursorDown(e) {}",
            "/* export function cursorClick() {}\n */ export function update() {}",
            "let help = 'export function cursorMove(';",
            "let help = \"export function cursorMove(\";",
            "let help = `export function cursorMove(`;",
            // A quote in a regex spoils one line, not the comments after it.
            "text = text.replace(/'/g, '');\n/* it's old: export function cursorDown(e) {} */",
            "export function cursorUpdate() { }",
            "export function cursorMoved() { }",
            "function cursorDown() { }",
            "export function mycursorDown() { }",
            "notexport function cursorDown() { }",
            "export const cursorDown = 1;",
            "export function CursorDown() { }",
        ] {
            assert!(!handlers(source), "{source}");
        }
        // Only script text counts, and broken JSON is no evidence.
        let named = br#"{"objects":[{"name":"export function cursorDown() {}"}]}"#;
        assert_eq!(scene_pointer(named), Pointer::default());
        assert_eq!(
            scene_pointer(b"{\"script\": \"export function cursorDown("),
            Pointer::default()
        );
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend(scene_with_script("export function cursorDown() {}"));
        assert!(scene_pointer(&bom).handlers);
    }

    #[test]
    fn scenes_reading_the_button_state_are_detected() {
        for (source, button) in [
            (
                "export function update(v) { return input.cursorLeftDown ? 1 : v; }",
                true,
            ),
            (
                "export function update(v) {\n if (input .\n cursorLeftDown) {} }",
                true,
            ),
            (
                "export function update(v) { return input.cursorLeftDownTime; }",
                false,
            ),
            (
                "// input.cursorLeftDown\nexport function update(v) { return v; }",
                false,
            ),
            (
                "export function update(v) { return 'cursorLeftDown'; }",
                false,
            ),
            ("export function cursorDown() {}", false),
            (
                "t = t.replace(/'/g, '');\n// don't: if (input.cursorLeftDown) {}",
                false,
            ),
        ] {
            assert_eq!(
                scene_pointer(&scene_with_script(source)),
                Pointer {
                    handlers: source.contains("function cursorDown"),
                    button,
                },
                "{source}"
            );
        }
    }

    #[test]
    fn probe_reads_pointer_scripts_from_loose_and_packed_scenes() {
        let script = "export function cursorClick() { }";
        let d = tempfile::tempdir().unwrap();
        let loose = d.path().join("loose");
        fs::create_dir(&loose).unwrap();
        fs::write(loose.join("scene.json"), scene_with_script(script)).unwrap();
        let packed = d.path().join("packed");
        fs::create_dir(&packed).unwrap();
        fs::write(
            packed.join("scene.pkg"),
            build_pkgv(&[("scene.json", &scene_with_script(script))]),
        )
        .unwrap();
        let fixed = Resolution::Fixed {
            width: 1920,
            height: 1080,
        };
        for (item, entry) in [(&loose, "scene.json"), (&packed, "scene.pkg")] {
            assert_eq!(
                probe(item, "scene", Some(entry)),
                Probe {
                    resolution: fixed,
                    pointer: Pointer {
                        handlers: true,
                        button: false,
                    },
                }
            );
        }
        let plain = d.path().join("plain");
        fs::create_dir(&plain).unwrap();
        fs::write(
            plain.join("scene.json"),
            scene_with_script("export function update(v) { return v; }"),
        )
        .unwrap();
        assert_eq!(
            probe(&plain, "scene", Some("scene.json")),
            Probe {
                resolution: fixed,
                pointer: Pointer::default(),
            }
        );
        // Only scenes run SceneScript.
        fs::write(loose.join("index.html"), b"<p>").unwrap();
        assert_eq!(
            probe(&loose, "web", Some("index.html")),
            Probe {
                resolution: Resolution::Dynamic,
                pointer: Pointer::default(),
            }
        );
    }

    #[test]
    fn tree_stats_counts_regular_files_and_skips_symlinks() {
        let d = tempfile::tempdir().unwrap();
        let item = d.path().join("123");
        fs::create_dir_all(item.join("nested")).unwrap();
        fs::write(item.join("a.bin"), vec![0u8; 100]).unwrap();
        fs::write(item.join("nested/b.bin"), vec![0u8; 250]).unwrap();
        let outside = d.path().join("huge.bin");
        fs::write(&outside, vec![0u8; 5000]).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, item.join("link.bin")).unwrap();

        let stats = tree_stats(&item);
        assert_eq!(stats.size, 350);
        assert!(stats.updated.is_some());
    }

    #[test]
    fn format_helpers_handle_dates_sizes_and_resolutions() {
        assert_eq!(format_date(0), "1970-01-01");
        assert_eq!(format_date(1_797_379_200), "2026-12-16");
        assert_eq!(format_date(-86_400), "1969-12-31");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.5 KiB");
        assert_eq!(format_size(142 * 1024 * 1024), "142 MiB");
        assert_eq!(
            format_resolution(Resolution::Fixed {
                width: 3840,
                height: 2160
            }),
            "3840 × 2160"
        );
        assert_eq!(format_resolution(Resolution::Dynamic), "Dynamic");
        assert_eq!(format_resolution(Resolution::Unknown), "Unknown");
    }
}
