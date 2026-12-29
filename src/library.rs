use crate::{
    backend::{Output, OutputKey},
    browse::SearchMeta,
    media::{self, Resolution},
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fmt, fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Skipped {
    pub path: PathBuf,
    pub reason: String,
}

impl fmt::Display for Skipped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.reason)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Wallpaper {
    pub id: String,
    pub directory: PathBuf,
    pub title: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsupported: Option<String>,
    pub tags: Vec<String>,
    pub description: String,
    pub properties: serde_json::Value,
    pub audio_reactive: bool,
    /// A scene script handles SceneScript cursor events.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cursor_events: bool,
    /// A scene script reads the left button state, `input.cursorLeftDown`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cursor_button: bool,
    pub preview: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_rating: Option<String>,
    pub resolution: Resolution,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub added: Option<i64>,
    /// Steam's download record for this item, when its library has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steam: Option<SteamState>,
    #[serde(skip)]
    pub meta: SearchMeta,
}

/// What Steam's local download record says about an installed item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct SteamState {
    /// Steam knows of a newer version than the one installed.
    pub update_waiting: bool,
}
pub fn libraries() -> Vec<PathBuf> {
    let home = directories::BaseDirs::new()
        .expect("home directory")
        .home_dir()
        .to_path_buf();
    let mut roots = vec![
        home.join(".local/share/Steam"),
        home.join(".steam/steam"),
        home.join("Library/Application Support/Steam"),
    ];
    if let Some(p) = std::env::var_os("PROGRAMFILES(X86)") {
        roots.push(PathBuf::from(p).join("Steam"));
    }
    let mut all = roots.clone();
    for root in roots {
        if let Ok(text) = fs::read_to_string(root.join("steamapps/libraryfolders.vdf")) {
            all.extend(vdf_paths(&text).into_iter().map(PathBuf::from));
        }
    }
    let mut unique = BTreeMap::new();
    for root in all {
        if let Ok(path) = root.canonicalize() {
            unique.insert(path.clone(), path);
        }
    }
    unique.into_values().collect()
}

/// Steam `steamapps` directories to inspect for Workshop items.
/// `NX_WALL_STEAMAPPS` overrides discovery (primarily for isolated tests).
pub fn steamapps_roots() -> Vec<PathBuf> {
    if let Some(override_dir) = std::env::var_os("NX_WALL_STEAMAPPS").filter(|s| !s.is_empty()) {
        return vec![PathBuf::from(override_dir)];
    }
    let mut all: Vec<PathBuf> = libraries()
        .into_iter()
        .map(|root| root.join("steamapps"))
        .collect();
    if let Some(dirs) = directories::BaseDirs::new() {
        all.push(dirs.home_dir().join(".steam/root/steamapps"));
    }
    let mut unique = BTreeMap::new();
    for apps in all {
        if let Ok(path) = apps.canonicalize() {
            unique.insert(path.clone(), path);
        }
    }
    unique.into_values().collect()
}
// Steam's quoted VDF tokens: braces and // comments are structural, escapes are retained.
pub fn vdf_paths(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '/' && chars.peek() == Some(&'/') {
            for c in chars.by_ref() {
                if c == '\n' {
                    break;
                }
            }
        } else if c == '"' {
            let mut value = String::new();
            while let Some(c) = chars.next() {
                if c == '"' {
                    break;
                }
                if c == '\\' {
                    if let Some(c) = chars.next() {
                        value.push(c);
                    }
                } else {
                    value.push(c);
                }
            }
            tokens.push(value);
        }
    }
    tokens
        .windows(2)
        .filter(|t| t[0] == "path")
        .map(|t| t[1].clone())
        .collect()
}
pub fn scan() -> (Vec<Wallpaper>, Vec<Skipped>) {
    let cancel = AtomicBool::new(false);
    scan_with_cancel(&cancel)
}

pub fn scan_with_cancel(cancel: &AtomicBool) -> (Vec<Wallpaper>, Vec<Skipped>) {
    scan_roots_with_cancel(&libraries(), cancel)
}

pub fn scan_roots_with_cancel(
    roots: &[PathBuf],
    cancel: &AtomicBool,
) -> (Vec<Wallpaper>, Vec<Skipped>) {
    let mut paths = Vec::new();
    // The library each path came from, to pair it with that library's record.
    let mut path_roots = Vec::new();
    let mut records = Vec::new();
    let mut warnings = Vec::new();
    for root in roots {
        if cancel.load(Ordering::Relaxed) {
            return (Vec::new(), Vec::new());
        }
        let folder = root.join("steamapps/workshop/content/431960");
        let entries = match fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                warnings.push(Skipped {
                    path: folder,
                    reason: format!("cannot read workshop directory: {e}"),
                });
                continue;
            }
        };
        let mut root_paths = Vec::new();
        for entry in entries {
            match entry {
                Ok(e) => root_paths.push(e.path()),
                Err(e) => warnings.push(Skipped {
                    path: folder.clone(),
                    reason: format!("cannot read directory entry: {e}"),
                }),
            }
        }
        root_paths.sort();
        path_roots.extend(std::iter::repeat_n(records.len(), root_paths.len()));
        paths.extend(root_paths);
        records.push(crate::workshop_state::read(root));
    }

    let mut results: Vec<Option<Result<Wallpaper>>> = (0..paths.len()).map(|_| None).collect();
    crate::safety::parallel_map(
        &paths,
        |path| {
            if cancel.load(Ordering::Relaxed) {
                return Err(anyhow::anyhow!("cancelled"));
            }
            read(path)
        },
        |index, result| {
            results[index] = Some(result);
            !cancel.load(Ordering::Relaxed)
        },
    );
    if cancel.load(Ordering::Relaxed) {
        return (Vec::new(), Vec::new());
    }

    let mut items: BTreeMap<String, Wallpaper> = BTreeMap::new();
    for ((path, result), root) in paths.into_iter().zip(results).zip(path_roots) {
        let Some(result) = result else { continue };
        match result {
            Ok(mut item) => {
                let record = records[root]
                    .as_ref()
                    .zip(item.id.parse::<u64>().ok())
                    .and_then(|(record, id)| record.get(&id));
                if let Some(record) = record {
                    item.updated = record.installed_updated.or(item.updated);
                    item.steam = Some(SteamState {
                        update_waiting: record.update_waiting,
                    });
                }
                if let Some(existing) = items.get(&item.id) {
                    warnings.push(Skipped {
                        path,
                        reason: format!(
                            "duplicate Workshop ID {} (already loaded from {})",
                            item.id,
                            existing.directory.display()
                        ),
                    });
                } else {
                    items.insert(item.id.clone(), item);
                }
            }
            Err(e) => warnings.push(Skipped {
                path,
                reason: format!("{e:#}"),
            }),
        }
    }
    let mut items: Vec<_> = items.into_values().collect();
    items.sort_by(|a, b| {
        a.meta
            .title_lower
            .cmp(&b.meta.title_lower)
            .then(a.id.cmp(&b.id))
    });
    (items, warnings)
}
const MAX_PROJECT_BYTES: u64 = 4 * 1024 * 1024;
pub(crate) fn read_project_json(path: &Path) -> Result<serde_json::Value> {
    read_manifest(path, MAX_PROJECT_BYTES)
}

fn read_manifest(path: &Path, limit: u64) -> Result<serde_json::Value> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options
        .open(path.join("project.json"))
        .context("Open project.json")?;
    anyhow::ensure!(
        file.metadata().context("Inspect project.json")?.is_file(),
        "project.json must be a regular file"
    );
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(file, limit + 1), &mut bytes)
        .context("Read project.json")?;
    anyhow::ensure!(
        bytes.len() as u64 <= limit,
        "project.json exceeds {} MiB",
        limit / 1024 / 1024
    );
    serde_json::from_slice(&bytes).context("Parse project.json")
}
/// Explains why `linux-wallpaperengine` cannot run a `project.json` object, or
/// returns `None` when it has a supported wallpaper type and entry file.
pub fn unsupported_reason(v: &serde_json::Value) -> Option<String> {
    // Match linux-wallpaperengine's ProjectParser: lowercase verbatim, no trimming.
    let kind = v["type"].as_str().filter(|s| !s.is_empty());
    let Some(kind) = kind else {
        return Some(
            if v.get("preset").is_some() || v.get("dependency").is_some() {
                "Wallpaper Engine presets are not supported by linux-wallpaperengine.".into()
            } else {
                "Missing wallpaper type in project.json.".into()
            },
        );
    };
    if !matches!(
        kind.to_ascii_lowercase().as_str(),
        "scene" | "video" | "web"
    ) {
        return Some(format!(
            "Wallpaper type \"{kind}\" is not supported by linux-wallpaperengine."
        ));
    }
    if !v["file"]
        .as_str()
        .is_some_and(|file| !file.trim().is_empty())
    {
        return Some("Missing main wallpaper file in project.json.".into());
    }
    None
}
/// Rejects items whose `project.json` cannot be run by `linux-wallpaperengine`
/// (such as Wallpaper Engine presets without a `type` or `file`), returning the
/// lowercase wallpaper type (for example `"scene"`, `"video"`, or `"web"`).
pub fn runnable_kind(path: &Path) -> Result<String> {
    let v = read_project_json(path)?;
    if let Some(reason) = unsupported_reason(&v) {
        anyhow::bail!("{reason}");
    }
    Ok(v["type"].as_str().unwrap_or_default().to_ascii_lowercase())
}
/// Rejects items whose `project.json` cannot be run by `linux-wallpaperengine`
/// (such as Wallpaper Engine presets without a `type` or `file`).
pub fn check_runnable(path: &Path) -> Result<()> {
    runnable_kind(path).map(|_| ())
}
fn canonical_content_rating(raw: Option<&str>) -> Option<String> {
    let trimmed = raw.map(str::trim).filter(|s| !s.is_empty())?;
    Some(match trimmed.to_ascii_lowercase().as_str() {
        "everyone" => "Everyone".into(),
        "questionable" => "Questionable".into(),
        "mature" => "Mature".into(),
        _ => trimmed.to_owned(),
    })
}

fn read(path: &Path) -> Result<Wallpaper> {
    read_item(path, false)
}

/// A transferred local project can have a name instead of a Workshop ID.
/// The renderer makes the final decision about supported projects.
pub fn read_mobile_project(path: &Path) -> Result<Wallpaper> {
    read_item(path, true)
}

fn read_item(path: &Path, mobile: bool) -> Result<Wallpaper> {
    let root_meta = fs::symlink_metadata(path)?;
    anyhow::ensure!(
        !root_meta.file_type().is_symlink() && root_meta.is_dir(),
        "item path must be a real directory"
    );
    let id = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    anyhow::ensure!(
        !id.is_empty()
            && if mobile {
                path.file_name().and_then(|s| s.to_str()).is_some()
                    && !id.contains(['/', '\\'])
                    && !id.chars().any(char::is_control)
            } else {
                id.bytes().all(|b| b.is_ascii_digit())
            },
        "invalid workshop ID"
    );
    let v = if mobile {
        read_manifest(path, 8 * 1024 * 1024)?
    } else {
        read_project_json(path)?
    };
    let mut unsupported = unsupported_reason(&v);
    let mut kind: String = v["type"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(
            if v.get("preset").is_some() || v.get("dependency").is_some() {
                "preset"
            } else {
                "unknown"
            },
        )
        .into();
    if mobile {
        let file = v["file"].as_str().unwrap_or_default();
        kind.make_ascii_lowercase();
        if kind == "unknown" && file.to_ascii_lowercase().ends_with(".json") {
            kind = "scene".into();
        }
        if kind == "static" {
            kind = "image".into();
        }
        unsupported = match kind.as_str() {
            "web" => Some("Web wallpapers can only be viewed on desktop.".into()),
            "scene" | "image" | "video" if !file.trim().is_empty() => None,
            _ => Some("This project needs a different renderer.".into()),
        };
    }
    // Previews are only read from regular files inside the item directory,
    // whether named by project.json or found by the conventional names.
    let root = path.canonicalize()?;
    let contained = |name: &str| {
        if mobile {
            media::open_contained_file(&root, name).ok()?;
            return Some(path.join(name.replace('\\', "/")));
        }
        let p = path.join(name).canonicalize().ok()?;
        (p.starts_with(&root) && p.is_file()).then_some(p)
    };
    let preview = v["preview"].as_str().and_then(contained).or_else(|| {
        ["preview.gif", "preview.jpg", "preview.png"]
            .into_iter()
            .find_map(contained)
    });
    let preview = preview.or_else(|| {
        (mobile && kind == "image")
            .then(|| v["file"].as_str().and_then(contained))
            .flatten()
    });
    let title: String = v["title"].as_str().unwrap_or(&id).into();
    let description: String = v["description"].as_str().unwrap_or("").into();
    let mut seen_tags = HashSet::new();
    let tags: Vec<String> = v["tags"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str())
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .filter(|t| seen_tags.insert((*t).to_owned()))
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let content_rating = canonical_content_rating(v["contentrating"].as_str());
    let media::Probe {
        resolution,
        pointer,
    } = if mobile {
        // The preview command supplies the actual, uncropped dimensions
        // when the wallpaper is opened. Do not open every scene archive.
        media::Probe {
            resolution: media::Resolution::Unknown,
            pointer: media::Pointer::default(),
        }
    } else {
        media::probe(path, &kind, v["file"].as_str())
    };
    // A transferred tree can include gigabytes of textures on NFS. The
    // mobile browser only needs the project's own timestamp for "Recent".
    let stats = if mobile {
        media::TreeStats {
            updated: root_meta.modified().ok().and_then(|t| {
                t.duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .map(|v| v.as_secs() as i64)
            }),
            ..Default::default()
        }
    } else {
        media::tree_stats(path)
    };
    let meta = SearchMeta::build(
        &title,
        &description,
        &kind,
        &tags,
        content_rating.as_deref(),
        resolution,
    );
    Ok(Wallpaper {
        title,
        directory: path.to_path_buf(),
        id,
        kind,
        unsupported,
        tags,
        description,
        properties: v["general"]["properties"].clone(),
        audio_reactive: v["general"]["supportsaudioprocessing"].as_bool() == Some(true),
        cursor_events: pointer.handlers,
        cursor_button: pointer.button,
        preview,
        content_rating,
        resolution,
        size: stats.size,
        updated: stats.updated,
        added: stats.added,
        steam: None,
        meta,
    })
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assignment {
    pub wallpaper_id: String,
    #[serde(default)]
    pub properties: crate::properties::Overrides,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupMode {
    Clone,
    Span,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayGroup {
    pub mode: GroupMode,
    pub members: BTreeSet<OutputKey>,
    /// Keep explicit overrides attached to the display originally found on a
    /// port, even when the compositor cannot report a stable serial.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub connector_identities: BTreeMap<String, String>,
    pub assignment: Assignment,
}

impl DisplayGroup {
    pub(crate) fn matches_member(&self, key: &OutputKey, output: &Output) -> bool {
        key.matches(output)
            && match key {
                OutputKey::Connector(name) if !self.assignment.properties.is_empty() => {
                    self.connector_identities.get(name) == output.identity.as_ref()
                }
                _ => true,
            }
    }

    pub fn resolve<'a>(&self, outputs: &'a [Output]) -> Result<Vec<&'a Output>> {
        anyhow::ensure!(
            self.members.len() >= 2,
            "A display group requires two or more displays."
        );
        let resolved: Vec<_> = self
            .members
            .iter()
            .map(|key| {
                outputs
                    .iter()
                    .find(|output| self.matches_member(key, output))
                    .with_context(|| format!("Display {} is disconnected or changed.", key.label()))
            })
            .collect::<Result<_>>()?;
        anyhow::ensure!(
            resolved
                .iter()
                .map(|output| &output.name)
                .collect::<BTreeSet<_>>()
                .len()
                == resolved.len(),
            "Two group members resolve to the same connector."
        );
        Ok(resolved)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub version: u32,
    /// Keyed by connector name: displays without an identity, and every display in files
    /// written before identities existed.
    pub outputs: BTreeMap<String, Assignment>,
    /// Keyed by display identity (`backend::Output::identity`), whatever connector it is on.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub displays: BTreeMap<String, Assignment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<DisplayGroup>,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            version: 1,
            outputs: BTreeMap::new(),
            displays: BTreeMap::new(),
            group: None,
        }
    }
}
impl Config {
    pub fn active_assignment(&self, output: &Output, connected: &[Output]) -> Option<&Assignment> {
        if self
            .group
            .as_ref()
            .is_some_and(|group| group.resolve(connected).is_ok())
        {
            self.effective(output)
        } else {
            self.get(output)
        }
    }

    /// The wallpaper for a member when the saved group is enabled.
    pub fn effective(&self, output: &Output) -> Option<&Assignment> {
        self.group
            .as_ref()
            .filter(|group| {
                group
                    .members
                    .iter()
                    .any(|key| group.matches_member(key, output))
            })
            .map(|group| &group.assignment)
            .or_else(|| self.get(output))
    }

    /// The output's entry: by its identity, else by its connector.
    pub fn get(&self, output: &Output) -> Option<&Assignment> {
        output
            .identity
            .as_ref()
            .and_then(|i| self.displays.get(i))
            .or_else(|| self.get_connector(output))
    }
    /// Older connector entries can identify a wallpaper when a monitor gains
    /// an identity. Overrides require an explicit Apply to that display.
    pub(crate) fn get_connector(&self, output: &Output) -> Option<&Assignment> {
        self.outputs
            .get(&output.name)
            .filter(|a| output.identity.is_none() || a.properties.is_empty())
    }
    /// The exact key `insert` uses for `output`, without falling back from a display to its connector.
    pub fn get_exact(&self, output: &Output) -> Option<&Assignment> {
        match &output.identity {
            Some(identity) => self.displays.get(identity),
            None => self.outputs.get(&output.name),
        }
    }
    /// Stores the output's entry under its identity when it has one, else its connector.
    pub fn insert(&mut self, output: &Output, assignment: Assignment) {
        match &output.identity {
            Some(identity) => self.displays.insert(identity.clone(), assignment),
            None => self.outputs.insert(output.name.clone(), assignment),
        };
    }
    pub(crate) fn has_properties(&self) -> bool {
        self.outputs
            .values()
            .chain(self.displays.values())
            .chain(self.group.iter().map(|group| &group.assignment))
            .any(|a| !a.properties.is_empty())
    }

    pub fn is_empty(&self) -> bool {
        self.outputs.is_empty() && self.displays.is_empty() && self.group.is_none()
    }
}
pub fn config_path() -> PathBuf {
    directories::BaseDirs::new()
        .expect("home directory")
        .config_dir()
        .join("linux-wallpaperengine/assignments.json")
}
pub fn load_config(path: &Path) -> Result<Config> {
    Ok(read_config(path)?.unwrap_or_default())
}

pub(crate) fn read_config(path: &Path) -> Result<Option<Config>> {
    let c: Config = match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    validate_config(&c)?;
    Ok(Some(c))
}

fn validate_config(config: &Config) -> Result<()> {
    anyhow::ensure!(
        config.version == 1,
        "unsupported assignments version {}",
        config.version
    );
    if let Some(group) = &config.group {
        anyhow::ensure!(
            group.members.len() >= 2 && crate::safety::valid_id(&group.assignment.wallpaper_id),
            "Invalid display group"
        );
    }
    Ok(())
}

pub fn load_profiles(assignments: &Path) -> Result<BTreeMap<String, Config>> {
    let path = assignments.with_file_name("display-profiles.json");
    let profiles: BTreeMap<String, Config> = match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
        Err(error) => return Err(error.into()),
    };
    for profile in profiles.values() {
        validate_config(profile)?;
    }
    Ok(profiles)
}

pub fn save_profile(assignments: &Path, name: &str) -> Result<()> {
    let name = name.trim();
    anyhow::ensure!(!name.is_empty(), "Enter a display profile name.");
    let _lock = lock_config(assignments)?;
    let mut profiles = load_profiles(assignments)?;
    anyhow::ensure!(
        !profiles.contains_key(name),
        "A display profile with that name already exists."
    );
    let config = load_config(assignments)?;
    anyhow::ensure!(
        !config.is_empty(),
        "Apply a wallpaper before saving a display profile."
    );
    profiles.insert(name.to_owned(), config);
    let mut bytes = serde_json::to_vec_pretty(&profiles)?;
    bytes.push(b'\n');
    write_atomic_bytes(&assignments.with_file_name("display-profiles.json"), &bytes)
}
/// Advisory lock serializing updates and rollbacks on an assignments file.
pub struct ConfigLock(#[allow(dead_code)] fs::File);

pub fn lock_config(path: &Path) -> Result<ConfigLock> {
    let parent = path.parent().unwrap();
    fs::create_dir_all(parent)?;
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    Ok(ConfigLock(lock))
}
pub(crate) fn write_atomic_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let parent = path.parent().unwrap();
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

/// Atomically writes `config` to `path` via a synced temporary file in the same directory.
pub fn write_config(path: &Path, config: &Config) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(config)?;
    bytes.push(b'\n');
    write_atomic_bytes(path, &bytes)
}

/// Exact prior bytes and the expected current bytes for a conditional rollback.
#[derive(Clone, Debug)]
pub struct AssignmentUndo {
    previous: Option<Vec<u8>>,
    written: Vec<u8>,
}

pub(crate) fn edit_assignments_locked<T>(
    _lock: &ConfigLock,
    path: &Path,
    edit: impl FnOnce(&mut Config) -> Result<T>,
) -> Result<(AssignmentUndo, T)> {
    let previous = match fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let mut config: Config = match &previous {
        Some(bytes) => serde_json::from_slice(bytes)?,
        None => Config::default(),
    };
    validate_config(&config)?;
    let result = edit(&mut config)?;
    let mut written = serde_json::to_vec_pretty(&config)?;
    written.push(b'\n');
    write_atomic_bytes(path, &written)?;
    Ok((AssignmentUndo { previous, written }, result))
}

pub(crate) fn assign(config: &mut Config, output: &Output, assignment: Assignment) -> Result<()> {
    anyhow::ensure!(
        !output.name.is_empty() && crate::safety::valid_id(&assignment.wallpaper_id),
        "invalid assignment"
    );
    if output.identity.is_some() {
        config.outputs.remove(&output.name);
    }
    config.insert(output, assignment);
    Ok(())
}

/// Assigns a wallpaper while holding the lock, keeping properties when its ID is unchanged.
pub fn save_assignment_locked(
    lock: &ConfigLock,
    path: &Path,
    output: &Output,
    id: &str,
) -> Result<AssignmentUndo> {
    let (undo, ()) = edit_assignments_locked(lock, path, |config| {
        let assignment = config
            .get_exact(output)
            .or_else(|| config.outputs.get(&output.name))
            .filter(|a| a.wallpaper_id == id)
            .cloned()
            .unwrap_or_else(|| Assignment {
                wallpaper_id: id.into(),
                ..Default::default()
            });
        assign(config, output, assignment)
    })?;
    Ok(undo)
}

pub fn save_assignment(path: &Path, output: &Output, id: &str) -> Result<()> {
    let lock = lock_config(path)?;
    save_assignment_locked(&lock, path, output, id)?;
    Ok(())
}

/// Reverts the write only while the whole file still matches that request.
pub fn restore_assignment_locked(
    _lock: &ConfigLock,
    path: &Path,
    undo: &AssignmentUndo,
) -> Result<()> {
    match fs::read(path) {
        Ok(bytes) if bytes == undo.written => (),
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    if let Some(previous) = &undo.previous {
        write_atomic_bytes(path, previous)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_group_follows_serials_without_overwriting_independent_assignments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("assignments.json");
        let first = Output {
            identity: Some("Acme View 101".into()),
            serial: "101".into(),
            ..connector("DP-1")
        };
        let second = Output {
            identity: Some("Acme View 102".into()),
            serial: "102".into(),
            ..connector("DP-2")
        };
        save_assignment(&path, &first, "111").unwrap();
        save_assignment(&path, &second, "222").unwrap();
        let mut independent = load_config(&path).unwrap();
        assert!(independent.group.is_none());
        independent.group = Some(DisplayGroup {
            mode: GroupMode::Span,
            members: [first.key(), second.key()].into(),
            connector_identities: Default::default(),
            assignment: Assignment {
                wallpaper_id: "333".into(),
                ..Default::default()
            },
        });
        write_config(&path, &independent).unwrap();
        save_profile(&path, "Office").unwrap();
        assert!(save_profile(&path, "Office").is_err());
        let renamed = Output {
            name: "DP-4".into(),
            ..first
        };
        let profiles = load_profiles(&path).unwrap();
        let saved = &profiles["Office"];
        assert_eq!(saved.get(&renamed).unwrap().wallpaper_id, "111");
        assert_eq!(saved.effective(&renamed).unwrap().wallpaper_id, "333");
        let group = saved.group.as_ref().unwrap();
        assert!(group.resolve(std::slice::from_ref(&renamed)).is_err());
        assert_eq!(group.resolve(&[renamed, second]).unwrap()[0].name, "DP-4");
        assert_eq!(load_config(&path).unwrap(), independent);
    }

    #[test]
    fn connector_group_refuses_overrides_on_a_different_reported_display() {
        let first = Output {
            identity: Some("Acme View".into()),
            ..connector("DP-1")
        };
        let second = connector("DP-2");
        let mut group = DisplayGroup {
            mode: GroupMode::Clone,
            members: [first.key(), second.key()].into(),
            connector_identities: [("DP-1".into(), "Acme View".into())].into(),
            assignment: Assignment {
                wallpaper_id: "111".into(),
                properties: [("visible".into(), serde_json::json!(true))].into(),
            },
        };
        assert!(group.resolve(&[first.clone(), second.clone()]).is_ok());
        let replacement = Output {
            identity: Some("Acme Other".into()),
            ..first
        };
        let connected = [replacement, second];
        assert!(group.resolve(&connected).is_err());
        group.assignment.properties.clear();
        assert!(group.resolve(&connected).is_ok());
    }
    #[test]
    fn steam_paths_and_escapes() {
        assert_eq!(
            vdf_paths(
                r#""libraryfolders" { // "path" "wrong"
          "0" { "path" "/games/Steam Library" } "1" { "path" "D:\\Steam" } }"#
            ),
            vec!["/games/Steam Library", "D:\\Steam"]
        );
    }
    #[cfg(unix)]
    #[test]
    fn previews_stay_inside_the_item_directory() {
        let d = tempfile::tempdir().unwrap();
        let item = d.path().join("123");
        fs::create_dir(&item).unwrap();
        fs::write(d.path().join("outside.png"), b"x").unwrap();
        std::os::unix::fs::symlink(d.path().join("outside.png"), item.join("preview.png")).unwrap();
        fs::write(
            item.join("project.json"),
            br#"{"preview":"../outside.png"}"#,
        )
        .unwrap();
        assert_eq!(read(&item).unwrap().preview, None);
        fs::write(item.join("preview.jpg"), b"x").unwrap();
        assert_eq!(
            read(&item).unwrap().preview,
            Some(item.join("preview.jpg").canonicalize().unwrap())
        );
    }
    fn connector(name: &str) -> Output {
        Output {
            name: name.into(),
            ..Default::default()
        }
    }
    #[test]
    fn saving_a_display_replaces_its_connector_entry() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("assignments.json");
        save_assignment(&p, &connector("DP-3"), "123").unwrap();
        save_assignment(&p, &connector("DP-6"), "456").unwrap();
        let mut config = load_config(&p).unwrap();
        config
            .outputs
            .get_mut("DP-6")
            .unwrap()
            .properties
            .insert("color".into(), serde_json::json!("1 0 0"));
        fs::write(&p, serde_json::to_vec(&config).unwrap()).unwrap();
        let display = Output {
            identity: Some("Make Model Serial".into()),
            ..connector("DP-6")
        };
        save_assignment(&p, &display, "456").unwrap();
        let config = load_config(&p).unwrap();
        assert_eq!(config.outputs.keys().collect::<Vec<_>>(), ["DP-3"]);
        assert_eq!(
            config.displays["Make Model Serial"].properties["color"],
            "1 0 0"
        );
    }
    #[test]
    fn assignments_preserve_other_outputs_and_properties() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("assignments.json");
        save_assignment(&p, &connector("DP-1"), "123").unwrap();
        save_assignment(&p, &connector("DP-2"), "456").unwrap();
        let mut config = load_config(&p).unwrap();
        config
            .outputs
            .get_mut("DP-1")
            .unwrap()
            .properties
            .insert("color".into(), serde_json::json!("1 0 0"));
        fs::write(&p, serde_json::to_vec(&config).unwrap()).unwrap();
        save_assignment(&p, &connector("DP-1"), "123").unwrap();
        assert_eq!(
            load_config(&p).unwrap().outputs["DP-1"].properties["color"],
            "1 0 0"
        );
        save_assignment(&p, &connector("DP-1"), "789").unwrap();
        assert!(
            load_config(&p).unwrap().outputs["DP-1"]
                .properties
                .is_empty()
        );
        save_assignment(&p, &connector("DP-1"), "123").unwrap();
        assert_eq!(load_config(&p).unwrap().outputs["DP-1"].wallpaper_id, "123");
        fs::write(&p, b"{broken").unwrap();
        assert!(save_assignment(&p, &connector("DP-1"), "789").is_err());
        assert_eq!(fs::read(&p).unwrap(), b"{broken");
    }
    #[test]
    fn rejects_presets_unsupported_types_and_missing_files() {
        let d = tempfile::tempdir().unwrap();
        let make = |id: &str, json: &str| {
            let item = d.path().join(id);
            fs::create_dir(&item).unwrap();
            fs::write(item.join("project.json"), json).unwrap();
            item
        };
        let scene = make(
            "100",
            r#"{"title":"OK","type":"Scene","file":"scene.json"}"#,
        );
        assert!(check_runnable(&scene).is_ok());
        assert!(read(&scene).unwrap().unsupported.is_none());

        let preset = make(
            "101",
            r#"{"title":"Preset","dependency":"999","preset":{"a":1}}"#,
        );
        let parsed = read(&preset).unwrap();
        assert_eq!(parsed.kind, "preset");
        assert!(parsed.unsupported.as_deref().unwrap().contains("preset"));
        assert!(check_runnable(&preset).is_err());

        let app = make(
            "102",
            r#"{"title":"App","type":"application","file":"a.exe"}"#,
        );
        assert!(check_runnable(&app).is_err());
        assert!(
            read(&app)
                .unwrap()
                .unsupported
                .as_deref()
                .unwrap()
                .contains("application")
        );

        let no_file = make("103", r#"{"title":"NoFile","type":"video"}"#);
        assert!(check_runnable(&no_file).is_err());

        let padded = make(
            "104",
            r#"{"title":"Padded","type":" scene ","file":"scene.json"}"#,
        );
        assert!(check_runnable(&padded).is_err());
        assert!(read(&padded).unwrap().unsupported.is_some());
    }
    #[cfg(unix)]
    #[test]
    fn project_json_rejects_symlinks_and_fifos_without_blocking() {
        let d = tempfile::tempdir().unwrap();
        let outside = d.path().join("outside.json");
        fs::write(
            &outside,
            r#"{"title":"OK","type":"scene","file":"scene.json"}"#,
        )
        .unwrap();

        let linked = d.path().join("200");
        fs::create_dir(&linked).unwrap();
        std::os::unix::fs::symlink(&outside, linked.join("project.json")).unwrap();
        assert!(read(&linked).is_err());
        assert!(check_runnable(&linked).is_err());

        let fifo_item = d.path().join("201");
        fs::create_dir(&fifo_item).unwrap();
        let fifo_path =
            std::ffi::CString::new(fifo_item.join("project.json").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo_path.as_ptr(), 0o600) }, 0);
        assert!(read(&fifo_item).is_err());
        assert!(check_runnable(&fifo_item).is_err());
    }
    #[test]
    fn restore_assignment_reverts_file_absence_connector_keys_and_guards_newer_writes() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("assignments.json");
        let display = Output {
            identity: Some("Make Model Serial".into()),
            ..connector("DP-6")
        };

        // Failed first Apply deletes the newly created file, preserving legacy WPE_BG.
        let lock = lock_config(&p).unwrap();
        let first_undo = save_assignment_locked(&lock, &p, &display, "111").unwrap();
        assert!(p.exists());
        restore_assignment_locked(&lock, &p, &first_undo).unwrap();
        assert!(!p.exists());

        // Failed Apply to an identified display restores its prior connector entry too.
        save_assignment_locked(&lock, &p, &connector("DP-6"), "111").unwrap();
        let migrate_undo = save_assignment_locked(&lock, &p, &display, "222").unwrap();
        let during = load_config(&p).unwrap();
        assert!(!during.outputs.contains_key("DP-6"));
        assert_eq!(during.displays["Make Model Serial"].wallpaper_id, "222");
        restore_assignment_locked(&lock, &p, &migrate_undo).unwrap();
        let restored = load_config(&p).unwrap();
        assert!(restored.displays.is_empty());
        assert_eq!(restored.outputs["DP-6"].wallpaper_id, "111");

        // A later write (even with the same ID after an edit) is never undone by an old undo.
        let stale_undo = save_assignment_locked(&lock, &p, &display, "333").unwrap();
        save_assignment_locked(&lock, &p, &connector("DP-9"), "444").unwrap();
        restore_assignment_locked(&lock, &p, &stale_undo).unwrap();
        let after = load_config(&p).unwrap();
        assert_eq!(after.displays["Make Model Serial"].wallpaper_id, "333");
        assert_eq!(after.outputs["DP-9"].wallpaper_id, "444");
    }

    #[test]
    fn scan_roots_extracts_metadata_deduplicates_tags_and_reports_skipped() {
        let d = tempfile::tempdir().unwrap();
        let lib1 = d.path().join("lib1");
        let lib2 = d.path().join("lib2");
        let w1 = lib1.join("steamapps/workshop/content/431960");
        let w2 = lib2.join("steamapps/workshop/content/431960");
        fs::create_dir_all(&w1).unwrap();
        fs::create_dir_all(&w2).unwrap();

        // Valid scene with loose scene.json, duplicate/whitespace tags, lowercase rating
        let item1 = w1.join("1001");
        fs::create_dir(&item1).unwrap();
        fs::write(
            item1.join("project.json"),
            r#"{"title":"Nebula","type":"Scene","file":"scene.json","contentrating":"everyone","tags":["Space"," ","Space","Calm"]}"#,
        )
        .unwrap();
        fs::write(
            item1.join("scene.json"),
            r#"{"general":{"orthogonalprojection":{"width":3840,"height":2160}}}"#,
        )
        .unwrap();

        // Broken folder -> Skipped diagnostic
        let broken = w1.join("1002");
        fs::create_dir(&broken).unwrap();
        fs::write(broken.join("project.json"), b"{bad").unwrap();

        // Folder without project.json -> Skipped diagnostic
        let missing = w1.join("1004");
        fs::create_dir(&missing).unwrap();

        // Symlink item root -> Skipped diagnostic
        #[cfg(unix)]
        {
            let target = d.path().join("real-target");
            fs::create_dir(&target).unwrap();
            fs::write(
                target.join("project.json"),
                r#"{"title":"Linked","type":"web","file":"index.html"}"#,
            )
            .unwrap();
            std::os::unix::fs::symlink(&target, w1.join("1003")).unwrap();
        }

        // Duplicate Workshop ID in second library -> Skipped diagnostic
        let dup = w2.join("1001");
        fs::create_dir(&dup).unwrap();
        fs::write(
            dup.join("project.json"),
            r#"{"title":"Duplicate","type":"web","file":"index.html"}"#,
        )
        .unwrap();

        let cancel = AtomicBool::new(false);
        let (items, skipped) = scan_roots_with_cancel(&[lib1, lib2], &cancel);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "1001");
        assert_eq!(items[0].tags, vec!["Space", "Calm"]);
        assert_eq!(items[0].content_rating.as_deref(), Some("Everyone"));
        assert_eq!(
            items[0].resolution,
            Resolution::Fixed {
                width: 3840,
                height: 2160
            }
        );
        assert!(items[0].size > 0);
        assert!(items[0].updated.is_some());

        // Broken + missing + duplicate (+ symlink on unix)
        let reason = |path: &Path| {
            skipped
                .iter()
                .find(|s| s.path == path)
                .unwrap_or_else(|| panic!("{} was not skipped", path.display()))
                .reason
                .as_str()
        };
        let not_found = fs::File::open(missing.join("project.json")).unwrap_err();
        assert_eq!(reason(&missing), format!("Open project.json: {not_found}"));
        let broken_reason = reason(&broken);
        assert!(
            broken_reason.starts_with("Parse project.json: "),
            "{broken_reason}"
        );
        assert!(
            skipped
                .iter()
                .any(|s| s.path == dup && s.reason.contains("duplicate Workshop ID"))
        );
        #[cfg(unix)]
        assert!(skipped.iter().any(|s| s.path == w1.join("1003")));
    }

    #[test]
    fn scan_marks_scenes_whose_scripts_handle_the_cursor() {
        let d = tempfile::tempdir().unwrap();
        let content = d.path().join("steamapps/workshop/content/431960");
        for (id, script) in [
            ("1", "export function cursorClick() {}"),
            ("2", "export function update(v) { return v; }"),
            (
                "3",
                "export function update(v) { return input.cursorLeftDown ? 1 : v; }",
            ),
        ] {
            let dir = content.join(id);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("project.json"),
                r#"{"title":"S","type":"scene","file":"scene.json"}"#,
            )
            .unwrap();
            fs::write(
                dir.join("scene.json"),
                serde_json::json!({"objects": [{"alpha": {"script": script, "value": 1}}]})
                    .to_string(),
            )
            .unwrap();
        }
        let (items, _) = scan_roots_with_cancel(&[d.path().to_path_buf()], &AtomicBool::new(false));
        let by_id = |id: &str| items.iter().find(|item| item.id == id).unwrap();
        assert!(by_id("1").cursor_events && !by_id("1").cursor_button);
        assert!(!by_id("2").cursor_events && !by_id("2").cursor_button);
        assert!(!by_id("3").cursor_events && by_id("3").cursor_button);
        let json = serde_json::to_string(&items).unwrap();
        assert_eq!(json.matches(r#""cursor_events":true"#).count(), 1, "{json}");
        assert_eq!(json.matches(r#""cursor_button":true"#).count(), 1, "{json}");
    }

    /// Issue #2: dates and download state come from Steam's record in the
    /// same library folder as the item, never another folder's.
    #[test]
    fn scan_uses_steam_records_from_the_items_own_library() {
        let d = tempfile::tempdir().unwrap();
        let roots = [
            d.path().join("lib0"),
            d.path().join("lib1"),
            d.path().join("lib2"),
            d.path().join("lib3"),
        ];
        let item = |root: &Path, id: &str| {
            let dir = root.join("steamapps/workshop/content/431960").join(id);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("project.json"),
                r#"{"title":"W","type":"web","file":"index.html"}"#,
            )
            .unwrap();
        };
        let record = |root: &Path, items: &[(&str, &str, &str)]| {
            let body: String = items
                .iter()
                .map(|(id, installed, _)| {
                    format!(r#""{id}" {{ "timeupdated" "{installed}" "manifest" "1" }}"#)
                })
                .collect();
            let details: String = items
                .iter()
                .map(|(id, _, latest)| {
                    format!(
                        r#""{id}" {{ "subscribedby" "76561190000000001" "latest_timeupdated" "{latest}" }}"#
                    )
                })
                .collect();
            let folder = root.join("steamapps/workshop");
            fs::create_dir_all(&folder).unwrap();
            fs::write(
                folder.join("appworkshop_431960.acf"),
                format!(
                    r#""AppWorkshop" {{ "appid" "431960" "WorkshopItemsInstalled" {{ {body} }} "WorkshopItemDetails" {{ {details} }} }}"#
                ),
            )
            .unwrap();
        };
        // The first library has a record but no content folder, so its
        // record must not shift onto the next library's items.
        record(
            &roots[0],
            &[
                ("1001", "1400000000", "1400000500"),
                ("1002", "1400000000", "1400000000"),
            ],
        );
        item(&roots[1], "1001");
        item(&roots[2], "1002");
        item(&roots[3], "1003");
        record(&roots[1], &[("1001", "1600000000", "1600000000")]);
        // The next library's record lists 1001 too, and an update for 1002.
        record(
            &roots[2],
            &[
                ("1001", "1500000000", "1500000000"),
                ("1002", "1600000100", "1600000200"),
            ],
        );
        // The last library has no record.
        let (items, _) = scan_roots_with_cancel(&roots, &AtomicBool::new(false));
        let by_id = |id: &str| items.iter().find(|item| item.id == id).unwrap();
        assert_eq!(by_id("1001").updated, Some(1_600_000_000));
        assert_eq!(
            by_id("1001").steam,
            Some(SteamState {
                update_waiting: false
            })
        );
        assert_eq!(by_id("1002").updated, Some(1_600_000_100));
        assert_eq!(
            by_id("1002").steam,
            Some(SteamState {
                update_waiting: true
            })
        );
        assert_eq!(by_id("1003").steam, None);
        assert!(by_id("1003").updated.is_some(), "falls back to file times");
        let json = serde_json::to_string(&items).unwrap();
        assert!(!json.contains("76561190000000001"));
        assert!(
            json.contains(r#""steam":{"update_waiting":true}"#),
            "{json}"
        );
    }
}
