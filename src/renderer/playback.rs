//! Saved launch options. The renderer still receives only verified assignments.
use crate::{APP_ID, library};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

const FPS: &str = "--fps";
const FULLSCREEN: &str = "--no-fullscreen-pause";
const PARTICLES: &str = "--disable-particles";
const MOUSE: &str = "--disable-mouse";
const PARALLAX: &str = "--disable-parallax";
const VOLUME: &str = "--volume";
const AUDIO_PROCESSING: &str = "--no-audio-processing";
const IGNORE_APP: &str = "--fullscreen-pause-ignore-appid";
const NO_AUTOMUTE: &str = "--noautomute";
const HWDEC: &str = "--hwdec";
const VERSION: u8 = 2;
pub const MAX_IGNORED_APPS: usize = 16;

/// libmpv decoder for video wallpapers. `Auto` omits `--hwdec`, which the
/// renderer defaults to `auto`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum VideoDecoding {
    #[default]
    Auto,
    NvdecCopy,
    Software,
}

impl VideoDecoding {
    fn renderer_value(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::NvdecCopy => Some("nvdec-copy"),
            Self::Software => Some("no"),
        }
    }
}

// Unknown fields are rejected so this version never rewrites a file it only
// partly understands. Version 1 files are migrated on read and saved as 2.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    version: u8,
    pub fps: Option<u16>,
    pub keep_playing_fullscreen: bool,
    /// App ID fragments the renderer ignores when pausing for fullscreen apps.
    pub ignored_fullscreen_apps: Vec<String>,
    pub disable_particles: bool,
    /// Wallpapers ignore the pointer and clicks (`--disable-mouse`).
    // Written only when set, so a default save still reads in a launcher
    // built before these options, which may be running during an upgrade.
    #[serde(skip_serializing_if = "is_false")]
    pub disable_mouse: bool,
    /// Scene camera parallax stays still (`--disable-parallax`). Kept while
    /// the pointer is off, which turns parallax off regardless.
    #[serde(skip_serializing_if = "is_false")]
    pub disable_parallax: bool,
    pub volume: u8,
    /// Keep wallpaper sound while other apps play audio (`--noautomute`).
    pub keep_sound_with_other_audio: bool,
    pub disable_audio_processing: bool,
    pub video_decoding: VideoDecoding,
}

fn is_false(value: &bool) -> bool {
    !value
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: VERSION,
            fps: None,
            keep_playing_fullscreen: false,
            ignored_fullscreen_apps: Vec::new(),
            disable_particles: false,
            disable_mouse: false,
            disable_parallax: false,
            volume: 0,
            keep_sound_with_other_audio: false,
            disable_audio_processing: false,
            video_decoding: VideoDecoding::Auto,
        }
    }
}

/// Parses comma-separated app ID fragments as typed in the playback dialog.
/// Drops blanks, case-insensitive repeats and the gallery's own ID, which is
/// always ignored.
pub fn parse_ignored_apps(text: &str) -> Result<Vec<String>> {
    let mut apps: Vec<String> = Vec::new();
    for app in text.split(',').map(str::trim).filter(|app| !app.is_empty()) {
        if !app.eq_ignore_ascii_case(APP_ID)
            && !apps.iter().any(|known| known.eq_ignore_ascii_case(app))
        {
            validate_ignored_app(app)?;
            apps.push(app.into());
        }
    }
    ensure!(
        apps.len() <= MAX_IGNORED_APPS,
        "Enter up to {MAX_IGNORED_APPS} app IDs."
    );
    Ok(apps)
}

/// An entry as quoted in an error, short enough to keep the message on two lines.
fn quoted(app: &str) -> String {
    match app.char_indices().nth(20) {
        Some((end, _)) => format!("{}…", &app[..end]),
        None => app.into(),
    }
}

fn validate_ignored_app(app: &str) -> Result<()> {
    let shown = quoted(app);
    // The renderer's argument parser reads a leading '-' as an option. The
    // dialog separates entries with commas, so an entry cannot contain one.
    ensure!(
        !app.starts_with('-')
            && app
                .bytes()
                .all(|byte| byte.is_ascii_graphic() && byte != b','),
        "{shown}: app IDs must be ASCII, without spaces, commas or a leading '-'."
    );
    // A one-letter fragment matches nearly every app and disables pausing.
    ensure!(
        (2..=64).contains(&app.len()),
        "{shown}: app IDs must be 2 to 64 characters."
    );
    Ok(())
}

impl Settings {
    pub fn path() -> PathBuf {
        library::config_path().with_file_name("playback.json")
    }

    pub fn read(path: &Path) -> Result<Self> {
        let settings: Self = match fs::read(path) {
            Ok(bytes) => {
                let mut settings: Self = serde_json::from_slice(&bytes)?;
                if settings.version == 1 {
                    // Version 1 has no newer fields; reject a file that mixes them.
                    let v1 = Self {
                        fps: settings.fps,
                        keep_playing_fullscreen: settings.keep_playing_fullscreen,
                        disable_particles: settings.disable_particles,
                        volume: settings.volume,
                        disable_audio_processing: settings.disable_audio_processing,
                        version: 1,
                        ..Self::default()
                    };
                    ensure!(
                        settings == v1,
                        "Playback settings version 1 cannot contain newer options"
                    );
                    settings.version = VERSION;
                }
                settings
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(error) => return Err(error.into()),
        };
        settings.validate()?;
        Ok(settings)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.version == VERSION,
            "Unsupported playback settings version {}",
            self.version
        );
        ensure!(
            self.ignored_fullscreen_apps.len() <= MAX_IGNORED_APPS,
            "Enter up to {MAX_IGNORED_APPS} app IDs."
        );
        for (index, app) in self.ignored_fullscreen_apps.iter().enumerate() {
            validate_ignored_app(app)?;
            ensure!(
                !app.eq_ignore_ascii_case(APP_ID),
                "The gallery is always ignored. Remove its app ID."
            );
            ensure!(
                !self.ignored_fullscreen_apps[..index]
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(app)),
                "{}: remove the repeated app ID.",
                quoted(app)
            );
        }
        ensure!(
            self.fps.is_none_or(|fps| (1..=1000).contains(&fps)),
            "Enter a frame limit from 1 to 1000, or leave it blank."
        );
        ensure!(
            self.volume <= 100,
            "Enter a wallpaper volume from 0 to 100."
        );
        Ok(())
    }

    pub fn save(&self, path: &Path, original: Self) -> Result<()> {
        self.validate()?;
        let _lock = library::lock_config(path)?;
        // Preserve settings created by a newer version, as well as unreadable files.
        ensure!(
            Self::read(path)? == original,
            "Playback settings changed in another window. Reopen this dialog to load them."
        );
        let mut bytes = serde_json::to_vec_pretty(self)?;
        bytes.push(b'\n');
        library::write_atomic_bytes(path, &bytes)
    }

    /// Whether the renderer will pause for fullscreen apps.
    pub fn pauses_for_fullscreen(&self, support: Capabilities) -> bool {
        !(self.keep_playing_fullscreen && support.fullscreen)
    }

    /// Whether the renderer gets `--disable-mouse`.
    pub fn pointer_off(&self, support: Capabilities) -> bool {
        self.disable_mouse && support.pointer()
    }

    /// Whether the renderer gets `--disable-parallax`. It feeds parallax a
    /// fixed corner position while the pointer is off, so parallax goes off
    /// with it.
    pub fn parallax_off(&self, support: Capabilities) -> bool {
        support.parallax && (self.disable_parallax || self.pointer_off(support))
    }

    /// Whether the renderer gets a volume instead of `--silent`.
    pub fn audible(&self, support: Capabilities) -> bool {
        self.volume > 0 && support.volume
    }

    pub fn unavailable(&self, support: Capabilities) -> Vec<&'static str> {
        // Options another setting makes irrelevant are not reported.
        let pausing = self.pauses_for_fullscreen(support);
        let audible = self.audible(support);
        [
            (self.fps.is_some() && !support.fps, FPS),
            (
                self.keep_playing_fullscreen && !support.fullscreen,
                FULLSCREEN,
            ),
            (
                pausing && !self.ignored_fullscreen_apps.is_empty() && !support.ignore_app,
                IGNORE_APP,
            ),
            (self.disable_particles && !support.particles, PARTICLES),
            (self.disable_mouse && !support.pointer(), MOUSE),
            (self.disable_parallax && !support.parallax, PARALLAX),
            (self.volume > 0 && !support.volume, VOLUME),
            (
                audible && self.keep_sound_with_other_audio && !support.automute,
                NO_AUTOMUTE,
            ),
            (
                self.disable_audio_processing && !support.audio_processing,
                AUDIO_PROCESSING,
            ),
            (
                self.video_decoding != VideoDecoding::Auto && !support.hwdec,
                HWDEC,
            ),
        ]
        .into_iter()
        .filter_map(|(unavailable, flag)| unavailable.then_some(flag))
        .collect()
    }

    fn arguments(&self, inherited_fps: Option<&str>, support: Capabilities) -> Result<Vec<String>> {
        let fps = match self.fps.filter(|_| support.fps) {
            Some(fps) => fps.to_string(),
            None => {
                let value = inherited_fps.unwrap_or("30");
                ensure!(
                    value
                        .parse::<u32>()
                        .is_ok_and(|fps| (1..=1000).contains(&fps)),
                    "WPE_FPS must be 1..1000"
                );
                value.into()
            }
        };
        let audible = self.audible(support);
        let mut args = if audible {
            // linux-wallpaperengine uses SDL's 0..128 scale for scene and video audio.
            let gain = (u16::from(self.volume) * 128 + 50) / 100;
            vec![VOLUME.into(), gain.to_string()]
        } else {
            vec!["--silent".into()]
        };
        if audible && self.keep_sound_with_other_audio && support.automute {
            args.push(NO_AUTOMUTE.into());
        }
        args.extend([FPS.into(), fps]);
        let pausing = self.pauses_for_fullscreen(support);
        args.push(if pausing {
            "--fullscreen-pause-only-active".into()
        } else {
            FULLSCREEN.into()
        });
        args.extend([IGNORE_APP.into(), APP_ID.into()]);
        if pausing && support.ignore_app {
            for app in &self.ignored_fullscreen_apps {
                args.extend([IGNORE_APP.into(), app.clone()]);
            }
        }
        if let Some(decoder) = self
            .video_decoding
            .renderer_value()
            .filter(|_| support.hwdec)
        {
            args.extend([HWDEC.into(), decoder.into()]);
        }
        if self.disable_particles && support.particles {
            args.push(PARTICLES.into());
        }
        if self.pointer_off(support) {
            args.push(MOUSE.into());
        }
        if self.parallax_off(support) {
            args.push(PARALLAX.into());
        }
        if self.disable_audio_processing && support.audio_processing {
            args.push(AUDIO_PROCESSING.into());
        }
        Ok(args)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub fps: bool,
    pub fullscreen: bool,
    pub particles: bool,
    pub mouse: bool,
    pub parallax: bool,
    pub volume: bool,
    pub audio_processing: bool,
    pub screen_span: bool,
    pub ignore_app: bool,
    pub automute: bool,
    pub hwdec: bool,
}

impl Capabilities {
    /// The pointer can be turned off only together with parallax, which
    /// would otherwise drift toward a corner. Renderers between the two
    /// options have only `--disable-mouse`.
    pub fn pointer(self) -> bool {
        self.mouse && self.parallax
    }

    fn from_help(help: &str) -> Self {
        // Look only in option definitions. The usage synopsis and examples can
        // mention options the installed build does not advertise as supported.
        let options: Vec<_> = help
            .lines()
            .map(str::trim_start)
            .filter(|line| line.starts_with('-'))
            .flat_map(|line| {
                line.split("  ")
                    .next()
                    .unwrap_or_default()
                    .split_ascii_whitespace()
                    .map(|token| token.trim_end_matches(','))
            })
            .collect();
        Self {
            fps: options.contains(&FPS),
            fullscreen: options.contains(&FULLSCREEN),
            particles: options.contains(&PARTICLES),
            mouse: options.contains(&MOUSE),
            parallax: options.contains(&PARALLAX),
            volume: options.contains(&VOLUME),
            audio_processing: options.contains(&AUDIO_PROCESSING),
            screen_span: options.contains(&"--screen-span"),
            ignore_app: options.contains(&IGNORE_APP),
            automute: options.contains(&NO_AUTOMUTE),
            hwdec: options.contains(&HWDEC),
        }
    }

    pub fn probe() -> Result<Self> {
        #[cfg(target_os = "linux")]
        return probe_help(Path::new(super::compat::DEFAULT_RENDERER_PATH));
        #[cfg(not(target_os = "linux"))]
        anyhow::bail!("Renderer playback settings require Linux")
    }
}

#[cfg(target_os = "linux")]
fn probe_help(path: &Path) -> Result<Capabilities> {
    use super::bounded::{self, RunError};
    use std::{process::Command, time::Duration};

    const MAX_HELP: usize = 64 * 1024;
    let mut command = Command::new(path);
    command
        .arg("--help")
        .current_dir("/")
        .env_clear()
        .env("PATH", "/usr/bin:/bin");
    let finished =
        bounded::run(command, Duration::from_secs(2), MAX_HELP).map_err(|error| match error {
            RunError::Spawn(error) => {
                anyhow::Error::new(error).context("Cannot check installed renderer options")
            }
            RunError::TooLarge => anyhow::anyhow!("Renderer help exceeded 64 KiB"),
            RunError::TimedOut => anyhow::anyhow!("Renderer help timed out"),
            RunError::Io(error) => anyhow::Error::new(error)
                .context("Cannot read renderer help within the probe budget"),
        })?;
    ensure!(
        finished.status.success(),
        "Renderer help exited with {}",
        finished.status
    );
    Ok(Capabilities::from_help(std::str::from_utf8(
        &finished.stdout,
    )?))
}

pub(super) fn launch_arguments(launching: bool) -> Result<Vec<String>> {
    let settings = Settings::read(&Settings::path()).unwrap_or_else(|error| {
        eprintln!(
            "wallpaperengine-start: cannot read playback settings: {error:#}; using defaults"
        );
        Settings::default()
    });
    resolve_arguments(
        settings,
        std::env::var("WPE_FPS").ok().as_deref(),
        launching,
        Capabilities::probe,
    )
}

fn resolve_arguments(
    settings: Settings,
    inherited_fps: Option<&str>,
    launching: bool,
    probe: impl FnOnce() -> Result<Capabilities>,
) -> Result<Vec<String>> {
    let capabilities = if settings == Settings::default() {
        Capabilities::default()
    } else if launching {
        let support = probe().unwrap_or_else(|error| {
            eprintln!("wallpaperengine-start: {error:#}");
            Capabilities::default()
        });
        let unavailable = settings.unavailable(support);
        if !unavailable.is_empty() {
            eprintln!(
                "wallpaperengine-start: using defaults for unavailable playback options: {}",
                unavailable.join(", ")
            );
        }
        support
    } else {
        eprintln!(
            "wallpaperengine-start: proposed playback flags are checked against the renderer at launch"
        );
        Capabilities {
            fps: true,
            fullscreen: true,
            particles: true,
            mouse: true,
            parallax: true,
            volume: true,
            audio_processing: true,
            screen_span: false,
            ignore_app: true,
            automute: true,
            hwdec: true,
        }
    };
    settings.arguments(inherited_fps, capabilities)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_preview_of_saved_flags_never_probe_the_renderer() {
        let no_probe = || panic!("renderer help was called");
        let default = resolve_arguments(Settings::default(), Some("240"), true, no_probe).unwrap();
        assert_eq!(
            default,
            [
                "--silent",
                "--fps",
                "240",
                "--fullscreen-pause-only-active",
                "--fullscreen-pause-ignore-appid",
                APP_ID
            ]
        );

        let settings = Settings {
            fps: Some(60),
            keep_playing_fullscreen: true,
            disable_particles: true,
            volume: 25,
            disable_audio_processing: true,
            ..Default::default()
        };
        let requested = resolve_arguments(settings, Some("invalid"), false, no_probe).unwrap();
        assert_eq!(
            requested,
            [
                "--volume",
                "32",
                "--fps",
                "60",
                FULLSCREEN,
                "--fullscreen-pause-ignore-appid",
                APP_ID,
                PARTICLES,
                AUDIO_PROCESSING
            ]
        );
    }

    #[test]
    fn launch_falls_back_per_option_after_a_renderer_downgrade() {
        let settings = Settings {
            fps: Some(60),
            keep_playing_fullscreen: true,
            disable_particles: true,
            volume: 25,
            disable_audio_processing: true,
            ..Default::default()
        };
        let support = Capabilities::from_help(
            "Usage: app --volume\n -f, --fps  rate\n --volume-max  range\n --disable-particles  particles\n Example: app --no-fullscreen-pause",
        );
        assert_eq!(
            settings.unavailable(support),
            [FULLSCREEN, VOLUME, AUDIO_PROCESSING]
        );
        let args = resolve_arguments(settings.clone(), Some("240"), true, || Ok(support)).unwrap();
        assert_eq!(
            args,
            [
                "--silent",
                "--fps",
                "60",
                "--fullscreen-pause-only-active",
                "--fullscreen-pause-ignore-appid",
                APP_ID,
                PARTICLES
            ]
        );
        let failed_probe =
            resolve_arguments(settings, None, true, || anyhow::bail!("missing renderer")).unwrap();
        assert_eq!(
            failed_probe,
            [
                "--silent",
                "--fps",
                "30",
                "--fullscreen-pause-only-active",
                "--fullscreen-pause-ignore-appid",
                APP_ID
            ]
        );
    }

    #[test]
    fn saves_typed_options_and_preserves_invalid_or_newer_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("playback.json");
        assert_eq!(Settings::read(&path).unwrap(), Settings::default());
        let settings = Settings {
            fps: Some(60),
            volume: 25,
            ..Default::default()
        };
        settings.save(&path, Settings::default()).unwrap();
        assert_eq!(Settings::read(&path).unwrap(), settings);
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains(r#""version": 2"#)
        );
        let stale = Settings {
            volume: 10,
            ..Default::default()
        };
        assert!(stale.save(&path, Settings::default()).is_err());
        assert_eq!(Settings::read(&path).unwrap(), settings);
        for bytes in [
            "{",
            r#"{"version":3}"#,
            r#"{"fps":0}"#,
            r#"{"volume":101}"#,
            r#"{"version":2,"future_option":true}"#,
            r#"{"version":1,"video_decoding":"software"}"#,
            r#"{"version":2,"ignored_fullscreen_apps":["-x"]}"#,
            r#"{"version":2,"ignored_fullscreen_apps":["mpv","MPV"]}"#,
            r#"{"version":2,"ignored_fullscreen_apps":["IO.GITHUB.POIPOI300.WPE-GALLERY"]}"#,
            r#"{"version":2,"ignored_fullscreen_apps":["mpv,vlc"]}"#,
            &format!(
                r#"{{"version":2,"ignored_fullscreen_apps":{:?}}}"#,
                (0..=MAX_IGNORED_APPS)
                    .map(|i| format!("app{i}"))
                    .collect::<Vec<_>>()
            ),
            r#"{"version":2,"video_decoding":"vaapi"}"#,
        ] {
            let bytes = bytes as &str;
            fs::write(&path, bytes).unwrap();
            assert!(Settings::read(&path).is_err(), "accepted {bytes}");
            assert!(settings.save(&path, Settings::default()).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), bytes);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn probe_only_runs_help_in_a_clean_environment_and_caps_output() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let stub = dir.path().join("renderer");
        fs::write(&stub, "#!/bin/sh\n[ \"$*\" = '--help' ] && [ -z \"$HOME$WAYLAND_DISPLAY$DISPLAY$DBUS_SESSION_BUS_ADDRESS$PULSE_SERVER\" ] || exit 1\nprintf '  --volume  volume\\n'").unwrap();
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(probe_help(&stub).unwrap().volume);
        fs::write(&stub, "#!/bin/sh\nexec head -c 65537 /dev/zero").unwrap();
        assert!(
            probe_help(&stub)
                .unwrap_err()
                .to_string()
                .contains("64 KiB")
        );
    }

    /// `linux-wallpaperengine --help` from linux-wallpaperengine-git r643.a0ddce58.
    const HELP_R643: &str = include_str!("fixtures/help-r643.txt");

    fn ignore_values(args: &[String]) -> Vec<&str> {
        args.windows(2)
            .filter(|pair| pair[0] == IGNORE_APP)
            .map(|pair| pair[1].as_str())
            .collect()
    }

    #[test]
    fn packaged_renderer_help_advertises_every_option() {
        let support = Capabilities::from_help(HELP_R643);
        assert_eq!(
            support,
            Capabilities {
                fps: true,
                fullscreen: true,
                particles: true,
                mouse: true,
                parallax: true,
                volume: true,
                audio_processing: true,
                screen_span: true,
                ignore_app: true,
                automute: true,
                hwdec: true,
            }
        );
    }

    #[test]
    fn version_1_files_migrate_without_probing_and_save_as_version_2() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("playback.json");
        // Bytes as written by the version 1 gallery.
        let v1 = |keep: bool| {
            format!(
                "{{\n  \"version\": 1,\n  \"fps\": null,\n  \"keep_playing_fullscreen\": {keep},\n  \"disable_particles\": false,\n  \"volume\": 0,\n  \"disable_audio_processing\": false\n}}\n"
            )
        };
        fs::write(&path, v1(false)).unwrap();
        let default = Settings::read(&path).unwrap();
        assert_eq!(default, Settings::default());
        let no_probe = || panic!("renderer help was called");
        assert_eq!(
            resolve_arguments(default.clone(), None, true, no_probe).unwrap(),
            resolve_arguments(Settings::default(), None, true, no_probe).unwrap()
        );

        fs::write(&path, v1(true)).unwrap();
        let original = Settings::read(&path).unwrap();
        assert!(original.keep_playing_fullscreen);
        original.save(&path, original.clone()).unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains(r#""version": 2"#), "{saved}");
        assert_eq!(Settings::read(&path).unwrap(), original);
    }

    #[test]
    fn ignored_apps_parse_into_single_safe_arguments() {
        assert_eq!(
            parse_ignored_apps(" mpv, org.mozilla.firefox ,,MPV, IO.GITHUB.POIPOI300.WPE-GALLERY ")
                .unwrap(),
            ["mpv", "org.mozilla.firefox"]
        );
        assert!(parse_ignored_apps("").unwrap().is_empty());
        let long = format!("-{}", "é".repeat(40));
        let error = parse_ignored_apps(&long).unwrap_err().to_string();
        assert!(
            error.starts_with(&format!("-{}…:", "é".repeat(19))),
            "{error}"
        );
        let longest = "a".repeat(64);
        assert_eq!(parse_ignored_apps(&longest).unwrap(), [longest.as_str()]);
        let most = (0..MAX_IGNORED_APPS)
            .map(|i| format!("app{i}"))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(parse_ignored_apps(&most).unwrap().len(), MAX_IGNORED_APPS);
        for text in [
            "-x",
            "--screen-root",
            "--",
            "my app",
            "a\tb",
            "é",
            "a",
            &"a".repeat(65),
            &format!("{most},app16"),
        ] {
            assert!(parse_ignored_apps(text).is_err(), "accepted {text:?}");
        }

        let settings = Settings {
            ignored_fullscreen_apps: vec!["mpv".into(), "--volume=100".into()],
            ..Default::default()
        };
        assert!(settings.validate().is_err());
        let settings = Settings {
            ignored_fullscreen_apps: vec!["mpv".into(), "steam_app_".into()],
            ..Default::default()
        };
        let args = settings
            .arguments(None, Capabilities::from_help(HELP_R643))
            .unwrap();
        assert_eq!(ignore_values(&args), [APP_ID, "mpv", "steam_app_"]);
        // Keeping playback over fullscreen apps makes the list irrelevant.
        let keep = Settings {
            keep_playing_fullscreen: true,
            ..settings
        };
        let args = keep
            .arguments(None, Capabilities::from_help(HELP_R643))
            .unwrap();
        assert_eq!(ignore_values(&args), [APP_ID]);
        assert!(args.contains(&FULLSCREEN.to_string()));
    }

    #[test]
    fn sound_and_decoder_options_follow_effective_settings() {
        let support = Capabilities::from_help(HELP_R643);
        let audible = Settings {
            volume: 50,
            keep_sound_with_other_audio: true,
            video_decoding: VideoDecoding::NvdecCopy,
            ..Default::default()
        };
        let args = audible.arguments(Some("24"), support).unwrap();
        assert_eq!(
            args,
            [
                "--volume",
                "64",
                NO_AUTOMUTE,
                "--fps",
                "24",
                "--fullscreen-pause-only-active",
                IGNORE_APP,
                APP_ID,
                HWDEC,
                "nvdec-copy"
            ]
        );
        let software = Settings {
            video_decoding: VideoDecoding::Software,
            ..Default::default()
        };
        assert!(
            software
                .arguments(None, support)
                .unwrap()
                .ends_with(&[HWDEC.into(), "no".into()])
        );

        // Muted playback never asks for --noautomute, so it is never unavailable.
        let muted = Settings {
            volume: 0,
            ..audible.clone()
        };
        let old = Capabilities {
            automute: false,
            hwdec: false,
            ignore_app: false,
            ..support
        };
        assert_eq!(muted.unavailable(old), [HWDEC]);
        assert!(
            !muted
                .arguments(None, support)
                .unwrap()
                .contains(&NO_AUTOMUTE.into())
        );
        let no_volume = Capabilities {
            volume: false,
            ..support
        };
        assert!(audible.unavailable(no_volume) == [VOLUME]);
        let args = audible.arguments(None, no_volume).unwrap();
        assert_eq!(args[0], "--silent");
        assert!(!args.contains(&NO_AUTOMUTE.into()));
    }

    #[test]
    fn pointer_off_also_stills_parallax() {
        let support = Capabilities::from_help(HELP_R643);
        let pointer = |settings: &Settings, support| -> Vec<String> {
            let args = settings.arguments(None, support).unwrap();
            args.into_iter()
                .filter(|arg| arg == MOUSE || arg == PARALLAX)
                .collect()
        };
        let mouse = Settings {
            disable_mouse: true,
            ..Default::default()
        };
        let parallax = Settings {
            disable_parallax: true,
            ..Default::default()
        };
        let both = Settings {
            disable_mouse: true,
            disable_parallax: true,
            ..Default::default()
        };
        assert!(pointer(&Settings::default(), support).is_empty());
        // Without the pointer, scene parallax settles on a corner position,
        // which shifts the whole view; it is turned off with it.
        assert_eq!(pointer(&mouse, support), [MOUSE, PARALLAX]);
        assert!(mouse.parallax_off(support));
        assert_eq!(pointer(&parallax, support), [PARALLAX]);
        assert_eq!(pointer(&both, support), [MOUSE, PARALLAX]);
        for settings in [&mouse, &parallax, &both] {
            assert!(settings.unavailable(support).is_empty());
        }

        // A renderer without --disable-mouse keeps the pointer, so parallax
        // follows only its own setting.
        let no_mouse = Capabilities {
            mouse: false,
            ..support
        };
        assert_eq!(mouse.unavailable(no_mouse), [MOUSE]);
        assert!(pointer(&mouse, no_mouse).is_empty());
        assert!(!mouse.parallax_off(no_mouse));
        assert_eq!(both.unavailable(no_mouse), [MOUSE]);
        assert_eq!(pointer(&both, no_mouse), [PARALLAX]);

        // Renderers between the two options: the pointer stays on rather than
        // leave parallax drifting.
        let no_parallax = Capabilities {
            parallax: false,
            ..support
        };
        assert!(!no_parallax.pointer());
        assert_eq!(parallax.unavailable(no_parallax), [PARALLAX]);
        assert!(pointer(&parallax, no_parallax).is_empty());
        assert_eq!(mouse.unavailable(no_parallax), [MOUSE]);
        assert!(pointer(&mouse, no_parallax).is_empty());
        assert_eq!(both.unavailable(no_parallax), [MOUSE, PARALLAX]);
        assert!(pointer(&both, no_parallax).is_empty());
    }

    #[test]
    fn pointer_options_are_written_only_when_set() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("playback.json");
        let fps = Settings {
            fps: Some(60),
            ..Default::default()
        };
        fps.save(&path, Settings::default()).unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        // A launcher built before these options rejects unknown keys.
        assert!(
            !saved.contains("disable_mouse") && !saved.contains("disable_parallax"),
            "{saved}"
        );
        let both = Settings {
            disable_mouse: true,
            disable_parallax: true,
            ..fps.clone()
        };
        both.save(&path, fps).unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains(r#""disable_mouse": true"#), "{saved}");
        assert!(saved.contains(r#""disable_parallax": true"#), "{saved}");
        assert_eq!(Settings::read(&path).unwrap(), both);

        fs::write(&path, r#"{"version":2,"disable_parallax":false}"#).unwrap();
        assert_eq!(Settings::read(&path).unwrap(), Settings::default());
        for bytes in [
            r#"{"version":1,"disable_mouse":true}"#,
            r#"{"version":2,"disable_mouse":1}"#,
        ] {
            fs::write(&path, bytes).unwrap();
            assert!(Settings::read(&path).is_err(), "accepted {bytes}");
        }
    }

    #[test]
    fn launch_falls_back_for_new_options_on_older_renderers() {
        let settings = Settings {
            volume: 50,
            keep_sound_with_other_audio: true,
            ignored_fullscreen_apps: vec!["mpv".into()],
            video_decoding: VideoDecoding::Software,
            ..Default::default()
        };
        // Help from a renderer that predates these options.
        let help: String = HELP_R643
            .lines()
            .filter(|line| {
                ![HWDEC, NO_AUTOMUTE, IGNORE_APP]
                    .iter()
                    .any(|flag| line.trim_start().starts_with(flag))
            })
            .map(|line| format!("{line}\n"))
            .collect();
        let old = Capabilities::from_help(&help);
        assert!(old.volume && !old.hwdec && !old.automute && !old.ignore_app);
        assert_eq!(settings.unavailable(old), [IGNORE_APP, NO_AUTOMUTE, HWDEC]);
        // The list is irrelevant while fullscreen apps keep playing.
        let keep = Settings {
            keep_playing_fullscreen: true,
            video_decoding: VideoDecoding::Auto,
            volume: 0,
            ..settings.clone()
        };
        assert!(keep.unavailable(old).is_empty());
        let args = resolve_arguments(settings, None, true, || Ok(old)).unwrap();
        assert_eq!(
            args,
            [
                "--volume",
                "64",
                "--fps",
                "30",
                "--fullscreen-pause-only-active",
                IGNORE_APP,
                APP_ID
            ]
        );
    }
}
