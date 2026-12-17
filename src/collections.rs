//! Persistent favourites and named collections (`$XDG_CONFIG_HOME/wpe-gallery/collections.json`).

use crate::safety;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    io::Write,
    path::{Path, PathBuf},
};

pub const CURRENT_VERSION: u32 = 1;
pub const MAX_COLLECTION_NAME_CHARS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Collections {
    pub version: u32,
    #[serde(default)]
    pub favourites: BTreeSet<String>,
    #[serde(default)]
    pub collections: BTreeMap<String, BTreeSet<String>>,
}

impl Default for Collections {
    fn default() -> Self {
        Self {
            version: CURRENT_VERSION,
            favourites: BTreeSet::new(),
            collections: BTreeMap::new(),
        }
    }
}

#[derive(Debug)]
pub enum UpdateError {
    /// User-facing validation error (empty/duplicate/overlong name, missing collection).
    Validation(String),
    /// Disk, lock, parse, version, or schema failure; existing file is never overwritten.
    Storage(anyhow::Error),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(msg) => f.write_str(msg),
            Self::Storage(err) => write!(f, "{err:#}"),
        }
    }
}

impl std::error::Error for UpdateError {}

/// Validates and trims a proposed collection name.
pub fn normalize_name(raw: &str) -> std::result::Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Collection name cannot be empty.".into());
    }
    if trimmed.chars().count() > MAX_COLLECTION_NAME_CHARS {
        return Err(format!(
            "Collection name must be at most {MAX_COLLECTION_NAME_CHARS} characters."
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err("Collection name cannot contain control characters.".into());
    }
    Ok(trimmed.to_owned())
}

impl Collections {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.version == CURRENT_VERSION,
            "unsupported collections version {}",
            self.version
        );
        for id in &self.favourites {
            ensure!(
                safety::valid_id(id),
                "invalid Workshop ID {id:?} in favourites"
            );
        }
        let mut seen_lower = BTreeSet::new();
        for (name, ids) in &self.collections {
            ensure!(
                name == name.trim(),
                "collection name {name:?} has leading or trailing whitespace"
            );
            normalize_name(name).map_err(anyhow::Error::msg)?;
            let lower = name.to_lowercase();
            ensure!(
                seen_lower.insert(lower),
                "duplicate collection name differing only in case: {name:?}"
            );
            for id in ids {
                ensure!(
                    safety::valid_id(id),
                    "invalid Workshop ID {id:?} in collection {name:?}"
                );
            }
        }
        Ok(())
    }

    pub fn is_favourite(&self, id: &str) -> bool {
        self.favourites.contains(id)
    }

    pub fn in_collection(&self, name: &str, id: &str) -> bool {
        self.collections.get(name).is_some_and(|s| s.contains(id))
    }

    pub fn toggle_favourite(&mut self, id: &str) -> std::result::Result<bool, String> {
        if !safety::valid_id(id) {
            return Err(format!("Invalid Workshop ID {id:?}."));
        }
        if self.favourites.remove(id) {
            Ok(false)
        } else {
            self.favourites.insert(id.to_owned());
            Ok(true)
        }
    }

    pub fn create_collection(
        &mut self,
        raw_name: &str,
        initial_id: Option<&str>,
    ) -> std::result::Result<String, String> {
        let name = normalize_name(raw_name)?;
        if self.has_case_insensitive(&name, None) {
            return Err(format!("A collection named \"{name}\" already exists."));
        }
        let mut members = BTreeSet::new();
        if let Some(id) = initial_id {
            if !safety::valid_id(id) {
                return Err(format!("Invalid Workshop ID {id:?}."));
            }
            members.insert(id.to_owned());
        }
        self.collections.insert(name.clone(), members);
        Ok(name)
    }

    pub fn rename_collection(
        &mut self,
        old_name: &str,
        raw_new_name: &str,
    ) -> std::result::Result<String, String> {
        let new_name = normalize_name(raw_new_name)?;
        if !self.collections.contains_key(old_name) {
            return Err(format!("Collection \"{old_name}\" no longer exists."));
        }
        if old_name == new_name {
            return Ok(new_name);
        }
        if self.has_case_insensitive(&new_name, Some(old_name)) {
            return Err(format!("A collection named \"{new_name}\" already exists."));
        }
        let members = self
            .collections
            .remove(old_name)
            .ok_or_else(|| format!("Collection \"{old_name}\" no longer exists."))?;
        self.collections.insert(new_name.clone(), members);
        Ok(new_name)
    }

    pub fn delete_collection(&mut self, name: &str) -> std::result::Result<(), String> {
        if self.collections.remove(name).is_none() {
            return Err(format!("Collection \"{name}\" no longer exists."));
        }
        Ok(())
    }

    pub fn toggle_membership(&mut self, name: &str, id: &str) -> std::result::Result<bool, String> {
        if !safety::valid_id(id) {
            return Err(format!("Invalid Workshop ID {id:?}."));
        }
        let Some(members) = self.collections.get_mut(name) else {
            return Err(format!("Collection \"{name}\" no longer exists."));
        };
        if members.remove(id) {
            Ok(false)
        } else {
            members.insert(id.to_owned());
            Ok(true)
        }
    }

    fn has_case_insensitive(&self, candidate: &str, ignore: Option<&str>) -> bool {
        let lower = candidate.to_lowercase();
        self.collections
            .keys()
            .any(|k| Some(k.as_str()) != ignore && k.to_lowercase() == lower)
    }
}

pub fn path() -> PathBuf {
    directories::BaseDirs::new()
        .expect("home directory")
        .config_dir()
        .join("wpe-gallery/collections.json")
}

/// Reads and validates `collections.json`. Missing file returns an empty v1 store.
/// Malformed, future-version, or schema-invalid files return `Err`.
pub fn read(path: &Path) -> Result<Collections> {
    let value: Collections = match fs::read(path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("Parse {}", path.display()))?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Collections::default(),
        Err(e) => return Err(e).with_context(|| format!("Read {}", path.display())),
    };
    value
        .validate()
        .with_context(|| format!("Validate {}", path.display()))?;
    Ok(value)
}

/// Acquires `collections.lock`, re-reads and validates `path`, runs `op`, re-validates,
/// and atomically writes the updated JSON via a synced temporary file.
/// Returns the merged persisted state on success; never overwrites an unreadable file.
pub fn update<R>(
    path: &Path,
    op: impl FnOnce(&mut Collections) -> std::result::Result<R, String>,
) -> std::result::Result<(Collections, R), UpdateError> {
    let dir = path
        .parent()
        .context("collections path has no parent directory")
        .map_err(UpdateError::Storage)?;
    fs::create_dir_all(dir)
        .with_context(|| format!("Create {}", dir.display()))
        .map_err(UpdateError::Storage)?;
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))
        .with_context(|| format!("Open lock for {}", path.display()))
        .map_err(UpdateError::Storage)?;
    lock.lock()
        .with_context(|| format!("Lock {}", path.display()))
        .map_err(UpdateError::Storage)?;

    let mut state = read(path).map_err(UpdateError::Storage)?;
    let output = op(&mut state).map_err(UpdateError::Validation)?;
    state.validate().map_err(UpdateError::Storage)?;

    let mut bytes = serde_json::to_vec_pretty(&state)
        .context("Serialize collections")
        .map_err(UpdateError::Storage)?;
    bytes.push(b'\n');
    let mut temp = tempfile::NamedTempFile::new_in(dir)
        .with_context(|| format!("Create temp file in {}", dir.display()))
        .map_err(UpdateError::Storage)?;
    temp.write_all(&bytes)
        .and_then(|()| temp.as_file().sync_all())
        .with_context(|| format!("Write {}", path.display()))
        .map_err(UpdateError::Storage)?;
    temp.persist(path)
        .map_err(|e| anyhow::Error::new(e).context(format!("Replace {}", path.display())))
        .map_err(UpdateError::Storage)?;
    Ok((state, output))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_and_round_trip_preserve_uninstalled_ids() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("wpe-gallery/collections.json");
        assert_eq!(read(&p).unwrap(), Collections::default());

        let (state, added) = update(&p, |c| c.toggle_favourite("999999")).unwrap();
        assert!(added);
        assert!(state.is_favourite("999999"));

        let (state, name) = update(&p, |c| c.create_collection("  Calm  ", Some("1001"))).unwrap();
        assert_eq!(name, "Calm");
        assert!(state.in_collection("Calm", "1001"));

        // Case-only rename is permitted
        let (state, renamed) = update(&p, |c| c.rename_collection("Calm", "calm")).unwrap();
        assert_eq!(renamed, "calm");
        assert!(state.in_collection("calm", "1001"));

        // Reloading preserves both IDs even if neither is installed
        let reloaded = read(&p).unwrap();
        assert!(reloaded.is_favourite("999999"));
        assert!(reloaded.in_collection("calm", "1001"));

        let (state, _) = update(&p, |c| c.delete_collection("calm")).unwrap();
        assert!(!state.collections.contains_key("calm"));
        assert!(state.is_favourite("999999"));
    }

    #[test]
    fn malformed_future_version_and_unknown_fields_are_never_overwritten() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("collections.json");

        for broken in [
            b"{broken".as_slice(),
            br#"{"version":2,"favourites":[],"collections":{}}"#,
            br#"{"version":1,"favorites":["1001"],"collections":{}}"#,
            br#"{"version":1,"favourites":["not-a-number"],"collections":{}}"#,
            br#"{"version":1,"favourites":[],"collections":{"Calm":[],"calm":[]}}"#,
        ] {
            fs::write(&p, broken).unwrap();
            assert!(read(&p).is_err(), "expected read error for {broken:?}");
            let err = update(&p, |c| c.toggle_favourite("1001")).unwrap_err();
            assert!(matches!(err, UpdateError::Storage(_)));
            assert_eq!(fs::read(&p).unwrap(), broken);
        }
    }

    #[test]
    fn name_validation_rules() {
        let mut c = Collections::default();
        assert!(c.create_collection("   ", None).is_err());
        assert!(c.create_collection("bad\nname", None).is_err());
        assert!(c.create_collection(&"a".repeat(65), None).is_err());
        // 64 Unicode chars are allowed even when > 64 UTF-8 bytes
        let unicode_64 = "é".repeat(64);
        assert!(c.create_collection(&unicode_64, None).is_ok());
        assert!(c.create_collection("Space", None).is_ok());
        assert!(c.create_collection("space", None).is_err());
    }

    #[test]
    fn concurrent_updates_merge_without_losing_edits() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("collections.json");
        std::thread::scope(|s| {
            for i in 0..8 {
                let p = p.clone();
                s.spawn(move || {
                    for j in 0..5 {
                        let id = format!("{}", 1000 + i * 10 + j);
                        update(&p, |c| c.toggle_favourite(&id)).unwrap();
                    }
                });
            }
        });
        let final_state = read(&p).unwrap();
        assert_eq!(final_state.favourites.len(), 40);
    }
}
