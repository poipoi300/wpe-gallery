//! Saved settings and the clock-independent decisions for a gallery session.
use crate::{library, safety};
use anyhow::{Context as _, Result, ensure};
use chrono::{NaiveDate, Timelike};
use rand::{Rng, seq::SliceRandom as _};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    path::Path,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub playlists: BTreeMap<String, Playlist>,
    pub selected_playlist: Option<String>,
    pub schedules: BTreeMap<u16, String>,
    pub applications: BTreeMap<String, String>,
    pub shortcut_profile: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Playlist {
    pub wallpapers: Vec<String>,
    pub interval_seconds: u32,
    pub shuffled: bool,
    pub synchronized: bool,
}

impl Default for Playlist {
    fn default() -> Self {
        Self {
            wallpapers: Vec::new(),
            interval_seconds: 300,
            shuffled: false,
            synchronized: false,
        }
    }
}

impl Settings {
    pub fn read(path: &Path) -> Result<Self> {
        let value: Self = match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("Read playlist settings")?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(err).context("Read playlist settings"),
        };
        value.validate()?;
        Ok(value)
    }

    pub fn save(&self, path: &Path, original: &Self) -> Result<()> {
        self.validate()?;
        let _lock = library::lock_config(path)?;
        ensure!(
            Self::read(path)? == *original,
            "Playlist settings changed in another window. Reopen this dialog to reload them."
        );
        library::write_atomic_bytes(path, &serde_json::to_vec_pretty(self)?)
    }

    pub fn playlist(&self) -> Option<&Playlist> {
        self.playlists.get(self.selected_playlist.as_ref()?)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.selected_playlist
                .as_ref()
                .is_none_or(|name| self.playlists.contains_key(name)),
            "The selected playlist no longer exists."
        );
        for (name, list) in &self.playlists {
            ensure!(!name.trim().is_empty(), "Enter a playlist name.");
            ensure!(
                (10..=86_400).contains(&list.interval_seconds),
                "Enter an interval from 10 to 86400 seconds."
            );
            let mut ids = BTreeSet::new();
            ensure!(
                list.wallpapers
                    .iter()
                    .all(|id| safety::valid_id(id) && ids.insert(id)),
                "Playlists require distinct Workshop wallpapers."
            );
        }
        ensure!(
            self.schedules
                .iter()
                .all(|(minute, profile)| *minute < 1440 && !profile.trim().is_empty()),
            "Each schedule needs a local time and a saved profile."
        );
        ensure!(
            self.applications
                .iter()
                .all(|(app, profile)| !app.trim().is_empty() && !profile.trim().is_empty()),
            "Each application rule needs an app ID and a saved profile."
        );
        Ok(())
    }
}

pub fn parse_time(text: &str) -> Result<u16> {
    let (hour, minute) = text
        .trim()
        .split_once(':')
        .context("Enter a time as HH:MM.")?;
    ensure!(
        hour.len() == 2
            && minute.len() == 2
            && hour
                .bytes()
                .chain(minute.bytes())
                .all(|byte| byte.is_ascii_digit()),
        "Enter a time as HH:MM."
    );
    let (hour, minute) = (hour.parse::<u16>()?, minute.parse::<u16>()?);
    ensure!(
        hour < 24 && minute < 60,
        "Enter a time from 00:00 to 23:59."
    );
    Ok(hour * 60 + minute)
}

pub fn time_label(minute: u16) -> String {
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

pub fn local_time() -> (NaiveDate, u16) {
    let now = chrono::Local::now();
    (now.date_naive(), (now.hour() * 60 + now.minute()) as u16)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Wallpaper(String),
    Profile(String),
}

pub struct Rotation {
    settings: Settings,
    queue: VecDeque<String>,
    last_wallpaper: Option<String>,
    next_rotation: Instant,
    scheduled: Option<(NaiveDate, u16)>,
    app_profile: Option<String>,
}

impl Rotation {
    pub fn new(settings: Settings, now: Instant) -> Self {
        Self {
            settings,
            queue: VecDeque::new(),
            last_wallpaper: None,
            next_rotation: now,
            scheduled: None,
            app_profile: None,
        }
    }

    pub fn watches_apps(&self) -> bool {
        !self.settings.applications.is_empty()
    }

    pub fn next_poll(&self, now: Instant) -> Duration {
        if self.watches_apps() {
            return Duration::from_secs(1);
        }
        let review_schedule = Duration::from_secs(5);
        let rotation = self.settings.playlist().map(|_| {
            self.next_rotation
                .saturating_duration_since(now)
                .max(Duration::from_millis(250))
        });
        match (rotation, self.settings.schedules.is_empty()) {
            (Some(wait), false) => wait.min(review_schedule),
            (Some(wait), true) => wait,
            (None, _) => review_schedule,
        }
    }

    pub fn app_holds_profile(&self) -> bool {
        self.app_profile.is_some()
    }

    pub fn decide(
        &mut self,
        now: Instant,
        (date, minute): (NaiveDate, u16),
        focused_app: Option<&str>,
        skip_wait: bool,
        eligible: impl Fn(&str) -> bool,
        rng: &mut impl Rng,
    ) -> Result<Option<Action>> {
        let profile = focused_app.and_then(|id| self.settings.applications.get(id));
        if let Some(profile) = profile {
            if self.app_profile.as_ref() == Some(profile) {
                return Ok(None);
            }
            self.app_profile = Some(profile.clone());
            return Ok(Some(Action::Profile(profile.clone())));
        }
        let app_ended = self.app_profile.take().is_some();
        let scheduled = self
            .settings
            .schedules
            .range(..=minute)
            .next_back()
            .map(|(&minute, profile)| ((date, minute), profile))
            .or_else(|| {
                let previous = date.pred_opt()?;
                let (&minute, profile) = self.settings.schedules.last_key_value()?;
                Some(((previous, minute), profile))
            });
        if let Some((slot, profile)) = scheduled
            && (app_ended || self.scheduled.is_none_or(|last| slot > last))
        {
            self.scheduled = Some(slot);
            return Ok(Some(Action::Profile(profile.clone())));
        }
        let Some(playlist) = self.settings.playlist() else {
            return Ok(None);
        };
        if now < self.next_rotation && !skip_wait && !app_ended {
            return Ok(None);
        }
        while let Some(id) = self.queue.pop_front() {
            if eligible(&id) {
                return Ok(Some(Action::Wallpaper(id)));
            }
        }
        let mut cycle: Vec<_> = playlist
            .wallpapers
            .iter()
            .filter(|id| eligible(id))
            .cloned()
            .collect();
        ensure!(
            !cycle.is_empty(),
            "The playlist has no installed, verified wallpapers."
        );
        if playlist.shuffled {
            cycle.shuffle(rng);
            if cycle.len() > 1 && cycle.first() == self.last_wallpaper.as_ref() {
                let replacement = rng.random_range(1..cycle.len());
                cycle.swap(0, replacement);
            }
        }
        self.queue = cycle.into();
        Ok(self.queue.pop_front().map(Action::Wallpaper))
    }

    pub fn confirmed(&mut self, action: Action, now: Instant) {
        if let Action::Wallpaper(id) = action {
            self.last_wallpaper = Some(id);
        }
        if let Some(playlist) = self.settings.playlist() {
            self.next_rotation = now + Duration::from_secs(playlist.interval_seconds.into());
        }
    }
}

#[cfg(test)]
mod tests;

/// Only the compositor exposes Wayland app IDs. Read a single IPC reply with
/// a deadline and distinguish no focused window from unavailable observation.
#[cfg(target_os = "linux")]
pub fn focused_app(socket: &Path) -> Result<Option<String>> {
    use std::{
        io::{BufRead as _, BufReader, Read as _, Write as _},
        os::unix::net::UnixStream,
    };

    #[derive(Deserialize)]
    enum Reply {
        FocusedWindow(Option<Window>),
    }

    #[derive(Deserialize)]
    struct Window {
        app_id: Option<String>,
    }

    let deadline = Some(Duration::from_millis(300));
    let mut connection =
        UnixStream::connect(socket).context("Connect to niri for application rules")?;
    connection.set_read_timeout(deadline)?;
    connection.set_write_timeout(deadline)?;
    connection.write_all(b"\"FocusedWindow\"\n")?;
    let mut reply = String::new();
    BufReader::new(connection)
        .take(64 * 1024)
        .read_line(&mut reply)?;
    let Reply::FocusedWindow(window) = serde_json::from_str::<Result<Reply, String>>(&reply)
        .context("Read niri's focused application")?
        .map_err(anyhow::Error::msg)?;
    Ok(window.and_then(|window| window.app_id))
}

#[cfg(not(target_os = "linux"))]
pub fn focused_app(_: &Path) -> Result<Option<String>> {
    anyhow::bail!("Application rules require niri on Linux.")
}
