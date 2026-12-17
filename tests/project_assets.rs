#![cfg(target_os = "linux")]

use std::{fs, path::Path};
use wpe_gallery::projects::{Asset, AssetKind, Store};

fn manifest(dir: &Path) -> serde_json::Value {
    serde_json::from_slice(&fs::read(dir.join("project.json")).unwrap()).unwrap()
}

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

/// An image project with a preview, a nested extra file and a manifest field
/// that only survives byte-preserving rewrites.
fn image_project(store: &Store, scratch: &Path) -> wpe_gallery::projects::Draft {
    let source = scratch.join("image-source");
    write(&source.join("wallpaper.png"), b"main image");
    write(&source.join("preview.jpg"), b"preview");
    write(&source.join("extra/Notes.TXT"), b"notes");
    write(
        &source.join("project.json"),
        br#"{"title":"Image","type":"image","file":"wallpaper.png","preview":"preview.jpg","external":{"keep": 123456789012345678901}}"#,
    );
    store.import(&source).unwrap()
}

fn find<'a>(items: &'a [Asset], path: &str) -> &'a Asset {
    items.iter().find(|asset| asset.path == path).unwrap()
}

fn leftovers(scratch: &Path) -> Vec<String> {
    fs::read_dir(scratch.join("data/projects"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| !name.starts_with("project-"))
        .collect()
}

#[test]
fn lists_assets_with_kinds_sizes_roles_and_unreferenced_files() {
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::new(scratch.path().join("data"));
    let draft = image_project(&store, scratch.path());
    let assets = store.assets(draft.id()).unwrap();
    let paths: Vec<_> = assets
        .items
        .iter()
        .map(|asset| asset.path.as_str())
        .collect();
    assert_eq!(paths, ["extra/Notes.TXT", "preview.jpg", "wallpaper.png"]);
    let main = find(&assets.items, "wallpaper.png");
    assert!(main.main && !main.preview);
    assert_eq!((main.kind, main.size), (AssetKind::Image, 10));
    let preview = find(&assets.items, "preview.jpg");
    assert!(preview.preview && !preview.main);
    assert_eq!(
        find(&assets.items, "extra/Notes.TXT").kind,
        AssetKind::Other
    );
    assert!(assets.missing.is_empty());
    assert_eq!(
        assets.unreferenced.as_deref(),
        Some(&["extra/Notes.TXT".to_owned()][..])
    );
    // Unreferenced files are reported, not refused.
    store.validate(draft.id()).unwrap();
    store.export(draft.id()).unwrap();

    for (name, kind) in [
        ("a.JPEG", AssetKind::Image),
        ("a.webm", AssetKind::Video),
        ("a.ogg", AssetKind::Audio),
        ("a.htm", AssetKind::Page),
        ("a.css", AssetKind::Stylesheet),
        ("a.mjs", AssetKind::Script),
        ("a.json", AssetKind::Data),
        ("scene.pkg", AssetKind::Package),
        ("noext", AssetKind::Other),
        ("dir.png/noext", AssetKind::Other),
    ] {
        assert_eq!(AssetKind::of(name), kind, "{name}");
    }
}

#[test]
fn adds_a_copy_and_refuses_collisions_links_and_special_files() {
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::new(scratch.path().join("data"));
    let draft = image_project(&store, scratch.path());
    let inbox = scratch.path().join("inbox");
    write(&inbox.join("extra.png"), b"extra image");

    let added = store
        .add_asset(draft.id(), &inbox.join("extra.png"))
        .unwrap();
    assert_eq!((added.path.as_str(), added.size), ("extra.png", 11));
    assert!(!added.main && !added.preview);
    assert_eq!(
        fs::read(draft.folder.join("extra.png")).unwrap(),
        b"extra image"
    );
    assert_eq!(fs::read(inbox.join("extra.png")).unwrap(), b"extra image");

    write(&inbox.join("upper/EXTRA.PNG"), b"other");
    write(&inbox.join("PROJECT.json"), b"{}");
    write(&inbox.join("bad:name.png"), b"x");
    std::os::unix::fs::symlink(inbox.join("extra.png"), inbox.join("link.png")).unwrap();
    fs::hard_link(inbox.join("extra.png"), inbox.join("hard.png")).unwrap();
    let fifo = std::ffi::CString::new(inbox.join("pipe.png").to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    for refused in [
        "extra.png",
        "upper/EXTRA.PNG",
        "PROJECT.json",
        "bad:name.png",
        "link.png",
        "hard.png",
        "pipe.png",
        "upper",
        "missing.png",
    ] {
        assert!(
            store.add_asset(draft.id(), &inbox.join(refused)).is_err(),
            "accepted {refused}"
        );
    }
    assert!(
        store
            .add_asset(draft.id(), Path::new("relative.png"))
            .is_err()
    );
    let collision = store
        .add_asset(draft.id(), &inbox.join("upper/EXTRA.PNG"))
        .unwrap_err()
        .to_string();
    assert_eq!(
        collision,
        "EXTRA.PNG already exists. Select it and use Replace instead."
    );
    assert_eq!(
        fs::read(draft.folder.join("extra.png")).unwrap(),
        b"extra image"
    );
    assert_eq!(store.assets(draft.id()).unwrap().items.len(), 4);
    assert!(
        leftovers(scratch.path()).is_empty(),
        "{:?}",
        leftovers(scratch.path())
    );
}

#[test]
fn replaces_and_removes_only_what_the_listing_showed() {
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::new(scratch.path().join("data"));
    let draft = image_project(&store, scratch.path());
    let inbox = scratch.path().join("inbox");
    write(&inbox.join("new preview.JPG"), b"new preview");
    write(&inbox.join("empty.jpg"), b"");
    write(&inbox.join("other.png"), b"png");
    let items = store.assets(draft.id()).unwrap().items;
    let preview = find(&items, "preview.jpg").clone();

    assert!(
        store
            .replace_asset(draft.id(), &preview, &inbox.join("other.png"))
            .is_err()
    );
    assert!(
        store
            .replace_asset(draft.id(), &preview, &inbox.join("empty.jpg"))
            .is_err()
    );
    let replaced = store
        .replace_asset(draft.id(), &preview, &inbox.join("new preview.JPG"))
        .unwrap();
    assert_eq!(replaced.path, "preview.jpg");
    assert!(replaced.preview);
    assert_eq!(
        fs::read(draft.folder.join("preview.jpg")).unwrap(),
        b"new preview"
    );
    // The listing is stale now: neither replace nor remove may act on it.
    assert!(
        store
            .replace_asset(draft.id(), &preview, &inbox.join("new preview.JPG"))
            .is_err()
    );
    assert!(store.remove_asset(draft.id(), &preview).is_err());

    let main = find(&items, "wallpaper.png").clone();
    assert!(
        store
            .remove_asset(draft.id(), &main)
            .unwrap_err()
            .to_string()
            .starts_with("wallpaper.png is the main file")
    );
    assert!(draft.folder.join("wallpaper.png").exists());
    let mut escape = find(&items, "extra/Notes.TXT").clone();
    for path in [
        "../image-source/wallpaper.png",
        "/etc/hostname",
        "extra/../preview.jpg",
    ] {
        escape.path = path.into();
        assert!(store.remove_asset(draft.id(), &escape).is_err(), "{path}");
    }

    let items = store.assets(draft.id()).unwrap().items;
    store
        .remove_asset(draft.id(), find(&items, "preview.jpg"))
        .unwrap();
    let doc = manifest(&draft.folder);
    assert!(doc.get("preview").is_none());
    assert!(
        fs::read_to_string(draft.folder.join("project.json"))
            .unwrap()
            .contains("123456789012345678901")
    );
    store
        .remove_asset(draft.id(), find(&items, "extra/Notes.TXT"))
        .unwrap();
    assert!(!draft.folder.join("extra/Notes.TXT").exists());
    let assets = store.assets(draft.id()).unwrap();
    assert_eq!(assets.items.len(), 1);
    assert_eq!(assets.unreferenced.as_deref(), Some(&[][..]));
    store.validate(draft.id()).unwrap();
    assert!(leftovers(scratch.path()).is_empty());
}

#[test]
fn sets_an_image_preview_and_repairs_a_broken_reference() {
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::new(scratch.path().join("data"));
    let draft = image_project(&store, scratch.path());
    let inbox = scratch.path().join("inbox");
    write(&inbox.join("cover.webp"), b"cover");
    write(&inbox.join("blank.gif"), b"");
    store
        .add_asset(draft.id(), &inbox.join("blank.gif"))
        .unwrap();
    fs::remove_file(draft.folder.join("preview.jpg")).unwrap();
    assert!(store.validate(draft.id()).is_err());

    // A missing preview is reported but still allows repairs.
    let assets = store.assets(draft.id()).unwrap();
    assert_eq!(assets.missing.len(), 1, "{:?}", assets.missing);
    assert!(assets.missing[0].contains("preview.jpg"));
    let notes = find(&assets.items, "extra/Notes.TXT");
    assert!(store.set_preview(draft.id(), notes).is_err());
    assert!(
        store
            .set_preview(draft.id(), find(&assets.items, "blank.gif"))
            .is_err()
    );
    let cover = store
        .add_asset(draft.id(), &inbox.join("cover.webp"))
        .unwrap();
    let updated = store.set_preview(draft.id(), &cover).unwrap();
    assert_eq!(updated.title, "Image");
    assert_eq!(manifest(&draft.folder)["preview"], "cover.webp");
    let assets = store.assets(draft.id()).unwrap();
    assert!(assets.missing.is_empty());
    assert!(find(&assets.items, "cover.webp").preview);
    store.validate(draft.id()).unwrap();
    let export = store.export(draft.id()).unwrap();
    assert_eq!(manifest(&export)["preview"], "cover.webp");

    // Workshop fields still block changes, as they block metadata saves.
    let mut doc = manifest(&draft.folder);
    doc["workshopid"] = serde_json::json!("42");
    fs::write(draft.folder.join("project.json"), doc.to_string()).unwrap();
    assert!(store.set_preview(draft.id(), &cover).is_err());
    assert!(
        store
            .add_asset(draft.id(), &inbox.join("cover.webp"))
            .is_err()
    );
}

#[test]
fn web_template_validates_exports_and_tracks_references_by_name() {
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::new(scratch.path().join("data"));
    let draft = store.create_web("Untitled web wallpaper").unwrap();
    assert_eq!(
        (draft.kind.as_str(), draft.title.as_str()),
        ("web", "Untitled web wallpaper")
    );
    assert_ne!(store.create_web("Second").unwrap().folder, draft.folder);
    assert!(store.create_web(" ").is_err());
    assert_eq!(store.validate(draft.id()).unwrap(), draft);
    let page = fs::read_to_string(draft.folder.join("index.html")).unwrap();
    assert!(!page.contains("://") && !page.contains("src="));
    let assets = store.assets(draft.id()).unwrap();
    assert_eq!(assets.items.len(), 1);
    assert!(assets.items[0].main);
    assert_eq!(assets.unreferenced.as_deref(), Some(&[][..]));

    let inbox = scratch.path().join("inbox");
    write(
        &inbox.join("style.css"),
        b"body { background: url(img/my%20photo.png) }",
    );
    write(
        &inbox.join("unused.js"),
        b"// mentions style.css, which counts",
    );
    write(&inbox.join("my photo.png"), b"photo");
    for name in ["style.css", "unused.js", "my photo.png"] {
        store.add_asset(draft.id(), &inbox.join(name)).unwrap();
    }
    // The page names neither file yet. The script naming style.css counts,
    // the CSS names the photo by its encoded name, and nothing names the script.
    let unreferenced = store.assets(draft.id()).unwrap().unreferenced.unwrap();
    assert_eq!(unreferenced, ["unused.js"]);
    let linked = page.replace("</head>", "<link rel=\"stylesheet\" href=\"style.css\">\n<script src=\"unused.js\"></script>\n</head>");
    fs::write(draft.folder.join("index.html"), linked).unwrap();
    assert_eq!(
        store.assets(draft.id()).unwrap().unreferenced.unwrap(),
        Vec::<String>::new()
    );

    let export = store.export(draft.id()).unwrap();
    let imported = store.import(&export).unwrap();
    assert_eq!(imported.kind, "web");
    store.validate(imported.id()).unwrap();
}

fn package(entry: &str) -> Vec<u8> {
    let mut package = Vec::new();
    for bytes in [b"PKGV0023".as_slice(), entry.as_bytes()] {
        package.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        package.extend_from_slice(bytes);
        if bytes == b"PKGV0023" {
            package.extend_from_slice(&1u32.to_le_bytes());
        }
    }
    package.extend_from_slice(&0u32.to_le_bytes());
    package.extend_from_slice(&2u32.to_le_bytes());
    package.extend_from_slice(b"{}");
    package
}

#[test]
fn scenes_protect_their_package_and_are_not_judged_for_references() {
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::new(scratch.path().join("data"));
    let source = scratch.path().join("scene");
    write(&source.join("scene.pkg"), &package("scene.json"));
    write(&source.join("materials/unused.tex"), b"texture");
    write(
        &source.join("project.json"),
        br#"{"title":"Scene","type":"scene","file":"scene.json"}"#,
    );
    let draft = store.import(&source).unwrap();
    let assets = store.assets(draft.id()).unwrap();
    assert_eq!(assets.unreferenced, None);
    let pkg = find(&assets.items, "scene.pkg").clone();
    assert!(pkg.main);
    assert!(store.remove_asset(draft.id(), &pkg).is_err());

    let inbox = scratch.path().join("inbox");
    write(&inbox.join("wrong.pkg"), &package("other.json"));
    write(&inbox.join("right.pkg"), &package("scene.json"));
    assert!(
        store
            .replace_asset(draft.id(), &pkg, &inbox.join("wrong.pkg"))
            .is_err()
    );
    store.validate(draft.id()).unwrap();
    store
        .replace_asset(draft.id(), &pkg, &inbox.join("right.pkg"))
        .unwrap();
    store.validate(draft.id()).unwrap();
    assert!(leftovers(scratch.path()).is_empty());
}

#[test]
fn checks_roles_against_the_manifest_not_the_listing() {
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::new(scratch.path().join("data"));
    let draft = image_project(&store, scratch.path());
    let inbox = scratch.path().join("inbox");
    write(&inbox.join("cover.png"), b"cover");
    write(&inbox.join("empty.png"), b"");
    let cover = store
        .add_asset(draft.id(), &inbox.join("cover.png"))
        .unwrap();
    assert!(!cover.preview);
    // Another tool makes the listed file the preview after the listing.
    let mut doc = manifest(&draft.folder);
    doc["preview"] = serde_json::json!("cover.png");
    fs::write(draft.folder.join("project.json"), doc.to_string()).unwrap();
    let error = store
        .replace_asset(draft.id(), &cover, &inbox.join("empty.png"))
        .unwrap_err()
        .to_string();
    assert_eq!(
        error,
        "cover.png is used by project.json and cannot be empty"
    );
    store.validate(draft.id()).unwrap();

    // A forged type does not make a page usable as the preview.
    let mut page = store
        .add_asset(draft.id(), &{
            write(&inbox.join("page.html"), b"<p>page</p>");
            inbox.join("page.html")
        })
        .unwrap();
    page.kind = AssetKind::Image;
    assert!(store.set_preview(draft.id(), &page).is_err());
    assert_eq!(manifest(&draft.folder)["preview"], "cover.png");
}

#[test]
fn a_link_in_the_draft_is_reported_without_hiding_the_other_files() {
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::new(scratch.path().join("data"));
    let draft = store.create_web("Web").unwrap();
    // Editors such as Emacs leave lock links beside files they are editing.
    std::os::unix::fs::symlink("user@host.1234", draft.folder.join(".#index.html")).unwrap();
    let assets = store.assets(draft.id()).unwrap();
    assert_eq!(assets.items.len(), 1);
    assert_eq!(
        assets.missing,
        [".#index.html must be a regular file without links"]
    );
    write(&scratch.path().join("inbox/style.css"), b"body {}");
    store
        .add_asset(draft.id(), &scratch.path().join("inbox/style.css"))
        .unwrap();
    assert!(store.validate(draft.id()).is_err());
    fs::remove_file(draft.folder.join(".#index.html")).unwrap();
    store.validate(draft.id()).unwrap();
}

#[test]
fn the_reference_scan_stays_linear_in_large_web_drafts() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("big");
    let mut bundle = String::with_capacity(4 * 1024 * 1024);
    for frame in 0..2000 {
        write(&source.join(format!("frames/frame{frame:05}.png")), b"x");
        if frame % 2 == 0 {
            bundle.push_str(&format!("load('frames/frame{frame:05}.png');\n"));
        }
    }
    while bundle.len() < 4 * 1024 * 1024 - 64 {
        bundle.push_str("// padding padding padding padding padding padding\n");
    }
    write(&source.join("bundle.js"), bundle.as_bytes());
    write(
        &source.join("index.html"),
        b"<script src=\"bundle.js\"></script>",
    );
    write(
        &source.join("project.json"),
        br#"{"title":"Big","type":"web","file":"index.html"}"#,
    );
    let store = Store::new(scratch.path().join("data"));
    let draft = store.import(&source).unwrap();
    let started = std::time::Instant::now();
    let unreferenced = store.assets(draft.id()).unwrap().unreferenced.unwrap();
    assert_eq!(unreferenced.len(), 1000);
    assert!(unreferenced.iter().all(|path| {
        let frame: usize = path[12..17].parse().unwrap();
        frame % 2 == 1
    }));
    // The quadratic scan this replaced took minutes here.
    assert!(started.elapsed() < std::time::Duration::from_secs(60));
}

#[test]
fn literal_names_with_spaces_and_brackets_count_as_references() {
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::new(scratch.path().join("data"));
    let draft = store.create_web("Web").unwrap();
    let inbox = scratch.path().join("inbox");
    let names = [
        "photo (1).jpg",
        "x,y.png",
        "img[2].png",
        "two words.png",
        "font.woff2",
        "bg.png",
        "a.js",
        "q.png",
        "it's.png",
        "unused.png",
    ];
    for name in names {
        write(&inbox.join(name), b"x");
        store.add_asset(draft.id(), &inbox.join(name)).unwrap();
    }
    write(
        &draft.folder.join("index.html"),
        br#"<img src="photo (1).jpg"><img src='x,y.png'><img src="img/img[2].png">
<img src="two%20words.png?v=2"><style>@font-face { src: url("font.woff2") }
body { background: url(bg.png) }</style><script src="./a.js?v=3"></script>
<script>load(`q.png#frag`)</script><img src="it's.png">"#,
    );
    assert_eq!(
        store.assets(draft.id()).unwrap().unreferenced.unwrap(),
        ["unused.png"]
    );
}

#[test]
fn skipped_entries_still_count_against_the_size_limit() {
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::new(scratch.path().join("data"));
    let draft = store.create_web("Web").unwrap();
    // A sparse 8 GiB file reached through a hard link is listed as a problem.
    let big = fs::File::create(draft.folder.join("big.bin")).unwrap();
    big.set_len(8 * 1024 * 1024 * 1024).unwrap();
    fs::hard_link(
        draft.folder.join("big.bin"),
        scratch.path().join("other-link"),
    )
    .unwrap();
    write(&scratch.path().join("inbox/small.png"), b"small");
    let error = store
        .add_asset(draft.id(), &scratch.path().join("inbox/small.png"))
        .unwrap_err()
        .to_string();
    assert_eq!(error, "Project would exceed 8 GiB of assets");
    let assets = store.assets(draft.id()).unwrap();
    assert_eq!(
        assets.missing,
        ["big.bin must be a regular file without links"]
    );
}
