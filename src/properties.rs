//! Wallpaper property definitions, saved preferences, and renderer value encoding.

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Component, Path, PathBuf},
};

pub type Overrides = BTreeMap<String, Value>;
const MAX_CONTROLS: usize = 128;
const MAX_CHOICES: usize = 128;
const MAX_VALUE_BYTES: usize = 4096;
const MAX_OVERRIDE_BYTES: usize = 8 * 1024;
const MAX_STORE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct Definition {
    pub key: String,
    pub label: String,
    pub default: Value,
    pub kind: Kind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Boolean,
    Slider { min: f32, max: f32, step: f32 },
    Color,
    Choice(Vec<(String, String)>),
    File,
}

impl Kind {
    pub fn compatible_with(&self, other: &Self) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && !key.starts_with('-')
        && key
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
}

fn safe_text(text: &str, max: usize) -> bool {
    text.len() <= max && !text.chars().any(char::is_control)
}

fn label(value: &Value, fallback: &str) -> String {
    let raw = value.as_str().unwrap_or(fallback);
    let text: String = raw
        .chars()
        .take(512)
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(100)
        .collect();
    if text.trim().is_empty() {
        fallback.into()
    } else {
        text
    }
}

fn number(value: &Value) -> Option<f32> {
    let value = value.as_f64()?;
    let number = value as f32;
    let native = f64::from(number);
    ((number.is_normal() || value == 0.0)
        && (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&native))
    .then_some(if number == 0.0 { 0.0 } else { number })
}

fn decimal(number: f32) -> String {
    if number == 0.0 {
        "0.0".into()
    } else {
        let mut text = number.to_string();
        if !text.contains('.') {
            text.push_str(".0");
        }
        text
    }
}

/// Read the renderer's integer (0..255) or decimal (0..1) vectors. For manifest
/// defaults accept only forms with unambiguous upstream interpretation.
fn color(text: &str, manifest: bool) -> Option<[f32; 4]> {
    if !safe_text(text, 256) {
        return None;
    }
    if let Some(hex) = text.strip_prefix('#') {
        // Renderer manifests interpret a six-digit hex value as packed RGBA
        // without an implicit alpha. User input follows conventional RGB hex.
        let digits = match hex.len() {
            3 | 4 => hex.chars().flat_map(|c| [c, c]).collect::<String>(),
            6 | 8 => hex.to_owned(),
            _ => return None,
        };
        if !digits.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let packed = u32::from_str_radix(&digits, 16).ok()?;
        let packed = if digits.len() == 6 && (!manifest || hex.len() == 3) {
            (packed << 8) | 255
        } else {
            packed
        };
        if manifest && packed > i32::MAX as u32 {
            return None;
        }
        return Some([24, 16, 8, 0].map(|shift| ((packed >> shift) & 255) as f32 / 255.0));
    }
    let normalized = text.replace(',', " ");
    let parts: Vec<_> = normalized.split(' ').collect();
    if !matches!(parts.len(), 3 | 4) {
        return None;
    }
    let fractional = normalized.contains('.');
    let mut rgba = [1.0; 4];
    for (channel, part) in rgba.iter_mut().zip(parts) {
        *channel = if fractional {
            if !part.bytes().all(|c| c.is_ascii_digit() || c == b'.') {
                return None;
            }
            part.parse::<f32>().ok()?
        } else {
            part.parse::<u8>().ok()? as f32 / 255.0
        };
        if !(0.0..=1.0).contains(channel) {
            return None;
        }
    }
    Some(rgba)
}

fn encode_color(rgba: [f32; 4]) -> String {
    let count = if rgba[3] == 1.0 { 3 } else { 4 };
    rgba[..count]
        .iter()
        .copied()
        .map(decimal)
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn color_hex(value: &Value) -> Option<String> {
    let rgba = color(value.as_str()?, false)?;
    let count = if rgba[3] == 1.0 { 3 } else { 4 };
    Some(format!(
        "#{}",
        rgba[..count]
            .iter()
            .map(|v| format!("{:02X}", (v * 255.0).round() as u8))
            .collect::<String>()
    ))
}

// A file tag is written only for an explicit file input. In particular, a
// manifest-derived choice string must remain inert if its property's type changes.
pub fn file_path(value: &Value) -> Option<&str> {
    let map = value.as_object()?;
    if map.len() != 1 {
        return None;
    }
    map.get("file")?.as_str()
}

fn choice(value: &Value) -> Option<String> {
    if let Some(text) = value.as_str() {
        return safe_text(text, 256).then(|| text.into());
    }
    Some(i32::try_from(value.as_i64()?).ok()?.to_string())
}

impl Definition {
    pub fn parse(key: &str, value: &Value) -> Option<Self> {
        if !valid_key(key) {
            return None;
        }
        let raw = &value["value"];
        let (kind, default) = match value["type"].as_str()? {
            "bool" => (
                Kind::Boolean,
                json!(if raw.is_null() { false } else { raw.as_bool()? }),
            ),
            "slider" => {
                let min =
                    number(&value["min"]).or_else(|| value["min"].is_null().then_some(0.0))?;
                let max =
                    number(&value["max"]).or_else(|| value["max"].is_null().then_some(0.0))?;
                let default = number(raw)?;
                if !(min..=max).contains(&default) {
                    return None;
                }
                let range = max - min;
                if !range.is_finite() {
                    return None;
                }
                let step = number(&value["step"]).filter(|&s| s > 0.0).unwrap_or(
                    if value["fraction"].as_bool() == Some(false) {
                        1.0
                    } else {
                        range / 100.0
                    },
                );
                (Kind::Slider { min, max, step }, json!(f64::from(default)))
            }
            "color" => (
                Kind::Color,
                json!(encode_color(color(raw.as_str()?, true)?)),
            ),
            "combo" => {
                let options = value["options"].as_array()?;
                if options.len() > MAX_CHOICES {
                    return None;
                }
                let mut seen = BTreeSet::new();
                let mut entries = Vec::new();
                for option in options {
                    let value = choice(&option["value"])?;
                    if seen.insert(value.clone()) {
                        entries.push((value.clone(), label(&option["label"], &value)));
                    }
                }
                let default = choice(raw)?;
                if !seen.contains(&default) {
                    return None;
                }
                (Kind::Choice(entries), json!(default))
            }
            "file" | "scenetexture" => {
                let raw = if raw.is_null() { "" } else { raw.as_str()? };
                if !safe_text(raw, MAX_VALUE_BYTES) {
                    return None;
                }
                (Kind::File, json!({"file": raw}))
            }
            _ => return None,
        };
        Some(Self {
            key: key.into(),
            label: label(&value["text"], key),
            kind,
            default,
        })
    }

    pub fn normalize(&self, value: &Value) -> Result<Value> {
        let invalid = || anyhow::anyhow!("Invalid value for {}.", self.label);
        Ok(match &self.kind {
            Kind::Boolean => json!(value.as_bool().ok_or_else(invalid)?),
            Kind::Slider { min, max, .. } => {
                let v = number(value)
                    .filter(|v| (*min..=*max).contains(v))
                    .ok_or_else(invalid)?;
                json!(f64::from(v))
            }
            Kind::Color => json!(encode_color(
                value
                    .as_str()
                    .and_then(|s| color(s, false))
                    .ok_or_else(invalid)?
            )),
            Kind::Choice(entries) => {
                let selected = choice(value).ok_or_else(invalid)?;
                ensure!(entries.iter().any(|(v, _)| *v == selected), "{}", invalid());
                json!(selected)
            }
            Kind::File => {
                let path = file_path(value).ok_or_else(invalid)?;
                ensure!(
                    safe_text(path, MAX_VALUE_BYTES)
                        && (path.is_empty()
                            || (Path::new(path).is_absolute()
                                && !Path::new(path)
                                    .components()
                                    .any(|c| c == Component::ParentDir))),
                    "{} needs an absolute local file path.",
                    self.label
                );
                json!({"file": path})
            }
        })
    }

    pub fn encode(&self, value: &Value) -> String {
        match &self.kind {
            Kind::Boolean => if value.as_bool() == Some(true) {
                "1"
            } else {
                "0"
            }
            .into(),
            Kind::Slider { .. } => (value.as_f64().expect("validated slider") as f32).to_string(),
            Kind::File => file_path(value).expect("validated file path").to_owned(),
            _ => value
                .as_str()
                .expect("validated string property")
                .to_owned(),
        }
    }
}

pub fn controls(raw: &Value) -> Vec<Definition> {
    let Some(entries) = raw.as_object() else {
        return Vec::new();
    };
    let mut controls: Vec<_> = entries
        .iter()
        .filter(|(_, value)| !matches!(value["type"].as_str(), None | Some("group" | "text")))
        .collect();
    controls.sort_by_key(|(key, value)| (value["order"].as_i64().unwrap_or(i64::MAX), *key));
    controls
        .into_iter()
        .filter_map(|(key, value)| Definition::parse(key, value))
        .take(MAX_CONTROLS)
        .collect()
}

fn validate_shape(values: &Overrides) -> Result<()> {
    ensure!(values.len() <= MAX_CONTROLS, "Too many property overrides.");
    for (key, value) in values {
        ensure!(valid_key(key), "Invalid property key.");
        ensure!(
            value.is_number()
                || value.is_boolean()
                || value
                    .as_str()
                    .or_else(|| file_path(value))
                    .is_some_and(|s| safe_text(s, MAX_VALUE_BYTES)),
            "Invalid saved property value for {key}."
        );
    }
    ensure!(
        serde_json::to_vec_pretty(values)?.len() <= MAX_OVERRIDE_BYTES,
        "Property overrides exceed 8 KiB."
    );
    Ok(())
}

/// Validates saved overrides against the current project. File defaults stay
/// inert, and only explicitly supplied overrides are eligible for a disk check.
pub fn normalize(raw: &Value, values: &Overrides, check_files: bool) -> Result<Overrides> {
    validate_shape(values)?;
    let mut normalized = Overrides::new();
    for (key, value) in values {
        let Some(def) = Definition::parse(key, &raw[key]) else {
            bail!(
                "Property {key} is no longer supported by this wallpaper. Reset its properties and try again."
            );
        };
        if value == &def.default {
            continue;
        }
        let value = def.normalize(value)?;
        if value == def.default {
            continue;
        }
        if check_files && def.kind == Kind::File {
            let path = file_path(&value).expect("validated file path");
            if !path.is_empty() {
                let metadata = fs::symlink_metadata(path)
                    .with_context(|| format!("Cannot access file for {}.", def.label))?;
                ensure!(metadata.is_file(), "{} needs a regular file.", def.label);
            }
        }
        normalized.insert(key.clone(), value);
    }
    validate_shape(&normalized)?;
    Ok(normalized)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Store {
    version: u32,
    wallpapers: BTreeMap<String, Overrides>,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            version: 1,
            wallpapers: BTreeMap::new(),
        }
    }
}

impl Store {
    pub fn get(&self, id: &str) -> Option<&Overrides> {
        self.wallpapers.get(id)
    }
}

pub fn path() -> PathBuf {
    directories::BaseDirs::new()
        .expect("home directory")
        .config_dir()
        .join("wpe-gallery/properties.json")
}

pub fn read(path: &Path) -> Result<Store> {
    use std::io::Read;
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Store::default()),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        file.metadata()?.is_file(),
        "Properties must be stored in a regular file."
    );
    let mut bytes = Vec::new();
    file.take(MAX_STORE_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_STORE_BYTES,
        "Properties file exceeds 4 MiB."
    );
    let store: Store = serde_json::from_slice(&bytes).context("Read saved properties")?;
    ensure!(
        store.version == 1,
        "Unsupported properties version {}",
        store.version
    );
    for (id, values) in &store.wallpapers {
        ensure!(crate::safety::valid_id(id), "Invalid saved Workshop ID.");
        validate_shape(values)?;
    }
    Ok(store)
}

pub fn save(
    path: &Path,
    id: &str,
    raw: &Value,
    values: &Overrides,
    expected: &Overrides,
) -> Result<Store> {
    ensure!(crate::safety::valid_id(id), "Invalid Workshop ID.");
    let values = normalize(raw, values, false)?;
    let _lock = crate::library::lock_config(path)?;
    let mut store = read(path)?;
    ensure!(
        store
            .get(id)
            .map_or(expected.is_empty(), |saved| saved == expected),
        "Saved properties changed in another window. Reopen the gallery to load them."
    );
    if values.is_empty() {
        store.wallpapers.remove(id);
    } else {
        store.wallpapers.insert(id.into(), values);
    }
    let bytes = serde_json::to_vec_pretty(&store)?;
    ensure!(
        bytes.len() as u64 <= MAX_STORE_BYTES,
        "Properties file exceeds 4 MiB."
    );
    crate::library::write_atomic_bytes(path, &bytes)?;
    Ok(store)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_by_wallpaper_resets_and_keeps_a_conflicting_write() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("properties.json");
        let schema = json!({"visible":{"type":"bool","value":false}});
        let enabled = Overrides::from([("visible".into(), json!(true))]);
        let empty = Overrides::new();
        save(&path, "42", &schema, &enabled, &empty).unwrap();
        save(&path, "43", &schema, &enabled, &empty).unwrap();
        assert!(save(&path, "42", &schema, &empty, &empty).is_err());
        assert_eq!(read(&path).unwrap().get("42"), Some(&enabled));
        let default = Overrides::from([("visible".into(), json!(false))]);
        save(&path, "42", &schema, &default, &enabled).unwrap();
        let store = read(&path).unwrap();
        assert!(store.get("42").is_none());
        assert_eq!(store.get("43"), Some(&enabled));

        let corrupt = br#"{"version":2,"wallpapers":{}}"#;
        fs::write(&path, corrupt).unwrap();
        assert!(save(&path, "42", &schema, &enabled, &empty).is_err());
        assert_eq!(fs::read(path).unwrap(), corrupt);
    }

    #[test]
    fn invalid_values_and_manifest_defaults_stay_inert() {
        let schema = json!({
            "photo":{"type":"file","value":"/unavailable/project-default.png"},
            "speed":{"type":"slider","min":0,"max":2,"value":1},
            "choice":{"type":"combo","value":0,"options":[{"value":0,"label":"Normal"}]},
            "unsupported":{"type":"textinput","value":""}
        });
        let validate = |key: &str, value: Value| {
            normalize(&schema, &Overrides::from([(key.into(), value)]), true)
        };
        assert!(
            normalize(&schema, &Overrides::new(), true)
                .unwrap()
                .is_empty()
        );
        assert!(
            validate("photo", json!({"file":"/unavailable/project-default.png"}))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            validate("photo", json!({"file":""})).unwrap()["photo"],
            json!({"file":""})
        );
        assert!(validate("photo", json!("/unavailable/project-default.png")).is_err());
        for path in [
            "relative",
            "/with/../traversal",
            "/with\0nul",
            "/with\nnewline",
        ] {
            assert!(validate("photo", json!({"file":path})).is_err());
        }
        for bad in [
            json!(3),
            json!(1e-50),
            json!(1e50),
            json!("1.0"),
            Value::Null,
        ] {
            assert!(validate("speed", bad).is_err());
        }
        assert!(validate("choice", json!(1)).is_err());
        assert!(validate("unsupported", json!("x")).is_err());
        assert!(Definition::parse("unsafe", &json!({
            "type":"combo","value":0,"options":[{"value":0,"label":"Valid"},{"value":"with\nnewline","label":"Invalid"}]
        })).is_none());
    }

    #[test]
    fn color_defaults_use_renderer_scale_without_rounding() {
        let def = Definition::parse("tint", &json!({"type":"color","value":"1 0 0"})).unwrap();
        assert_eq!(color_hex(&def.default).unwrap(), "#010000");
        assert_eq!(def.normalize(&json!("#010000")).unwrap(), def.default);
        assert_eq!(
            def.normalize(&json!("#FF000080")).unwrap(),
            "1.0 0.0 0.0 0.5019608"
        );
        assert_eq!(
            Definition::parse("tint", &json!({"type":"color","value":"#00FF00"}))
                .unwrap()
                .default,
            "0.0 0.0 1.0 0.0"
        );
    }
}
