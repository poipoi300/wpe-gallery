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
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env_remove("XDG_RUNTIME_DIR")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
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
fn launcher_proposes_saved_playback_rules_and_ignores_hostile_files() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let config = temp.path().join("config");
    let one = fixture(&home, "1001");
    let whitelist = config.join("wpe-gallery/whitelist.json");
    fs::create_dir_all(whitelist.parent().unwrap()).unwrap();
    let hash = wpe_gallery::safety::content_hash(&one).unwrap();
    fs::write(
        &whitelist,
        json!({"1001":{"verdict":"safe","reviewed":"2026-12-17","reviewer":"synthetic test","notes":"","content_hash":hash}})
            .to_string(),
    )
    .unwrap();
    let playback = config.join("linux-wallpaperengine/playback.json");
    fs::create_dir_all(playback.parent().unwrap()).unwrap();
    fs::write(
        &playback,
        br#"{"version":2,"volume":40,"keep_sound_with_other_audio":true,
            "ignored_fullscreen_apps":["mpv","steam_app_"],"video_decoding":"software"}"#,
    )
    .unwrap();
    let result = run(&home, &config, &["--renderer-args"]);
    assert!(result.status.success(), "{result:?}");
    let args: Vec<String> = serde_json::from_slice(&result.stdout).unwrap();
    let ignored: Vec<_> = args
        .windows(2)
        .filter(|pair| pair[0] == "--fullscreen-pause-ignore-appid")
        .map(|pair| pair[1].as_str())
        .collect();
    assert_eq!(ignored, [wpe_gallery::APP_ID, "mpv", "steam_app_"]);
    assert!(args.contains(&"--noautomute".into()));
    assert!(args.windows(2).any(|pair| pair == ["--hwdec", "no"]));
    assert!(!args.contains(&"--disable-mouse".into()));
    assert!(!args.contains(&"--disable-parallax".into()));

    // Turning the pointer off also stills scene parallax.
    fs::write(&playback, br#"{"version":2,"disable_mouse":true}"#).unwrap();
    let result = run(&home, &config, &["--renderer-args"]);
    assert!(result.status.success(), "{result:?}");
    let args: Vec<String> = serde_json::from_slice(&result.stdout).unwrap();
    let pointer: Vec<_> = args
        .iter()
        .filter(|arg| arg.starts_with("--disable-"))
        .collect();
    assert_eq!(pointer, ["--disable-mouse", "--disable-parallax"]);

    // A hand-edited entry that the renderer would parse as an option.
    fs::write(
        &playback,
        br#"{"version":2,"ignored_fullscreen_apps":["--screen-root"]}"#,
    )
    .unwrap();
    let result = run(&home, &config, &["--renderer-args"]);
    assert!(result.status.success(), "{result:?}");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("using defaults"), "{stderr}");
    let args: Vec<String> = serde_json::from_slice(&result.stdout).unwrap();
    let ignored: Vec<_> = args
        .windows(2)
        .filter(|pair| pair[0] == "--fullscreen-pause-ignore-appid")
        .map(|pair| pair[1].as_str())
        .collect();
    assert_eq!(ignored, [wpe_gallery::APP_ID], "{args:?}");
    assert_eq!(
        fs::read(&playback).unwrap(),
        br#"{"version":2,"ignored_fullscreen_apps":["--screen-root"]}"#
    );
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

fn synthetic_elf64(needed: &[&str], runpath: Option<&str>) -> Vec<u8> {
    let mut strtab = vec![0u8];
    let mut push_str = |s: &str| -> u64 {
        let off = strtab.len() as u64;
        strtab.extend_from_slice(s.as_bytes());
        strtab.push(0);
        off
    };
    let needed_offsets: Vec<u64> = needed.iter().map(|s| push_str(s)).collect();
    let runpath_offset = runpath.map(&mut push_str);
    let dyn_offset: u64 = 0x100;
    let dyn_count = needed_offsets.len() + usize::from(runpath_offset.is_some()) + 3;
    let dyn_size: u64 = (dyn_count * 16) as u64;
    let strtab_offset: u64 = dyn_offset + dyn_size;
    let strtab_vaddr: u64 = 0x400000 + strtab_offset;
    let total_size = (strtab_offset as usize) + strtab.len();

    let mut buf = vec![0u8; total_size];
    buf[0..4].copy_from_slice(b"\x7fELF");
    buf[4] = 2; // ELFCLASS64
    buf[5] = 1; // ELFDATA2LSB
    buf[6] = 1;
    buf[16..18].copy_from_slice(&3u16.to_le_bytes());
    buf[18..20].copy_from_slice(&62u16.to_le_bytes());
    buf[20..24].copy_from_slice(&1u32.to_le_bytes());
    buf[32..40].copy_from_slice(&64u64.to_le_bytes());
    buf[52..54].copy_from_slice(&64u16.to_le_bytes());
    buf[54..56].copy_from_slice(&56u16.to_le_bytes());
    buf[56..58].copy_from_slice(&2u16.to_le_bytes());

    // PT_LOAD
    let ph0 = 64;
    buf[ph0..ph0 + 4].copy_from_slice(&1u32.to_le_bytes());
    buf[ph0 + 4..ph0 + 8].copy_from_slice(&5u32.to_le_bytes());
    buf[ph0 + 16..ph0 + 24].copy_from_slice(&0x400000u64.to_le_bytes());
    buf[ph0 + 24..ph0 + 32].copy_from_slice(&0x400000u64.to_le_bytes());
    buf[ph0 + 32..ph0 + 40].copy_from_slice(&(total_size as u64).to_le_bytes());
    buf[ph0 + 40..ph0 + 48].copy_from_slice(&(total_size as u64).to_le_bytes());
    buf[ph0 + 48..ph0 + 56].copy_from_slice(&0x1000u64.to_le_bytes());

    // PT_DYNAMIC
    let ph1 = 64 + 56;
    buf[ph1..ph1 + 4].copy_from_slice(&2u32.to_le_bytes());
    buf[ph1 + 4..ph1 + 8].copy_from_slice(&6u32.to_le_bytes());
    buf[ph1 + 8..ph1 + 16].copy_from_slice(&dyn_offset.to_le_bytes());
    buf[ph1 + 16..ph1 + 24].copy_from_slice(&(0x400000 + dyn_offset).to_le_bytes());
    buf[ph1 + 24..ph1 + 32].copy_from_slice(&(0x400000 + dyn_offset).to_le_bytes());
    buf[ph1 + 32..ph1 + 40].copy_from_slice(&dyn_size.to_le_bytes());
    buf[ph1 + 40..ph1 + 48].copy_from_slice(&dyn_size.to_le_bytes());
    buf[ph1 + 48..ph1 + 56].copy_from_slice(&8u64.to_le_bytes());

    let mut cursor = dyn_offset as usize;
    let mut push_dyn = |tag: i64, val: u64| {
        buf[cursor..cursor + 8].copy_from_slice(&tag.to_le_bytes());
        buf[cursor + 8..cursor + 16].copy_from_slice(&val.to_le_bytes());
        cursor += 16;
    };
    for off in needed_offsets {
        push_dyn(1, off); // DT_NEEDED
    }
    if let Some(off) = runpath_offset {
        push_dyn(29, off); // DT_RUNPATH
    }
    push_dyn(5, strtab_vaddr); // DT_STRTAB
    push_dyn(10, strtab.len() as u64); // DT_STRSZ
    push_dyn(0, 0); // DT_NULL

    buf[strtab_offset as usize..].copy_from_slice(&strtab);
    buf
}

#[test]
fn diagnose_renderer_cli_reports_affected_ok_and_missing_without_execution() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let config = temp.path().join("config");
    let opt = temp.path().join("opt");
    fs::create_dir_all(&opt).unwrap();

    fs::write(
        opt.join("linux-wallpaperengine"),
        synthetic_elf64(
            &["liblinux-wallpaperengine-lib.so", "libc.so.6"],
            Some("$ORIGIN"),
        ),
    )
    .unwrap();
    fs::write(
        opt.join("liblinux-wallpaperengine-lib.so"),
        synthetic_elf64(&["libcef.so", "libc.so.6"], Some("$ORIGIN")),
    )
    .unwrap();
    fs::write(opt.join("libcef.so"), b"fake").unwrap();

    let wrapper = temp.path().join("wrapper-renderer");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/bash\ncd {}; exec ./linux-wallpaperengine \"$@\"\n",
            opt.display()
        ),
    )
    .unwrap();

    let out = run(
        &home,
        &config,
        &["--diagnose-renderer", wrapper.to_str().unwrap()],
    );
    assert!(out.status.success(), "{:?}", out);
    let diag: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(diag["status"], "cef_link_order_affected");
    assert_eq!(
        diag["transitive_cef_via"],
        "liblinux-wallpaperengine-lib.so"
    );
    assert!(
        diag["guidance"]
            .as_str()
            .unwrap()
            .contains("do not disable the browser sandbox")
    );

    let ok_bin = temp.path().join("fixed-renderer");
    fs::write(
        &ok_bin,
        synthetic_elf64(&["libcef.so", "libc.so.6"], Some("$ORIGIN")),
    )
    .unwrap();
    let out_ok = run(
        &home,
        &config,
        &["--diagnose-renderer", ok_bin.to_str().unwrap()],
    );
    assert!(out_ok.status.success(), "{:?}", out_ok);
    let diag_ok: Value = serde_json::from_slice(&out_ok.stdout).unwrap();
    assert_eq!(diag_ok["status"], "ok");

    let missing = temp.path().join("does-not-exist");
    let out_missing = run(
        &home,
        &config,
        &["--diagnose-renderer", missing.to_str().unwrap()],
    );
    assert!(out_missing.status.success(), "{:?}", out_missing);
    let diag_missing: Value = serde_json::from_slice(&out_missing.stdout).unwrap();
    assert_eq!(diag_missing["status"], "not_found");
}

#[test]
fn launcher_validates_and_encodes_saved_properties() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let config = temp.path().join("config");
    let photo = temp.path().join("fixture = photo.png");
    fs::write(&photo, b"synthetic").unwrap();
    let one = fixture_with_project(
        &home, "1001",
        br#"{"type":"Scene","file":"scene.json","general":{"properties":{
            "enabled":{"type":"bool","value":false},
            "speed":{"type":"slider","value":1,"min":0,"max":3},
            "tint":{"type":"color","value":"1 0 0"},
            "mode":{"type":"combo","value":0,"options":[{"value":0,"label":"Zero"},{"value":"a=b","label":"Choice"}]},
            "photo":{"type":"file","value":"/does-not-exist/default.png"}
        }}}"#,
    );
    let other = fixture_with_project(
        &home, "1002",
        br#"{"type":"scene","file":"scene.json","general":{"properties":{"enabled":{"type":"bool","value":true},"speed":{"type":null}}}}"#,
    );
    let whitelist = config.join("wpe-gallery/whitelist.json");
    fs::create_dir_all(whitelist.parent().unwrap()).unwrap();
    fs::write(
        &whitelist,
        json!({
            "1001":{
                "verdict":"safe","reviewed":"2026-11-16","reviewer":"synthetic test","notes":"",
                "content_hash":wpe_gallery::safety::content_hash(&one).unwrap()
            },
            "1002":{
                "verdict":"safe","reviewed":"2026-11-16","reviewer":"synthetic test","notes":"",
                "content_hash":wpe_gallery::safety::content_hash(&other).unwrap()
            }
        })
        .to_string(),
    )
    .unwrap();
    let assignments = config.join("linux-wallpaperengine/assignments.json");
    fs::create_dir_all(assignments.parent().unwrap()).unwrap();
    let mut saved = json!({"version":1,"outputs":{"TEST-1":{"wallpaper_id":"1001","properties":{
        "enabled":true,"speed":1.5,"tint":"1.0 0.0 0.0","mode":"a=b","photo":{"file":photo}
    }}}});
    fs::write(&assignments, saved.to_string()).unwrap();
    let result = run(&home, &config, &["--renderer-args"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let args: Vec<String> = serde_json::from_slice(&result.stdout).unwrap();
    let values: Vec<_> = args
        .windows(2)
        .filter(|pair| pair[0] == "--set-property")
        .map(|pair| pair[1].as_str())
        .collect();
    assert_eq!(
        values,
        [
            "enabled=1",
            "mode=a=b",
            &format!("photo={}", photo.display()),
            "speed=1.5",
            "tint=1.0 0.0 0.0"
        ]
    );

    saved["outputs"]["TEST-2"] = json!({"wallpaper_id":"1001"});
    fs::write(&assignments, saved.to_string()).unwrap();
    let result = run(&home, &config, &["--renderer-args"]);
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("TEST-2") && stderr.contains("process-wide"),
        "{stderr}"
    );

    saved["outputs"]["TEST-2"] = json!({"wallpaper_id":"1002"});
    fs::write(&assignments, saved.to_string()).unwrap();
    let result = run(&home, &config, &["--renderer-args"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    saved["outputs"]["TEST-2"] = json!({"wallpaper_id":"1002","properties":{"enabled":false}});
    fs::write(&assignments, saved.to_string()).unwrap();
    let result = run(&home, &config, &["--renderer-args"]);
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("Property enabled conflicts between TEST-1 and TEST-2"),
        "{stderr}"
    );
    let previous = assignments.with_file_name("last-safe-assignments.json");
    fs::write(
        &previous,
        json!({"version":1,"outputs":{
            "TEST-1":{"wallpaper_id":"1001"},
            "TEST-2":{"wallpaper_id":"1002"}
        }})
        .to_string(),
    )
    .unwrap();
    let result = run(&home, &config, &["--renderer-args"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        String::from_utf8_lossy(&result.stderr)
            .contains("using the revalidated last-safe assignments")
    );
    let args: Vec<String> = serde_json::from_slice(&result.stdout).unwrap();
    assert!(!args.iter().any(|arg| arg == "--set-property"));
    fs::remove_file(previous).unwrap();

    let second = json!({"version":1,"outputs":{"TEST-2":saved["outputs"]["TEST-2"]}});
    fs::write(&assignments, second.to_string()).unwrap();
    let result = run(&home, &config, &["--renderer-args"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let args: Vec<String> = serde_json::from_slice(&result.stdout).unwrap();
    assert!(
        args.windows(2)
            .any(|pair| pair[0] == "--set-property" && pair[1] == "enabled=0")
    );

    saved["outputs"].as_object_mut().unwrap().remove("TEST-2");
    saved["outputs"]["TEST-1"]["properties"]["photo"] =
        json!({"file":temp.path().join("missing.png")});
    fs::write(&assignments, saved.to_string()).unwrap();
    let result = run(&home, &config, &["--renderer-args"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("Cannot access file for photo"));
}
