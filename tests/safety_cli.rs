use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_wpe-gallery")
}
fn run(home: &Path, config: &Path, args: &[&str]) -> Output {
    Command::new(binary())
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", config)
        .env("WPE_OUTPUT", "TEST-1")
        .env("WPE_BG", "1001")
        .env("WPE_FPS", "240")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("NIRI_SOCKET")
        .env_remove("DISPLAY")
        .output()
        .unwrap()
}
fn fixture(home: &Path, id: &str) -> std::path::PathBuf {
    fixture_with_project(home, id, br#"{"type":"scene","file":"scene.json"}"#)
}
fn fixture_with_project(home: &Path, id: &str, project_json: &[u8]) -> std::path::PathBuf {
    let path = home
        .join(".local/share/Steam/steamapps/workshop/content/431960")
        .join(id);
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("project.json"), project_json).unwrap();
    path
}
#[test]
fn launcher_requires_review_rechecks_fallback_and_passes_verified_paths() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let config = temp.path().join("config");
    let one = fixture(&home, "1001");
    let two = fixture(&home, "1002");
    let whitelist = config.join("wpe-gallery/whitelist.json");
    fs::create_dir_all(whitelist.parent().unwrap()).unwrap();
    assert!(!run(&home, &config, &["--renderer-args"]).status.success());
    let hash = wpe_gallery::safety::content_hash(&one).unwrap();
    let review = json!({"verdict":"safe","reviewed":"2026-11-16","reviewer":"synthetic test","notes":"","content_hash":hash,
        "type":"scene", "future_metadata":{"tool_version":2}});
    fs::write(
        &whitelist,
        serde_json::to_vec(&json!({"1001":review})).unwrap(),
    )
    .unwrap();
    let result = run(&home, &config, &["--renderer-args"]);
    assert!(result.status.success(), "{:?}", result);
    let args: Vec<String> = serde_json::from_slice(&result.stdout).unwrap();
    assert!(args.contains(&one.to_str().unwrap().to_string()));
    assert!(args.contains(&"240".into()));
    assert!(args.windows(2).any(|pair| {
        pair[0] == "--fullscreen-pause-ignore-appid" && pair[1] == wpe_gallery::APP_ID
    }));
    let pending = config.join("linux-wallpaperengine/assignments.json");
    fs::create_dir_all(pending.parent().unwrap()).unwrap();
    fs::write(
        &pending,
        br#"{"version":1,"outputs":{"TEST-1":{"wallpaper_id":"1002"}}}"#,
    )
    .unwrap();
    fs::write(
        pending.with_file_name("last-safe-assignments.json"),
        br#"{"version":1,"outputs":{"TEST-1":{"wallpaper_id":"1001"}}}"#,
    )
    .unwrap();
    let result = run(&home, &config, &["--renderer-args"]);
    assert!(result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("falling back to last safe"));
    assert!(!String::from_utf8_lossy(&result.stdout).contains(two.to_str().unwrap()));

    // A whitelisted preset (missing `type`/`file`) is rejected and falls back to last-safe.
    let preset = fixture_with_project(
        &home,
        "1003",
        br#"{"title":"Preset","dependency":"999","preset":{"a":1}}"#,
    );
    let preset_hash = wpe_gallery::safety::content_hash(&preset).unwrap();
    let mut reviews: Value = serde_json::from_slice(&fs::read(&whitelist).unwrap()).unwrap();
    reviews["1003"] = json!({"verdict":"safe","reviewed":"2026-11-16","reviewer":"synthetic test","notes":"","content_hash":preset_hash});
    fs::write(&whitelist, serde_json::to_vec(&reviews).unwrap()).unwrap();
    fs::write(
        &pending,
        br#"{"version":1,"outputs":{"TEST-1":{"wallpaper_id":"1003"}}}"#,
    )
    .unwrap();
    let result = run(&home, &config, &["--renderer-args"]);
    assert!(result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("presets are not supported"), "{stderr}");
    assert!(stderr.contains("falling back to last safe"), "{stderr}");
    assert!(!String::from_utf8_lossy(&result.stdout).contains(preset.to_str().unwrap()));

    fs::write(one.join("new-file"), b"update").unwrap();
    assert!(!run(&home, &config, &["--renderer-args"]).status.success());
    let mut reviews: Value = serde_json::from_slice(&fs::read(&whitelist).unwrap()).unwrap();
    reviews["1001"]["verdict"] = json!("blocked");
    fs::write(&whitelist, serde_json::to_vec(&reviews).unwrap()).unwrap();
    assert!(!run(&home, &config, &["--renderer-args"]).status.success());
    fs::write(&whitelist, b"{broken").unwrap();
    assert!(!run(&home, &config, &["--renderer-args"]).status.success());
}
#[test]
fn extra_review_metadata_does_not_relax_required_fields() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("whitelist.json");
    let review = json!({"verdict":"safe","reviewed":"2026-11-16","reviewer":"synthetic test","notes":"", "content_hash":"a".repeat(64),
        "type":"video", "future_metadata":[1,{"source":"triage"}]});
    let write = |entry: &Value| {
        fs::write(&path, serde_json::to_vec(&json!({"1001":entry})).unwrap()).unwrap();
    };
    write(&review);
    assert!(wpe_gallery::safety::read_whitelist(&path).is_ok());
    for field in ["verdict", "reviewed", "reviewer", "notes", "content_hash"] {
        let mut missing = review.clone();
        missing.as_object_mut().unwrap().remove(field);
        write(&missing);
        assert!(
            wpe_gallery::safety::read_whitelist(&path).is_err(),
            "missing {field}"
        );
    }
    for (field, value) in [
        ("verdict", json!("unreviewed")),
        ("reviewed", json!("invalid")),
        ("reviewer", json!(" ")),
        ("notes", Value::Null),
        ("content_hash", json!("invalid")),
    ] {
        let mut invalid = review.clone();
        invalid[field] = value;
        write(&invalid);
        assert!(
            wpe_gallery::safety::read_whitelist(&path).is_err(),
            "invalid {field}"
        );
    }
}
#[test]
fn matches_independent_wpe_gallery_content_v1_golden() {
    use sha2::{Digest, Sha256};
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("a"), b"one").unwrap();
    let mut h = Sha256::new();
    h.update(b"wpe-gallery-content-v1\0");
    h.update(b"F");
    h.update(1u64.to_be_bytes());
    h.update(b"a");
    h.update(3u64.to_be_bytes());
    h.update(b"one");
    assert_eq!(
        wpe_gallery::safety::content_hash(temp.path()).unwrap(),
        format!("{:x}", h.finalize())
    );
}

#[test]
fn scan_cli_preserves_warning_strings_and_emits_browsing_metadata() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let config = temp.path().join("config");
    let item = fixture_with_project(
        &home,
        "1001",
        br#"{"title":"Ocean","type":"scene","file":"scene.json","contentrating":"Everyone","tags":["Water"]}"#,
    );
    fs::write(
        item.join("scene.json"),
        br#"{"general":{"orthogonalprojection":{"width":2560,"height":1440}}}"#,
    )
    .unwrap();
    let broken = home
        .join(".local/share/Steam/steamapps/workshop/content/431960")
        .join("1002");
    fs::create_dir_all(&broken).unwrap();
    fs::write(broken.join("project.json"), b"{broken").unwrap();

    let result = run(&home, &config, &["--scan"]);
    assert!(result.status.success(), "{:?}", result);
    let payload: Value = serde_json::from_slice(&result.stdout).unwrap();
    let wallpapers = payload["wallpapers"].as_array().unwrap();
    assert_eq!(wallpapers.len(), 1);
    assert_eq!(wallpapers[0]["content_rating"], "Everyone");
    assert_eq!(wallpapers[0]["resolution"]["kind"], "fixed");
    assert_eq!(wallpapers[0]["resolution"]["width"], 2560);
    assert_eq!(wallpapers[0]["resolution"]["height"], 1440);
    assert!(wallpapers[0]["size"].as_u64().unwrap() > 0);
    let warnings = payload["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].as_str().unwrap().contains("1002"));
}
