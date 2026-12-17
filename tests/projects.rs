#![cfg(target_os = "linux")]

use std::{fs, path::Path};
use wpe_gallery::projects::Store;

fn fixture(dir: &Path, kind: &str, entry: &str) {
    fs::create_dir_all(dir.join(entry).parent().unwrap()).unwrap();
    fs::write(dir.join(entry), b"original synthetic asset").unwrap();
    fs::write(
        dir.join("project.json"),
        serde_json::json!({
            "title": "Original",
            "description": "This is a scratch project.",
            "type": kind,
            "file": entry,
            "workshopid": "42",
            "external": {"keep": true},
        })
        .to_string(),
    )
    .unwrap();
}

#[test]
fn copy_edit_validate_and_export_all_project_types() {
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::new(scratch.path().join("data"));
    for (kind, entry) in [
        ("image", "assets/blue.png"),
        ("video", "assets/loop.mp4"),
        ("scene", "assets/scene.json"),
        ("web", "assets/index.html"),
    ] {
        let source = scratch.path().join(kind);
        fixture(&source, kind, entry);
        let original = fs::read(source.join("project.json")).unwrap();
        let draft = store.import(&source).unwrap();
        assert_eq!(draft.kind, kind);
        let manifest = draft.folder.join("project.json");
        let on_disk = fs::read_to_string(&manifest).unwrap();
        assert!(!on_disk.contains("workshopid"));
        fs::write(
            &manifest,
            on_disk.replace("\"keep\":true", "\"keep\": 123456789012345678901"),
        )
        .unwrap();
        fs::write(draft.folder.join("assets/extra.txt"), b"added externally").unwrap();
        let saved = store
            .save_metadata(&draft, "Edited", "First line\nSecond line")
            .unwrap();
        assert_eq!(saved.title, "Edited");
        assert_eq!(store.validate(saved.id()).unwrap(), saved);
        let exported = store.export(saved.id()).unwrap();
        assert_ne!(exported, store.export(saved.id()).unwrap());
        assert_eq!(
            fs::read(exported.join(entry)).unwrap(),
            b"original synthetic asset"
        );
        assert_eq!(
            fs::read(exported.join("assets/extra.txt")).unwrap(),
            b"added externally"
        );
        assert!(
            fs::read_to_string(exported.join("project.json"))
                .unwrap()
                .contains("123456789012345678901")
        );
        assert_eq!(
            store.import(&exported).unwrap().description,
            "First line\nSecond line"
        );
        assert_eq!(fs::read(source.join("project.json")).unwrap(), original);
    }
    assert_eq!(store.list().unwrap().len(), 8);
}

#[test]
fn create_from_image_and_video_preserves_the_source() {
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::new(scratch.path().join("data"));
    let png = scratch.path().join("Blue.png");
    image::RgbImage::from_pixel(3, 2, image::Rgb([63, 110, 169]))
        .save(&png)
        .unwrap();
    let mp4 = scratch.path().join("Loop.mp4");
    fs::write(&mp4, b"\0\0\0\x18ftypisom\0\0\0\0isommp42").unwrap();
    for (asset, kind) in [(png, "image"), (mp4, "video")] {
        let data = fs::read(&asset).unwrap();
        let draft = store.create(&asset).unwrap();
        let export = store.export(draft.id()).unwrap();
        assert_eq!(draft.kind, kind);
        let name = format!("wallpaper.{}", asset.extension().unwrap().to_str().unwrap());
        assert_eq!(fs::read(export.join(name)).unwrap(), data);
        assert_eq!(fs::read(asset).unwrap(), data);
    }
}

#[test]
fn imports_a_scene_whose_entry_is_inside_its_package() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("scene");
    fixture(&source, "scene", "scene.json");
    let scene = source.join("scene.json");
    let mut entry = vec![b' '; 4 * 1024 * 1024 + 1];
    entry[..2].copy_from_slice(b"{}");
    let mut package = Vec::new();
    for bytes in [b"PKGV0023".as_slice(), b"scene.json"] {
        package.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        package.extend_from_slice(bytes);
        if bytes == b"PKGV0023" {
            package.extend_from_slice(&1u32.to_le_bytes());
        }
    }
    package.extend_from_slice(&0u32.to_le_bytes());
    package.extend_from_slice(&(entry.len() as u32).to_le_bytes());
    package.extend_from_slice(&entry);
    fs::remove_file(scene).unwrap();
    fs::write(source.join("scene.pkg"), &package).unwrap();

    let store = Store::new(scratch.path().join("data"));
    let draft = store.import(&source).unwrap();
    assert_eq!(store.validate(draft.id()).unwrap(), draft);
    let export = store.export(draft.id()).unwrap();
    assert_eq!(fs::read(export.join("scene.pkg")).unwrap(), package);
    assert!(!export.join("scene.json").exists());

    let manifest = source.join("project.json");
    fs::write(
        manifest,
        r#"{"title":"Packed scene","type":"scene","file":"scene.pkg"}"#,
    )
    .unwrap();
    let direct = store.import(&source).unwrap();
    assert_eq!(store.validate(direct.id()).unwrap(), direct);
    fs::write(source.join("scene.pkg"), b"scratch placeholder").unwrap();
    assert!(store.import(&source).is_err());
}

#[test]
fn refuses_bad_manifests_and_unsafe_paths_without_leaving_projects() {
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::new(scratch.path().join("data"));
    let source = scratch.path().join("web");
    fixture(&source, "web", "index.html");
    let manifest = source.join("project.json");
    for entry in [
        "/index.html",
        "./index.html",
        "../index.html",
        "nested/../index.html",
        "C:/index.html",
        "\\server\\index.html",
        "project.json",
        "missing.html",
    ] {
        fs::write(
            &manifest,
            serde_json::json!({"title": "Web", "type": "web", "file": entry}).to_string(),
        )
        .unwrap();
        assert!(store.import(&source).is_err(), "accepted {entry:?}");
    }
    for malformed in [
        String::from("{ malformed"),
        String::from(r#"{"title":"Web","type":"web","file":"missing.html","file":"index.html"}"#),
        " ".repeat(4 * 1024 * 1024 + 1),
    ] {
        fs::write(&manifest, malformed).unwrap();
        assert!(store.import(&source).is_err());
    }
    fixture(&source, "web", "index.html");
    let outside = scratch.path().join("outside.html");
    fs::write(&outside, b"outside").unwrap();
    let linked = source.join("preview.png");
    std::os::unix::fs::symlink(&outside, &linked).unwrap();
    assert!(store.import(&source).is_err());
    fs::remove_file(&linked).unwrap();
    fs::hard_link(&outside, &linked).unwrap();
    assert!(store.import(&source).is_err());
    fs::remove_file(&linked).unwrap();
    std::os::unix::fs::symlink(scratch.path(), source.join("directory-link")).unwrap();
    assert!(store.import(&source).is_err());
    fs::remove_file(source.join("directory-link")).unwrap();
    let fifo = source.join("pipe");
    let name = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    assert!(store.import(&source).is_err());
    fs::remove_file(fifo).unwrap();
    assert!(
        store.import(scratch.path()).is_err(),
        "accepted recursive import"
    );
    assert!(store.list().unwrap().is_empty());
    assert_eq!(
        fs::read_dir(scratch.path().join("data/projects"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn external_edits_can_block_a_stale_save_or_an_invalid_export() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("source");
    let root = scratch.path().join("data");
    let store = Store::new(root.clone());
    fixture(&source, "scene", "scene.json");
    let draft = store.import(&source).unwrap();
    let manifest = draft.folder.join("project.json");
    let external = fs::read_to_string(&manifest)
        .unwrap()
        .replace("Original", "External title");
    fs::write(&manifest, &external).unwrap();
    assert!(
        store
            .save_metadata(&draft, "Stale edit", &draft.description)
            .is_err()
    );
    assert_eq!(fs::read_to_string(&manifest).unwrap(), external);

    let exported = store.export(draft.id()).unwrap();
    fs::remove_file(draft.folder.join("scene.json")).unwrap();
    assert!(store.validate(draft.id()).is_err());
    assert!(store.export(draft.id()).is_err());
    assert_eq!(
        fs::read(exported.join("scene.json")).unwrap(),
        b"original synthetic asset"
    );
    assert_eq!(fs::read_dir(root.join("exports")).unwrap().count(), 1);
}

#[test]
fn description_save_preserves_title_and_checks_external_changes() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("source");
    let store = Store::new(scratch.path().join("data"));
    fixture(&source, "web", "index.html");
    let manifest = source.join("project.json");
    let padded = fs::read_to_string(&manifest)
        .unwrap()
        .replace("Original", "  Original  ");
    fs::write(manifest, padded).unwrap();
    let draft = store.import(&source).unwrap();
    let saved = store
        .save_metadata(&draft, &draft.title, "New description")
        .unwrap();
    assert_eq!(saved.title, "  Original  ");

    let manifest = draft.folder.join("project.json");
    let external = fs::read_to_string(&manifest)
        .unwrap()
        .replace("  Original  ", "External title");
    fs::write(&manifest, &external).unwrap();
    let saved = store
        .save_metadata(&saved, &saved.title, "Edited again")
        .unwrap();
    assert_eq!(saved.title, "External title");
    let mut changed: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    changed["WorkshopID"] = serde_json::json!("42");
    let external = changed.to_string();
    fs::write(&manifest, &external).unwrap();
    assert!(
        store
            .save_metadata(&saved, &saved.title, "Blocked edit")
            .is_err()
    );
    assert_eq!(fs::read_to_string(&manifest).unwrap(), external);
}

#[test]
fn metadata_rewrites_respect_the_manifest_limit() {
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::new(scratch.path().join("data"));
    let source = scratch.path().join("source");
    fixture(&source, "web", "index.html");
    let path = source.join("project.json");
    let limit = 4 * 1024 * 1024;
    for workshop in [true, false] {
        let mut doc = serde_json::json!({
            "title": "Alpha", "type": "web", "file": "index.html", "extra": "",
        });
        if workshop {
            doc["workshopid"] = serde_json::json!("42");
        }
        doc["extra"] = serde_json::json!("x".repeat(limit - doc.to_string().len()));
        fs::write(&path, doc.to_string()).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len() as usize, limit);
        let draft = store.import(&source).unwrap();
        assert_eq!(
            store.save_metadata(&draft, "Bravo", "").unwrap().title,
            "Bravo"
        );
    }
}
