use crate::steam::SteamItem;
use anyhow::{Context, Result};
use std::{
    fs,
    path::{Path, PathBuf},
};
use wpe_gallery::{
    library::{self, SteamState, Wallpaper},
    properties::{self, Definition, Kind},
};

pub fn root() -> Result<PathBuf> {
    Ok(directories::BaseDirs::new()
        .context("Set HOME or XDG_DATA_HOME to find your wallpapers.")?
        .data_dir()
        .join("wpe-gallery/phone"))
}

#[derive(Default)]
pub struct Library {
    pub items: Vec<Wallpaper>,
    pub skipped: usize,
}

pub fn display_text(text: &str, limit: usize) -> String {
    text.chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(limit)
        .collect()
}

impl Library {
    fn insert(
        &mut self,
        directory: &Path,
        logical: Option<String>,
        steam_record: Option<(Option<i64>, bool)>,
    ) {
        let Ok(mut item) = library::read_mobile_project(directory) else {
            self.skipped += 1;
            return;
        };
        if let Some(id) = logical {
            item.id = id;
        }
        if let Some((updated, update_waiting)) = steam_record {
            item.updated = updated.or(item.updated);
            item.steam = Some(SteamState { update_waiting });
        }
        item.title = display_text(&item.title, 200);
        if item.title.trim().is_empty() {
            item.title = "Untitled wallpaper".into();
        }
        self.items.push(item);
    }
}

pub fn scan(path: &Path, steam: &[SteamItem]) -> Result<Library> {
    let mut library = Library::default();
    match fs::read_dir(path.join("projects")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).context("Could not open the wallpaper library."),
        Ok(entries) => {
            for entry in entries {
                let Ok(entry) = entry else {
                    library.skipped += 1;
                    continue;
                };
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with('.')
                    || name.strip_prefix("steam-").is_some_and(crate::steam::is_id)
                {
                    continue;
                }
                library.insert(&entry.path(), None, None);
            }
        }
    }
    for item in steam {
        if crate::steam::is_id(&item.id) {
            library.insert(
                &item.directory,
                Some(format!("steam-{}", item.id)),
                Some((item.updated, item.update_waiting)),
            );
        } else {
            library.skipped += 1;
        }
    }
    library.items.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(library)
}

fn label(text: &str) -> String {
    let Some(key) = text
        .strip_prefix("ui_browse_properties_")
        .or_else(|| text.strip_prefix("ui_editor_properties_"))
    else {
        return text.to_owned();
    };
    let plain = key.replace('_', " ");
    let mut chars = plain.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => text.to_owned(),
    }
}

pub fn controls(item: &Wallpaper) -> Vec<Definition> {
    if item.kind != "scene" || item.unsupported.is_some() {
        return vec![];
    }
    properties::controls(&item.properties)
        .into_iter()
        .filter_map(|mut def| {
            match &mut def.kind {
                Kind::File => return None,
                Kind::Slider { min, max, step } if *min >= *max || *step <= 0. => return None,
                Kind::Choice(options) => {
                    for (_, caption) in options {
                        *caption = label(caption);
                    }
                }
                _ => {}
            }
            def.label = label(&def.label);
            Some(def)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::symlink;

    #[test]
    fn uses_mobile_manifests_and_rejects_linked_files() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        let project = root.join("projects/local");
        fs::create_dir_all(&project).unwrap();
        let scene = json!({"title":"Dawn","file":"scene.json","general":{"properties":{
            "amount":{"type":"slider","text":"ui_browse_properties_sun_top","value":1,"min":0,"max":10},
            "path":{"type":"file","text":"File","value":""}
        }}});
        fs::write(project.join("project.json"), scene.to_string()).unwrap();
        fs::write(root.join("private"), "unrelated").unwrap();
        symlink(root.join("private"), project.join("preview.jpg")).unwrap();
        symlink(&project, root.join("projects/link")).unwrap();
        let lib = scan(root, &[]).unwrap();
        assert_eq!((lib.items.len(), lib.skipped), (1, 1));
        assert_eq!(lib.items[0].kind, "scene");
        assert!(lib.items[0].preview.is_none());
        let defs = controls(&lib.items[0]);
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].label, "Sun top");
    }
    #[test]
    fn completed_steam_projects_are_read_directly_and_edits_replace_the_cached_listing() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("local");
        let workshop = directory.path().join("Workshop");
        let id = "123";
        fs::create_dir_all(workshop.join(id)).unwrap();
        let manifest = workshop.join(id).join("project.json");
        fs::write(
            &manifest,
            r#"{"title":"Local","type":"web","file":"index.html"}"#,
        )
        .unwrap();
        let item = SteamItem {
            id: id.into(),
            directory: workshop.join(id),
            updated: Some(1_700_000_000),
            update_waiting: false,
        };
        let items = [item];
        assert!(scan(&root, &[]).unwrap().items.is_empty());
        let listed = scan(&root, &items).unwrap();
        assert_eq!((listed.items.len(), listed.skipped), (1, 0));
        let project = &listed.items[0];
        assert!(project.unsupported.is_some());
        assert_eq!(project.id, "steam-123");
        assert_eq!(project.directory, workshop.join(id));
        assert_eq!(project.updated, Some(1_700_000_000));
        assert!(!root.exists());
        fs::write(
            &manifest,
            r#"{"title":"Blank","type":"image","file":"   "}"#,
        )
        .unwrap();
        assert!(scan(&root, &items).unwrap().items[0].unsupported.is_some());
        fs::write(
            &manifest,
            r#"{"title":"Edited","type":"image","file":"sun.png"}"#,
        )
        .unwrap();
        let updated = scan(&root, &items).unwrap();
        assert_eq!(updated.items[0].title, "Edited");
        assert!(updated.items[0].unsupported.is_none());
        let impostor = root.join("projects/steam-123");
        fs::create_dir_all(&impostor).unwrap();
        fs::copy(&manifest, impostor.join("project.json")).unwrap();
        assert_eq!(scan(&root, &items).unwrap().items.len(), 1);
        assert!(scan(&root, &[]).unwrap().items.is_empty());
        fs::remove_file(&manifest).unwrap();
        assert_eq!(scan(&root, &items).unwrap().skipped, 1);
    }
}
