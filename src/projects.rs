//! Offline project folders. Drafts never enter the Workshop library or renderer.
use crate::safety::{Fingerprint, fingerprint};
use anyhow::{Context, Result, bail, ensure};
use serde::de::{MapAccess, Visitor};
use serde_json::value::RawValue;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ffi::{CString, OsStr, OsString},
    fmt, fs,
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Component, Path, PathBuf},
};

const MAX_MANIFEST: u64 = 4 * 1024 * 1024;
const MAX_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const MAX_ENTRIES: usize = 20_000;
const MAX_DEPTH: usize = 32;
const MANIFEST: &str = "project.json";
const DRAFT: &str = "project-";

#[derive(Clone)]
pub struct Store {
    root: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    pub folder: PathBuf,
    pub title: String,
    pub description: String,
    pub kind: String,
}

impl Draft {
    pub fn id(&self) -> &str {
        self.folder
            .file_name()
            .and_then(OsStr::to_str)
            .unwrap_or_default()
    }
}

type Manifest = BTreeMap<String, Box<RawValue>>;
pub type ProjectList = Vec<(PathBuf, Result<Draft, String>)>;

/// What a project file holds, judged by its extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssetKind {
    Image,
    Video,
    Audio,
    Page,
    Stylesheet,
    Script,
    Data,
    Package,
    Other,
}

impl AssetKind {
    pub fn of(path: &str) -> Self {
        let suffix = path
            .rsplit('/')
            .next()
            .and_then(|name| name.rsplit_once('.'))
            .map(|(_, suffix)| suffix.to_ascii_lowercase())
            .unwrap_or_default();
        match suffix.as_str() {
            "png" | "jpg" | "jpeg" | "gif" | "webp" => Self::Image,
            "mp4" | "webm" => Self::Video,
            "mp3" | "ogg" | "wav" | "flac" => Self::Audio,
            "html" | "htm" => Self::Page,
            "css" => Self::Stylesheet,
            "js" | "mjs" => Self::Script,
            "json" => Self::Data,
            "pkg" => Self::Package,
            _ => Self::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Image => "Image",
            Self::Video => "Video",
            Self::Audio => "Audio",
            Self::Page => "Web page",
            Self::Stylesheet => "Stylesheet",
            Self::Script => "Script",
            Self::Data => "JSON",
            Self::Package => "Package",
            Self::Other => "File",
        }
    }
}

/// A file inside a local project, other than its root project.json.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    /// Relative path with `/` separators.
    pub path: String,
    pub size: u64,
    pub kind: AssetKind,
    /// The manifest's main file, or the scene package that holds it.
    pub main: bool,
    pub preview: bool,
    revision: Fingerprint,
}

impl Asset {
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Assets {
    pub items: Vec<Asset>,
    /// Manifest references that do not resolve to a usable file.
    pub missing: Vec<String>,
    /// Files nothing in the project names. `None` when the project type does
    /// not allow a reliable answer (scenes) or the text files exceed the scan budget.
    pub unreferenced: Option<Vec<String>>,
}

const MAX_SCAN_FILE: u64 = 4 * 1024 * 1024;
const MAX_SCAN_TOTAL: u64 = 64 * 1024 * 1024;
const IMAGE_SUFFIXES: &str = "PNG, JPEG, WebP or GIF";
const WEB_TEMPLATE: &str = include_str!("../assets/web-template.html");

impl Store {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn local() -> Result<Self> {
        let dirs = directories::BaseDirs::new().context("Cannot find the user data folder")?;
        let root = dirs.data_local_dir().join("wpe-gallery");
        ensure!(
            !root
                .components()
                .any(|part| part.as_os_str() == "steamapps")
                && !crate::library::libraries()
                    .iter()
                    .any(|steam| root.starts_with(steam)),
            "Local project data must be outside Steam libraries"
        );
        Ok(Self::new(root))
    }

    pub fn list(&self) -> Result<ProjectList> {
        let path = self.root.join("projects");
        let dir = match directory(&path, false) {
            Ok(dir) => dir,
            Err(e)
                if e.downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            {
                return Ok(Vec::new());
            }
            Err(e) => return Err(e),
        };
        let mut rows = Vec::new();
        for entry in fs::read_dir(anchor(&dir))? {
            let name = entry?.file_name();
            let Some(id) = name.to_str().filter(|id| draft_id(id)) else {
                continue;
            };
            let folder = path.join(id);
            let draft = open_dir(&dir, &name)
                .map_err(anyhow::Error::from)
                .and_then(|dir| {
                    dir.lock_shared().context("Lock project for refresh")?;
                    draft_info(&folder, &read_manifest(&dir)?.0)
                })
                .map_err(|e| format!("{e:#}"));
            rows.push((folder, draft));
        }
        rows.sort_by(|(a, _), (b, _)| a.cmp(b));
        Ok(rows)
    }

    pub fn create(&self, source: &Path) -> Result<Draft> {
        let name = source
            .file_name()
            .context("Choose an image or video file")?;
        let parent = directory(source.parent().context("Missing asset folder")?, false)?;
        let file = regular(&parent, name)?;
        let suffix = source
            .extension()
            .and_then(OsStr::to_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        let kind = match suffix.as_str() {
            "png" | "jpg" | "jpeg" | "webp" | "gif" => "image",
            "mp4" | "webm" => "video",
            _ => bail!("Choose a PNG, JPEG, WebP, GIF, MP4 or WebM file"),
        };
        let title = source
            .file_stem()
            .and_then(OsStr::to_str)
            .unwrap_or_default();
        check_metadata(title, "")?;
        let entry = format!("wallpaper.{suffix}");
        let manifest = serde_json::json!({ "title": title.trim(), "type": kind, "file": entry });
        self.stage("projects", DRAFT, |dest, folder| {
            transfer_file(file, Some(dest), OsStr::new(&entry), MAX_BYTES)?;
            let mut output = fs::File::create_new(anchor(dest).join(MANIFEST))?;
            serde_json::to_writer_pretty(&mut output, &manifest)?;
            output.sync_all()?;
            draft_info(&folder, &read_local_manifest(dest)?.0)
        })
    }

    pub fn import(&self, source: &Path) -> Result<Draft> {
        let source = directory(source, false)?;
        source
            .lock_shared()
            .context("Lock source project for reading")?;
        ensure!(
            !self.root.starts_with(fs::read_link(anchor(&source))?),
            "Choose a project folder that does not contain the local project store"
        );
        let (manifest, _) = read_manifest(&source)?;
        check_refs(&source, &manifest)?;
        self.stage("projects", DRAFT, |dest, folder| {
            transfer(&source, Some(dest), 0, &mut Budget::default())?;
            let (mut manifest, fingerprint) = read_manifest(dest)?;
            let before = manifest.len();
            manifest.retain(|key, _| !workshop_key(key));
            if manifest.len() != before {
                write_manifest(dest, &manifest, fingerprint)?;
            }
            draft_info(&folder, &read_local_manifest(dest)?.0)
        })
    }

    pub fn save_metadata(&self, draft: &Draft, title: &str, description: &str) -> Result<Draft> {
        check_metadata(title, description)?;
        let (folder, dir) = self.open(draft.id())?;
        dir.lock().context("Lock project metadata")?;
        let (mut manifest, fingerprint) = read_local_manifest(&dir)?;
        let current = draft_info(&folder, &manifest)?;
        transfer(&dir, None, 0, &mut Budget::default())?;
        for (key, initial, disk, new) in [
            ("title", draft.title.as_str(), current.title.as_str(), title),
            (
                "description",
                draft.description.as_str(),
                current.description.as_str(),
                description,
            ),
        ] {
            if new == initial {
                continue;
            }
            ensure!(
                disk == initial || disk == new,
                "The {key} changed on disk. Refresh from disk before saving it."
            );
            manifest.insert(key.to_owned(), serde_json::value::to_raw_value(new)?);
        }
        write_manifest(&dir, &manifest, fingerprint)?;
        draft_info(&folder, &manifest)
    }

    pub fn validate(&self, id: &str) -> Result<Draft> {
        let (folder, dir) = self.open(id)?;
        dir.lock_shared().context("Lock project for validation")?;
        let (manifest, original) = read_local_manifest(&dir)?;
        transfer(&dir, None, 0, &mut Budget::default())?;
        check_manifest_unchanged(&dir, original)?;
        draft_info(&folder, &manifest)
    }

    pub fn export(&self, id: &str) -> Result<PathBuf> {
        let (_, source) = self.open(id)?;
        source.lock_shared().context("Lock project for export")?;
        self.stage("exports", "export-", |dest, folder| {
            transfer(&source, Some(dest), 0, &mut Budget::default())?;
            read_local_manifest(dest)?;
            Ok(folder)
        })
    }

    /// Creates a web draft from the built-in template.
    pub fn create_web(&self, title: &str) -> Result<Draft> {
        check_metadata(title, "")?;
        let manifest =
            serde_json::json!({ "title": title.trim(), "type": "web", "file": "index.html" });
        self.stage("projects", DRAFT, |dest, folder| {
            let mut page = fs::File::create_new(anchor(dest).join("index.html"))?;
            io::Write::write_all(&mut page, WEB_TEMPLATE.as_bytes())?;
            page.sync_all()?;
            let mut output = fs::File::create_new(anchor(dest).join(MANIFEST))?;
            serde_json::to_writer_pretty(&mut output, &manifest)?;
            output.sync_all()?;
            draft_info(&folder, &read_local_manifest(dest)?.0)
        })
    }

    /// Lists a project's files. Broken references are reported, not fatal,
    /// so a damaged project can still be repaired from here.
    pub fn assets(&self, id: &str) -> Result<Assets> {
        let (_, dir) = self.open(id)?;
        dir.lock_shared().context("Lock project for reading")?;
        let (manifest, _) = read_manifest(&dir)?;
        let draft = draft_info(Path::new(""), &manifest)?;
        let refs = Refs::read(&dir, &draft.kind, &manifest)?;
        let tree = walk(&dir)?;
        let unreferenced = unreferenced(&dir, &draft.kind, &refs, &tree.files)?;
        let mut missing = refs.missing.clone();
        missing.extend(tree.problems);
        let items = tree
            .files
            .into_iter()
            .map(|(path, revision)| refs.asset(path, revision))
            .collect();
        Ok(Assets {
            items,
            missing,
            unreferenced,
        })
    }

    /// Copies a regular file into the project's top folder under its own name.
    pub fn add_asset(&self, id: &str, source: &Path) -> Result<Asset> {
        let (source, name) = open_source(source)?;
        ensure!(
            !name.eq_ignore_ascii_case(MANIFEST),
            "Edit project.json in your own tools instead"
        );
        let (_, dir) = self.open(id)?;
        let size = source.metadata()?.len();
        let check = |dir: &fs::File| -> Result<()> {
            let names = top_names(dir)?;
            ensure!(
                !names.iter().any(|other| other.eq_ignore_ascii_case(&name)),
                "{name} already exists. Select it and use Replace instead."
            );
            check_budget(&walk(dir)?, 1, size, 0)
        };
        {
            dir.lock_shared().context("Lock project for reading")?;
            check(&dir)?;
            dir.unlock()?;
        }
        let incoming = self.incoming(source, &name)?;
        dir.lock().context("Lock project for changes")?;
        draft_manifest(&dir)?;
        check(&dir)?;
        rename_at(
            &incoming.dir,
            OsStr::new(&name),
            &dir,
            OsStr::new(&name),
            libc::RENAME_NOREPLACE,
        )?;
        let (manifest, _) = read_manifest(&dir)?;
        let draft = draft_info(Path::new(""), &manifest)?;
        let refs = Refs::read(&dir, &draft.kind, &manifest)?;
        let revision = fingerprint(&fs::symlink_metadata(anchor(&dir).join(&name))?)?;
        Ok(refs.asset(name, revision))
    }

    /// Replaces a file's contents with a copy of `source`, keeping its name.
    pub fn replace_asset(&self, id: &str, target: &Asset, source: &Path) -> Result<Asset> {
        let (source, name) = open_source(source)?;
        let suffix = |name: &str| {
            name.rsplit_once('.')
                .map(|(_, suffix)| suffix.to_ascii_lowercase())
        };
        ensure!(
            suffix(&name) == suffix(target.name()),
            "Choose a file with the same extension as {}",
            target.name()
        );
        let size = source.metadata()?.len();
        let (_, dir) = self.open(id)?;
        let check = |dir: &fs::File| -> Result<()> {
            let tree = walk(dir)?;
            let current = tree
                .files
                .iter()
                .find(|(path, _)| *path == target.path)
                .map(|(_, revision)| revision);
            ensure!(
                current == Some(&target.revision),
                "{} changed on disk. Refresh from disk before replacing it.",
                target.path
            );
            check_budget(&tree, 0, size, target.revision.size)
        };
        {
            dir.lock_shared().context("Lock project for reading")?;
            check(&dir)?;
            dir.unlock()?;
        }
        let incoming = self.incoming(source, &name)?;
        dir.lock().context("Lock project for changes")?;
        let (manifest, _) = draft_manifest(&dir)?;
        let draft = draft_info(Path::new(""), &manifest)?;
        let refs = Refs::read(&dir, &draft.kind, &manifest)?;
        ensure!(
            size != 0
                || !(refs.protected(&target.path)
                    || refs.preview.as_deref() == Some(target.path.as_str())),
            "{} is used by project.json and cannot be empty",
            target.name()
        );
        if let Some(entry) = refs.packed_entry(&target.path) {
            let mut package = regular(&incoming.dir, OsStr::new(&name))?;
            check_packed_entry(&mut package, &entry, target.name())?;
        }
        check(&dir)?;
        let (parent, target_name) = resolve(&dir, &target.path)?;
        rename_at(&incoming.dir, OsStr::new(&name), &parent, &target_name, 0)?;
        let revision = fingerprint(&fs::symlink_metadata(anchor(&parent).join(&target_name))?)?;
        Ok(refs.asset(target.path.clone(), revision))
    }

    /// Deletes a file from the draft. The main file cannot be removed;
    /// removing the preview also clears the manifest's preview field.
    pub fn remove_asset(&self, id: &str, target: &Asset) -> Result<()> {
        let (_, dir) = self.open(id)?;
        dir.lock().context("Lock project for changes")?;
        let (mut manifest, original) = draft_manifest(&dir)?;
        let draft = draft_info(Path::new(""), &manifest)?;
        let refs = Refs::read(&dir, &draft.kind, &manifest)?;
        ensure!(
            !refs.protected(&target.path),
            "{} is the main file. Point project.json at another file before removing it.",
            target.path
        );
        let (parent, name) = resolve(&dir, &target.path)?;
        ensure!(
            current_revision(&parent, &name)? == target.revision,
            "{} changed on disk. Refresh from disk before removing it.",
            target.path
        );
        if refs.preview.as_deref() == Some(target.path.as_str()) {
            manifest.remove("preview");
            write_manifest(&dir, &manifest, original)?;
        }
        fs::remove_file(anchor(&parent).join(&name))
            .with_context(|| format!("Remove {}", target.path))
    }

    /// Names an image file as the project's preview.
    pub fn set_preview(&self, id: &str, target: &Asset) -> Result<Draft> {
        ensure!(
            AssetKind::of(&target.path) == AssetKind::Image,
            "Choose a {IMAGE_SUFFIXES} file as the preview"
        );
        let (folder, dir) = self.open(id)?;
        dir.lock().context("Lock project for changes")?;
        let (mut manifest, original) = draft_manifest(&dir)?;
        let (parent, name) = resolve(&dir, &target.path)?;
        let revision = current_revision(&parent, &name)?;
        ensure!(
            revision == target.revision,
            "{} changed on disk. Refresh from disk before using it.",
            target.path
        );
        ensure!(revision.size != 0, "{} is empty", target.path);
        manifest.insert(
            "preview".to_owned(),
            serde_json::value::to_raw_value(&target.path)?,
        );
        write_manifest(&dir, &manifest, original)?;
        draft_info(&folder, &manifest)
    }

    /// Copies `source` into a private folder beside the drafts, without
    /// holding any project lock during a long copy.
    fn incoming(&self, source: fs::File, name: &str) -> Result<Incoming> {
        let parent = directory(&self.root.join("projects"), false)?;
        let stage = tempfile::Builder::new()
            .prefix(".incoming-")
            .tempdir_in(anchor(&parent))?;
        let staged = stage
            .path()
            .file_name()
            .context("Missing staging folder name")?;
        let dir = open_dir(&parent, staged)?;
        transfer_file(source, Some(&dir), OsStr::new(name), MAX_BYTES)?;
        Ok(Incoming {
            _stage: stage,
            dir,
            _parent: parent,
        })
    }

    fn open(&self, id: &str) -> Result<(PathBuf, fs::File)> {
        ensure!(draft_id(id), "Invalid local project identifier");
        let folder = self.root.join("projects").join(id);
        let dir = directory(&folder, false)?;
        Ok((folder, dir))
    }

    fn stage<T>(
        &self,
        area: &str,
        prefix: &str,
        fill: impl FnOnce(&fs::File, PathBuf) -> Result<T>,
    ) -> Result<T> {
        let path = self.root.join(area);
        let parent = directory(&path, true)?;
        let stage = tempfile::Builder::new()
            .prefix(".staging-")
            .tempdir_in(anchor(&parent))?;
        let staged = stage
            .path()
            .file_name()
            .context("Missing staging folder name")?;
        let dest = open_dir(&parent, staged)?;
        let suffix = staged
            .to_str()
            .and_then(|name| name.strip_prefix(".staging-"))
            .context("Invalid staging name")?;
        let name = format!("{prefix}{suffix}");
        let result = fill(&dest, path.join(&name))?;
        rename_new(&parent, staged, OsStr::new(&name))?;
        Ok(result)
    }
}

fn draft_id(id: &str) -> bool {
    id.strip_prefix(DRAFT).is_some_and(|suffix| {
        !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

fn anchor(dir: &fs::File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

fn open_dir(parent: &fs::File, name: &OsStr) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(anchor(parent).join(name))
}

fn directory(path: &Path, create: bool) -> Result<fs::File> {
    ensure!(path.is_absolute(), "Enter a full local path");
    let mut dir = fs::File::open("/")?;
    for part in path.components().skip(1) {
        let Component::Normal(name) = part else {
            bail!("Parent directory traversal is not allowed")
        };
        dir = match open_dir(&dir, name) {
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                let mut builder = fs::DirBuilder::new();
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
                match builder.create(anchor(&dir).join(name)) {
                    Ok(()) => (),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                    Err(e) => {
                        return Err(e).with_context(|| format!("Create folder {}", path.display()));
                    }
                }
                open_dir(&dir, name)
            }
            result => result,
        }
        .with_context(|| format!("Open folder {}", path.display()))?;
    }
    Ok(dir)
}

fn regular(dir: &fs::File, name: &OsStr) -> Result<fs::File> {
    let path = anchor(dir).join(name);
    let metadata = fs::symlink_metadata(&path)
        .with_context(|| format!("Cannot find {}", name.to_string_lossy()))?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1,
        "{} must be a regular file without links",
        name.to_string_lossy()
    );
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("Open {}", name.to_string_lossy()))?;
    ensure!(
        fingerprint(&metadata)? == fingerprint(&file.metadata()?)?,
        "{} changed while opening",
        name.to_string_lossy()
    );
    Ok(file)
}

fn rename_new(parent: &fs::File, from: &OsStr, to: &OsStr) -> Result<()> {
    rename_at(parent, from, parent, to, libc::RENAME_NOREPLACE).context("Commit project folder")
}

fn rename_at(
    from_dir: &fs::File,
    from: &OsStr,
    to_dir: &fs::File,
    to: &OsStr,
    flags: libc::c_uint,
) -> Result<()> {
    let from_name = CString::new(from.as_bytes())?;
    let to_name = CString::new(to.as_bytes())?;
    // Both names are single components in pinned directories.
    if unsafe {
        libc::renameat2(
            from_dir.as_raw_fd(),
            from_name.as_ptr(),
            to_dir.as_raw_fd(),
            to_name.as_ptr(),
            flags,
        )
    } != 0
    {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::AlreadyExists {
            bail!("{} already exists", to.to_string_lossy());
        }
        return Err(error).with_context(|| format!("Move {} into place", to.to_string_lossy()));
    }
    Ok(())
}

fn portable_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && !name
            .chars()
            .any(|c| c.is_control() || "/\\:\"<>|?*".contains(c))
}

/// Opens the folder holding a relative project path, one component at a
/// time without following links, and returns it with the final name.
fn resolve_in(dir: &fs::File, field: &str, rel: &str) -> Result<(fs::File, OsString)> {
    ensure!(
        rel.split('/').all(portable_name),
        "{field} must use a relative project path"
    );
    let (folders, name) = rel.rsplit_once('/').unwrap_or(("", rel));
    let mut parent = dir.try_clone()?;
    for folder in folders.split('/').filter(|folder| !folder.is_empty()) {
        parent = open_dir(&parent, OsStr::new(folder))
            .with_context(|| format!("Cannot find folder {folder} in {field}"))?;
    }
    ensure!(name != MANIFEST, "{field} cannot refer to project.json");
    Ok((parent, name.into()))
}

fn resolve(dir: &fs::File, rel: &str) -> Result<(fs::File, OsString)> {
    resolve_in(dir, rel, rel)
}

fn referenced_file(dir: &fs::File, field: &str, rel: &str) -> Result<fs::File> {
    let (parent, name) = resolve_in(dir, field, rel)?;
    let file = regular(&parent, &name)?;
    ensure!(file.metadata()?.len() != 0, "{field} is empty");
    Ok(file)
}

fn read_manifest(dir: &fs::File) -> Result<(Manifest, Fingerprint)> {
    struct Object;
    impl<'de> Visitor<'de> for Object {
        type Value = Manifest;
        fn expecting(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
            fmt.write_str("a project.json object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut manifest = BTreeMap::new();
            while let Some((key, value)) = map.next_entry::<String, Box<RawValue>>()? {
                if manifest.insert(key.clone(), value).is_some() {
                    return Err(serde::de::Error::custom(format!(
                        "duplicate project.json field {key}"
                    )));
                }
            }
            Ok(manifest)
        }
    }
    use serde::Deserializer as _;
    let file = regular(dir, OsStr::new(MANIFEST))?;
    let original = fingerprint(&file.metadata()?)?;
    let mut bytes = Vec::new();
    (&file).take(MAX_MANIFEST + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_MANIFEST,
        "project.json exceeds 4 MiB"
    );
    ensure!(
        fingerprint(&file.metadata()?)? == original,
        "project.json changed while reading"
    );
    let mut de = serde_json::Deserializer::from_slice(&bytes);
    let manifest = de.deserialize_map(Object).context("Read project.json")?;
    de.end().context("Read project.json")?;
    Ok((manifest, original))
}

fn write_manifest(dir: &fs::File, manifest: &Manifest, original: Fingerprint) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(anchor(dir))?;
    serde_json::to_writer(&mut temp, manifest)?;
    ensure!(
        temp.as_file().metadata()?.len() <= MAX_MANIFEST,
        "project.json exceeds 4 MiB"
    );
    temp.as_file().sync_all()?;
    check_manifest_unchanged(dir, original)?;
    temp.persist(anchor(dir).join(MANIFEST))?;
    Ok(())
}

fn check_manifest_unchanged(dir: &fs::File, original: Fingerprint) -> Result<()> {
    ensure!(
        fingerprint(&fs::symlink_metadata(anchor(dir).join(MANIFEST))?)? == original,
        "project.json changed during the operation"
    );
    Ok(())
}

fn field(manifest: &Manifest, key: &str) -> Result<Option<String>> {
    manifest
        .get(key)
        .map(|value| {
            serde_json::from_str(value.get()).with_context(|| format!("{key} must be text"))
        })
        .transpose()
}

fn check_metadata(title: &str, description: &str) -> Result<()> {
    ensure!(
        !title.trim().is_empty()
            && title.chars().count() <= 160
            && !title.chars().any(char::is_control),
        "Enter a title of 1 to 160 characters on one line"
    );
    ensure!(
        description.chars().count() <= 8192
            && !description
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')),
        "Enter a description of up to 8192 characters without control characters"
    );
    Ok(())
}

fn draft_info(folder: &Path, manifest: &Manifest) -> Result<Draft> {
    let title = field(manifest, "title")?.unwrap_or_default();
    let description = field(manifest, "description")?.unwrap_or_default();
    check_metadata(&title, &description)?;
    let kind = field(manifest, "type")?
        .unwrap_or_default()
        .to_ascii_lowercase();
    ensure!(
        matches!(kind.as_str(), "image" | "scene" | "video" | "web"),
        "Project type must be image, scene, video or web"
    );
    Ok(Draft {
        folder: folder.to_owned(),
        title,
        description,
        kind,
    })
}

fn check_refs(dir: &fs::File, manifest: &Manifest) -> Result<()> {
    let draft = draft_info(Path::new(""), manifest)?;
    let file = field(manifest, "file")?.context("project.json needs a main file")?;
    check_main(dir, &draft.kind, &file)?;
    if let Some(preview) = preview(manifest)? {
        referenced_file(dir, "Preview", &preview)?;
    }
    Ok(())
}

fn preview(manifest: &Manifest) -> Result<Option<String>> {
    Ok(field(manifest, "preview")?.filter(|preview| !preview.is_empty()))
}

fn check_main(dir: &fs::File, kind: &str, file: &str) -> Result<()> {
    let suffix = file.rsplit_once('.').map_or("", |(_, suffix)| suffix);
    match referenced_file(dir, "Main file", file) {
        Ok(mut package) if kind == "scene" && suffix.eq_ignore_ascii_case("pkg") => {
            check_packed_entry(&mut package, "scene.json", file)?;
        }
        Ok(_) => (),
        Err(error)
            if kind == "scene"
                && suffix.eq_ignore_ascii_case("json")
                && error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
        {
            let mut package = regular(dir, OsStr::new("scene.pkg"))
                .with_context(|| format!("Main file {file} is missing"))?;
            check_packed_entry(&mut package, file, "scene.pkg")?;
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

fn check_packed_entry(package: &mut fs::File, entry: &str, package_name: &str) -> Result<()> {
    let range = crate::media::pkgv_entry_range(package, entry)
        .with_context(|| format!("Cannot find {entry} in {package_name}"))?;
    ensure!(!range.is_empty(), "{entry} is empty in {package_name}");
    Ok(())
}

fn workshop_key(key: &str) -> bool {
    key.eq_ignore_ascii_case("workshopid") || key.eq_ignore_ascii_case("workshopurl")
}

fn read_local_manifest(dir: &fs::File) -> Result<(Manifest, Fingerprint)> {
    let (manifest, fingerprint) = read_manifest(dir)?;
    check_refs(dir, &manifest)?;
    ensure!(
        !manifest.keys().any(|key| workshop_key(key)),
        "Remove the Workshop ID and URL from project.json for this local draft"
    );
    Ok((manifest, fingerprint))
}

/// The manifest of a draft about to change. Workshop fields stay refused,
/// but broken references do not block repairs.
fn draft_manifest(dir: &fs::File) -> Result<(Manifest, Fingerprint)> {
    let (manifest, original) = read_manifest(dir)?;
    ensure!(
        !manifest.keys().any(|key| workshop_key(key)),
        "Remove the Workshop ID and URL from project.json for this local draft"
    );
    draft_info(Path::new(""), &manifest)?;
    Ok((manifest, original))
}

/// The files project.json depends on, and what is wrong with them.
struct Refs {
    scene: bool,
    main: Option<String>,
    /// scene.pkg when the main scene.json may be read from it.
    package: Option<String>,
    preview: Option<String>,
    missing: Vec<String>,
}

impl Refs {
    fn read(dir: &fs::File, kind: &str, manifest: &Manifest) -> Result<Self> {
        let mut missing = Vec::new();
        let main = field(manifest, "file")?;
        let mut package = None;
        match &main {
            None => missing.push("project.json needs a main file".to_owned()),
            Some(file) => {
                if kind == "scene"
                    && file
                        .rsplit_once('.')
                        .is_some_and(|(_, suffix)| suffix.eq_ignore_ascii_case("json"))
                {
                    package = Some("scene.pkg".to_owned());
                }
                if let Err(error) = check_main(dir, kind, file) {
                    missing.push(format!("{error:#}"));
                }
            }
        }
        let preview = preview(manifest)?;
        if let Some(preview) = &preview
            && let Err(error) = referenced_file(dir, "Preview", preview)
        {
            missing.push(format!("Preview {preview}: {error:#}"));
        }
        Ok(Self {
            scene: kind == "scene",
            main,
            package,
            preview,
            missing,
        })
    }

    fn protected(&self, path: &str) -> bool {
        self.main.as_deref() == Some(path) || self.package.as_deref() == Some(path)
    }

    /// The scene entry a replacement package must still contain.
    fn packed_entry(&self, path: &str) -> Option<String> {
        let main = self.main.as_deref()?;
        if self.package.as_deref() == Some(path) {
            Some(main.to_owned())
        } else if self.scene && main == path && AssetKind::of(path) == AssetKind::Package {
            Some("scene.json".to_owned())
        } else {
            None
        }
    }

    fn asset(&self, path: String, revision: Fingerprint) -> Asset {
        Asset {
            size: revision.size,
            kind: AssetKind::of(&path),
            main: self.protected(&path),
            preview: self.preview.as_deref() == Some(path.as_str()),
            path,
            revision,
        }
    }
}

/// A staging folder addressed through `/proc/self/fd`. Fields drop in
/// order, so the folder is removed while its parent descriptor is still open.
struct Incoming {
    _stage: tempfile::TempDir,
    dir: fs::File,
    _parent: fs::File,
}

fn open_source(source: &Path) -> Result<(fs::File, String)> {
    let name = source.file_name().context("Choose a file to copy")?;
    let parent = directory(source.parent().context("Missing source folder")?, false)?;
    let file = regular(&parent, name)?;
    let name = name
        .to_str()
        .filter(|name| portable_name(name))
        .with_context(|| {
            format!(
                "Rename {} to a portable file name first",
                name.to_string_lossy()
            )
        })?
        .to_owned();
    Ok((file, name))
}

fn current_revision(parent: &fs::File, name: &OsStr) -> Result<Fingerprint> {
    let metadata = fs::symlink_metadata(anchor(parent).join(name))
        .with_context(|| format!("Cannot find {}", name.to_string_lossy()))?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1,
        "{} must be a regular file without links",
        name.to_string_lossy()
    );
    fingerprint(&metadata)
}

fn top_names(dir: &fs::File) -> Result<Vec<String>> {
    fs::read_dir(anchor(dir))?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect()
}

/// Every regular file below `dir` except the root manifest, sorted by path.
/// Entries that validation and export would refuse, such as links or
/// non-portable names, are reported in `problems` and skipped, so the rest
/// of the draft stays listed and repairable.
fn walk(dir: &fs::File) -> Result<Tree> {
    /// Entries below a skipped folder are counted but not listed.
    fn visit(
        dir: &fs::File,
        prefix: &str,
        depth: usize,
        listed: bool,
        tree: &mut Tree,
    ) -> Result<()> {
        ensure!(depth <= MAX_DEPTH, "Project folder exceeds 32 levels");
        for entry in fs::read_dir(anchor(dir))? {
            let entry = entry?;
            tree.entries += 1;
            ensure!(
                tree.entries <= MAX_ENTRIES,
                "Project exceeds 20,000 entries"
            );
            let raw = entry.file_name();
            let kind = entry.file_type()?;
            let portable = raw.to_str().filter(|name| portable_name(name));
            let path = format!("{prefix}{}", raw.to_string_lossy());
            if listed && portable.is_none() {
                tree.problems
                    .push(format!("{path:?} needs a portable file name"));
            }
            let listed = listed && portable.is_some();
            if kind.is_dir() {
                let child = open_dir(dir, &raw)?;
                visit(&child, &format!("{path}/"), depth + 1, listed, tree)?;
            } else if depth == 0 && raw == MANIFEST {
                continue;
            } else if listed && let Ok(revision) = current_revision(dir, &raw) {
                tree.files.push((path, revision));
            } else {
                if !kind.is_symlink() {
                    tree.hidden_bytes += entry.metadata()?.len();
                }
                if listed {
                    tree.problems
                        .push(format!("{path} must be a regular file without links"));
                }
            }
        }
        Ok(())
    }
    let mut tree = Tree {
        files: Vec::new(),
        entries: 0,
        problems: Vec::new(),
        hidden_bytes: 0,
    };
    visit(dir, "", 0, true, &mut tree)?;
    tree.files.sort_by(|(a, _), (b, _)| a.cmp(b));
    tree.problems.sort();
    Ok(tree)
}

struct Tree {
    files: Vec<(String, Fingerprint)>,
    /// Files and folders, including the manifest, as `transfer` counts them.
    entries: usize,
    problems: Vec<String>,
    /// Bytes of skipped entries, which still count against the size limit.
    hidden_bytes: u64,
}

fn check_budget(tree: &Tree, added: usize, size: u64, replaced: u64) -> Result<()> {
    ensure!(
        tree.entries + added <= MAX_ENTRIES,
        "Project would exceed 20,000 entries"
    );
    let total: u64 = tree.hidden_bytes
        + tree
            .files
            .iter()
            .map(|(_, revision)| revision.size)
            .sum::<u64>();
    ensure!(
        total.saturating_sub(replaced).saturating_add(size) <= MAX_BYTES,
        "Project would exceed 8 GiB of assets"
    );
    Ok(())
}

/// Files that nothing in the project names. Image and video projects use
/// only their manifest. Web projects also count a file as used when its
/// name appears in an HTML, CSS, JavaScript or JSON file. Scenes keep most
/// references in packages and extensionless texture names, so they are not judged.
fn unreferenced(
    dir: &fs::File,
    kind: &str,
    refs: &Refs,
    files: &[(String, Fingerprint)],
) -> Result<Option<Vec<String>>> {
    let named = |path: &str| refs.protected(path) || refs.preview.as_deref() == Some(path);
    let texts = match kind {
        "image" | "video" => Vec::new(),
        "web" => {
            let mut texts = Vec::new();
            let mut budget = 0;
            for (path, revision) in files {
                if !matches!(
                    AssetKind::of(path),
                    AssetKind::Page | AssetKind::Stylesheet | AssetKind::Script | AssetKind::Data
                ) {
                    continue;
                }
                budget += revision.size;
                if revision.size > MAX_SCAN_FILE || budget > MAX_SCAN_TOTAL {
                    return Ok(None);
                }
                let (parent, name) = resolve(dir, path)?;
                let mut text = Vec::new();
                (&regular(&parent, &name)?)
                    .take(MAX_SCAN_FILE + 1)
                    .read_to_end(&mut text)?;
                texts.push((path.as_str(), text));
            }
            texts
        }
        _ => return Ok(None),
    };
    // Each name-like token maps to the first text file holding it and whether
    // another file holds it too, so a file never counts as naming itself.
    let mut tokens: HashMap<Vec<u8>, (usize, bool)> = HashMap::new();
    for (index, (_, text)) in texts.iter().enumerate() {
        for token in names_in(text) {
            let seen = tokens.entry(token).or_insert((index, false));
            seen.1 |= seen.0 != index;
        }
    }
    let mentioned = |path: &str| {
        let name = path.rsplit('/').next().unwrap_or(path);
        let source = texts.iter().position(|(source, _)| *source == path);
        [name.to_owned(), percent_encode(name)].iter().any(|name| {
            tokens
                .get(name.as_bytes())
                .is_some_and(|&(first, more)| more || Some(first) != source)
        })
    };
    Ok(Some(
        files
            .iter()
            .map(|(path, _)| path.as_str())
            .filter(|path| !named(path) && !mentioned(path))
            .map(str::to_owned)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
    ))
}

/// File-name candidates in a text file, each found in one pass:
/// - every word between separators, split again at `/`
/// - the last path segment of every quoted, bracketed or tag-delimited
///   string, without its query or fragment, so names with spaces or
///   parentheses such as `photo (1).jpg` count. Percent-encoded segments
///   are also added decoded.
fn names_in(text: &[u8]) -> impl Iterator<Item = Vec<u8>> + '_ {
    let words = text
        .split(|byte| !name_byte(*byte))
        .flat_map(|word| word.split(|byte| *byte == b'/'))
        .filter(|word| !word.is_empty())
        .map(<[u8]>::to_vec);
    // Each quote and the brackets are split separately: a quoted name may
    // hold parentheses or another quote (`"it's.png"`), and `url(...)` may
    // hold an unquoted name.
    let strings = [&b"\"\n"[..], &b"'\n"[..], &b"`\n"[..], &b"()<>\n"[..]]
        .into_iter()
        .flat_map(move |delimiters| text.split(move |byte| delimiters.contains(byte)))
        .filter_map(|segment| {
            let end = segment
                .iter()
                .position(|byte| matches!(byte, b'?' | b'#'))
                .unwrap_or(segment.len());
            let last = segment[..end].rsplit(|byte| *byte == b'/').next()?;
            let name = last.trim_ascii();
            (!name.is_empty() && name.len() <= 255).then_some(name)
        })
        .flat_map(|name| {
            let decoded = name.contains(&b'%').then(|| percent_decode(name));
            std::iter::once(name.to_vec()).chain(decoded)
        });
    words.chain(strings)
}

fn percent_decode(text: &[u8]) -> Vec<u8> {
    let mut decoded = Vec::with_capacity(text.len());
    let mut index = 0;
    while index < text.len() {
        let hex = text
            .get(index + 1..index + 3)
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match (text[index], hex) {
            (b'%', Some(byte)) => {
                decoded.push(byte);
                index += 3;
            }
            (byte, _) => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    decoded
}

/// Bytes that can appear in a file name inside HTML, CSS, JavaScript or JSON
/// text. Quotes, spaces, brackets and URL or markup punctuation end a token.
fn name_byte(byte: u8) -> bool {
    !byte.is_ascii_whitespace() && !br#"'"`()[]{}<>,;=?#&|\*!^"#.contains(&byte)
}

fn percent_encode(name: &str) -> String {
    name.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

#[derive(Default)]
struct Budget {
    files: usize,
    bytes: u64,
}

fn transfer(
    source: &fs::File,
    destination: Option<&fs::File>,
    depth: usize,
    budget: &mut Budget,
) -> Result<()> {
    ensure!(depth <= MAX_DEPTH, "Project folder exceeds 32 levels");
    let original = fingerprint(&source.metadata()?)?;
    for entry in fs::read_dir(anchor(source))? {
        let entry = entry?;
        let name = entry.file_name();
        ensure!(
            name.to_str().is_some_and(portable_name),
            "Invalid project filename: {}",
            name.to_string_lossy()
        );
        budget.files += 1;
        ensure!(
            budget.files <= MAX_ENTRIES,
            "Project exceeds 20,000 entries"
        );
        let kind = entry.file_type()?;
        if kind.is_dir() {
            let child = open_dir(source, &name)?;
            let copy = destination
                .map(|dir| {
                    fs::create_dir(anchor(dir).join(&name))?;
                    open_dir(dir, &name)
                })
                .transpose()?;
            transfer(&child, copy.as_ref(), depth + 1, budget)?;
        } else {
            ensure!(
                kind.is_file(),
                "{} must be a regular file or folder",
                name.to_string_lossy()
            );
            let file = regular(source, &name)?;
            if depth == 0 && name == MANIFEST {
                transfer_file(file, destination, &name, MAX_MANIFEST)?;
            } else {
                budget.bytes += transfer_file(file, destination, &name, MAX_BYTES - budget.bytes)?;
            }
        }
    }
    ensure!(
        fingerprint(&source.metadata()?)? == original,
        "Project folder changed during the operation"
    );
    Ok(())
}

fn transfer_file(
    file: fs::File,
    dest: Option<&fs::File>,
    name: &OsStr,
    remaining: u64,
) -> Result<u64> {
    let original = fingerprint(&file.metadata()?)?;
    ensure!(
        original.size <= remaining,
        "Project file size limit exceeded at {}",
        name.to_string_lossy()
    );
    if let Some(dest) = dest {
        let mut output = fs::File::create_new(anchor(dest).join(name))?;
        let bytes = io::copy(&mut (&file).take(original.size + 1), &mut output)?;
        ensure!(
            bytes == original.size && fingerprint(&file.metadata()?)? == original,
            "{} changed while copying",
            name.to_string_lossy()
        );
    }
    Ok(original.size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staged_commit_preserves_a_destination_created_before_rename() {
        let scratch = tempfile::tempdir().unwrap();
        fs::create_dir(scratch.path().join("staged")).unwrap();
        fs::create_dir(scratch.path().join("existing")).unwrap();
        let dir = directory(scratch.path(), false).unwrap();
        assert!(rename_new(&dir, OsStr::new("staged"), OsStr::new("existing")).is_err());
        assert!(scratch.path().join("staged").is_dir());
        assert!(scratch.path().join("existing").is_dir());
    }

    #[test]
    fn the_root_manifest_does_not_use_the_asset_budget() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = directory(scratch.path(), false).unwrap();
        fs::write(scratch.path().join(MANIFEST), b"{}").unwrap();
        fs::write(scratch.path().join("one-byte"), b"a").unwrap();
        let mut budget = Budget {
            files: 0,
            bytes: MAX_BYTES - 1,
        };
        transfer(&dir, None, 0, &mut budget).unwrap();
        assert_eq!(budget.bytes, MAX_BYTES);
    }
}
