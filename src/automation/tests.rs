use super::*;
use rand::{SeedableRng as _, rngs::StdRng};

const INTERVAL: Duration = Duration::from_secs(10);

fn date(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, day).unwrap()
}

fn settings(shuffled: bool) -> Settings {
    Settings {
        playlists: BTreeMap::from([(
            "Work".into(),
            Playlist {
                wallpapers: vec!["11".into(), "22".into(), "33".into()],
                interval_seconds: 10,
                shuffled,
                synchronized: true,
            },
        )]),
        selected_playlist: Some("Work".into()),
        ..Default::default()
    }
}

#[test]
fn ordered_rotation_uses_confirmation_time_and_skips_missing_entries() {
    let start = Instant::now();
    let mut rng = StdRng::seed_from_u64(2);
    let mut run = Rotation::new(settings(false), start);
    let mut next = |run: &mut Rotation, elapsed| {
        run.decide(
            start + elapsed,
            (date(17), 60),
            None,
            false,
            |id| id != "22",
            &mut rng,
        )
        .unwrap()
    };
    let first = next(&mut run, Duration::ZERO).unwrap();
    assert_eq!(first, Action::Wallpaper("11".into()));
    run.confirmed(first, start + INTERVAL);
    assert_eq!(next(&mut run, INTERVAL), None);
    let second = next(&mut run, INTERVAL * 10).unwrap();
    assert_eq!(second, Action::Wallpaper("33".into()));
    run.confirmed(second, start + INTERVAL * 10);
    assert_eq!(next(&mut run, INTERVAL * 10), None);
    let third = next(&mut run, INTERVAL * 11).unwrap();
    assert_eq!(third, Action::Wallpaper("11".into()));
}

#[test]
fn shuffled_cycles_cover_each_wallpaper_without_boundary_repeats() {
    let start = Instant::now();
    let mut rng = StdRng::seed_from_u64(4);
    let mut run = Rotation::new(settings(true), start);
    let mut seen = Vec::new();
    for step in 0..15 {
        let now = start + INTERVAL * step;
        let action = run
            .decide(now, (date(17), 60), None, false, |_| true, &mut rng)
            .unwrap()
            .unwrap();
        let Action::Wallpaper(id) = &action else {
            panic!("Expected rotation");
        };
        seen.push(id.clone());
        run.confirmed(action, now);
    }
    assert!(seen.windows(2).all(|pair| pair[0] != pair[1]));
    assert!(
        seen.as_chunks::<3>()
            .0
            .iter()
            .all(|cycle| cycle.iter().collect::<BTreeSet<_>>().len() == 3)
    );
    assert_ne!(&seen[0..3], &seen[3..6]);
}

#[test]
fn app_rules_hold_and_then_apply_the_latest_due_profile_once() {
    let start = Instant::now();
    let mut settings = settings(false);
    settings.schedules = BTreeMap::from([(60, "Morning".into()), (120, "Day".into())]);
    settings.applications = BTreeMap::from([("org.demo.Editor".into(), "Editor".into())]);
    let mut run = Rotation::new(settings, start);
    let mut rng = StdRng::seed_from_u64(1);
    let mut next = |run: &mut Rotation, day, minute, app: Option<&'static str>| {
        run.decide(start, (date(day), minute), app, false, |_| true, &mut rng)
            .unwrap()
    };
    let initial = next(&mut run, 17, 20, None).unwrap();
    assert_eq!(initial, Action::Profile("Day".into())); // previous evening
    run.confirmed(initial, start);
    assert_eq!(
        next(&mut run, 17, 60, Some("org.demo.Editor")),
        Some(Action::Profile("Editor".into()))
    );
    assert_eq!(next(&mut run, 17, 120, Some("org.demo.Editor")), None);
    let day = next(&mut run, 17, 122, Some("org.demo.editor")).unwrap();
    assert_eq!(day, Action::Profile("Day".into()));
    run.confirmed(day, start);
    assert_eq!(next(&mut run, 17, 60, None), None); // repeated hour
    assert_eq!(next(&mut run, 17, 122, None), None);
    assert_eq!(
        next(&mut run, 18, 60, None),
        Some(Action::Profile("Morning".into()))
    );
}

#[test]
fn settings_round_trip_and_protect_newer_or_unreadable_files() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("playlists.json");
    let original = Settings::read(&path).unwrap();
    let mut saved = settings(true);
    saved.schedules.insert(420, "Morning".into());
    saved.applications.insert("demo".into(), "Focus".into());
    saved.shortcut_profile = Some("Evening".into());
    saved.save(&path, &original).unwrap();
    assert_eq!(Settings::read(&path).unwrap(), saved);
    assert!(original.save(&path, &original).is_err());
    fs::write(&path, "{").unwrap();
    assert!(saved.save(&path, &saved).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"{");
    assert_eq!(parse_time("00:00").unwrap(), 0);
    assert_eq!(parse_time("23:59").unwrap(), 1439);
    assert!(parse_time("24:00").is_err());
    assert!(parse_time("+0:01").is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn niri_ipc_distinguishes_focused_id_no_window_and_unavailable() {
    use std::{
        io::{BufRead as _, BufReader, Write as _},
        os::unix::net::UnixListener,
    };

    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("niri-test.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = std::thread::spawn(move || {
        for reply in [
            r#"{"Ok":{"FocusedWindow":{"app_id":"org.demo.Editor","title":"ignored"}}}"#,
            r#"{"Ok":{"FocusedWindow":null}}"#,
            r#"{"Err":"unavailable"}"#,
        ] {
            let (mut conn, _) = listener.accept().unwrap();
            let mut request = String::new();
            BufReader::new(&conn).read_line(&mut request).unwrap();
            assert_eq!(request.trim(), r#""FocusedWindow""#);
            writeln!(conn, "{reply}").unwrap();
        }
    });
    assert_eq!(
        focused_app(&socket).unwrap().as_deref(),
        Some("org.demo.Editor")
    );
    assert_eq!(focused_app(&socket).unwrap(), None);
    assert!(
        focused_app(&socket)
            .unwrap_err()
            .to_string()
            .contains("unavailable")
    );
    server.join().unwrap();
}

#[test]
fn configured_interval_and_app_release_without_schedule_use_fake_time() {
    let start = Instant::now();
    let mut saved = settings(false);
    saved.playlists.get_mut("Work").unwrap().interval_seconds = 47;
    saved
        .applications
        .insert("fixture.App".into(), "Focus".into());
    let mut rotation = Rotation::new(saved, start);
    let mut rng = StdRng::seed_from_u64(3);
    let mut tick = |elapsed, app, rotation: &mut Rotation| {
        let now = start + Duration::from_secs(elapsed);
        let action = rotation
            .decide(now, (date(17), 60), app, false, |_| true, &mut rng)
            .unwrap();
        if let Some(action) = &action {
            rotation.confirmed(
                match action {
                    Action::Profile(name) => Action::Profile(name.clone()),
                    Action::Wallpaper(id) => Action::Wallpaper(id.clone()),
                },
                now,
            );
        }
        action
    };
    assert_eq!(
        tick(0, None, &mut rotation),
        Some(Action::Wallpaper("11".into()))
    );
    assert_eq!(tick(46, None, &mut rotation), None);
    assert_eq!(
        tick(47, None, &mut rotation),
        Some(Action::Wallpaper("22".into()))
    );
    assert_eq!(
        tick(48, Some("fixture.App"), &mut rotation),
        Some(Action::Profile("Focus".into()))
    );
    assert_eq!(
        tick(49, None, &mut rotation),
        Some(Action::Wallpaper("33".into()))
    );
}

#[test]
fn app_release_can_restore_same_slot_and_then_follow_the_repeated_hour() {
    let start = Instant::now();
    let settings = Settings {
        schedules: BTreeMap::from([(60, "Early".into()), (100, "Late".into())]),
        applications: BTreeMap::from([("fixture.App".into(), "Focus".into())]),
        ..Default::default()
    };
    let mut rotation = Rotation::new(settings, start);
    let mut rng = StdRng::seed_from_u64(7);
    for (minute, app, profile) in [
        (100, None, "Late"),
        (110, Some("fixture.App"), "Focus"),
        (115, None, "Late"),
        (116, Some("fixture.App"), "Focus"),
        (75, None, "Early"),
        (100, None, "Late"),
    ] {
        let action = rotation
            .decide(start, (date(17), minute), app, false, |_| true, &mut rng)
            .unwrap();
        assert_eq!(
            action,
            Some(Action::Profile(profile.into())),
            "local minute {minute}"
        );
        rotation.confirmed(action.unwrap(), start);
    }
}
