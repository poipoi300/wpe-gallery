//! Offline project folders. Drafts never enter the Workshop library or renderer.
use crate::safety::{Fingerprint, fingerprint};
use anyhow::{Context, Result, bail, ensure};
use serde::de::{MapAccess, Visitor};
use serde_json::value::RawValue;
use std::{
    collections::BTreeMap,
    ffi::{CString, OsStr},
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
    let from = CString::new(from.as_bytes())?;
    let to = CString::new(to.as_bytes())?;
    let fd = parent.as_raw_fd();
    // Both names are single components in the pinned directory.
    if unsafe { libc::renameat2(fd, from.as_ptr(), fd, to.as_ptr(), libc::RENAME_NOREPLACE) } != 0 {
        return Err(io::Error::last_os_error()).context("Commit project folder");
    }
    Ok(())
}

fn portable_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && !name
            .chars()
            .any(|c| c.is_control() || "/\\:\"<>|?*".contains(c))
}

fn referenced_file(dir: &fs::File, field: &str, rel: &str) -> Result<fs::File> {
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
    let file = regular(&parent, OsStr::new(name))?;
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
    let suffix = file.rsplit_once('.').map_or("", |(_, suffix)| suffix);
    match referenced_file(dir, "Main file", &file) {
        Ok(mut package) if draft.kind == "scene" && suffix.eq_ignore_ascii_case("pkg") => {
            check_packed_entry(&mut package, "scene.json", &file)?;
        }
        Ok(_) => (),
        Err(error)
            if draft.kind == "scene"
                && suffix.eq_ignore_ascii_case("json")
                && error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
        {
            let mut package = regular(dir, OsStr::new("scene.pkg"))
                .with_context(|| format!("Main file {file} is missing"))?;
            check_packed_entry(&mut package, &file, "scene.pkg")?;
        }
        Err(error) => return Err(error),
    }
    if let Some(preview) = field(manifest, "preview")?.filter(|preview| !preview.is_empty()) {
        referenced_file(dir, "Preview", &preview)?;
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
