//! Saved launch options. The renderer still receives only verified assignments.
use crate::{APP_ID, library};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

const FPS: &str = "--fps";
const FULLSCREEN: &str = "--no-fullscreen-pause";
const PARTICLES: &str = "--disable-particles";
const VOLUME: &str = "--volume";
const AUDIO_PROCESSING: &str = "--no-audio-processing";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Settings {
    version: u8,
    pub fps: Option<u16>,
    pub keep_playing_fullscreen: bool,
    pub disable_particles: bool,
    pub volume: u8,
    pub disable_audio_processing: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: 1,
            fps: None,
            keep_playing_fullscreen: false,
            disable_particles: false,
            volume: 0,
            disable_audio_processing: false,
        }
    }
}

impl Settings {
    pub fn path() -> PathBuf {
        library::config_path().with_file_name("playback.json")
    }

    pub fn read(path: &Path) -> Result<Self> {
        let settings: Self = match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(error) => return Err(error.into()),
        };
        settings.validate()?;
        Ok(settings)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 1,
            "Unsupported playback settings version {}",
            self.version
        );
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

    pub fn unavailable(self, support: Capabilities) -> Vec<&'static str> {
        [
            (self.fps.is_some() && !support.fps, FPS),
            (
                self.keep_playing_fullscreen && !support.fullscreen,
                FULLSCREEN,
            ),
            (self.disable_particles && !support.particles, PARTICLES),
            (self.volume > 0 && !support.volume, VOLUME),
            (
                self.disable_audio_processing && !support.audio_processing,
                AUDIO_PROCESSING,
            ),
        ]
        .into_iter()
        .filter_map(|(unavailable, flag)| unavailable.then_some(flag))
        .collect()
    }

    fn arguments(self, inherited_fps: Option<&str>, support: Capabilities) -> Result<Vec<String>> {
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
        let mut args = if self.volume > 0 && support.volume {
            // linux-wallpaperengine uses SDL's 0..128 scale for scene and video audio.
            let gain = (u16::from(self.volume) * 128 + 50) / 100;
            vec![VOLUME.into(), gain.to_string()]
        } else {
            vec!["--silent".into()]
        };
        args.extend([FPS.into(), fps]);
        args.push(if self.keep_playing_fullscreen && support.fullscreen {
            FULLSCREEN.into()
        } else {
            "--fullscreen-pause-only-active".into()
        });
        args.extend(["--fullscreen-pause-ignore-appid".into(), APP_ID.into()]);
        if self.disable_particles && support.particles {
            args.push(PARTICLES.into());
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
    pub volume: bool,
    pub audio_processing: bool,
    pub screen_span: bool,
}

impl Capabilities {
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
            volume: options.contains(&VOLUME),
            audio_processing: options.contains(&AUDIO_PROCESSING),
            screen_span: options.contains(&"--screen-span"),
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
    use std::{
        io::Read,
        os::{
            fd::OwnedFd,
            unix::{net::UnixStream, process::CommandExt},
        },
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    const MAX_HELP: usize = 64 * 1024;
    let (mut reader, writer) = UnixStream::pair()?;
    let mut child = Command::new(path)
        .arg("--help")
        .current_dir("/")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(OwnedFd::from(writer))
        .process_group(0)
        .spawn()
        .context("Cannot check installed renderer options")?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let result = (|| {
        let mut help = Vec::new();
        let mut chunk = [0; 4096];
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            ensure!(!remaining.is_zero(), "Renderer help timed out");
            reader.set_read_timeout(Some(remaining))?;
            let size = reader
                .read(&mut chunk)
                .context("Cannot read renderer help within the probe budget")?;
            if size == 0 {
                break;
            }
            ensure!(
                help.len() + size <= MAX_HELP,
                "Renderer help exceeded 64 KiB"
            );
            help.extend_from_slice(&chunk[..size]);
        }
        let help = std::str::from_utf8(&help)?;
        while Instant::now() < deadline {
            if let Some(status) = child.try_wait()? {
                return Ok((status, Capabilities::from_help(help)));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        anyhow::bail!("Renderer help timed out")
    })();
    match result {
        Ok((status, capabilities)) => {
            ensure!(status.success(), "Renderer help exited with {status}");
            Ok(capabilities)
        }
        Err(error) => {
            // This group belongs only to this invocation, including wrapper children.
            unsafe {
                libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
            }
            let _ = child.wait();
            Err(error)
        }
    }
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
            volume: true,
            audio_processing: true,
            screen_span: false,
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
        let args = resolve_arguments(settings, Some("240"), true, || Ok(support)).unwrap();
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
        let stale = Settings {
            volume: 10,
            ..Default::default()
        };
        assert!(stale.save(&path, Settings::default()).is_err());
        assert_eq!(Settings::read(&path).unwrap(), settings);
        for bytes in ["{", r#"{"version":2}"#, r#"{"fps":0}"#, r#"{"volume":101}"#] {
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
}
