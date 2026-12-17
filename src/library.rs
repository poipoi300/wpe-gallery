use crate::{
    backend::Output,
    browse::SearchMeta,
    media::{self, Resolution},
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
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
    pub preview: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_rating: Option<String>,
    pub resolution: Resolution,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub added: Option<i64>,
    #[serde(skip)]
    pub meta: SearchMeta,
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
        paths.extend(root_paths);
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
    for (path, result) in paths.into_iter().zip(results) {
        let Some(result) = result else { continue };
        match result {
            Ok(item) => {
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
fn read_project_json(path: &Path) -> Result<serde_json::Value> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path.join("project.json"))?;
    anyhow::ensure!(
        file.metadata()?.is_file(),
        "project.json must be a regular file"
    );
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(file, MAX_PROJECT_BYTES + 1),
        &mut bytes,
    )?;
    anyhow::ensure!(
        bytes.len() as u64 <= MAX_PROJECT_BYTES,
        "project.json exceeds 4 MiB"
    );
    Ok(serde_json::from_slice(&bytes)?)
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
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()),
        "invalid workshop ID"
    );
    let v = read_project_json(path)?;
    let unsupported = unsupported_reason(&v);
    let kind: String = v["type"]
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
    // Previews are only read from regular files inside the item directory,
    // whether named by project.json or found by the conventional names.
    let root = path.canonicalize()?;
    let contained = |name: &str| {
        let p = path.join(name).canonicalize().ok()?;
        (p.starts_with(&root) && p.is_file()).then_some(p)
    };
    let preview = v["preview"].as_str().and_then(contained).or_else(|| {
        ["preview.gif", "preview.jpg", "preview.png"]
            .into_iter()
            .find_map(contained)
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
    let resolution = media::probe_resolution(path, &kind, v["file"].as_str());
    let stats = media::tree_stats(path);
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
        preview,
        content_rating,
        resolution,
        size: stats.size,
        updated: stats.updated,
        added: stats.added,
        meta,
    })
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assignment {
    pub wallpaper_id: String,
    #[serde(default)]
    pub properties: BTreeMap<String, serde_json::Value>,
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
}
impl Default for Config {
    fn default() -> Self {
        Self {
            version: 1,
            outputs: BTreeMap::new(),
            displays: BTreeMap::new(),
        }
    }
}
impl Config {
    /// The output's entry: by its identity, else by its connector.
    pub fn get(&self, output: &Output) -> Option<&Assignment> {
        output
            .identity
            .as_ref()
            .and_then(|i| self.displays.get(i))
            .or_else(|| self.outputs.get(&output.name))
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
    pub fn is_empty(&self) -> bool {
        self.outputs.is_empty() && self.displays.is_empty()
    }
}
pub fn config_path() -> PathBuf {
    directories::BaseDirs::new()
        .expect("home directory")
        .config_dir()
        .join("linux-wallpaperengine/assignments.json")
}
pub fn load_config(path: &Path) -> Result<Config> {
    let c: Config = match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
        Err(e) => return Err(e.into()),
    };
    anyhow::ensure!(
        c.version == 1,
        "unsupported assignments version {}",
        c.version
    );
    Ok(c)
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
fn write_config_bytes(path: &Path, config: &Config) -> Result<Vec<u8>> {
    use std::io::Write;
    let parent = path.parent().unwrap();
    fs::create_dir_all(parent)?;
    let mut bytes = serde_json::to_vec_pretty(config)?;
    bytes.push(b'\n');
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(bytes)
}
/// Atomically writes `config` to `path` via a synced temporary file in the same directory.
pub fn write_config(path: &Path, config: &Config) -> Result<()> {
    write_config_bytes(path, config)?;
    Ok(())
}
/// Exact prior state for a single assignment write, guarding rollback against concurrent edits.
#[derive(Clone, Debug)]
pub struct AssignmentUndo {
    existed: bool,
    display_key: Option<String>,
    prev_display: Option<Assignment>,
    connector_key: String,
    prev_connector: Option<Assignment>,
    written_bytes: Vec<u8>,
}
/// Assigns wallpaper `id` to `output` while holding `ConfigLock`, returning the undo record.
pub fn save_assignment_locked(
    _lock: &ConfigLock,
    path: &Path,
    output: &Output,
    id: &str,
) -> Result<AssignmentUndo> {
    anyhow::ensure!(
        !output.name.is_empty() && !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()),
        "invalid assignment"
    );
    let (existed, mut config) = match fs::read(path) {
        Ok(bytes) => {
            let c: Config = serde_json::from_slice(&bytes)?;
            anyhow::ensure!(
                c.version == 1,
                "unsupported assignments version {}",
                c.version
            );
            (true, c)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (false, Config::default()),
        Err(e) => return Err(e.into()),
    };
    let display_key = output.identity.clone();
    let prev_display = display_key
        .as_ref()
        .and_then(|k| config.displays.get(k).cloned());
    let connector_key = output.name.clone();
    let prev_connector = config.outputs.get(&connector_key).cloned();
    let old = config.get(output).filter(|a| a.wallpaper_id == id).cloned();
    if output.identity.is_some() {
        config.outputs.remove(&output.name);
    }
    config.insert(
        output,
        old.unwrap_or(Assignment {
            wallpaper_id: id.into(),
            ..Default::default()
        }),
    );
    let written_bytes = write_config_bytes(path, &config)?;
    Ok(AssignmentUndo {
        existed,
        display_key,
        prev_display,
        connector_key,
        prev_connector,
        written_bytes,
    })
}
/// Assigns wallpaper `id` to `output`, keeping its properties when the wallpaper is unchanged. A
/// display with an identity drops its connector entry so the two never disagree.
pub fn save_assignment(path: &Path, output: &Output, id: &str) -> Result<()> {
    let lock = lock_config(path)?;
    save_assignment_locked(&lock, path, output, id)?;
    Ok(())
}
/// Reverts the exact write recorded in `undo`, restoring file absence and both affected keys,
/// only if `path` still contains the bytes written by that request.
pub fn restore_assignment_locked(
    _lock: &ConfigLock,
    path: &Path,
    undo: &AssignmentUndo,
) -> Result<()> {
    let current_bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if current_bytes != undo.written_bytes {
        return Ok(());
    }
    if !undo.existed {
        match fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        }
    }
    let mut config: Config = serde_json::from_slice(&current_bytes)?;
    if let Some(key) = &undo.display_key {
        match &undo.prev_display {
            Some(prev) => {
                config.displays.insert(key.clone(), prev.clone());
            }
            None => {
                config.displays.remove(key);
            }
        }
    }
    match &undo.prev_connector {
        Some(prev) => {
            config
                .outputs
                .insert(undo.connector_key.clone(), prev.clone());
        }
        None => {
            config.outputs.remove(&undo.connector_key);
        }
    }
    write_config_bytes(path, &config)?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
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

        // Broken + duplicate (+ symlink on unix)
        assert!(skipped.iter().any(|s| s.path == broken));
        assert!(
            skipped
                .iter()
                .any(|s| s.path == dup && s.reason.contains("duplicate Workshop ID"))
        );
        #[cfg(unix)]
        assert!(skipped.iter().any(|s| s.path == w1.join("1003")));
    }
}
