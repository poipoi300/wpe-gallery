//! Static ELF64 dynamic-linkage diagnostic for `linux-wallpaperengine` CEF startup.
//!
//! On glibc Linux, Chromium/CEF's `libcef.so` resolves `dlsym(RTLD_NEXT, "close")`
//! during `CefInitialize`. When `linux-wallpaperengine` links `libc.so.6` directly
//! while pulling `libcef.so` in transitively through `liblinux-wallpaperengine-lib.so`
//! (or directly after `libc.so.6`), `libc.so.6` precedes `libcef.so` in the dynamic
//! loader's breadth-first symbol search order, causing `close symbol missing` and a
//! `SIGTRAP` crash on web wallpapers (upstream Almamu/linux-wallpaperengine#628,
//! CEF #4066). Scene and video wallpapers do not initialize CEF and are unaffected.
//!
//! This module inspects binaries read-only without executing them or altering any
//! environment, launcher load path, packaging flag, or browser sandbox setting.

use serde::Serialize;
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

pub const DEFAULT_RENDERER_PATH: &str = "/usr/bin/linux-wallpaperengine";
pub const UPSTREAM_ISSUE_URL: &str = "https://github.com/Almamu/linux-wallpaperengine/issues/628";

const MAX_WRAPPER_BYTES: u64 = 64 * 1024;
const MAX_PHNUM: usize = 4096;
const MAX_DYNAMIC_BYTES: u64 = 1024 * 1024;
const MAX_STRTAB_BYTES: u64 = 4 * 1024 * 1024;
const MAX_INSPECTED_DEPS: usize = 64;

const ELF_MAGIC: &[u8; 4] = b"\x7fELF";
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;

const DT_NULL: i64 = 0;
const DT_NEEDED: i64 = 1;
const DT_STRTAB: i64 = 5;
const DT_STRSZ: i64 = 10;
const DT_RPATH: i64 = 15;
const DT_RUNPATH: i64 = 29;

const STANDARD_LIB_DIRS: &[&str] = &["/usr/lib", "/usr/lib64", "/lib", "/lib64"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CompatStatus {
    /// `libcef.so` is directly linked before `libc` (the #628 link-order defect is absent).
    Ok,
    /// `libc` precedes `libcef.so` in the dynamic loader search order (upstream #628 pattern).
    CefLinkOrderAffected,
    /// Renderer ELF and inspected local helper libraries do not link `libcef.so`.
    NoCef,
    /// Renderer binary path does not exist.
    NotFound,
    /// Binary could not be inspected statically (e.g. unrecognized wrapper, non-ELF64, or I/O error).
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RendererDiagnostic {
    pub renderer_path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wrapper_script: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_binary: Option<PathBuf>,
    pub status: CompatStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub direct_needed: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transitive_cef_via: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundled_libcef: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream_issue: Option<String>,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guidance: Option<String>,
}

impl RendererDiagnostic {
    pub fn is_cef_link_order_affected(&self) -> bool {
        self.status == CompatStatus::CefLinkOrderAffected
    }

    pub fn guidance_text(&self) -> &str {
        self.guidance.as_deref().unwrap_or(safe_guidance_text())
    }

    /// Formats an enriched failure message when a renderer traps with `SIGTRAP`
    /// before presenting a launch plan that includes a web wallpaper.
    pub fn format_sigtrap_failure(&self, kept_previous: bool) -> String {
        let prefix = if kept_previous {
            "Renderer trapped before presenting (SIGTRAP); kept the previous wallpaper."
        } else {
            "Renderer trapped before presenting (SIGTRAP)."
        };
        if self.is_cef_link_order_affected() {
            let cef_label = if self.bundled_libcef.is_some() {
                "bundled libcef.so"
            } else {
                "libcef.so"
            };
            format!(
                "{prefix} The installed linux-wallpaperengine links libc before {cef_label} \
                 (upstream #628), which breaks web wallpaper CEF startup. {} Inspect \
                 `journalctl --user -u linux-wallpaperengine.service`.",
                self.guidance_text()
            )
        } else {
            format!(
                "{prefix} Inspect `journalctl --user -u linux-wallpaperengine.service` for details."
            )
        }
    }
}

pub fn diagnose_default() -> RendererDiagnostic {
    diagnose_renderer(Path::new(DEFAULT_RENDERER_PATH))
}

/// Statically inspects `renderer_path` (direct ELF64, symlink, or simple shell wrapper)
/// for the upstream #628 / CEF #4066 dynamic-linkage order defect without executing it.
pub fn diagnose_renderer(renderer_path: &Path) -> RendererDiagnostic {
    let meta = match fs::metadata(renderer_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return RendererDiagnostic {
                renderer_path: renderer_path.to_path_buf(),
                wrapper_script: None,
                resolved_binary: None,
                status: CompatStatus::NotFound,
                direct_needed: Vec::new(),
                transitive_cef_via: None,
                bundled_libcef: None,
                upstream_issue: None,
                summary: format!("Renderer binary not found at {}.", renderer_path.display()),
                guidance: None,
            };
        }
        Err(err) => {
            return unknown_diagnostic(
                renderer_path,
                None,
                None,
                format!("Cannot inspect {}: {err}", renderer_path.display()),
            );
        }
    };
    if !meta.is_file() {
        return unknown_diagnostic(
            renderer_path,
            None,
            None,
            format!("{} is not a regular file.", renderer_path.display()),
        );
    }

    let canonical = fs::canonicalize(renderer_path).unwrap_or_else(|_| renderer_path.to_path_buf());
    let mut header = [0u8; 4];
    match open_regular_file(&canonical).and_then(|mut f| read_prefix(&mut f, &mut header)) {
        Ok(n) if n >= 4 && &header == ELF_MAGIC => {
            inspect_elf_binary(renderer_path, None, &canonical)
        }
        Ok(n) if n >= 2 && &header[..2] == b"#!" => {
            let script_bytes = match open_regular_file(&canonical)
                .and_then(|f| read_bounded(f, MAX_WRAPPER_BYTES))
            {
                Ok(bytes) => bytes,
                Err(err) => {
                    return unknown_diagnostic(
                        renderer_path,
                        Some(canonical),
                        None,
                        format!("Cannot read wrapper script: {err}"),
                    );
                }
            };
            let Some(target) = parse_wrapper_target(&script_bytes) else {
                return unknown_diagnostic(
                    renderer_path,
                    Some(canonical),
                    None,
                    "Renderer path is a wrapper script whose target binary could not be resolved statically.".into(),
                );
            };
            let resolved_target = match fs::canonicalize(&target) {
                Ok(p) => p,
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    return RendererDiagnostic {
                        renderer_path: renderer_path.to_path_buf(),
                        wrapper_script: Some(canonical),
                        resolved_binary: Some(target),
                        status: CompatStatus::NotFound,
                        direct_needed: Vec::new(),
                        transitive_cef_via: None,
                        bundled_libcef: None,
                        upstream_issue: None,
                        summary: "Wrapper target binary was not found on disk.".into(),
                        guidance: None,
                    };
                }
                Err(err) => {
                    return unknown_diagnostic(
                        renderer_path,
                        Some(canonical),
                        Some(target),
                        format!("Cannot resolve wrapper target binary: {err}"),
                    );
                }
            };
            inspect_elf_binary(renderer_path, Some(canonical), &resolved_target)
        }
        Ok(_) => unknown_diagnostic(
            renderer_path,
            None,
            Some(canonical),
            "Renderer file is neither an ELF binary nor a recognized wrapper script.".into(),
        ),
        Err(err) => unknown_diagnostic(
            renderer_path,
            None,
            Some(canonical),
            format!("Cannot read renderer file: {err}"),
        ),
    }
}

fn unknown_diagnostic(
    renderer_path: &Path,
    wrapper_script: Option<PathBuf>,
    resolved_binary: Option<PathBuf>,
    summary: String,
) -> RendererDiagnostic {
    RendererDiagnostic {
        renderer_path: renderer_path.to_path_buf(),
        wrapper_script,
        resolved_binary,
        status: CompatStatus::Unknown,
        direct_needed: Vec::new(),
        transitive_cef_via: None,
        bundled_libcef: None,
        upstream_issue: None,
        summary,
        guidance: None,
    }
}

fn inspect_elf_binary(
    renderer_path: &Path,
    wrapper_script: Option<PathBuf>,
    binary_path: &Path,
) -> RendererDiagnostic {
    let info = match parse_elf64_dynamic(binary_path) {
        Ok(info) => info,
        Err(err) => {
            return unknown_diagnostic(
                renderer_path,
                wrapper_script,
                Some(binary_path.to_path_buf()),
                format!("Cannot parse ELF64 dynamic linkage: {err}"),
            );
        }
    };

    let origin = binary_path.parent().unwrap_or_else(|| Path::new("/"));
    let search_dirs = resolve_search_dirs(origin, &info);
    let mut bundled_libcef = find_in_dirs(&search_dirs, "libcef.so");

    let libc_pos = info.needed.iter().position(|name| is_libc(name));
    let cef_pos = info.needed.iter().position(|name| is_libcef(name));

    if let Some(cef_idx) = cef_pos {
        if libc_pos.is_none_or(|libc_idx| cef_idx < libc_idx) {
            return RendererDiagnostic {
                renderer_path: renderer_path.to_path_buf(),
                wrapper_script,
                resolved_binary: Some(binary_path.to_path_buf()),
                status: CompatStatus::Ok,
                direct_needed: info.needed,
                transitive_cef_via: None,
                bundled_libcef,
                upstream_issue: None,
                summary: "Renderer links libcef.so directly before libc; the upstream #628 link-order defect is not present.".into(),
                guidance: None,
            };
        }
        return RendererDiagnostic {
            renderer_path: renderer_path.to_path_buf(),
            wrapper_script,
            resolved_binary: Some(binary_path.to_path_buf()),
            status: CompatStatus::CefLinkOrderAffected,
            direct_needed: info.needed,
            transitive_cef_via: None,
            bundled_libcef,
            upstream_issue: Some(UPSTREAM_ISSUE_URL.into()),
            summary: "Renderer directly links libc before libcef.so, which can trap CEF initialization (SIGTRAP / close symbol missing) on web wallpapers.".into(),
            guidance: Some(safe_guidance_text().into()),
        };
    }

    // `libcef.so` is not a direct DT_NEEDED entry of the executable.
    // Check direct helper shared libraries resolved from RUNPATH/RPATH (or standard dirs for
    // `liblinux-wallpaperengine-lib.so*`) to detect transitive CEF loaded after direct `libc`.
    let mut missing_wpe_helper = false;
    let truncated_deps = info.needed.len() > MAX_INSPECTED_DEPS;
    let mut uninspected_earlier_dep = false;
    for dep in info.needed.iter().take(MAX_INSPECTED_DEPS) {
        if is_libc(dep) || dep.contains('/') {
            continue;
        }
        let dep_path = find_in_dirs(&search_dirs, dep).or_else(|| {
            dep.starts_with("liblinux-wallpaperengine-lib.so")
                .then(|| find_in_standard_dirs(dep))
                .flatten()
        });
        let Some(dep_path) = dep_path else {
            if dep.starts_with("liblinux-wallpaperengine-lib.so") {
                missing_wpe_helper = true;
            }
            uninspected_earlier_dep = true;
            continue;
        };
        let Ok(dep_info) = parse_elf64_dynamic(&dep_path) else {
            if dep.starts_with("liblinux-wallpaperengine-lib.so") {
                missing_wpe_helper = true;
            }
            uninspected_earlier_dep = true;
            continue;
        };
        if bundled_libcef.is_none() {
            let dep_origin = dep_path.parent().unwrap_or(origin);
            let dep_dirs = resolve_search_dirs(dep_origin, &dep_info);
            bundled_libcef = find_in_dirs(&dep_dirs, "libcef.so");
        }
        if let Some(dep_cef_idx) = dep_info.needed.iter().position(|name| is_libcef(name)) {
            let dep_name = dep.clone();
            if libc_pos.is_some() {
                return RendererDiagnostic {
                    renderer_path: renderer_path.to_path_buf(),
                    wrapper_script,
                    resolved_binary: Some(binary_path.to_path_buf()),
                    status: CompatStatus::CefLinkOrderAffected,
                    direct_needed: info.needed,
                    transitive_cef_via: Some(dep_name.clone()),
                    bundled_libcef,
                    upstream_issue: Some(UPSTREAM_ISSUE_URL.into()),
                    summary: format!(
                        "Renderer directly links libc while loading libcef.so one level later via {dep_name}, \
                         matching the upstream #628 CEF startup trap (SIGTRAP / close symbol missing) on web wallpapers."
                    ),
                    guidance: Some(safe_guidance_text().into()),
                };
            }
            let dep_libc_pos = dep_info.needed.iter().position(|name| is_libc(name));
            if dep_libc_pos.is_some_and(|libc_idx| libc_idx < dep_cef_idx) {
                return RendererDiagnostic {
                    renderer_path: renderer_path.to_path_buf(),
                    wrapper_script,
                    resolved_binary: Some(binary_path.to_path_buf()),
                    status: CompatStatus::CefLinkOrderAffected,
                    direct_needed: info.needed,
                    transitive_cef_via: Some(dep_name.clone()),
                    bundled_libcef,
                    upstream_issue: Some(UPSTREAM_ISSUE_URL.into()),
                    summary: format!(
                        "Renderer dependency {dep_name} links libc before libcef.so, \
                         matching the upstream #628 CEF startup trap (SIGTRAP / close symbol missing) on web wallpapers."
                    ),
                    guidance: Some(safe_guidance_text().into()),
                };
            }
            if uninspected_earlier_dep {
                return RendererDiagnostic {
                    renderer_path: renderer_path.to_path_buf(),
                    wrapper_script,
                    resolved_binary: Some(binary_path.to_path_buf()),
                    status: CompatStatus::Unknown,
                    direct_needed: info.needed,
                    transitive_cef_via: Some(dep_name.clone()),
                    bundled_libcef,
                    upstream_issue: None,
                    summary: format!(
                        "Renderer loads libcef.so via {dep_name}, but earlier direct dependencies could not be inspected for libc ordering."
                    ),
                    guidance: None,
                };
            }
            return RendererDiagnostic {
                renderer_path: renderer_path.to_path_buf(),
                wrapper_script,
                resolved_binary: Some(binary_path.to_path_buf()),
                status: CompatStatus::Ok,
                direct_needed: info.needed,
                transitive_cef_via: Some(dep_name.clone()),
                bundled_libcef,
                upstream_issue: None,
                summary: format!("Renderer loads libcef.so via {dep_name} ahead of libc."),
                guidance: None,
            };
        }
        if dep_info.needed.iter().any(|name| is_libc(name)) {
            uninspected_earlier_dep = true;
        }
    }

    if missing_wpe_helper || truncated_deps || bundled_libcef.is_some() {
        return RendererDiagnostic {
            renderer_path: renderer_path.to_path_buf(),
            wrapper_script,
            resolved_binary: Some(binary_path.to_path_buf()),
            status: CompatStatus::Unknown,
            direct_needed: info.needed,
            transitive_cef_via: None,
            bundled_libcef,
            upstream_issue: None,
            summary: "Could not verify CEF linkage order across all renderer dependencies.".into(),
            guidance: None,
        };
    }

    RendererDiagnostic {
        renderer_path: renderer_path.to_path_buf(),
        wrapper_script,
        resolved_binary: Some(binary_path.to_path_buf()),
        status: CompatStatus::NoCef,
        direct_needed: info.needed,
        transitive_cef_via: None,
        bundled_libcef: None,
        upstream_issue: None,
        summary: "Renderer binary does not link libcef.so (web wallpaper support may be absent)."
            .into(),
        guidance: None,
    }
}

pub fn safe_guidance_text() -> &'static str {
    "Scene and video wallpapers are unaffected. Wait for an upstream linux-wallpaperengine \
     link-order fix; do not disable the browser sandbox or set global loader overrides."
}

fn is_libc(soname: &str) -> bool {
    soname == "libc.so" || soname.starts_with("libc.so.")
}

fn is_libcef(soname: &str) -> bool {
    soname == "libcef.so" || soname.starts_with("libcef.so.")
}

pub(crate) fn open_regular_file(path: &Path) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

fn read_prefix(file: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        let n = file.read(&mut buf[total..])?;
        if n == 0 {
            break;
        }
        total += n;
    }
    Ok(total)
}

pub(crate) fn read_bounded(file: File, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file exceeds diagnostic read limit",
        ));
    }
    Ok(bytes)
}

/// The renderer's executable and its `liblinux-wallpaperengine-lib.so*`
/// helper, canonical and resolved as [`diagnose_renderer`] does, without
/// running anything. Empty when the executable cannot be resolved.
pub(crate) fn renderer_images(renderer_path: &Path) -> Vec<PathBuf> {
    let Some(binary) = resolve_binary(renderer_path) else {
        return Vec::new();
    };
    let helper = parse_elf64_dynamic(&binary).ok().and_then(|info| {
        let origin = binary.parent().unwrap_or_else(|| Path::new("/"));
        let dirs = resolve_search_dirs(origin, &info);
        info.needed
            .iter()
            .filter(|dep| dep.starts_with("liblinux-wallpaperengine-lib.so"))
            .find_map(|dep| find_in_dirs(&dirs, dep).or_else(|| find_in_standard_dirs(dep)))
    });
    let mut images = vec![binary];
    images.extend(helper.map(|helper| fs::canonicalize(&helper).unwrap_or(helper)));
    images
}

fn resolve_binary(renderer_path: &Path) -> Option<PathBuf> {
    let canonical = fs::canonicalize(renderer_path).ok()?;
    let mut header = [0u8; 4];
    let read = open_regular_file(&canonical)
        .and_then(|mut file| read_prefix(&mut file, &mut header))
        .ok()?;
    if read >= 4 && &header == ELF_MAGIC {
        return Some(canonical);
    }
    if read < 2 || &header[..2] != b"#!" {
        return None;
    }
    let script = open_regular_file(&canonical)
        .and_then(|file| read_bounded(file, MAX_WRAPPER_BYTES))
        .ok()?;
    fs::canonicalize(parse_wrapper_target(&script)?).ok()
}

/// Parses a simple shell wrapper script such as Arch Linux's `/usr/bin/linux-wallpaperengine`:
/// `cd /opt/linux-wallpaperengine; exec ./linux-wallpaperengine "$@"`
/// without executing it or interpreting shell variable expansions.
fn parse_wrapper_target(bytes: &[u8]) -> Option<PathBuf> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut cwd: Option<PathBuf> = None;
    for raw_line in text.lines() {
        let statements = split_simple_shell_statements(raw_line)?;
        for tokens in statements {
            match tokens.as_slice() {
                [cmd, dir] if cmd == "cd" => {
                    if has_shell_expansion(dir) {
                        return None;
                    }
                    let path = PathBuf::from(dir);
                    if !path.is_absolute() {
                        return None;
                    }
                    cwd = Some(path);
                }
                [cmd, rest @ ..] if cmd == "exec" => {
                    let mut iter = rest.iter();
                    let mut target = iter.next()?;
                    if target == "--" {
                        target = iter.next()?;
                    }
                    if has_shell_expansion(target) || target.starts_with('-') {
                        return None;
                    }
                    let path = Path::new(target);
                    if path.is_absolute() {
                        return Some(path.to_path_buf());
                    }
                    if let Some(dir) = &cwd
                        && target.contains('/')
                    {
                        return Some(dir.join(path));
                    }
                    return None;
                }
                _ => {}
            }
        }
    }
    None
}

fn has_shell_expansion(token: &str) -> bool {
    token.contains('$') || token.contains('`') || token.contains('\0')
}

/// Splits one shell line into `;`-separated simple statements in a single
/// quote- and comment-aware pass (unquoted `#` at token start ends the line).
fn split_simple_shell_statements(input: &str) -> Option<Vec<Vec<String>>> {
    let mut statements = Vec::new();
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else if q == '"' && c == '\\' {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                } else {
                    current.push(c);
                }
            }
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    in_token = true;
                }
                '\\' => {
                    if let Some(next) = chars.next() {
                        current.push(next);
                        in_token = true;
                    }
                }
                '#' if !in_token => break,
                ';' => {
                    if in_token {
                        tokens.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                    if !tokens.is_empty() {
                        statements.push(std::mem::take(&mut tokens));
                    }
                }
                c if c.is_ascii_whitespace() => {
                    if in_token {
                        tokens.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                }
                _ => {
                    current.push(c);
                    in_token = true;
                }
            },
        }
    }
    if quote.is_some() {
        return None;
    }
    if in_token {
        tokens.push(current);
    }
    if !tokens.is_empty() {
        statements.push(tokens);
    }
    Some(statements)
}

#[derive(Debug, Default)]
struct ElfDynamicInfo {
    needed: Vec<String>,
    runpath: Option<String>,
    rpath: Option<String>,
}

#[derive(Clone, Copy, Debug)]
struct LoadSegment {
    offset: u64,
    vaddr: u64,
    filesz: u64,
}

fn parse_elf64_dynamic(path: &Path) -> io::Result<ElfDynamicInfo> {
    let mut file = open_regular_file(path)?;
    let file_len = file.metadata()?.len();
    let mut ehdr = [0u8; 64];
    file.read_exact(&mut ehdr)?;
    if &ehdr[0..4] != ELF_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not an ELF file",
        ));
    }
    if ehdr[4] != ELFCLASS64 || ehdr[5] != ELFDATA2LSB {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported ELF class or endianness (expected ELF64 little-endian)",
        ));
    }

    let phoff = u64_le(&ehdr[32..40]);
    let phentsize = u16_le(&ehdr[54..56]) as usize;
    let phnum = u16_le(&ehdr[56..58]) as usize;
    if phnum == 0 || phnum > MAX_PHNUM || phentsize != 56 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid ELF64 program header table",
        ));
    }
    let ph_bytes = (phentsize as u64)
        .checked_mul(phnum as u64)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "program header overflow"))?;
    let ph_end = phoff
        .checked_add(ph_bytes)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "program header end overflow"))?;
    if ph_end > file_len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "truncated ELF64 program headers",
        ));
    }

    let mut ph_table = vec![0u8; ph_bytes as usize];
    file.seek(SeekFrom::Start(phoff))?;
    file.read_exact(&mut ph_table)?;

    let mut loads = Vec::new();
    let mut dynamic_span: Option<(u64, u64)> = None;
    for i in 0..phnum {
        let entry = &ph_table[i * phentsize..i * phentsize + 56];
        let p_type = u32_le(&entry[0..4]);
        let p_offset = u64_le(&entry[8..16]);
        let p_vaddr = u64_le(&entry[16..24]);
        let p_filesz = u64_le(&entry[32..40]);
        if p_type == PT_LOAD {
            loads.push(LoadSegment {
                offset: p_offset,
                vaddr: p_vaddr,
                filesz: p_filesz,
            });
        } else if p_type == PT_DYNAMIC {
            dynamic_span = Some((p_offset, p_filesz));
        }
    }

    let Some((dyn_offset, dyn_size)) = dynamic_span else {
        return Ok(ElfDynamicInfo::default());
    };
    if dyn_size > MAX_DYNAMIC_BYTES
        || dyn_offset
            .checked_add(dyn_size)
            .is_none_or(|end| end > file_len)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid PT_DYNAMIC segment bounds",
        ));
    }

    let mut dyn_bytes = vec![0u8; dyn_size as usize];
    file.seek(SeekFrom::Start(dyn_offset))?;
    file.read_exact(&mut dyn_bytes)?;

    let mut needed_offsets = Vec::new();
    let mut strtab_vaddr: Option<u64> = None;
    let mut strsz: Option<u64> = None;
    let mut runpath_offset: Option<u64> = None;
    let mut rpath_offset: Option<u64> = None;

    for chunk in dyn_bytes.as_chunks::<16>().0 {
        let tag = i64_le(&chunk[0..8]);
        let val = u64_le(&chunk[8..16]);
        match tag {
            DT_NULL => break,
            DT_NEEDED => needed_offsets.push(val),
            DT_STRTAB => strtab_vaddr = Some(val),
            DT_STRSZ => strsz = Some(val),
            DT_RUNPATH => runpath_offset = Some(val),
            DT_RPATH => rpath_offset = Some(val),
            _ => {}
        }
    }

    let has_string_refs =
        !needed_offsets.is_empty() || runpath_offset.is_some() || rpath_offset.is_some();
    let Some(strtab_vaddr) = strtab_vaddr else {
        if has_string_refs {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "PT_DYNAMIC references strings without DT_STRTAB",
            ));
        }
        return Ok(ElfDynamicInfo::default());
    };
    let (strtab_offset, seg_avail) = vaddr_to_offset(&loads, strtab_vaddr).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "DT_STRTAB does not map to any PT_LOAD segment",
        )
    })?;
    let desired_len = match strsz {
        Some(0) if has_string_refs => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "DT_STRSZ is zero while dynamic string entries exist",
            ));
        }
        Some(sz) if sz > seg_avail => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "DT_STRSZ exceeds enclosing PT_LOAD segment",
            ));
        }
        Some(sz) => sz,
        None if has_string_refs => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "DT_STRSZ is missing while dynamic string entries exist",
            ));
        }
        None => 0,
    };
    if desired_len > MAX_STRTAB_BYTES
        || strtab_offset
            .checked_add(desired_len)
            .is_none_or(|end| end > file_len)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid DT_STRTAB bounds",
        ));
    }

    let mut strtab = vec![0u8; desired_len as usize];
    file.seek(SeekFrom::Start(strtab_offset))?;
    file.read_exact(&mut strtab)?;

    let mut needed = Vec::with_capacity(needed_offsets.len());
    for off in needed_offsets {
        let name = read_cstr(&strtab, off).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "DT_NEEDED offset does not resolve to a valid UTF-8 C string",
            )
        })?;
        needed.push(name);
    }
    let runpath = match runpath_offset {
        Some(off) => Some(read_cstr(&strtab, off).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "DT_RUNPATH offset does not resolve to a valid UTF-8 C string",
            )
        })?),
        None => None,
    };
    let rpath = match rpath_offset {
        Some(off) => Some(read_cstr(&strtab, off).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "DT_RPATH offset does not resolve to a valid UTF-8 C string",
            )
        })?),
        None => None,
    };

    Ok(ElfDynamicInfo {
        needed,
        runpath,
        rpath,
    })
}

fn vaddr_to_offset(loads: &[LoadSegment], vaddr: u64) -> Option<(u64, u64)> {
    for seg in loads {
        let end = seg.vaddr.checked_add(seg.filesz)?;
        if vaddr >= seg.vaddr && vaddr < end {
            let delta = vaddr - seg.vaddr;
            let offset = seg.offset.checked_add(delta)?;
            let avail = seg.filesz - delta;
            return Some((offset, avail));
        }
    }
    None
}

fn read_cstr(strtab: &[u8], offset: u64) -> Option<String> {
    let start = usize::try_from(offset).ok()?;
    let tail = strtab.get(start..)?;
    let nul = tail.iter().position(|&b| b == 0)?;
    std::str::from_utf8(&tail[..nul]).ok().map(str::to_owned)
}

fn resolve_search_dirs(origin: &Path, info: &ElfDynamicInfo) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let origin_str = origin.to_string_lossy();
    let raw = info.runpath.as_deref().or(info.rpath.as_deref());
    if let Some(raw) = raw {
        for part in raw.split(':').filter(|p| !p.is_empty()) {
            let expanded = part
                .replace("${ORIGIN}", &origin_str)
                .replace("$ORIGIN", &origin_str);
            let candidate = PathBuf::from(expanded);
            if candidate.is_absolute() && !dirs.contains(&candidate) {
                dirs.push(candidate);
            }
        }
    }
    let origin_buf = origin.to_path_buf();
    if origin_buf.is_absolute() && !dirs.contains(&origin_buf) {
        dirs.push(origin_buf);
    }
    dirs
}

fn find_in_dirs(dirs: &[PathBuf], soname: &str) -> Option<PathBuf> {
    if soname.is_empty() || soname.contains('/') {
        return None;
    }
    for dir in dirs {
        let candidate = dir.join(soname);
        if fs::metadata(&candidate).is_ok_and(|m| m.is_file()) {
            return Some(fs::canonicalize(&candidate).unwrap_or(candidate));
        }
    }
    None
}

fn find_in_standard_dirs(soname: &str) -> Option<PathBuf> {
    let dirs: Vec<PathBuf> = STANDARD_LIB_DIRS.iter().map(PathBuf::from).collect();
    find_in_dirs(&dirs, soname)
}

fn u16_le(bytes: &[u8]) -> u16 {
    u16::from_le_bytes(bytes.try_into().unwrap())
}

fn u32_le(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes.try_into().unwrap())
}

fn u64_le(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes.try_into().unwrap())
}

fn i64_le(bytes: &[u8]) -> i64 {
    i64::from_le_bytes(bytes.try_into().unwrap())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Builds a minimal valid ELF64 little-endian binary containing a PT_LOAD
    /// and PT_DYNAMIC segment with the requested DT_NEEDED and optional DT_RUNPATH.
    pub(crate) fn synthetic_elf64(needed: &[&str], runpath: Option<&str>) -> Vec<u8> {
        let mut strtab = vec![0u8];
        let mut push_str = |s: &str| -> u64 {
            let off = strtab.len() as u64;
            strtab.extend_from_slice(s.as_bytes());
            strtab.push(0);
            off
        };

        let needed_offsets: Vec<u64> = needed.iter().map(|s| push_str(s)).collect();
        let runpath_offset = runpath.map(&mut push_str);

        // Layout:
        //   0x000..0x040: Elf64_Ehdr (64 bytes)
        //   0x040..0x0b0: 2 * Elf64_Phdr (112 bytes: PT_LOAD + PT_DYNAMIC)
        //   0x100..     : PT_DYNAMIC entries
        //   aligned     : DT_STRTAB
        let dyn_offset: u64 = 0x100;
        let dyn_count = needed_offsets.len() + usize::from(runpath_offset.is_some()) + 3; // STRTAB, STRSZ, NULL
        let dyn_size: u64 = (dyn_count * 16) as u64;
        let strtab_offset: u64 = dyn_offset + dyn_size;
        let strtab_vaddr: u64 = 0x400000 + strtab_offset;
        let total_size = (strtab_offset as usize) + strtab.len();

        let mut buf = vec![0u8; total_size];
        // ELF header
        buf[0..4].copy_from_slice(ELF_MAGIC);
        buf[4] = ELFCLASS64;
        buf[5] = ELFDATA2LSB;
        buf[6] = 1; // EV_CURRENT
        buf[16..18].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN
        buf[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
        buf[20..24].copy_from_slice(&1u32.to_le_bytes());
        buf[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
        buf[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
        buf[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
        buf[56..58].copy_from_slice(&2u16.to_le_bytes()); // e_phnum

        // Phdr 0: PT_LOAD covering the whole file at vaddr 0x400000
        let ph0 = 64;
        buf[ph0..ph0 + 4].copy_from_slice(&PT_LOAD.to_le_bytes());
        buf[ph0 + 4..ph0 + 8].copy_from_slice(&5u32.to_le_bytes()); // PF_R | PF_X
        buf[ph0 + 8..ph0 + 16].copy_from_slice(&0u64.to_le_bytes()); // p_offset
        buf[ph0 + 16..ph0 + 24].copy_from_slice(&0x400000u64.to_le_bytes()); // p_vaddr
        buf[ph0 + 24..ph0 + 32].copy_from_slice(&0x400000u64.to_le_bytes()); // p_paddr
        buf[ph0 + 32..ph0 + 40].copy_from_slice(&(total_size as u64).to_le_bytes()); // p_filesz
        buf[ph0 + 40..ph0 + 48].copy_from_slice(&(total_size as u64).to_le_bytes()); // p_memsz
        buf[ph0 + 48..ph0 + 56].copy_from_slice(&0x1000u64.to_le_bytes());

        // Phdr 1: PT_DYNAMIC
        let ph1 = 64 + 56;
        buf[ph1..ph1 + 4].copy_from_slice(&PT_DYNAMIC.to_le_bytes());
        buf[ph1 + 4..ph1 + 8].copy_from_slice(&6u32.to_le_bytes()); // PF_R | PF_W
        buf[ph1 + 8..ph1 + 16].copy_from_slice(&dyn_offset.to_le_bytes());
        buf[ph1 + 16..ph1 + 24].copy_from_slice(&(0x400000 + dyn_offset).to_le_bytes());
        buf[ph1 + 24..ph1 + 32].copy_from_slice(&(0x400000 + dyn_offset).to_le_bytes());
        buf[ph1 + 32..ph1 + 40].copy_from_slice(&dyn_size.to_le_bytes());
        buf[ph1 + 40..ph1 + 48].copy_from_slice(&dyn_size.to_le_bytes());
        buf[ph1 + 48..ph1 + 56].copy_from_slice(&8u64.to_le_bytes());

        // Dynamic table
        let mut cursor = dyn_offset as usize;
        let mut push_dyn = |tag: i64, val: u64| {
            buf[cursor..cursor + 8].copy_from_slice(&tag.to_le_bytes());
            buf[cursor + 8..cursor + 16].copy_from_slice(&val.to_le_bytes());
            cursor += 16;
        };
        for off in needed_offsets {
            push_dyn(DT_NEEDED, off);
        }
        if let Some(off) = runpath_offset {
            push_dyn(DT_RUNPATH, off);
        }
        push_dyn(DT_STRTAB, strtab_vaddr);
        push_dyn(DT_STRSZ, strtab.len() as u64);
        push_dyn(DT_NULL, 0);

        // String table
        buf[strtab_offset as usize..].copy_from_slice(&strtab);
        buf
    }

    #[test]
    fn detects_transitive_libcef_after_direct_libc_via_wrapper() {
        let dir = tempfile::tempdir().unwrap();
        let opt = dir.path().join("opt");
        fs::create_dir(&opt).unwrap();

        let main_elf = synthetic_elf64(
            &[
                "liblinux-wallpaperengine-lib.so",
                "libstdc++.so.6",
                "libgcc_s.so.1",
                "libc.so.6",
            ],
            Some("$ORIGIN:$ORIGIN/lib:$ORIGIN/lib64"),
        );
        let helper_elf =
            synthetic_elf64(&["libGL.so.1", "libcef.so", "libc.so.6"], Some("$ORIGIN"));
        fs::write(opt.join("linux-wallpaperengine"), main_elf).unwrap();
        fs::write(opt.join("liblinux-wallpaperengine-lib.so"), helper_elf).unwrap();
        fs::write(opt.join("libcef.so"), b"fake-bundled-cef").unwrap();

        let wrapper = dir.path().join("linux-wallpaperengine");
        fs::write(
            &wrapper,
            format!(
                "#!/bin/bash\nexport LD_LIBRARY_PATH=\"{}/lib:$LD_LIBRARY_PATH\"\ncd {}; exec ./linux-wallpaperengine \"$@\"\n",
                opt.display(),
                opt.display()
            ),
        )
        .unwrap();

        let diag = diagnose_renderer(&wrapper);
        assert_eq!(diag.status, CompatStatus::CefLinkOrderAffected);
        assert_eq!(
            diag.transitive_cef_via.as_deref(),
            Some("liblinux-wallpaperengine-lib.so")
        );
        assert_eq!(
            diag.bundled_libcef,
            Some(opt.join("libcef.so").canonicalize().unwrap())
        );
        assert_eq!(
            diag.resolved_binary,
            Some(opt.join("linux-wallpaperengine").canonicalize().unwrap())
        );
        assert_eq!(diag.wrapper_script, Some(wrapper.canonicalize().unwrap()));
        assert_eq!(diag.upstream_issue.as_deref(), Some(UPSTREAM_ISSUE_URL));
        assert!(
            diag.guidance
                .as_deref()
                .unwrap()
                .contains("do not disable the browser sandbox")
        );
        let sigtrap = diag.format_sigtrap_failure(true);
        assert!(sigtrap.contains("upstream #628"));
        assert!(sigtrap.contains("kept the previous wallpaper"));
    }

    #[test]
    fn reports_ok_when_libcef_precedes_libc_directly() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("linux-wallpaperengine");
        fs::write(
            &bin,
            synthetic_elf64(
                &[
                    "libcef.so",
                    "liblinux-wallpaperengine-lib.so",
                    "libstdc++.so.6",
                    "libc.so.6",
                ],
                Some("$ORIGIN"),
            ),
        )
        .unwrap();

        let diag = diagnose_renderer(&bin);
        assert_eq!(diag.status, CompatStatus::Ok);
        assert!(diag.upstream_issue.is_none());
        assert!(diag.guidance.is_none());
    }

    #[test]
    fn detects_direct_libc_before_direct_libcef() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("linux-wallpaperengine");
        fs::write(
            &bin,
            synthetic_elf64(&["libc.so.6", "libcef.so"], Some("$ORIGIN")),
        )
        .unwrap();

        let diag = diagnose_renderer(&bin);
        assert_eq!(diag.status, CompatStatus::CefLinkOrderAffected);
        assert!(diag.transitive_cef_via.is_none());
    }

    #[test]
    fn reports_no_cef_missing_and_unknown_truthfully() {
        let dir = tempfile::tempdir().unwrap();

        // Missing file
        let missing = diagnose_renderer(&dir.path().join("missing"));
        assert_eq!(missing.status, CompatStatus::NotFound);

        // Renderer without libcef
        let no_cef_dir = dir.path().join("no-cef");
        fs::create_dir(&no_cef_dir).unwrap();
        fs::write(
            no_cef_dir.join("linux-wallpaperengine"),
            synthetic_elf64(
                &["liblinux-wallpaperengine-lib.so", "libc.so.6"],
                Some("$ORIGIN"),
            ),
        )
        .unwrap();
        fs::write(
            no_cef_dir.join("liblinux-wallpaperengine-lib.so"),
            synthetic_elf64(&["libGL.so.1", "libc.so.6"], Some("$ORIGIN")),
        )
        .unwrap();
        let no_cef = diagnose_renderer(&no_cef_dir.join("linux-wallpaperengine"));
        assert_eq!(no_cef.status, CompatStatus::NoCef);

        // Truncated ELF
        let broken = dir.path().join("broken");
        fs::write(&broken, b"\x7fELF\x02\x01truncated").unwrap();
        assert_eq!(diagnose_renderer(&broken).status, CompatStatus::Unknown);

        // Wrapper using shell variable expansion is never guessed or executed
        let dynamic_wrapper = dir.path().join("dynamic-wrapper");
        fs::write(&dynamic_wrapper, "#!/bin/sh\nexec \"$TARGET\" \"$@\"\n").unwrap();
        assert_eq!(
            diagnose_renderer(&dynamic_wrapper).status,
            CompatStatus::Unknown
        );
    }

    #[test]
    fn parses_quoted_wrapper_paths_and_rejects_relative_cd() {
        assert_eq!(
            parse_wrapper_target(
                b"#!/bin/sh\ncd \"/opt/my renderer\"; exec './linux-wallpaperengine' \"$@\"\n"
            ),
            Some(PathBuf::from("/opt/my renderer/./linux-wallpaperengine"))
        );
        assert_eq!(
            parse_wrapper_target(b"#!/bin/sh\nexec /opt/wpe/linux-wallpaperengine \"$@\"\n"),
            Some(PathBuf::from("/opt/wpe/linux-wallpaperengine"))
        );
        assert_eq!(
            parse_wrapper_target(b"#!/bin/sh\ncd relative; exec ./linux-wallpaperengine\n"),
            None
        );
        // Inline comment containing `; exec ...` must not hijack the real exec on a later line.
        assert_eq!(
            parse_wrapper_target(
                b"#!/bin/sh\nexport FOO=bar # note; exec /usr/bin/false\ncd /opt/wpe; exec ./linux-wallpaperengine \"$@\"\n"
            ),
            Some(PathBuf::from("/opt/wpe/./linux-wallpaperengine"))
        );
    }

    #[test]
    fn fails_closed_on_malformed_strtab_transitive_order_and_missing_helper() {
        let dir = tempfile::tempdir().unwrap();

        // Transitive helper linking libc before libcef even when executable omits direct libc.
        let helper_order = dir.path().join("helper-order");
        fs::create_dir(&helper_order).unwrap();
        fs::write(
            helper_order.join("linux-wallpaperengine"),
            synthetic_elf64(&["liblinux-wallpaperengine-lib.so"], Some("$ORIGIN")),
        )
        .unwrap();
        fs::write(
            helper_order.join("liblinux-wallpaperengine-lib.so"),
            synthetic_elf64(&["libc.so.6", "libcef.so"], Some("$ORIGIN")),
        )
        .unwrap();
        let diag = diagnose_renderer(&helper_order.join("linux-wallpaperengine"));
        assert_eq!(diag.status, CompatStatus::CefLinkOrderAffected);
        // Without bundled libcef.so on disk, SIGTRAP message does not falsely say "bundled".
        let msg = diag.format_sigtrap_failure(false);
        assert!(msg.contains("links libc before libcef.so"), "{msg}");
        assert!(!msg.contains("bundled libcef.so"), "{msg}");
        assert!(msg.contains("global loader overrides"), "{msg}");

        // Earlier uninspected direct dep ahead of helper yields Unknown (not false Ok).
        let uninspected = dir.path().join("uninspected");
        fs::create_dir(&uninspected).unwrap();
        fs::write(
            uninspected.join("linux-wallpaperengine"),
            synthetic_elf64(
                &["libmissing-earlier.so", "liblinux-wallpaperengine-lib.so"],
                Some("$ORIGIN"),
            ),
        )
        .unwrap();
        fs::write(
            uninspected.join("liblinux-wallpaperengine-lib.so"),
            synthetic_elf64(&["libcef.so", "libc.so.6"], Some("$ORIGIN")),
        )
        .unwrap();
        assert_eq!(
            diagnose_renderer(&uninspected.join("linux-wallpaperengine")).status,
            CompatStatus::Unknown
        );

        // Missing helper library yields Unknown rather than NoCef.
        let missing_helper = dir.path().join("missing-helper");
        fs::create_dir(&missing_helper).unwrap();
        fs::write(
            missing_helper.join("linux-wallpaperengine"),
            synthetic_elf64(
                &["liblinux-wallpaperengine-lib.so", "libc.so.6"],
                Some("$ORIGIN"),
            ),
        )
        .unwrap();
        assert_eq!(
            diagnose_renderer(&missing_helper.join("linux-wallpaperengine")).status,
            CompatStatus::Unknown
        );

        // Directory is non-regular -> Unknown.
        assert_eq!(
            diagnose_renderer(&missing_helper).status,
            CompatStatus::Unknown
        );

        // Wrapper pointing to a missing binary -> NotFound.
        let missing_wrap = dir.path().join("missing-wrap");
        fs::write(
            &missing_wrap,
            format!(
                "#!/bin/sh\nexec {}/no-such-bin \"$@\"\n",
                dir.path().display()
            ),
        )
        .unwrap();
        assert_eq!(
            diagnose_renderer(&missing_wrap).status,
            CompatStatus::NotFound
        );

        // Corrupt DT_NEEDED string offset (out of DT_STRSZ bounds) -> Unknown, never Ok/NoCef.
        let mut corrupt = synthetic_elf64(&["libc.so.6", "libcef.so"], None);
        // First DT_NEEDED d_val sits at dyn_offset (0x100) + 8.
        corrupt[0x108..0x110].copy_from_slice(&0xffffu64.to_le_bytes());
        let corrupt_bin = dir.path().join("corrupt-strtab");
        fs::write(&corrupt_bin, corrupt).unwrap();
        assert_eq!(
            diagnose_renderer(&corrupt_bin).status,
            CompatStatus::Unknown
        );
    }
}
