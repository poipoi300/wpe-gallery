//! The on-disk assignments and the nx-wall request share a wire format.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    path::Path,
};
use wpe_gallery::properties::{Definition, Kind};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Crop {
    pub x: f32,
    pub y: f32,
    pub zoom: f32,
}

impl Default for Crop {
    fn default() -> Self {
        Self {
            x: 0.5,
            y: 0.5,
            zoom: 1.,
        }
    }
}

impl Crop {
    /// [left, top, width, height] relative to the portrait viewport.
    pub fn cover(self, source: [f32; 2], viewport: [f32; 2]) -> [f32; 4] {
        let [w, h] = viewport;
        let scale = (w / source[0]).max(h / source[1]) * self.zoom;
        let width = source[0] * scale;
        let height = source[1] * scale;
        [(w - width) * self.x, (h - height) * self.y, width, height]
    }

    /// Keep the image point under the gesture centre attached to the moving
    /// fingers. Clamp overflow independently on the two axes.
    pub fn transformed(
        self,
        source: [f32; 2],
        viewport: [f32; 2],
        from: [f32; 2],
        to: [f32; 2],
        zoom: f32,
    ) -> Self {
        let [x, y, w, h] = self.cover(source, viewport);
        let zoom = zoom.clamp(1., 4.);
        let factor = zoom / self.zoom;
        let fraction = |size: f32, bound: f32, desired: f32| {
            let overflow = size * factor - bound;
            if overflow > 0.01 {
                (desired / overflow).clamp(0., 1.)
            } else {
                0.5
            }
        };
        Self {
            x: fraction(w, viewport[0], (from[0] - x) * factor - to[0]),
            y: fraction(h, viewport[1], (from[1] - y) * factor - to[1]),
            zoom,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Selection {
    pub project: String,
    #[serde(flatten)]
    pub crop: Crop,
    pub fps: u8,
    #[serde(default)]
    pub properties: BTreeMap<String, String>,
}

impl Selection {
    pub fn new(project: &str) -> Self {
        Self {
            project: project.into(),
            crop: Crop::default(),
            fps: 12,
            properties: BTreeMap::new(),
        }
    }

    pub fn value(&self, def: &Definition) -> Value {
        self.properties
            .get(&def.key)
            .and_then(|raw| {
                let value = match def.kind {
                    Kind::Boolean => json!(raw.parse::<bool>().ok()?),
                    Kind::Slider { .. } => json!(raw.parse::<f32>().ok()?),
                    Kind::File => return None,
                    _ => json!(raw),
                };
                def.normalize(&value).ok()
            })
            .unwrap_or_else(|| def.default.clone())
    }

    pub fn change(&mut self, def: &Definition, value: Value) {
        if matches!(def.kind, Kind::File) {
            return;
        }
        let Ok(value) = def.normalize(&value) else {
            return;
        };
        if value == def.default {
            self.properties.remove(&def.key);
            return;
        }
        let raw = match def.kind {
            Kind::Boolean => value.to_string(),
            Kind::Color => def
                .encode(&value)
                .split_whitespace()
                .take(3)
                .collect::<Vec<_>>()
                .join(" "),
            _ => def.encode(&value),
        };
        self.properties.insert(def.key.clone(), raw);
    }

    fn validated(&self, controls: &[Definition]) -> Self {
        let mut current = Self::new(&self.project);
        current.fps = self.fps.clamp(1, 15);
        current.crop = Crop {
            x: self.crop.x.clamp(0., 1.),
            y: self.crop.y.clamp(0., 1.),
            zoom: self.crop.zoom.clamp(1., 4.),
        };
        for def in controls {
            current.change(def, self.value(def));
        }
        current
    }
}

#[derive(Default, Deserialize)]
pub struct Assignments {
    pub home: Option<Selection>,
    pub lock: Option<Selection>,
}

impl Assignments {
    pub fn read(root: &Path) -> Result<Self> {
        // nx-wall swaps a "current" symlink to publish both screens at once.
        // Resolve the snapshot, then use the gallery's no-follow path walker.
        let snapshot = match root.join("assignments.json").canonicalize() {
            Ok(path) => path,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        let root = root.canonicalize()?;
        let name = snapshot
            .strip_prefix(&root)?
            .to_str()
            .context("Invalid assignment path.")?;
        parse(wpe_gallery::media::open_contained_file(&root, name)?)
    }

    /// When both screens have distinct settings, return Home first and Lock
    /// second. A single version can open without an extra tap.
    pub fn for_project(&self, id: &str, controls: &[Definition]) -> (Selection, Option<Selection>) {
        let mut saved = [self.home.as_ref(), self.lock.as_ref()]
            .into_iter()
            .flatten()
            .filter(|s| s.project == id)
            .map(|s| s.validated(controls));
        let first = saved.next().unwrap_or_else(|| Selection::new(id));
        let alternate = saved.next().filter(|s| s != &first);
        (first, alternate)
    }

    pub fn badge(&self, id: &str) -> Option<&'static str> {
        match (
            self.home.as_ref().is_some_and(|s| s.project == id),
            self.lock.as_ref().is_some_and(|s| s.project == id),
        ) {
            (true, true) => Some("Home + Lock"),
            (true, false) => Some("Home"),
            (false, true) => Some("Lock"),
            _ => None,
        }
    }
}

fn read<T: serde::de::DeserializeOwned + Default>(path: &Path) -> Result<T> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(e.into()),
    };
    parse(file)
}

fn parse<T: serde::de::DeserializeOwned>(file: fs::File) -> Result<T> {
    let mut buf = vec![];
    ensure!(file.metadata()?.is_file(), "Unexpected settings path.");
    file.take(1024 * 1024 + 1).read_to_end(&mut buf)?;
    ensure!(buf.len() <= 1024 * 1024, "Settings file is too large.");
    Ok(serde_json::from_slice(&buf)?)
}

#[derive(Default, Serialize, Deserialize)]
pub struct Favourites(pub BTreeSet<String>);

impl Favourites {
    pub fn read(root: &Path) -> Result<Self> {
        read(&root.join("favourites.json"))
    }

    pub fn toggle(root: &Path, project: &str) -> Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        fs::create_dir_all(root)?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(root.join("favourites.lock"))?;
        lock.try_lock()
            .context("Favourites are being edited in another window.")?;
        let mut fav = Self::read(root)?;
        if !fav.0.remove(project) {
            fav.0.insert(project.into());
        }
        let mut file = tempfile::NamedTempFile::new_in(root)?;
        let bytes = serde_json::to_vec(&fav)?;
        ensure!(bytes.len() <= 1024 * 1024, "Too many favourites.");
        file.write_all(&bytes)?;
        file.persist(root.join("favourites.json"))?;
        Ok(fav)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_atomic_service_snapshots_and_rejects_external_links() {
        use std::os::unix::fs::symlink;
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("phone");
        let snapshot = root.join(".wall-test");
        fs::create_dir_all(&snapshot).unwrap();
        assert_eq!(Assignments::read(&root).unwrap().badge("dawn"), None);
        let assignment = serde_json::to_vec(&json!({"lock": Selection::new("dawn")})).unwrap();
        fs::write(snapshot.join("assignments.json"), &assignment).unwrap();
        symlink(".wall-test", root.join("current")).unwrap();
        symlink("current/assignments.json", root.join("assignments.json")).unwrap();
        assert_eq!(
            Assignments::read(&root).unwrap().badge("dawn"),
            Some("Lock")
        );
        fs::remove_file(root.join("current")).unwrap();
        fs::write(directory.path().join("assignments.json"), &assignment).unwrap();
        symlink("..", root.join("current")).unwrap();
        assert!(Assignments::read(&root).is_err());
    }

    #[test]
    fn different_screen_edits_offer_a_choice_and_identical_edits_open_directly() {
        let mut screens = Assignments {
            home: Some(Selection::new("p")),
            lock: Some(Selection::new("p")),
        };
        assert!(screens.for_project("p", &[]).1.is_none());
        screens.lock.as_mut().unwrap().crop.zoom = 2.;
        let (first, other) = screens.for_project("p", &[]);
        assert_eq!(first.crop.zoom, 1.);
        assert_eq!(other.unwrap().crop.zoom, 2.);
        screens.home = None;
        let (only, other) = screens.for_project("p", &[]);
        assert_eq!(only.crop.zoom, 2.);
        assert!(other.is_none());
        assert_eq!(screens.for_project("q", &[]), (Selection::new("q"), None));
    }

    #[test]
    fn portrait_uses_fraction_of_excess_and_follows_fingers() {
        let c = Crop::default();
        let portrait = [400., 900.];
        let landscape = [1600., 900.];
        assert_eq!(c.cover(landscape, portrait), [-600., 0., 1600., 900.]);
        let moved = c.transformed(landscape, portrait, [200., 400.], [500., 600.], 1.);
        assert_eq!(moved.x, 0.25);
        assert_eq!(moved.y, 0.5);
        let zoom = c.transformed(landscape, portrait, [100., 200.], [100., 200.], 2.);
        let [x, y, w, h] = zoom.cover(landscape, portrait);
        assert!((x + 700. / 1600. * w - 100.).abs() < 0.01);
        assert!((y + 200. / 900. * h - 200.).abs() < 0.01);
        let edge = c.transformed(landscape, portrait, [0., 0.], [1e6, -1e6], 6.);
        assert_eq!((edge.x, edge.y, edge.zoom), (0., 1., 4.));
    }

    #[test]
    fn sends_only_edited_values_as_strings_and_restores_supported_values() {
        let def = Definition::parse("rays", &json!({"type":"bool","value":true})).unwrap();
        let mut s = Selection::new("sample");
        s.change(&def, json!(false));
        s.properties.insert("stale".into(), "0".into());
        s.fps = 200;
        let mut valid = s.validated(std::slice::from_ref(&def));
        assert_eq!(
            json!(valid),
            json!({"project":"sample","fps":15,"x":0.5,"y":0.5,"zoom":1.,"properties":{"rays":"false"}})
        );
        valid.change(&def, json!(true));
        assert!(valid.properties.is_empty());
        let color =
            Definition::parse("sky", &json!({"type":"color","value":"1.0 0.0 0.0"})).unwrap();
        valid.change(&color, json!("#00FF00"));
        assert_eq!(valid.properties["sky"], "0.0 1.0 0.0");
        let menu = Definition::parse(
            "mode",
            &json!({"type":"combo","value":1,"options":[{"value":1},{"value":"night"}]}),
        )
        .unwrap();
        valid.change(&menu, json!("night"));
        assert_eq!(valid.properties["mode"], "night");
    }

    #[test]
    fn named_favourites_persist_and_a_corrupt_file_is_never_replaced() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("nested/phone");
        assert!(
            Favourites::toggle(&root, "example")
                .unwrap()
                .0
                .contains("example")
        );
        assert!(Favourites::read(&root).unwrap().0.contains("example"));
        assert!(Favourites::toggle(&root, "example").unwrap().0.is_empty());
        fs::write(root.join("favourites.json"), "oops").unwrap();
        assert!(Favourites::toggle(&root, "test").is_err());
        assert_eq!(fs::read(root.join("favourites.json")).unwrap(), b"oops");
    }
}
