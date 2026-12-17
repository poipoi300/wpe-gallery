//! Live audio state of the running renderer, as the audio server reports it.
//!
//! The renderer has no status channel, so this reads `pactl` (PulseAudio or
//! PipeWire's PulseAudio server) and samples each renderer stream with
//! `parec`. Nothing here changes audio routing or volume.
use super::{
    ProcessId,
    bounded::{self, RunError},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

/// The renderer's executable name after the packaged wrapper `exec`s it.
const RENDERER_EXE: &str = "linux-wallpaperengine";
const PACTL_BUDGET: Duration = Duration::from_secs(2);
const PACTL_CAP: usize = 1024 * 1024;
/// pipewire-pulse may buffer a new record stream before the first bytes.
const FIRST_SAMPLE: Duration = Duration::from_millis(1500);
const SAMPLE_WINDOW: Duration = Duration::from_millis(500);
const SAMPLE_RATE: u32 = 8000;
/// A peak below about -60 dBFS counts as silence; resampling leaves dither.
const SILENCE_PEAK: u16 = 33;
const NORM_VOLUME: u64 = 65536;

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Status {
    /// No live wallpaper service.
    NotRunning,
    /// The service is running without a renderer, for example while restarting.
    NoRenderer,
    /// `pactl` or `parec` is not installed.
    ToolsMissing,
    ServerUnavailable {
        detail: String,
    },
    /// Renderers ordered from oldest to newest. Two overlap while switching.
    Ready {
        renderers: Vec<RendererAudio>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RendererAudio {
    pub pid: u32,
    pub started_with: Flags,
    pub outputs: Vec<Output>,
    /// Sources the renderer records for audio processing.
    pub captures: Vec<String>,
    /// Apps whose streams meet the renderer's automute rule.
    pub automuting_apps: Vec<String>,
    pub summary: Summary,
}

/// Audio options the running renderer was started with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Flags {
    pub silent: bool,
    pub automute: bool,
    /// The `--volume` given, as the playback dialog's percent.
    pub volume: Option<u8>,
    pub audio_processing: bool,
}

impl Flags {
    pub(crate) fn from_args(args: &[String]) -> Self {
        let has = |flag: &str| args.iter().any(|arg| arg == flag);
        // The launcher maps a percent to SDL's 0..128 scale.
        let volume = args
            .windows(2)
            .rfind(|pair| pair[0] == "--volume")
            .and_then(|pair| pair[1].parse::<u16>().ok())
            .map(|gain| ((gain.min(128) * 100 + 64) / 128) as u8);
        Self {
            silent: has("--silent") || has("-s"),
            automute: !has("--noautomute"),
            volume,
            audio_processing: !has("--no-audio-processing"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Output {
    pub label: String,
    pub sink: String,
    /// Mixer volume per channel, in percent.
    pub volume: Vec<u32>,
    pub muted: bool,
    pub paused: bool,
    pub level: Level,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Sound,
    Silent,
    NotChecked,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Summary {
    Playing { sink: String },
    MutedInMixer { output: String, sink: String },
    StartedSilent,
    NoOutput,
    MixerVolumeZero { output: String, sink: String },
    Paused,
    NotChecked,
    Automuted { apps: Vec<String> },
    SilentAutomuteOn,
    SilentAutomuteOff,
}

impl Summary {
    pub fn message(&self) -> String {
        match self {
            Self::Playing { sink } => format!("Playing on {sink}."),
            Self::MutedInMixer { output, sink } => format!(
                "Silent: {output} is muted in the system mixer on {sink}. Unmute it in your sound settings."
            ),
            Self::StartedSilent => "Sound is off: the wallpaper was started muted. Set Scene and video volume above 0, save, then Apply the wallpaper again. A renderer without volume support always starts muted.".into(),
            Self::NoOutput => "The wallpaper isn’t sending sound anywhere. It may have no sound.".into(),
            Self::MixerVolumeZero { output, sink } => format!(
                "Silent: {output} is at 0% in the system mixer on {sink}. Raise it in your sound settings."
            ),
            Self::Paused => "The wallpaper’s audio stream is paused. Check again after it resumes.".into(),
            Self::NotChecked => "The sound level could not be checked. Check again.".into(),
            Self::Automuted { apps } => format!(
                "Silent: the wallpaper mutes itself while another app has an audio stream open, even a paused or muted one. Open now: {}. To keep sound, choose Keep sound under Other apps’ sound, save, then Apply the wallpaper again.",
                list_apps(apps)
            ),
            Self::SilentAutomuteOn => {
                "Silent. The wallpaper may have no sound right now, or a fullscreen window muted it."
                    .into()
            }
            Self::SilentAutomuteOff => "Silent. The wallpaper isn’t producing sound right now.".into(),
        }
    }
}

/// At most three names, then a count.
fn list_apps(apps: &[String]) -> String {
    match apps {
        [first, second, third, rest @ ..] if !rest.is_empty() => {
            format!("{first}, {second}, {third} and {} more", rest.len())
        }
        _ => apps.join(", "),
    }
}

/// Another app's name, which it chose itself.
fn short_name(name: &str) -> String {
    const MAX: usize = 40;
    let mut chars = name.chars().filter(|c| !c.is_control());
    let short: String = chars.by_ref().take(MAX).collect();
    if chars.next().is_some() {
        format!("{short}…")
    } else {
        short
    }
}

/// A PID as the renderer reads it with C `strtol`: leading whitespace and a
/// sign are accepted, digits stop at the first other character, and text
/// without digits reads as 0.
fn strtol_pid(value: &str) -> i64 {
    let text = value.trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']);
    let (negative, rest) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let digits = &rest[..rest.bytes().take_while(u8::is_ascii_digit).count()];
    let value = match digits {
        "" => 0,
        digits => digits.parse::<i64>().unwrap_or(i64::MAX),
    };
    if negative { -value } else { value }
}

impl Status {
    /// The `status` tag of the JSON form.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::NotRunning => "not_running",
            Self::NoRenderer => "no_renderer",
            Self::ToolsMissing => "tools_missing",
            Self::ServerUnavailable { .. } => "server_unavailable",
            Self::Ready { .. } => "ready",
        }
    }

    pub fn message(&self) -> Option<String> {
        match self {
            Self::NotRunning => Some(
                "The wallpaper isn’t running right now. Apply a wallpaper, then check again."
                    .into(),
            ),
            Self::NoRenderer => Some(
                "The wallpaper service is running, but the renderer isn’t. It may be restarting. Check again in a moment."
                    .into(),
            ),
            Self::ToolsMissing => Some(
                "Live audio needs pactl and parec from the PulseAudio command-line tools (pulseaudio-utils on Debian and Fedora, libpulse on Arch). They also work with PipeWire."
                    .into(),
            ),
            Self::ServerUnavailable { .. } => {
                Some("Couldn’t read the audio server’s state.".into())
            }
            Self::Ready { .. } => None,
        }
    }
}

// pactl -f json output, as reported by pactl 16 and later.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Stream {
    index: u32,
    #[serde(default)]
    client: Option<String>,
    #[serde(default)]
    sink: Option<u32>,
    #[serde(default)]
    source: Option<u32>,
    #[serde(default)]
    corked: bool,
    #[serde(default)]
    mute: bool,
    #[serde(default)]
    channel_map: String,
    #[serde(default)]
    volume: HashMap<String, Channel>,
    #[serde(default)]
    properties: HashMap<String, serde_json::Value>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
struct Channel {
    value: u64,
}

#[derive(Clone, Debug, Deserialize)]
struct Device {
    index: u32,
    name: String,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct Client {
    index: u32,
    #[serde(default)]
    properties: HashMap<String, serde_json::Value>,
}

fn property<'a>(properties: &'a HashMap<String, serde_json::Value>, key: &str) -> Option<&'a str> {
    properties.get(key)?.as_str()
}

impl Stream {
    fn reported_pid(&self) -> Option<u32> {
        property(&self.properties, "application.process.id")?
            .parse()
            .ok()
    }

    fn app_name(&self) -> String {
        property(&self.properties, "application.name")
            .map(short_name)
            .or_else(|| self.reported_pid().map(|pid| format!("process {pid}")))
            .unwrap_or_else(|| format!("stream {}", self.index))
    }

    /// Per-channel volumes in channel-map order.
    fn channel_values(&self) -> Vec<u64> {
        let mut values: Vec<_> = self
            .channel_map
            .split(',')
            .filter_map(|channel| self.volume.get(channel))
            .map(|channel| channel.value)
            .collect();
        if values.len() != self.volume.len() {
            let mut names: Vec<_> = self.volume.keys().collect();
            names.sort();
            values = names
                .into_iter()
                .map(|name| self.volume[name].value)
                .collect();
        }
        values
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Snapshot {
    sink_inputs: Vec<Stream>,
    source_outputs: Vec<Stream>,
    sinks: Vec<Device>,
    sources: Vec<Device>,
    clients: Vec<Client>,
}

impl Snapshot {
    fn parse(json: &[&[u8]; 5]) -> serde_json::Result<Self> {
        Ok(Self {
            sink_inputs: serde_json::from_slice(json[0])?,
            source_outputs: serde_json::from_slice(json[1])?,
            sinks: serde_json::from_slice(json[2])?,
            sources: serde_json::from_slice(json[3])?,
            clients: serde_json::from_slice(json[4])?,
        })
    }

    /// The connecting process: PipeWire's peer credentials for a native
    /// client, otherwise the PID the client reported, which can be namespaced.
    /// A client of pipewire-pulse carries the server's own credentials.
    fn stream_pid(&self, stream: &Stream) -> Option<u32> {
        let client = stream
            .client
            .as_deref()
            .and_then(|index| index.parse::<u32>().ok())
            .and_then(|index| self.clients.iter().find(|client| client.index == index));
        let parse = |pid: &str| pid.parse().ok();
        let native = client
            .filter(|client| property(&client.properties, "client.api") != Some("pipewire-pulse"));
        native
            .and_then(|client| property(&client.properties, "pipewire.sec.pid"))
            .and_then(parse)
            .or_else(|| stream.reported_pid())
            .or_else(|| {
                client
                    .and_then(|client| property(&client.properties, "application.process.id"))
                    .and_then(parse)
            })
    }

    fn find_device(devices: &[Device], index: Option<u32>) -> Option<String> {
        let device = devices.iter().find(|device| Some(device.index) == index)?;
        Some(
            device
                .description
                .clone()
                .unwrap_or_else(|| device.name.clone()),
        )
    }

    fn device_name(devices: &[Device], index: Option<u32>) -> String {
        Self::find_device(devices, index).unwrap_or_else(|| "an unknown device".into())
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct RendererProc {
    pid: u32,
    flags: Flags,
}

/// Builds the report from one snapshot. `owner` maps a process to the
/// renderer it belongs to, if any.
pub(crate) fn diagnose(
    renderers: &[RendererProc],
    snapshot: &Snapshot,
    owner: impl Fn(u32) -> Option<u32>,
    levels: &HashMap<u32, Level>,
) -> Vec<RendererAudio> {
    let owned = |stream: &Stream| snapshot.stream_pid(stream).and_then(&owner);
    renderers
        .iter()
        .map(|renderer| {
            let outputs: Vec<_> = snapshot
                .sink_inputs
                .iter()
                .filter(|stream| owned(stream) == Some(renderer.pid))
                .map(|stream| {
                    let pid = snapshot.stream_pid(stream);
                    let name = property(&stream.properties, "application.name").unwrap_or("");
                    let label = if pid != Some(renderer.pid) {
                        "Web audio".into()
                    } else if name.to_ascii_lowercase().contains("mpv") {
                        let media = property(&stream.properties, "media.name").unwrap_or(name);
                        format!("Video sound: {media}")
                    } else {
                        "Scene sound (all displays)".into()
                    };
                    Output {
                        label,
                        sink: Snapshot::device_name(&snapshot.sinks, stream.sink),
                        volume: stream
                            .channel_values()
                            .into_iter()
                            .map(|value| ((value * 100 + NORM_VOLUME / 2) / NORM_VOLUME) as u32)
                            .collect(),
                        muted: stream.mute,
                        paused: stream.corked,
                        level: levels
                            .get(&stream.index)
                            .copied()
                            .unwrap_or(Level::NotChecked),
                    }
                })
                .collect();
            let captures = snapshot
                .source_outputs
                .iter()
                .filter(|stream| owned(stream) == Some(renderer.pid))
                // A record stream still connecting has no source yet.
                .filter_map(|stream| Snapshot::find_device(&snapshot.sources, stream.source))
                .collect();
            // The renderer's rule: any sink input whose reported PID is not
            // its own and whose average volume is above 0, paused or muted
            // streams included (PulseAudioPlayingDetector.cpp).
            let mut automuting_apps: Vec<String> = Vec::new();
            if renderer.flags.automute {
                for stream in &snapshot.sink_inputs {
                    let values = stream.channel_values();
                    let audible =
                        !values.is_empty() && values.iter().sum::<u64>() / values.len() as u64 > 0;
                    let other = property(&stream.properties, "application.process.id")
                        .is_some_and(|pid| strtol_pid(pid) != i64::from(renderer.pid));
                    if other && audible {
                        let name = stream.app_name();
                        if !automuting_apps.contains(&name) {
                            automuting_apps.push(name);
                        }
                    }
                }
            }
            let summary = summarize(renderer.flags, &outputs, &automuting_apps);
            RendererAudio {
                pid: renderer.pid,
                started_with: renderer.flags,
                outputs,
                captures,
                automuting_apps,
                summary,
            }
        })
        .collect()
}

fn summarize(flags: Flags, outputs: &[Output], automuting_apps: &[String]) -> Summary {
    let named = |output: &Output| (output.label.clone(), output.sink.clone());
    if let Some(output) = outputs
        .iter()
        .find(|output| output.level == Level::Sound && !output.muted)
    {
        return Summary::Playing {
            sink: output.sink.clone(),
        };
    }
    if outputs.is_empty() {
        return if flags.silent {
            Summary::StartedSilent
        } else {
            Summary::NoOutput
        };
    }
    // A mixer setting is a certain cause; a silent sample is not.
    if let Some((output, sink)) = outputs.iter().find(|output| output.muted).map(named) {
        return Summary::MutedInMixer { output, sink };
    }
    if flags.silent {
        return Summary::StartedSilent;
    }
    let zero = |output: &Output| {
        !output.volume.is_empty() && output.volume.iter().all(|&volume| volume == 0)
    };
    if let Some((output, sink)) = outputs.iter().find(|output| zero(output)).map(named) {
        return Summary::MixerVolumeZero { output, sink };
    }
    if outputs.iter().all(|output| output.paused) {
        return Summary::Paused;
    }
    if outputs
        .iter()
        .any(|output| !output.paused && output.level == Level::NotChecked)
    {
        return Summary::NotChecked;
    }
    if !flags.automute {
        Summary::SilentAutomuteOff
    } else if automuting_apps.is_empty() {
        Summary::SilentAutomuteOn
    } else {
        Summary::Automuted {
            apps: automuting_apps.to_vec(),
        }
    }
}

/// A view of `/proc`, replaceable in tests.
pub(crate) struct Procfs {
    root: PathBuf,
}

impl Procfs {
    fn stat(&self, pid: u32) -> Option<super::ProcStat> {
        let stat = std::fs::read_to_string(self.root.join(pid.to_string()).join("stat")).ok()?;
        super::parse_proc_stat(&stat)
    }

    fn alive(&self, process: ProcessId) -> bool {
        self.stat(process.pid)
            .is_some_and(|stat| !stat.exited && stat.start_time == process.start_time)
    }

    /// Direct children of `parent` running the renderer, oldest first.
    fn renderers(&self, parent: u32) -> Vec<u32> {
        let Ok(entries) = std::fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut found: Vec<(u64, u32)> = entries
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<u32>().ok())
            .filter_map(|pid| {
                let stat = self.stat(pid)?;
                let exe = std::fs::read_link(self.root.join(pid.to_string()).join("exe")).ok()?;
                let name = exe.file_name()?.to_str()?;
                // A replaced binary reads as "name (deleted)".
                (stat.ppid == parent
                    && !stat.exited
                    && name.trim_end_matches(" (deleted)") == RENDERER_EXE)
                    .then_some((stat.start_time, pid))
            })
            .collect();
        found.sort_unstable();
        found.into_iter().map(|(_, pid)| pid).collect()
    }

    fn args(&self, pid: u32) -> Vec<String> {
        std::fs::read(self.root.join(pid.to_string()).join("cmdline"))
            .unwrap_or_default()
            .split(|&byte| byte == 0)
            .filter(|arg| !arg.is_empty())
            .map(|arg| String::from_utf8_lossy(arg).into_owned())
            .collect()
    }

    /// The renderer `pid` belongs to, following parents (web subprocesses).
    fn owner(&self, pid: u32, renderers: &[u32]) -> Option<u32> {
        let mut current = pid;
        for _ in 0..64 {
            if renderers.contains(&current) {
                return Some(current);
            }
            current = self.stat(current)?.ppid;
            if current <= 1 {
                return None;
            }
        }
        None
    }
}

/// Programs and the process table used by [`probe_with`].
pub(crate) struct Tools {
    pub pactl: PathBuf,
    pub parec: PathBuf,
    pub proc_root: PathBuf,
}

impl Default for Tools {
    fn default() -> Self {
        Self {
            pactl: "pactl".into(),
            parec: "parec".into(),
            proc_root: "/proc".into(),
        }
    }
}

enum Failure {
    Missing,
    Unavailable(String),
}

fn pactl_list(pactl: &Path, kind: &str) -> Result<Vec<u8>, Failure> {
    let mut command = Command::new(pactl);
    // JSON numbers must not use a locale's decimal comma.
    command
        .args(["-f", "json", "list", kind])
        .env("LC_ALL", "C");
    match bounded::run(command, PACTL_BUDGET, PACTL_CAP) {
        Ok(finished) if finished.status.success() => Ok(finished.stdout),
        Ok(finished) => Err(Failure::Unavailable(format!(
            "pactl failed ({}).",
            finished.status
        ))),
        Err(RunError::Spawn(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(Failure::Missing)
        }
        Err(RunError::TimedOut) => Err(Failure::Unavailable(format!(
            "No answer within {} seconds.",
            PACTL_BUDGET.as_secs()
        ))),
        Err(error) => Err(Failure::Unavailable(format!("pactl: {error}."))),
    }
}

fn read_snapshot(pactl: &Path) -> Result<Snapshot, Failure> {
    let kinds = [
        "sink-inputs",
        "source-outputs",
        "sinks",
        "sources",
        "clients",
    ];
    let results: Vec<_> = std::thread::scope(|scope| {
        let jobs: Vec<_> = kinds
            .iter()
            .map(|kind| scope.spawn(move || pactl_list(pactl, kind)))
            .collect();
        jobs.into_iter()
            .map(|job| {
                job.join()
                    .unwrap_or(Err(Failure::Unavailable("pactl failed.".into())))
            })
            .collect()
    });
    let mut json = Vec::new();
    for result in results {
        json.push(result?);
    }
    let parts: [&[u8]; 5] = std::array::from_fn(|i| json[i].as_slice());
    Snapshot::parse(&parts).map_err(|error| {
        Failure::Unavailable(format!(
            "pactl did not return the expected JSON ({error}). pactl 16 or later is needed."
        ))
    })
}

/// Peak level of one sink input, read through its monitor.
fn sample_level(parec: &Path, index: u32) -> Result<Level, Failure> {
    let mut command = Command::new(parec);
    command
        .arg(format!("--monitor-stream={index}"))
        .args([
            "--raw",
            "--format=s16le",
            "--channels=1",
            &format!("--rate={SAMPLE_RATE}"),
            "--latency-msec=100",
        ])
        .env("LC_ALL", "C");
    let cap = (SAMPLE_RATE as usize) * 2;
    match bounded::sample(command, FIRST_SAMPLE, SAMPLE_WINDOW, cap) {
        Ok(bytes) => Ok(level_of(&bytes)),
        Err(RunError::Spawn(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(Failure::Missing)
        }
        Err(_) => Ok(Level::NotChecked),
    }
}

fn level_of(bytes: &[u8]) -> Level {
    if bytes.len() < 2 {
        return Level::NotChecked;
    }
    let peak = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| i16::from_le_bytes(pair).unsigned_abs())
        .max()
        .unwrap_or(0);
    if peak > SILENCE_PEAK {
        Level::Sound
    } else {
        Level::Silent
    }
}

/// Live audio state of the running wallpaper service.
pub fn probe() -> Status {
    probe_with(
        super::read_live_supervisor_status().map(|status| status.process),
        &Tools::default(),
    )
}

pub(crate) fn probe_with(launcher: Option<ProcessId>, tools: &Tools) -> Status {
    let procfs = Procfs {
        root: tools.proc_root.clone(),
    };
    let Some(launcher) = launcher.filter(|launcher| procfs.alive(*launcher)) else {
        return Status::NotRunning;
    };
    let pids = procfs.renderers(launcher.pid);
    // The launcher's PID could have been reused during the scan.
    if !procfs.alive(launcher) {
        return Status::NotRunning;
    }
    if pids.is_empty() {
        return Status::NoRenderer;
    }
    let renderers: Vec<_> = pids
        .iter()
        .map(|&pid| RendererProc {
            pid,
            flags: Flags::from_args(&procfs.args(pid)),
        })
        .collect();
    let snapshot = match read_snapshot(&tools.pactl) {
        Ok(snapshot) => snapshot,
        Err(Failure::Missing) => return Status::ToolsMissing,
        Err(Failure::Unavailable(detail)) => return Status::ServerUnavailable { detail },
    };
    let owner = |pid: u32| procfs.owner(pid, &pids);
    let owned: Vec<u32> = snapshot
        .sink_inputs
        .iter()
        .filter(|stream| snapshot.stream_pid(stream).and_then(owner).is_some())
        .map(|stream| stream.index)
        .collect();
    let sampled: Vec<_> = std::thread::scope(|scope| {
        let jobs: Vec<_> = owned
            .iter()
            .map(|&index| {
                (
                    index,
                    scope.spawn(move || sample_level(&tools.parec, index)),
                )
            })
            .collect();
        jobs.into_iter()
            .map(|(index, job)| (index, job.join().unwrap_or(Ok(Level::NotChecked))))
            .collect()
    });
    let mut levels = HashMap::new();
    for (index, level) in sampled {
        match level {
            Ok(level) => {
                levels.insert(index, level);
            }
            Err(Failure::Missing) => return Status::ToolsMissing,
            Err(Failure::Unavailable(_)) => {}
        }
    }
    Status::Ready {
        renderers: diagnose(&renderers, &snapshot, owner, &levels),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::{fs, os::unix::fs::PermissionsExt};

    // pactl snapshots captured from the real renderer on a private PipeWire
    // (docs/VALIDATION.md, issue #6 live audio). PIDs are from the test's PID
    // namespace.
    const PLAYING: &str = include_str!("fixtures/audio-playing.json");
    const AUTOMUTED: &str = include_str!("fixtures/audio-automuted.json");
    const KEPT: &str = include_str!("fixtures/audio-kept-sound.json");
    const MUTED: &str = include_str!("fixtures/audio-muted.json");
    /// The renderer started with automute, then the one started after Keep sound.
    const FIRST: u32 = 81;
    const RELOADED: u32 = 197;
    const SINK: &str = "Agent-Test-Null";

    fn value(json: &str) -> Value {
        serde_json::from_str(json).unwrap()
    }

    fn snapshot(value: &Value) -> Snapshot {
        let parts = [
            "sink-inputs",
            "source-outputs",
            "sinks",
            "sources",
            "clients",
        ]
        .map(|kind| serde_json::to_vec(&value[kind]).unwrap());
        Snapshot::parse(&parts.each_ref().map(Vec::as_slice)).unwrap()
    }

    fn fixture(json: &str) -> Snapshot {
        snapshot(&value(json))
    }

    const PLAIN: Flags = Flags {
        silent: false,
        automute: true,
        volume: Some(50),
        audio_processing: true,
    };

    fn renderer(pid: u32, automute: bool) -> RendererProc {
        RendererProc {
            pid,
            flags: Flags { automute, ..PLAIN },
        }
    }

    /// The same sampled level for every sink input.
    fn every_input(snapshot: &Snapshot, level: Level) -> HashMap<u32, Level> {
        snapshot
            .sink_inputs
            .iter()
            .map(|stream| (stream.index, level))
            .collect()
    }

    fn report(snapshot: &Snapshot, renderer: RendererProc, level: Level) -> RendererAudio {
        let owner = |pid| (pid == renderer.pid).then_some(pid);
        let [report] = diagnose(&[renderer], snapshot, owner, &every_input(snapshot, level))
            .try_into()
            .unwrap();
        report
    }

    fn scene(volume: Vec<u32>, muted: bool, level: Level) -> Output {
        Output {
            label: "Scene sound (all displays)".into(),
            sink: SINK.into(),
            volume,
            muted,
            paused: false,
            level,
        }
    }

    #[test]
    fn real_renderer_streams_include_its_pulse_capture() {
        // The scene sound uses native PipeWire; the audio-processing capture
        // connects through pipewire-pulse, whose clients carry the server's
        // PID in pipewire.sec.pid.
        let report = report(&fixture(PLAYING), renderer(FIRST, true), Level::Sound);
        assert_eq!(report.captures, [format!("Monitor of {SINK}")]);
        assert_eq!(report.outputs, [scene(vec![100, 100], false, Level::Sound)]);
        assert_eq!(report.automuting_apps, Vec::<String>::new());
        assert_eq!(report.summary, Summary::Playing { sink: SINK.into() });
    }

    #[test]
    fn a_capture_still_connecting_is_not_named() {
        // pactl lists a record stream before it is attached to a source.
        let mut value = value(PLAYING);
        value["source-outputs"][0]["source"] = json!(u32::MAX);
        let report = report(&snapshot(&value), renderer(FIRST, true), Level::Sound);
        assert!(report.captures.is_empty(), "{:?}", report.captures);
    }

    #[test]
    fn another_apps_stream_explains_the_automuted_renderer() {
        let report = report(&fixture(AUTOMUTED), renderer(FIRST, true), Level::Silent);
        assert_eq!(report.automuting_apps, ["paplay"]);
        assert_eq!(
            report.summary,
            Summary::Automuted {
                apps: vec!["paplay".into()]
            }
        );
        let message = report.summary.message();
        assert!(
            message.contains("paplay") && message.contains("Keep sound"),
            "{message}"
        );
    }

    #[test]
    fn keep_sound_renderer_is_not_blamed_on_other_apps() {
        let kept = fixture(KEPT);
        let playing = report(&kept, renderer(RELOADED, false), Level::Sound);
        assert_eq!(playing.summary, Summary::Playing { sink: SINK.into() });
        assert!(playing.automuting_apps.is_empty());
        let silent = report(&kept, renderer(RELOADED, false), Level::Silent);
        assert_eq!(silent.summary, Summary::SilentAutomuteOff);
    }

    #[test]
    fn mixer_mute_and_per_channel_volume_come_from_the_mixer() {
        let report = report(&fixture(MUTED), renderer(RELOADED, false), Level::Silent);
        assert_eq!(report.outputs, [scene(vec![40, 60], true, Level::Silent)]);
        assert_eq!(
            report.summary,
            Summary::MutedInMixer {
                output: "Scene sound (all displays)".into(),
                sink: SINK.into()
            }
        );
    }

    /// The other app's stream in the automuted capture, edited.
    fn automuted_with(edit: impl FnOnce(&mut Value)) -> Vec<String> {
        let mut value = value(AUTOMUTED);
        let other = value["sink-inputs"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|stream| stream["properties"]["application.name"] == "paplay")
            .unwrap();
        edit(other);
        report(&snapshot(&value), renderer(FIRST, true), Level::Silent).automuting_apps
    }

    #[test]
    fn automute_cause_follows_the_renderers_own_rule() {
        let paplay = vec!["paplay".to_string()];
        let none = Vec::<String>::new();
        // Paused and muted streams still count: the renderer checks only
        // the reported PID and the average volume.
        assert_eq!(automuted_with(|s| s["corked"] = json!(true)), paplay);
        assert_eq!(automuted_with(|s| s["mute"] = json!(true)), paplay);
        // The average decides, not each channel.
        let uneven = |s: &mut Value| {
            s["channel_map"] = json!("front-left,front-right");
            s["volume"] = json!({"front-left": {"value": 0}, "front-right": {"value": 2}});
        };
        assert_eq!(automuted_with(uneven), paplay);
        let silent = |s: &mut Value| {
            for channel in s["volume"].as_object_mut().unwrap().values_mut() {
                channel["value"] = json!(0);
            }
        };
        assert_eq!(automuted_with(silent), none);
        let unnamed = |s: &mut Value| {
            s["properties"]
                .as_object_mut()
                .unwrap()
                .remove("application.process.id");
        };
        assert_eq!(automuted_with(unnamed), none);
        let own =
            |s: &mut Value| s["properties"]["application.process.id"] = json!(FIRST.to_string());
        assert_eq!(automuted_with(own), none);
    }

    #[test]
    fn automute_cause_is_not_claimed_when_the_renderer_ignores_other_apps() {
        let report = report(&fixture(AUTOMUTED), renderer(FIRST, false), Level::Silent);
        assert!(report.automuting_apps.is_empty());
        assert_eq!(report.summary, Summary::SilentAutomuteOff);
    }

    #[test]
    fn web_audio_video_and_unknown_sinks_are_labelled() {
        const WEB: u32 = 500;
        let mut value = value(PLAYING);
        let inputs = value["sink-inputs"].as_array_mut().unwrap();
        let mut web = inputs[0].clone();
        web["index"] = json!(900);
        web["client"] = Value::Null;
        web["properties"] =
            json!({"application.name": "Chromium", "application.process.id": WEB.to_string()});
        let mut video = inputs[0].clone();
        video["index"] = json!(901);
        video["client"] = Value::Null;
        video["sink"] = json!(4242);
        video["properties"] = json!({"application.name": "mpv", "media.name": "clip.mp4", "application.process.id": FIRST.to_string()});
        inputs.extend([web, video]);
        let snapshot = snapshot(&value);
        let owner = |pid| matches!(pid, FIRST | WEB).then_some(FIRST);
        let [report] = diagnose(
            &[renderer(FIRST, true)],
            &snapshot,
            owner,
            &every_input(&snapshot, Level::Silent),
        )
        .try_into()
        .unwrap();
        let labels: Vec<_> = report
            .outputs
            .iter()
            .map(|output| (output.label.as_str(), output.sink.as_str()))
            .collect();
        assert_eq!(
            labels,
            [
                ("Scene sound (all displays)", SINK),
                ("Web audio", SINK),
                ("Video sound: clip.mp4", "an unknown device"),
            ]
        );
        // The renderer counts its own web subprocess as another app.
        assert_eq!(report.automuting_apps, ["Chromium"]);
    }

    #[test]
    fn both_renderers_are_reported_while_switching() {
        let mut merged = value(KEPT);
        let first = value(PLAYING);
        for kind in ["sink-inputs", "source-outputs", "clients"] {
            let extra = first[kind].as_array().unwrap().clone();
            merged[kind].as_array_mut().unwrap().extend(extra);
        }
        let snapshot = snapshot(&merged);
        let owner = |pid| matches!(pid, FIRST | RELOADED).then_some(pid);
        let reports = diagnose(
            &[renderer(FIRST, true), renderer(RELOADED, false)],
            &snapshot,
            owner,
            &every_input(&snapshot, Level::Silent),
        );
        let pids: Vec<_> = reports.iter().map(|report| report.pid).collect();
        assert_eq!(pids, [FIRST, RELOADED]);
        for report in &reports {
            assert_eq!(report.outputs.len(), 1, "{report:?}");
            assert_eq!(report.captures, [format!("Monitor of {SINK}")]);
        }
        assert_eq!(reports[0].automuting_apps, ["paplay"]);
        assert!(reports[1].automuting_apps.is_empty());
    }

    #[test]
    fn summary_reports_the_first_cause_that_applies() {
        let on = PLAIN;
        let silent = Flags { silent: true, ..on };
        let off = Flags {
            automute: false,
            ..on
        };
        let quiet = scene(vec![100, 100], false, Level::Silent);
        let apps = ["paplay".to_string()];
        let sink = || SINK.to_string();
        let muted_in_mixer = || Summary::MutedInMixer {
            output: "Scene sound (all displays)".into(),
            sink: sink(),
        };
        let zero = || Summary::MixerVolumeZero {
            output: "Scene sound (all displays)".into(),
            sink: sink(),
        };
        let paused = Output {
            paused: true,
            level: Level::NotChecked,
            ..quiet.clone()
        };
        let cases: [(Flags, Vec<Output>, &[String], Summary); 16] = [
            // Web audio ignores --silent, so measured sound wins.
            (
                silent,
                vec![quiet.clone(), scene(vec![100], false, Level::Sound)],
                &apps,
                Summary::Playing { sink: sink() },
            ),
            (
                on,
                vec![scene(vec![100], true, Level::Sound)],
                &[],
                muted_in_mixer(),
            ),
            (silent, vec![], &[], Summary::StartedSilent),
            (on, vec![], &apps, Summary::NoOutput),
            (
                silent,
                vec![scene(vec![100], true, Level::Silent)],
                &[],
                muted_in_mixer(),
            ),
            (silent, vec![quiet.clone()], &[], Summary::StartedSilent),
            (
                on,
                vec![scene(vec![0, 0], false, Level::Silent)],
                &apps,
                zero(),
            ),
            (
                on,
                vec![Output {
                    paused: true,
                    ..quiet.clone()
                }],
                &apps,
                Summary::Paused,
            ),
            (
                on,
                vec![scene(vec![100], false, Level::NotChecked)],
                &apps,
                Summary::NotChecked,
            ),
            // With several outputs, a mixer setting on one of them is named
            // even when another is open but silent or not checked.
            (
                on,
                vec![quiet.clone(), scene(vec![100], true, Level::Silent)],
                &apps,
                muted_in_mixer(),
            ),
            (
                on,
                vec![scene(vec![0], false, Level::Silent), paused.clone()],
                &apps,
                zero(),
            ),
            (
                on,
                vec![paused.clone(), scene(vec![0], true, Level::Silent)],
                &apps,
                muted_in_mixer(),
            ),
            (
                on,
                vec![paused.clone(), quiet.clone()],
                &apps,
                Summary::Automuted {
                    apps: apps.to_vec(),
                },
            ),
            (off, vec![quiet.clone()], &[], Summary::SilentAutomuteOff),
            (on, vec![quiet.clone()], &[], Summary::SilentAutomuteOn),
            (
                on,
                vec![quiet],
                &apps,
                Summary::Automuted {
                    apps: apps.to_vec(),
                },
            ),
        ];
        for (flags, outputs, apps, expected) in cases {
            assert_eq!(
                summarize(flags, &outputs, apps),
                expected,
                "{flags:?} {outputs:?}"
            );
        }
    }

    #[test]
    fn level_needs_a_peak_above_dither() {
        let samples = |values: &[i16]| -> Vec<u8> {
            values
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect()
        };
        assert_eq!(level_of(&[]), Level::NotChecked);
        assert_eq!(level_of(&[7]), Level::NotChecked);
        assert_eq!(level_of(&samples(&[0; 800])), Level::Silent);
        assert_eq!(level_of(&samples(&[33, -33, 12])), Level::Silent);
        assert_eq!(level_of(&samples(&[0, 34])), Level::Sound);
        assert_eq!(level_of(&samples(&[0, -34])), Level::Sound);
        assert_eq!(level_of(&samples(&[i16::MIN])), Level::Sound);
    }

    #[test]
    fn flags_come_from_the_running_command_line() {
        let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        let flags = |list: &[&str]| Flags::from_args(&args(list));
        let plain = Flags {
            volume: None,
            ..PLAIN
        };
        assert_eq!(flags(&["wpe", "--bg", "1"]), plain);
        assert_eq!(
            flags(&["wpe", "--silent", "--noautomute", "--no-audio-processing"]),
            Flags {
                silent: true,
                automute: false,
                audio_processing: false,
                ..plain
            }
        );
        assert_eq!(
            flags(&["wpe", "-s"]),
            Flags {
                silent: true,
                ..plain
            }
        );
        // Values are not flags.
        assert_eq!(flags(&["wpe", "--bg", "--silent-x"]), plain);
        // The launcher's percent mapping, reversed.
        for (gain, percent) in [("64", 50), ("128", 100), ("1", 1), ("0", 0), ("999", 100)] {
            assert_eq!(
                flags(&["wpe", "--volume", gain]).volume,
                Some(percent),
                "{gain}"
            );
        }
        assert_eq!(flags(&["wpe", "--volume", "loud"]).volume, None);
        assert_eq!(flags(&["wpe", "--volume"]).volume, None);
    }

    #[test]
    fn automute_cause_reads_the_pid_like_the_renderer() {
        // The renderer compares strtol(value) with its own PID.
        for (value, counts) in [
            ("164", true),
            (" 164", true),
            ("164 ", true),
            ("123abc", true),
            ("-81", true),
            ("4294967377", true),
            ("abc", true),
            ("", true),
            ("81", false),
            (" +81x", false),
        ] {
            let apps = automuted_with(|s| {
                s["properties"]["application.process.id"] = json!(value);
            });
            assert_eq!(!apps.is_empty(), counts, "{value:?}");
        }
    }

    #[test]
    fn other_apps_are_named_briefly() {
        let long = "x".repeat(60);
        let apps = automuted_with(|s| {
            s["properties"]["application.name"] = json!(format!("{long}\n"));
        });
        assert_eq!(apps, [format!("{}…", "x".repeat(40))]);
        let names: Vec<String> = ["a", "b", "c", "d", "e"].map(String::from).to_vec();
        assert_eq!(list_apps(&names), "a, b, c and 2 more");
        assert_eq!(list_apps(&names[..3]), "a, b, c");
    }

    /// A fake `/proc` entry.
    fn process(root: &Path, pid: u32, ppid: u32, start: u64, exe: &str, args: &[&str]) {
        let dir = root.join(pid.to_string());
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let zeros = "0 ".repeat(17);
        // A name with ") " must not shift the fields.
        fs::write(
            dir.join("stat"),
            format!("{pid} (odd) name) S {ppid} {zeros}{start} 0 0\n"),
        )
        .unwrap();
        std::os::unix::fs::symlink(exe, dir.join("exe")).unwrap();
        fs::write(dir.join("cmdline"), args.join("\0") + "\0").unwrap();
    }

    const LAUNCHER: ProcessId = ProcessId {
        pid: 5,
        start_time: 400,
    };

    fn proc_tree(root: &Path) {
        process(
            root,
            5,
            1,
            400,
            "/usr/bin/wpe-gallery-launch",
            &["wpe-gallery-launch"],
        );
        let wpe = "/opt/linux-wallpaperengine/linux-wallpaperengine";
        process(
            root,
            RELOADED,
            5,
            900,
            &format!("{wpe} (deleted)"),
            &["./linux-wallpaperengine", "--noautomute"],
        );
        process(
            root,
            FIRST,
            5,
            500,
            wpe,
            &["./linux-wallpaperengine", "--bg", "1"],
        );
        process(root, 300, FIRST, 600, "/opt/cef/chrome", &["chrome"]);
        process(root, 301, 300, 601, "/opt/cef/chrome", &["chrome"]);
        // A renderer started by someone else, and a launcher child that is not one.
        process(root, 600, 1, 450, wpe, &["linux-wallpaperengine"]);
        process(root, 601, 5, 460, "/usr/bin/sh", &["sh"]);
        fs::create_dir_all(root.join("self")).unwrap();
    }

    #[test]
    fn renderers_are_the_launchers_children_oldest_first() {
        let dir = tempfile::tempdir().unwrap();
        proc_tree(dir.path());
        let procfs = Procfs {
            root: dir.path().into(),
        };
        assert!(procfs.alive(LAUNCHER));
        assert!(!procfs.alive(ProcessId {
            start_time: 401,
            ..LAUNCHER
        }));
        let renderers = procfs.renderers(LAUNCHER.pid);
        assert_eq!(renderers, [FIRST, RELOADED]);
        assert_eq!(procfs.owner(301, &renderers), Some(FIRST));
        assert_eq!(procfs.owner(RELOADED, &renderers), Some(RELOADED));
        assert_eq!(procfs.owner(600, &renderers), None);
        assert_eq!(procfs.owner(9999, &renderers), None);
        assert!(!Flags::from_args(&procfs.args(RELOADED)).automute);
    }

    fn script(path: &Path, body: &str) {
        fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    /// Stub tools serving the playing capture, and a process table with
    /// only the first renderer.
    fn stub_tools(dir: &Path, parec_source: &str) -> Tools {
        let proc_root = dir.join("proc");
        process(
            &proc_root,
            5,
            1,
            400,
            "/usr/bin/wpe-gallery-launch",
            &["wpe-gallery-launch"],
        );
        process(
            &proc_root,
            FIRST,
            5,
            500,
            "/opt/linux-wallpaperengine/linux-wallpaperengine",
            &["./linux-wallpaperengine"],
        );
        let snapshot = value(PLAYING);
        for kind in [
            "sink-inputs",
            "source-outputs",
            "sinks",
            "sources",
            "clients",
        ] {
            fs::write(dir.join(format!("{kind}.json")), snapshot[kind].to_string()).unwrap();
        }
        let (pactl, parec) = (dir.join("pactl"), dir.join("parec"));
        script(
            &pactl,
            &format!(
                "[ \"$LC_ALL $1 $2 $3\" = 'C -f json list' ] || exit 3\nexec cat '{}'/\"$4\".json",
                dir.display()
            ),
        );
        script(
            &parec,
            &format!(
                "[ \"$LC_ALL $*\" = 'C --monitor-stream=63 --raw --format=s16le --channels=1 --rate=8000 --latency-msec=100' ] || exit 4\nexec head -c 16000 {parec_source}"
            ),
        );
        Tools {
            pactl,
            parec,
            proc_root,
        }
    }

    #[test]
    fn probe_reports_the_live_renderer_through_stub_tools() {
        let dir = tempfile::tempdir().unwrap();
        let tools = stub_tools(dir.path(), "/dev/urandom");
        let Status::Ready { renderers } = probe_with(Some(LAUNCHER), &tools) else {
            panic!("not ready");
        };
        let [report] = renderers.try_into().unwrap();
        assert_eq!(report.pid, FIRST);
        assert_eq!(report.outputs, [scene(vec![100, 100], false, Level::Sound)]);
        assert_eq!(report.summary, Summary::Playing { sink: SINK.into() });

        let silent = stub_tools(dir.path(), "/dev/zero");
        let Status::Ready { renderers } = probe_with(Some(LAUNCHER), &silent) else {
            panic!("not ready");
        };
        assert_eq!(renderers[0].summary, Summary::SilentAutomuteOn);
    }

    #[test]
    fn probe_degrades_to_a_typed_status() {
        let dir = tempfile::tempdir().unwrap();
        let tools = stub_tools(dir.path(), "/dev/urandom");
        assert_eq!(probe_with(None, &tools), Status::NotRunning);
        let reused = ProcessId {
            start_time: 1,
            ..LAUNCHER
        };
        assert_eq!(probe_with(Some(reused), &tools), Status::NotRunning);

        let missing = dir.path().join("missing");
        let no_pactl = Tools {
            pactl: missing.clone(),
            ..stub_tools(dir.path(), "/dev/urandom")
        };
        assert_eq!(probe_with(Some(LAUNCHER), &no_pactl), Status::ToolsMissing);
        let no_parec = Tools {
            parec: missing,
            ..stub_tools(dir.path(), "/dev/urandom")
        };
        assert_eq!(probe_with(Some(LAUNCHER), &no_parec), Status::ToolsMissing);

        for (body, expected) in [
            ("exit 1", "pactl failed"),
            ("echo '[{\"index\": \"x\"}]'", "expected JSON"),
            ("exec sleep 10", "No answer within 2 seconds"),
        ] {
            script(&tools.pactl, body);
            let status = probe_with(Some(LAUNCHER), &tools);
            let Status::ServerUnavailable { detail } = &status else {
                panic!("{body}: {status:?}");
            };
            assert!(detail.contains(expected), "{body}: {detail}");
            assert!(status.message().is_some());
        }

        fs::remove_dir_all(tools.proc_root.join(FIRST.to_string())).unwrap();
        assert_eq!(probe_with(Some(LAUNCHER), &tools), Status::NoRenderer);
    }

    #[test]
    fn status_kind_matches_the_json_tag() {
        for status in [
            Status::NotRunning,
            Status::NoRenderer,
            Status::ToolsMissing,
            Status::ServerUnavailable { detail: "x".into() },
            Status::Ready {
                renderers: Vec::new(),
            },
        ] {
            assert_eq!(
                serde_json::to_value(&status).unwrap()["status"],
                status.kind()
            );
        }
        // No volume channels is not 0%.
        let unknown = Output {
            volume: Vec::new(),
            ..scene(Vec::new(), false, Level::Silent)
        };
        assert_eq!(summarize(PLAIN, &[unknown], &[]), Summary::SilentAutomuteOn);
    }

    #[test]
    fn status_json_is_tagged_for_scripts() {
        assert_eq!(
            serde_json::to_value(Status::ServerUnavailable { detail: "x".into() }).unwrap(),
            json!({"status": "server_unavailable", "detail": "x"})
        );
        let report = report(&fixture(AUTOMUTED), renderer(FIRST, true), Level::Silent);
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(
            json["summary"],
            json!({"kind": "automuted", "apps": ["paplay"]})
        );
        assert_eq!(json["outputs"][0]["level"], "silent");
    }
}
