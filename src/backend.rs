use crate::{
    library::{self, Assignment, Config},
    properties::{self, Overrides},
    renderer::{self, ExpectedApply, ProcessId, SupervisorState, SupervisorStatus},
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    path::Path,
    time::{Duration, Instant},
};

const RELOAD_POLL: Duration = Duration::from_millis(25);
/// How long an idle supervisor has to acknowledge a reload before we conclude it did not receive it.
const ACK_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum total wait for a busy supervisor finishing a prior reload to acknowledge ours.
const BUSY_ACK_TIMEOUT: Duration = Duration::from_secs(60);
/// Bounded handoff window while a restarted supervisor replaces an exiting one.
const RESTART_HANDOFF: Duration = Duration::from_secs(5);
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Output {
    /// Connector name (`DP-3`); compositors may renumber it across boots and driver updates.
    pub name: String,
    /// Stable identity, `make model serial` as niri names outputs; None when the display reports
    /// no make and model or another connected display shares it.
    pub identity: Option<String>,
    pub make: String,
    pub model: String,
    pub serial: String,
    pub width: i32,
    pub height: i32,
    /// The output instance scoped to this display server's socket, used only during Apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifetime: Option<OutputLifetime>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputLifetime {
    /// Device and inode of the Wayland or X11 server socket.
    pub(crate) socket: (u64, u64),
    /// The wl_output global, or the RandR output XID on X11.
    pub(crate) global: u32,
    /// X11 only: the root-window area the renderer reads once at start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) x11: Option<X11Area>,
}

/// An X11 output's root-window rectangle and the root size. The renderer paints
/// this area of a root-sized pixmap and never re-reads RandR, so any change ends
/// the endpoint, as does a new output XID (a reconnect, like a new wl_output).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct X11Area {
    pub(crate) rect: [i32; 4],
    pub(crate) root: [u32; 2],
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputKey {
    Display(String),
    Connector(String),
}

impl OutputKey {
    pub fn label(&self) -> &str {
        match self {
            Self::Display(value) | Self::Connector(value) => value,
        }
    }

    pub fn matches(&self, output: &Output) -> bool {
        match self {
            Self::Display(_) => self == &output.key(),
            Self::Connector(name) => name == &output.name,
        }
    }
}
impl Output {
    pub fn key(&self) -> OutputKey {
        if !self.serial.trim().is_empty()
            && self.serial.trim() != "Unknown"
            && let Some(identity) = &self.identity
        {
            return OutputKey::Display(identity.clone());
        }
        OutputKey::Connector(self.name.clone())
    }

    pub(crate) fn same_endpoint(&self, other: &Self) -> bool {
        self.lifetime.is_some()
            && self.lifetime == other.lifetime
            && self.name == other.name
            && self.identity == other.identity
    }

    /// Short display name for the UI: the model, or the connector when the display reports none
    /// (wlroots compositors send the placeholder "Unknown").
    pub fn label(&self) -> &str {
        Some(self.model.trim())
            .filter(|m| !m.is_empty() && *m != "Unknown")
            .unwrap_or(&self.name)
    }
}
/// Fills each output's identity; duplicates (two identical displays without serials) get none,
/// so an identity never names two outputs.
fn assign_identities(outputs: &mut [Output]) {
    // niri and wlroots report a missing make or model as "Unknown".
    let missing = |s: &str| s.trim().is_empty() || s.trim() == "Unknown";
    for o in outputs.iter_mut() {
        o.identity = (!(missing(&o.make) && missing(&o.model))).then(|| {
            [&o.make, &o.model, &o.serial]
                .into_iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        });
    }
    let identities: Vec<_> = outputs.iter().map(|o| o.identity.clone()).collect();
    for o in outputs.iter_mut() {
        if identities.iter().filter(|i| **i == o.identity).count() > 1 {
            o.identity = None;
        }
    }
}
/// niri's view of the outputs: connector, make, model, serial and the current mode.
fn niri_outputs() -> Option<Vec<Output>> {
    let result = std::process::Command::new("niri")
        .args(["msg", "--json", "outputs"])
        .output()
        .ok()?;
    if !result.status.success() {
        return None;
    }
    let Ok(serde_json::Value::Object(values)) = serde_json::from_slice(&result.stdout) else {
        return None;
    };
    let text = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_owned();
    let outputs = values
        .into_iter()
        .map(|(name, v)| {
            let mode = v["current_mode"].as_u64().map(|i| &v["modes"][i as usize]);
            Output {
                name,
                make: text(&v["make"]),
                model: text(&v["model"]),
                // niri names a display without a serial "make model Unknown".
                serial: v["serial"].as_str().unwrap_or("Unknown").to_owned(),
                width: mode.map_or(0, |m| m["width"].as_i64().unwrap_or(0) as i32),
                height: mode.map_or(0, |m| m["height"].as_i64().unwrap_or(0) as i32),
                ..Default::default()
            }
        })
        .collect();
    Some(outputs)
}
fn wait_for_supervisor<R, A>(
    before: Option<ProcessId>,
    request_id: &str,
    ack_timeout: Duration,
    restart_handoff: Duration,
    mut read: R,
    mut alive: A,
    cancelled: impl Fn() -> bool,
) -> std::result::Result<SupervisorStatus, String>
where
    R: FnMut() -> Option<SupervisorStatus>,
    A: FnMut(ProcessId) -> bool,
{
    let mut watched = before.unwrap_or(ProcessId {
        pid: 0,
        start_time: 0,
    });
    let mut acknowledged: Option<u64> = None;
    let mut ack_deadline = Instant::now() + ack_timeout;
    let busy_ack_deadline = Instant::now() + BUSY_ACK_TIMEOUT.max(ack_timeout);
    let mut handoff_deadline: Option<Instant> = None;
    let finish_if_terminal = |status: SupervisorStatus, default_msg: &str| match status.state {
        SupervisorState::Presenting => Some(Ok(status)),
        SupervisorState::Failed => Some(Err(status.message.unwrap_or_else(|| default_msg.into()))),
        SupervisorState::Starting => None,
    };
    loop {
        let mut supervisor_busy = false;
        if let Some(status) = read() {
            if status.request_id.as_deref() == Some(request_id) {
                acknowledged = Some(status.generation);
                watched = status.process;
                handoff_deadline = None;
                if let Some(done) = finish_if_terminal(
                    status,
                    "Renderer failed to apply wallpaper; inspect `journalctl --user -u linux-wallpaperengine.service`.",
                ) {
                    return done;
                }
            } else if let Some(acked_gen) = acknowledged {
                if status.process == watched && status.generation > acked_gen {
                    return Err("Apply was superseded by another reload.".into());
                }
                if status.process != watched {
                    return Err("Wallpaper renderer service restarted before presenting.".into());
                }
            } else if status.process != watched && alive(status.process) {
                watched = status.process;
                handoff_deadline = None;
                ack_deadline = Instant::now() + ack_timeout;
            } else if status.process == watched && status.state == SupervisorState::Starting {
                // Supervisor is finishing an earlier reload; our SIGHUP is queued behind it.
                supervisor_busy = true;
                ack_deadline = (Instant::now() + ack_timeout).min(busy_ack_deadline);
            }
        }
        if cancelled() {
            return Err("Automatic Apply stopped.".into());
        }
        if !alive(watched) {
            if let Some(status) = read() {
                if status.request_id.as_deref() == Some(request_id) {
                    if let Some(done) = finish_if_terminal(
                        status.clone(),
                        "Wallpaper renderer service stopped before presenting.",
                    ) {
                        return done;
                    }
                    if status.process != watched && alive(status.process) {
                        acknowledged = Some(status.generation);
                        watched = status.process;
                        handoff_deadline = None;
                        continue;
                    }
                } else if acknowledged.is_none()
                    && status.process != watched
                    && alive(status.process)
                {
                    watched = status.process;
                    handoff_deadline = None;
                    ack_deadline = Instant::now() + ack_timeout;
                    continue;
                }
            }
            if acknowledged.is_some() {
                // This process acknowledged the request and exited before presenting.
                return Err("Wallpaper renderer service stopped before presenting.".into());
            }
            let deadline =
                *handoff_deadline.get_or_insert_with(|| Instant::now() + restart_handoff);
            if Instant::now() >= deadline {
                return Err("Wallpaper renderer service stopped before presenting.".into());
            }
        } else {
            handoff_deadline = None;
            let now = Instant::now();
            if acknowledged.is_none()
                && ((!supervisor_busy && now >= ack_deadline) || now >= busy_ack_deadline)
            {
                return Err("Wallpaper renderer did not respond to reload.".into());
            }
        }
        std::thread::sleep(RELOAD_POLL);
    }
}

fn verify_target_presented(
    status: &SupervisorStatus,
    output: &Output,
    assignment: &Assignment,
) -> Result<()> {
    let applied = status.presented.get_exact(output) == Some(assignment)
        && status.fallbacks.get_exact(output).is_none();
    anyhow::ensure!(
        applied,
        "Wallpaper was not applied to {} (display disconnected or rejected by launcher).",
        output.label()
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn apply_with<R, A, B, W, C, F>(
    config_path: &Path,
    prepare: impl FnOnce(&mut Config) -> Result<Vec<Output>>,
    request_id: &str,
    automatic: Option<&AutomaticApply>,
    mut read_before: B,
    mut write_request: W,
    mut clear_request: C,
    mut reload_service: F,
    read_status: R,
    alive: A,
    ack_timeout: Duration,
    restart_handoff: Duration,
) -> Result<Applied>
where
    B: FnMut() -> Option<SupervisorStatus>,
    W: FnMut(&str, ExpectedApply) -> Result<()>,
    C: FnMut(&str),
    F: FnMut() -> Result<()>,
    R: FnMut() -> Option<SupervisorStatus>,
    A: FnMut(ProcessId) -> bool,
{
    let lock = library::lock_config(config_path)?;
    let before = read_before();
    let committed = library::read_config(config_path)?;
    let original_revision = renderer::config_revision(committed.as_ref())?;
    if let Some(automatic) = automatic {
        automatic.check()?;
        anyhow::ensure!(
            original_revision == automatic.revision,
            "Display assignments changed outside this automation session."
        );
    }
    let mut assignments = committed.unwrap_or_default();
    if original_revision.is_none()
        && let Some(status) = &before
        && status.state == SupervisorState::Presenting
        && status.presented.group.is_none()
    {
        // Preserve a running wallpaper.env assignment during the first Apply.
        assignments = status.presented.clone();
    }
    let targets = prepare(&mut assignments)?;
    if let Some(automatic) = automatic {
        automatic.check()?;
    }
    write_request(
        request_id,
        ExpectedApply {
            assignments: assignments.clone(),
            targets: targets.clone(),
            owner: renderer::current_process_id(),
            config_path: config_path.into(),
            original_revision,
        },
    )?;
    drop(lock);
    let outcome = reload_service().map(|()| {
        wait_for_supervisor(
            before.map(|status| status.process),
            request_id,
            ack_timeout,
            restart_handoff,
            read_status,
            alive,
            || automatic.is_some_and(AutomaticApply::cancelled),
        )
    });
    {
        let _lock = library::lock_config(config_path)?;
        clear_request(request_id);
    }
    match outcome? {
        Ok(status) => {
            anyhow::ensure!(
                status.presented.group == assignments.group,
                "The requested display layout was not applied."
            );
            for output in &targets {
                let wanted = assignments
                    .effective(output)
                    .context("Missing requested assignment")?;
                verify_target_presented(&status, output, wanted)?;
            }
            Ok(Applied {
                outputs: targets,
                revision: renderer::config_revision(Some(&assignments))?,
            })
        }
        Err(message) => anyhow::bail!("{message}"),
    }
}

/// Sets connected displays already assigned this wallpaper to the same
/// properties in one write. Disconnected assignments retain their snapshots.
fn assign_properties(
    config: &mut Config,
    output: &Output,
    assignment: &Assignment,
    connected: &[Output],
) -> Result<Vec<Output>> {
    let mut targets = vec![output.clone()];
    for other in connected.iter().filter(|other| other.name != output.name) {
        if config.get(other).is_some_and(|saved| {
            saved.wallpaper_id == assignment.wallpaper_id
                && saved.properties != assignment.properties
        }) {
            targets.push(other.clone());
        }
    }
    for target in &targets {
        library::assign(config, target, assignment.clone())?;
    }
    Ok(targets)
}

pub type AssignmentRevision = Option<[u8; 32]>;

pub fn assignment_snapshot(path: &Path) -> Result<(Config, AssignmentRevision)> {
    let config = library::read_config(path)?;
    let revision = renderer::config_revision(config.as_ref())?;
    Ok((config.unwrap_or_default(), revision))
}

pub struct AutomaticApply {
    pub revision: AssignmentRevision,
    pub permit: renderer::ApplyPermitKey,
}

impl AutomaticApply {
    fn cancelled(&self) -> bool {
        self.permit.cancelled()
    }

    fn check(&self) -> Result<()> {
        anyhow::ensure!(!self.cancelled(), "Automatic Apply stopped.");
        Ok(())
    }
}

#[derive(Debug)]
pub struct Applied {
    pub outputs: Vec<Output>,
    pub revision: AssignmentRevision,
}

#[derive(Clone)]
pub struct RotationTargets {
    pub outputs: Vec<Output>,
    pub mode: Option<library::GroupMode>,
}

impl RotationTargets {
    pub fn capture(
        config: &Config,
        connected: &[Output],
        selected: Option<&Output>,
        synchronized: bool,
    ) -> Result<Self> {
        if let Some(group) = &config.group
            && synchronized
        {
            return Ok(Self {
                outputs: group.resolve(connected)?.into_iter().cloned().collect(),
                mode: Some(group.mode),
            });
        }
        let outputs = if synchronized {
            connected.to_vec()
        } else {
            let selected = selected.context("Select a connected display.")?;
            anyhow::ensure!(
                config.group.as_ref().is_none_or(|group| !group
                    .members
                    .iter()
                    .any(|key| group.matches_member(key, selected))),
                "Enable synchronized displays to rotate the current Clone or Span layout."
            );
            vec![selected.clone()]
        };
        Ok(Self {
            outputs,
            mode: None,
        })
    }
}

fn verified_assignment(wallpaper: &str, values: &Overrides) -> Result<Assignment> {
    let project = renderer::verify_runnable(wallpaper)?;
    anyhow::ensure!(
        values.is_empty() || project.kind == "scene",
        "Property overrides require a scene wallpaper."
    );
    Ok(Assignment {
        wallpaper_id: wallpaper.into(),
        properties: properties::normalize(&project.properties, values, true)?,
    })
}

fn set_group(
    config: &mut Config,
    mode: library::GroupMode,
    targets: &[Output],
    connected: &[Output],
    assignment: Assignment,
) -> Result<()> {
    let group = library::DisplayGroup {
        mode,
        members: targets.iter().map(Output::key).collect(),
        connector_identities: targets
            .iter()
            .filter_map(|output| match (output.key(), &output.identity) {
                (OutputKey::Connector(name), Some(identity)) => Some((name, identity.clone())),
                _ => None,
            })
            .collect(),
        assignment,
    };
    group.resolve(connected)?;
    config.group = Some(group);
    Ok(())
}

fn prepare_rotation(
    config: &mut Config,
    targets: RotationTargets,
    connected: &[Output],
    assignment: Assignment,
) -> Result<Vec<Output>> {
    anyhow::ensure!(
        !targets.outputs.is_empty(),
        "No displays selected for rotation."
    );
    confirm_endpoints(&targets.outputs, connected)?;
    if let Some(group) = &config.group {
        let overlaps = targets.outputs.iter().any(|target| {
            group
                .members
                .iter()
                .any(|key| group.matches_member(key, target))
        });
        if targets.mode.is_some() || overlaps {
            let members = group.resolve(connected)?;
            anyhow::ensure!(
                members.iter().all(|member| {
                    targets
                        .outputs
                        .iter()
                        .any(|target| target.same_endpoint(member))
                }),
                "The current display group includes displays outside this playlist's targets."
            );
            config.group = None;
        }
    }
    if let Some(mode) = targets.mode {
        set_group(config, mode, &targets.outputs, connected, assignment)?;
    } else {
        for output in &targets.outputs {
            library::assign(config, output, assignment.clone())?;
        }
    }
    Ok(targets.outputs)
}

pub struct Platform;
impl Platform {
    pub fn apply(
        &self,
        output: &Output,
        group: Option<(library::GroupMode, Vec<Output>)>,
        wallpaper: &str,
        values: &Overrides,
    ) -> Result<Vec<Output>> {
        let assignment = verified_assignment(wallpaper, values)?;
        self.configure(None, |config| {
            let connected = discover().context("Cannot list the connected displays.")?;
            confirm_endpoints(std::slice::from_ref(output), &connected)?;
            if let Some((mode, targets)) = group {
                confirm_endpoints(&targets, &connected)?;
                set_group(config, mode, &targets, &connected, assignment)?;
                Ok(targets)
            } else {
                config.group = None;
                assign_properties(config, output, &assignment, &connected)
            }
        })
        .map(|applied| applied.outputs)
    }

    pub fn rotate(
        &self,
        targets: RotationTargets,
        wallpaper: &str,
        values: &Overrides,
        automatic: &AutomaticApply,
    ) -> Result<Applied> {
        automatic.check()?;
        let assignment = verified_assignment(wallpaper, values)?;
        self.configure(Some(automatic), |config| {
            let connected = discover().context("Cannot list the connected displays.")?;
            prepare_rotation(config, targets, &connected, assignment)
        })
    }

    pub fn restore_profile(&self, name: &str, snapshot: &[Output]) -> Result<Vec<Output>> {
        self.restore_profile_with(name, snapshot, None)
            .map(|applied| applied.outputs)
    }

    pub fn restore_profile_with(
        &self,
        name: &str,
        snapshot: &[Output],
        automatic: Option<&AutomaticApply>,
    ) -> Result<Applied> {
        self.configure(automatic, |config| {
            let profiles = library::load_profiles(&library::config_path())?;
            let saved = profiles
                .get(name)
                .context("Display profile no longer exists.")?;
            let targets = layout_targets(saved, snapshot)?;
            config.outputs.extend(saved.outputs.clone());
            config.displays.extend(saved.displays.clone());
            for output in &targets {
                if let Some(assignment) = saved.get(output) {
                    config.insert(output, assignment.clone());
                }
            }
            config.group = saved.group.clone();
            Ok(targets)
        })
    }

    pub fn restore_independent(&self, snapshot: &[Output]) -> Result<Vec<Output>> {
        self.configure(None, |config| {
            config.group = None;
            layout_targets(config, snapshot)
        })
        .map(|applied| applied.outputs)
    }

    fn configure(
        &self,
        automatic: Option<&AutomaticApply>,
        prepare: impl FnOnce(&mut Config) -> Result<Vec<Output>>,
    ) -> Result<Applied> {
        anyhow::ensure!(
            cfg!(target_os = "linux"),
            "Apply is currently supported on Linux only"
        );
        let request_id = renderer::new_request_id();
        apply_with(
            &library::config_path(),
            prepare,
            &request_id,
            automatic,
            renderer::read_live_supervisor_status,
            |id, expected| {
                renderer::plan(Some(&expected), true)?;
                if let Some(automatic) = automatic {
                    automatic.check()?;
                }
                let request = match automatic {
                    Some(automatic) => renderer::RequestedApply::Automatic {
                        permit: automatic.permit.token.clone(),
                        staged: expected,
                    },
                    None => renderer::RequestedApply::Manual(expected),
                };
                renderer::write_apply_request(id, Some(request))
            },
            renderer::clear_apply_request_if,
            || {
                if automatic.is_some_and(AutomaticApply::cancelled) {
                    return Ok(());
                }
                let result = std::process::Command::new("systemctl")
                    .args([
                        "--user",
                        "reload-or-restart",
                        "linux-wallpaperengine.service",
                    ])
                    .output()
                    .context("start systemctl")?;
                anyhow::ensure!(
                    result.status.success(),
                    "Service reload failed: {}",
                    String::from_utf8_lossy(&result.stderr)
                );
                Ok(())
            },
            || {
                let lifecycle = renderer::read_supervisor_status();
                renderer::read_apply_result(&request_id).or(lifecycle)
            },
            renderer::process_alive,
            ACK_TIMEOUT,
            RESTART_HANDOFF,
        )
    }
}

fn layout_targets(config: &Config, snapshot: &[Output]) -> Result<Vec<Output>> {
    let connected = discover().context("Cannot list the connected displays.")?;
    if let Some(group) = &config.group {
        group.resolve(snapshot)?;
    }
    let targets: Vec<_> = snapshot
        .iter()
        .filter(|output| config.effective(output).is_some())
        .cloned()
        .collect();
    anyhow::ensure!(
        !targets.is_empty(),
        "No saved assignments for the connected displays."
    );
    confirm_endpoints(&targets, &connected)?;
    Ok(targets)
}

pub(crate) fn confirm_endpoints(expected: &[Output], connected: &[Output]) -> Result<()> {
    for target in expected {
        anyhow::ensure!(
            connected.iter().any(|output| output.same_endpoint(target)),
            "Display {} disconnected or changed during Apply.",
            target.label()
        );
    }
    Ok(())
}

pub fn outputs() -> Vec<Output> {
    discover().unwrap_or_default()
}
/// The enabled outputs, or None when the display server could not be queried.
/// X11 sessions list RandR outputs; others ask Wayland, then niri.
pub fn discover() -> Option<Vec<Output>> {
    #[cfg(target_os = "linux")]
    if x11::session() {
        let mut outputs = x11::discover()
            .inspect_err(|error| log::debug!("cannot list X11 outputs: {error:#}"))
            .ok()?;
        outputs.sort_by(|a, b| a.name.cmp(&b.name));
        return Some(outputs);
    }
    #[cfg(target_os = "linux")]
    let wayland = wayland::discover().ok();
    #[cfg(not(target_os = "linux"))]
    let wayland: Option<Vec<Output>> = None;
    let niri = (wayland.as_ref().is_none_or(Vec::is_empty)
        || std::env::var_os("NIRI_SOCKET").is_some())
    .then(niri_outputs)
    .flatten();
    if niri.is_none() && wayland.is_none() {
        return None;
    }
    let (niri, wayland) = (niri.unwrap_or_default(), wayland.unwrap_or_default());
    let mut outputs = if wayland.is_empty() {
        niri.clone()
    } else {
        // wl_output carries no serial; take it from niri when niri runs the session.
        wayland
            .into_iter()
            .map(|mut o| {
                if let Some(n) = niri.iter().find(|n| n.name == o.name) {
                    o.serial = n.serial.clone();
                }
                o
            })
            .collect::<Vec<_>>()
    };
    // Disabled niri outputs count for duplicates, so enabling the other of two identical
    // displays cannot hand it this one's identity.
    let disabled = niri
        .iter()
        .filter(|n| !outputs.iter().any(|o| o.name == n.name))
        .map(|n| Output {
            width: 0,
            ..n.clone()
        })
        .collect::<Vec<_>>();
    outputs.extend(disabled);
    assign_identities(&mut outputs);
    outputs.retain(|o| o.width > 0);
    outputs.sort_by(|a, b| a.name.cmp(&b.name));
    Some(outputs)
}
#[cfg(target_os = "linux")]
mod x11;
#[cfg(target_os = "linux")]
pub(crate) use x11::{restore_root_background, root_background};

/// Whether this process lists X11 outputs (`XDG_SESSION_TYPE=x11`).
pub fn session_is_x11() -> bool {
    #[cfg(target_os = "linux")]
    {
        x11::session()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}
#[cfg(target_os = "linux")]
mod wayland {
    use super::*;
    use std::{collections::BTreeMap, os::unix::fs::MetadataExt, path::PathBuf};
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        protocol::{wl_output, wl_registry},
    };
    #[derive(Default)]
    struct State {
        outputs: BTreeMap<u32, Output>,
    }
    impl Dispatch<wl_registry::WlRegistry, ()> for State {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            q: &QueueHandle<Self>,
        ) {
            match event {
                wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } if interface == "wl_output" && version >= 4 => {
                    state.outputs.insert(name, Output::default());
                    registry.bind::<wl_output::WlOutput, _, _>(name, 4, q, name);
                }
                wl_registry::Event::GlobalRemove { name } => {
                    state.outputs.remove(&name);
                }
                _ => {}
            }
        }
    }
    impl Dispatch<wl_output::WlOutput, u32> for State {
        fn event(
            state: &mut Self,
            _: &wl_output::WlOutput,
            event: wl_output::Event,
            id: &u32,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            let Some(out) = state.outputs.get_mut(id) else {
                return;
            };
            match event {
                wl_output::Event::Name { name } => out.name = name,
                wl_output::Event::Geometry { make, model, .. } => {
                    out.make = make;
                    out.model = model;
                }
                wl_output::Event::Mode {
                    flags,
                    width,
                    height,
                    ..
                } if flags
                    .into_result()
                    .is_ok_and(|f| f.contains(wl_output::Mode::Current)) =>
                {
                    out.width = width;
                    out.height = height;
                }
                _ => {}
            }
        }
    }
    fn socket_identity() -> Option<(u64, u64)> {
        if std::env::var_os("WAYLAND_SOCKET").is_some() {
            return None;
        }
        let display = PathBuf::from(std::env::var_os("WAYLAND_DISPLAY")?);
        let path = if display.is_absolute() {
            display
        } else {
            PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join(display)
        };
        let metadata = std::fs::metadata(path).ok()?;
        Some((metadata.dev(), metadata.ino()))
    }

    pub fn discover() -> Result<Vec<Output>> {
        let before = socket_identity();
        let conn = Connection::connect_to_env()?;
        let mut queue = conn.new_event_queue();
        conn.display().get_registry(&queue.handle(), ());
        let mut state = State::default();
        queue.roundtrip(&mut state)?;
        queue.roundtrip(&mut state)?;
        let socket = before.filter(|before| Some(*before) == socket_identity());
        Ok(state
            .outputs
            .into_iter()
            .filter(|(_, o)| !o.name.is_empty() && o.width > 0)
            .map(|(global, mut output)| {
                output.lifetime = socket.map(|socket| OutputLifetime {
                    socket,
                    global,
                    x11: None,
                });
                output
            })
            .collect())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn output(name: &str, make: &str, model: &str, serial: &str) -> Output {
        Output {
            name: name.into(),
            make: make.into(),
            model: model.into(),
            serial: serial.into(),
            ..Default::default()
        }
    }

    #[test]
    fn apply_rejects_a_new_wayland_global_on_the_same_connector() {
        let mut first = output("DP-1", "Acme", "View", "101");
        assign_identities(std::slice::from_mut(&mut first));
        first.lifetime = Some(OutputLifetime {
            global: 4,
            socket: (1, 2),
            x11: None,
        });
        let mut reconnected = first.clone();
        reconnected.lifetime.as_mut().unwrap().global = 7;
        assert_eq!(first.key(), reconnected.key());
        assert!(confirm_endpoints(std::slice::from_ref(&first), &[reconnected]).is_err());
        assert!(
            confirm_endpoints(std::slice::from_ref(&first), std::slice::from_ref(&first)).is_ok()
        );
    }
    #[test]
    fn identities_follow_the_display_not_the_connector() {
        let mut outputs = vec![
            output("DP-6", "Acme Corporation", "Vista 34", "AC1234567"),
            output("DP-4", "", "", ""),
            output("DP-5", "Unknown", "Unknown", "Unknown"),
            output("HDMI-A-1", "Dell", "U2720Q", "Unknown"),
            output("HDMI-A-2", "Dell", "U2720Q", "Unknown"),
        ];
        assign_identities(&mut outputs);
        let identities: Vec<_> = outputs.iter().map(|o| o.identity.as_deref()).collect();
        assert_eq!(
            identities,
            [
                Some("Acme Corporation Vista 34 AC1234567"),
                None,
                None,
                None,
                None
            ]
        );
        assert_eq!(outputs[0].label(), "Vista 34");
        assert_eq!(
            output("HEADLESS-1", "headless", "Unknown", "").label(),
            "HEADLESS-1"
        );
    }
    #[test]
    fn wait_for_supervisor_tracks_request_id_restart_handoff_and_supervisor_deadline() {
        let p1 = ProcessId {
            pid: 42,
            start_time: 100,
        };
        let p2 = ProcessId {
            pid: 43,
            start_time: 200,
        };
        let before = SupervisorStatus {
            process: p1,
            generation: 3,
            request_id: Some("old-req".into()),
            state: SupervisorState::Starting,
            presented: Default::default(),
            fallbacks: Default::default(),
            message: None,
        };

        // R1: Prior reload presenting does not satisfy our request; later failure is caught.
        let mut step = 0;
        let outcome = wait_for_supervisor(
            Some(before.process),
            "req-4",
            Duration::from_secs(2),
            Duration::from_secs(2),
            || {
                step += 1;
                Some(match step {
                    1 => SupervisorStatus {
                        process: p1,
                        generation: 3,
                        request_id: Some("old-req".into()),
                        state: SupervisorState::Presenting,
                        presented: Default::default(),
                        fallbacks: Default::default(),
                        message: None,
                    },
                    2 => SupervisorStatus {
                        process: p1,
                        generation: 4,
                        request_id: Some("req-4".into()),
                        state: SupervisorState::Starting,
                        presented: Default::default(),
                        fallbacks: Default::default(),
                        message: None,
                    },
                    _ => SupervisorStatus {
                        process: p1,
                        generation: 4,
                        request_id: Some("req-4".into()),
                        state: SupervisorState::Failed,
                        presented: Default::default(),
                        fallbacks: Default::default(),
                        message: Some("exit status: 1".into()),
                    },
                })
            },
            |_| true,
            || false,
        );
        assert_eq!(outcome, Err("exit status: 1".into()));

        // R6: Restart handoff survives old PID exiting before new supervisor publishes Starting.
        let mut step = 0;
        let outcome = wait_for_supervisor(
            Some(before.process),
            "req-restart",
            Duration::from_secs(2),
            Duration::from_secs(2),
            || {
                step += 1;
                match step {
                    1 | 2 => None,
                    3 => Some(SupervisorStatus {
                        process: p2,
                        generation: 1,
                        request_id: Some("req-restart".into()),
                        state: SupervisorState::Starting,
                        presented: Default::default(),
                        fallbacks: Default::default(),
                        message: None,
                    }),
                    _ => Some(SupervisorStatus {
                        process: p2,
                        generation: 1,
                        request_id: Some("req-restart".into()),
                        state: SupervisorState::Presenting,
                        presented: Default::default(),
                        fallbacks: Default::default(),
                        message: None,
                    }),
                }
            },
            |proc| proc == p2,
            || false,
        );
        assert!(outcome.is_ok());

        // R7: Once acknowledged, supervisor owns the deadline beyond ack_timeout.
        let mut step = 0;
        let outcome = wait_for_supervisor(
            Some(before.process),
            "req-slow",
            Duration::from_millis(20),
            Duration::from_secs(1),
            || {
                step += 1;
                Some(SupervisorStatus {
                    process: p1,
                    generation: 4,
                    request_id: Some("req-slow".into()),
                    state: if step < 4 {
                        SupervisorState::Starting
                    } else {
                        SupervisorState::Presenting
                    },
                    presented: Default::default(),
                    fallbacks: Default::default(),
                    message: None,
                })
            },
            |_| true,
            || false,
        );
        assert!(outcome.is_ok());

        // Supervisor dying after acknowledging request_id fails and rolls back even if a new
        // process immediately starts with request_id: None.
        let mut step = 0;
        let outcome = wait_for_supervisor(
            Some(before.process),
            "req-crash",
            Duration::from_secs(2),
            Duration::from_secs(2),
            || {
                step += 1;
                Some(match step {
                    1 => SupervisorStatus {
                        process: p1,
                        generation: 4,
                        request_id: Some("req-crash".into()),
                        state: SupervisorState::Starting,
                        presented: Default::default(),
                        fallbacks: Default::default(),
                        message: None,
                    },
                    _ => SupervisorStatus {
                        process: p2,
                        generation: 1,
                        request_id: None,
                        state: SupervisorState::Starting,
                        presented: Default::default(),
                        fallbacks: Default::default(),
                        message: None,
                    },
                })
            },
            |proc| proc == p2,
            || false,
        );
        assert!(outcome.is_err());
    }

    #[test]
    fn synchronized_rotation_checks_every_endpoint_before_changing_any_assignment() {
        let equipped = |mut output: Output, global| {
            output.lifetime = Some(OutputLifetime {
                socket: (1, 2),
                global,
                x11: None,
            });
            assign_identities(std::slice::from_mut(&mut output));
            output
        };
        let first = equipped(output("DP-1", "Acme", "Left", "01"), 1);
        let second = equipped(output("DP-2", "Acme", "Right", "02"), 2);
        let other = equipped(output("DP-3", "Acme", "Other", "03"), 3);
        let original = Assignment {
            wallpaper_id: "333".into(),
            ..Default::default()
        };
        let next = Assignment {
            wallpaper_id: "444".into(),
            ..Default::default()
        };
        let mut config = Config::default();
        for display in [&first, &second, &other] {
            config.insert(display, original.clone());
        }
        let baseline = config.clone();
        let targets = RotationTargets {
            outputs: vec![first.clone(), second.clone()],
            mode: None,
        };
        assert!(
            prepare_rotation(
                &mut config,
                targets.clone(),
                std::slice::from_ref(&first),
                next.clone()
            )
            .is_err()
        );
        assert_eq!(config, baseline);

        let replacement = equipped(output("DP-2", "Acme", "Replacement", "09"), 4);
        assert!(
            prepare_rotation(
                &mut config,
                targets.clone(),
                &[first.clone(), replacement],
                next.clone()
            )
            .is_err()
        );
        assert_eq!(config, baseline);

        let connected = [first.clone(), second.clone(), other.clone()];
        assert_eq!(
            prepare_rotation(&mut config, targets, &connected, next.clone()).unwrap(),
            vec![first.clone(), second.clone()]
        );
        assert_eq!(config.get(&first), Some(&next));
        assert_eq!(config.get(&second), Some(&next));
        assert_eq!(config.get(&other), Some(&original));
    }

    #[test]
    fn rotation_preserves_groups_outside_its_captured_targets() {
        let connected = ["DP-1", "DP-2", "DP-3"].map(|name| Output {
            name: name.into(),
            lifetime: Some(OutputLifetime {
                socket: (1, 2),
                global: u32::from(name.as_bytes()[3]),
                x11: None,
            }),
            ..Default::default()
        });
        let wallpaper = |id: &str| Assignment {
            wallpaper_id: id.into(),
            ..Default::default()
        };
        let mut config = Config::default();
        let first =
            RotationTargets::capture(&config, &connected, Some(&connected[0]), false).unwrap();
        let all = RotationTargets::capture(&config, &connected, Some(&connected[0]), true).unwrap();
        assert_eq!(first.outputs, connected[..1]);
        assert_eq!(all.outputs, connected);

        set_group(
            &mut config,
            library::GroupMode::Span,
            &connected[1..],
            &connected,
            wallpaper("22"),
        )
        .unwrap();
        let saved_group = config.group.clone();
        let first =
            RotationTargets::capture(&config, &connected, Some(&connected[0]), false).unwrap();
        assert_eq!(first.outputs, connected[..1]);
        assert!(RotationTargets::capture(&config, &connected, Some(&connected[1]), false).is_err());
        assert_eq!(
            prepare_rotation(&mut config, first, &connected, wallpaper("33")).unwrap(),
            connected[..1]
        );
        assert_eq!(config.group, saved_group);
        assert_eq!(config.effective(&connected[1]), Some(&wallpaper("22")));

        let partial = RotationTargets {
            outputs: connected[1..2].to_vec(),
            mode: None,
        };
        assert!(prepare_rotation(&mut config, partial, &connected, wallpaper("99")).is_err());
        assert_eq!(config.group, saved_group);

        let span =
            RotationTargets::capture(&config, &connected, Some(&connected[0]), true).unwrap();
        assert_eq!(span.outputs, connected[1..]);
        assert_eq!(span.mode, Some(library::GroupMode::Span));
        prepare_rotation(&mut config, span, &connected, wallpaper("44")).unwrap();
        let group = config.group.unwrap();
        assert_eq!(group.mode, library::GroupMode::Span);
        assert_eq!(
            group.members,
            connected[1..]
                .iter()
                .map(Output::key)
                .collect::<std::collections::BTreeSet<_>>()
        );
        assert_eq!(group.assignment, wallpaper("44"));
    }

    #[cfg(unix)]
    #[test]
    fn automation_does_not_overwrite_an_external_assignment_change() {
        let dir = tempfile::Builder::new()
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = dir.path().join("assignments.json");
        let permit = renderer::ApplyPermit::test_at(dir.path()).unwrap();
        let automatic = AutomaticApply {
            revision: assignment_snapshot(&path).unwrap().1,
            permit: permit.key(),
        };
        let display = output("DP-1", "Acme", "Left", "01");
        library::save_assignment(&path, &display, "333").unwrap();
        let error = apply_with(
            &path,
            |_| panic!("An external assignment superseded this session"),
            "automatic",
            Some(&automatic),
            || None,
            |_, _| panic!("No Apply request should be staged"),
            |_| panic!("No Apply request should need cleanup"),
            || panic!("The service should not be contacted"),
            || None,
            |_| true,
            ACK_TIMEOUT,
            RESTART_HANDOFF,
        )
        .unwrap_err();
        assert!(error.to_string().contains("changed outside"));
        assert_eq!(
            library::load_config(&path)
                .unwrap()
                .get(&display)
                .unwrap()
                .wallpaper_id,
            "333"
        );
    }

    #[cfg(unix)]
    #[test]
    fn stopped_rotation_cannot_stage_and_clears_an_outstanding_request() {
        let dir = tempfile::Builder::new()
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = dir.path().join("assignments.json");
        let request = dir.path().join("request");
        for stop_during_prepare in [true, false] {
            let permit = renderer::ApplyPermit::test_at(dir.path()).unwrap();
            let automatic = AutomaticApply {
                revision: None,
                permit: permit.key(),
            };
            let permit = std::cell::RefCell::new(Some(permit));
            let result = apply_with(
                &path,
                |_| {
                    if stop_during_prepare {
                        permit.borrow_mut().take();
                    }
                    Ok(Vec::new())
                },
                "automatic",
                Some(&automatic),
                || None,
                |id, _| {
                    assert!(!stop_during_prepare, "Stop must prevent publication");
                    std::fs::write(&request, id)?;
                    Ok(())
                },
                |id| {
                    assert_eq!(std::fs::read_to_string(&request).unwrap(), id);
                    std::fs::remove_file(&request).unwrap();
                },
                || {
                    permit.borrow_mut().take();
                    Ok(())
                },
                || None,
                |_| true,
                ACK_TIMEOUT,
                RESTART_HANDOFF,
            );
            assert!(result.unwrap_err().to_string().contains("stopped"));
            assert!(!request.exists());
            assert!(!path.exists());
        }
    }

    #[test]
    fn apply_keeps_committed_config_on_service_error_and_omitted_or_fallback_target() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("assignments.json");
        let target = Output {
            name: "DP-6".into(),
            identity: Some("Acme Vista AC1".into()),
            ..Default::default()
        };
        let other = Output {
            name: "DP-2".into(),
            ..Default::default()
        };
        let p1 = ProcessId {
            pid: 42,
            start_time: 100,
        };
        let before = SupervisorStatus {
            process: p1,
            generation: 1,
            request_id: None,
            state: SupervisorState::Presenting,
            presented: Default::default(),
            fallbacks: Default::default(),
            message: None,
        };

        let wallpaper = Assignment {
            wallpaper_id: "222".into(),
            ..Default::default()
        };

        // R4 + R3: systemctl error leaves first Apply uncommitted.
        let err = apply_with(
            &path,
            |config| assign_properties(config, &target, &wallpaper, &[]),
            "req-cmd-fail",
            None,
            || Some(before.clone()),
            |_, _| Ok(()),
            |_| {},
            || anyhow::bail!("Service reload failed"),
            || None,
            |_| true,
            Duration::from_secs(1),
            Duration::from_secs(1),
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("Service reload failed"));
        assert!(!path.exists());

        // R2: Disconnected target omitted from presented config triggers error without replacing committed assignments.
        crate::library::save_assignment(&path, &target, "111").unwrap();
        let mut only_other = crate::library::Config::default();
        only_other.insert(
            &other,
            crate::library::Assignment {
                wallpaper_id: "999".into(),
                ..Default::default()
            },
        );
        let err = apply_with(
            &path,
            |config| assign_properties(config, &target, &wallpaper, &[]),
            "req-omitted",
            None,
            || Some(before.clone()),
            |_, _| Ok(()),
            |_| {},
            || Ok(()),
            || {
                Some(SupervisorStatus {
                    process: p1,
                    generation: 2,
                    request_id: Some("req-omitted".into()),
                    state: SupervisorState::Presenting,
                    presented: only_other.clone(),
                    fallbacks: Default::default(),
                    message: None,
                })
            },
            |_| true,
            Duration::from_secs(1),
            Duration::from_secs(1),
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("was not applied"));
        assert_eq!(
            crate::library::load_config(&path)
                .unwrap()
                .get(&target)
                .unwrap()
                .wallpaper_id,
            "111"
        );

        // R2: Fallback on target display triggers error without replacing committed assignments even if ID matched.
        let mut with_target = crate::library::Config::default();
        with_target.insert(
            &target,
            crate::library::Assignment {
                wallpaper_id: "222".into(),
                ..Default::default()
            },
        );
        let err = apply_with(
            &path,
            |config| assign_properties(config, &target, &wallpaper, &[]),
            "req-fallback",
            None,
            || Some(before.clone()),
            |_, _| Ok(()),
            |_| {},
            || Ok(()),
            || {
                Some(SupervisorStatus {
                    process: p1,
                    generation: 2,
                    request_id: Some("req-fallback".into()),
                    state: SupervisorState::Presenting,
                    presented: with_target.clone(),
                    fallbacks: with_target.clone(),
                    message: None,
                })
            },
            |_| true,
            Duration::from_secs(1),
            Duration::from_secs(1),
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("was not applied"));
        assert_eq!(
            crate::library::load_config(&path)
                .unwrap()
                .get(&target)
                .unwrap()
                .wallpaper_id,
            "111"
        );
    }
    #[test]
    fn property_apply_stages_only_connected_matching_outputs() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("assignments.json");
        let output = |name: &str| Output {
            name: name.into(),
            ..Default::default()
        };
        let first = output("FIRST");
        let second = output("SECOND");
        let disconnected = output("DISCONNECTED");
        let different = output("DIFFERENT");
        let mut original = Config::default();
        for output in [&first, &second, &disconnected] {
            original.insert(
                output,
                Assignment {
                    wallpaper_id: "42".into(),
                    ..Default::default()
                },
            );
        }
        original.insert(
            &different,
            Assignment {
                wallpaper_id: "43".into(),
                ..Default::default()
            },
        );
        library::write_config(&path, &original).unwrap();
        let updated = Assignment {
            wallpaper_id: "42".into(),
            properties: Overrides::from([("visible".into(), serde_json::json!(true))]),
        };
        let connected = [first.clone(), second.clone(), different.clone()];
        let result = apply_with(
            &path,
            |config| assign_properties(config, &first, &updated, &connected),
            "req-cold",
            None,
            || None,
            |request, expected| {
                assert_eq!(request, "req-cold");
                assert_eq!(expected.targets, [&first, &second].map(Clone::clone));
                assert_eq!(expected.assignments.get(&first), Some(&updated));
                assert_eq!(expected.assignments.get(&second), Some(&updated));
                assert_eq!(
                    expected.assignments.get(&disconnected),
                    original.get(&disconnected)
                );
                assert_eq!(
                    expected.assignments.get(&different),
                    original.get(&different)
                );
                Ok(())
            },
            |_| {},
            || {
                assert_eq!(library::load_config(&path).unwrap(), original);
                Ok(())
            },
            || {
                let mut presented = original.clone();
                presented.insert(&first, updated.clone());
                Some(SupervisorStatus {
                    process: ProcessId {
                        pid: 12,
                        start_time: 99,
                    },
                    request_id: Some("req-cold".into()),
                    generation: 1,
                    state: SupervisorState::Presenting,
                    presented,
                    fallbacks: Config::default(),
                    message: None,
                })
            },
            |_| true,
            Duration::from_secs(1),
            Duration::from_secs(1),
        );
        assert!(result.unwrap_err().to_string().contains("SECOND"));
        assert_eq!(library::load_config(&path).unwrap(), original);
    }
    #[test]
    fn clearing_last_override_is_staged_before_reload() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("assignments.json");
        let output = Output {
            name: "TEST-1".into(),
            ..Default::default()
        };
        let wallpaper = Assignment {
            wallpaper_id: "42".into(),
            ..Default::default()
        };
        let mut previous = Config::default();
        previous.insert(
            &output,
            Assignment {
                properties: Overrides::from([("visible".into(), serde_json::json!(true))]),
                ..wallpaper.clone()
            },
        );
        library::write_config(&path, &previous).unwrap();
        let failure = apply_with(
            &path,
            |config| assign_properties(config, &output, &wallpaper, &[]),
            "reset",
            None,
            || None,
            |id, expected| {
                assert_eq!(id, "reset");
                assert_eq!(expected.targets, std::slice::from_ref(&output));
                assert_eq!(expected.assignments.get(&output), Some(&wallpaper));
                anyhow::bail!("stub request write failure");
            },
            |_| {},
            || unreachable!("no reload after a request write failure"),
            || None,
            |_| false,
            Duration::from_secs(1),
            Duration::from_secs(1),
        )
        .unwrap_err();
        assert_eq!(failure.to_string(), "stub request write failure");
        assert_eq!(library::load_config(&path).unwrap(), previous);
    }
}
