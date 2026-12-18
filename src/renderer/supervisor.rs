//! Make-before-break renderer supervision.
//!
//! The launcher stays the unit's main process and owns one renderer at a time.
//! SIGHUP (`systemctl reload`) re-verifies the assignments and starts a second
//! renderer; the old one is killed only once the new one has presented frames,
//! so on Wayland the desktop never falls back to the bare background between
//! wallpapers. Wayland compositors (niri, wlroots) stack a newer layer surface above an
//! older one in the same layer, so the new wallpaper covers the old as soon as
//! it maps and killing the old one is invisible. On X11 the renderer paints a
//! root-sized pixmap and points the root background at it when it starts, so
//! the root shows black while a replacement loads, and a replacement that fails
//! leaves the root on its dead pixmap; the supervisor then points the root back
//! at the surviving renderer's pixmap.
//!
//! Readiness comes from the renderer's own `--screenshot`: it captures after
//! `--screenshot-delay` (at most 5) Wayland dispatch rounds, which only happen
//! once the compositor answers the first frames (rendered frames on X11). Measured under headless sway
//! and nested niri, the file appears 150-180 ms after the first visible frame.
use super::{
    ApplyRequest, ExpectedApply, SupervisorState, SupervisorStatus,
    compat::{self, RendererDiagnostic},
};
use crate::library::Config;
use anyhow::{Context, Result, bail};
use std::{
    fs, io,
    os::unix::process::{CommandExt, ExitStatusExt},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
    time::{Duration, Instant},
};

/// How often a starting renderer's readiness file is checked.
const POLL: Duration = Duration::from_millis(25);
const TOPOLOGY_POLL: Duration = Duration::from_secs(1);
/// Longest wait before the old renderer is replaced regardless. A renderer
/// paused behind a fullscreen window never draws, so never becomes ready.
const READY_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(PartialEq)]
enum Event {
    Reload,
    TopologyChanged,
    Stop,
}

enum RendererExit {
    Current(ExitStatus),
    BeforePresenting(String),
    TopologyChanged,
}

#[derive(Debug)]
struct OutputTopologyChanged(anyhow::Error);

impl std::fmt::Display for OutputTopologyChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for OutputTopologyChanged {}

struct StatusReport {
    generation: u64,
    request_id: Option<String>,
    state: SupervisorState,
    presented: Config,
    fallbacks: Config,
    message: Option<String>,
}

type PromoteHook = Box<dyn FnOnce() -> Result<()>>;
/// Called with the surviving and the abandoned renderer's process IDs.
type RestoreHook = Box<dyn FnOnce(u32, u32) -> Result<()>>;

/// A running renderer. Dropping it kills and reaps the process, so no exit
/// path of the supervisor can leave an orphaned renderer holding GPU memory.
struct Instance {
    generation: u64,
    request_id: Option<String>,
    presented: Config,
    fallbacks: Config,
    has_web: bool,
    child: Child,
    ready: PathBuf,
    started: Instant,
    require_readiness: bool,
    validate_ready: Option<PromoteHook>,
    /// Runs once the renderer has presented and replaced the previous one.
    on_promote: Option<PromoteHook>,
    /// Runs when this renderer fails after reaping it, while the previous one survives.
    restore_on_failure: Option<RestoreHook>,
}

impl Instance {
    /// Spawns `command`, which signals readiness by creating `ready`.
    #[allow(clippy::too_many_arguments)]
    fn spawn(
        generation: u64,
        request_id: Option<String>,
        presented: Config,
        fallbacks: Config,
        has_web: bool,
        mut command: Command,
        ready: PathBuf,
        on_promote: Option<PromoteHook>,
    ) -> Result<Self> {
        let parent = std::process::id();
        // SAFETY: the hook only calls async-signal-safe libc functions.
        unsafe {
            command.pre_exec(move || {
                // The renderer dies with the supervisor even outside systemd.
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::getppid() as u32 != parent {
                    libc::_exit(1);
                }
                // The supervisor blocks the signals it waits for, and children
                // inherit the mask: the renderer must start with none blocked.
                let mut set = std::mem::zeroed();
                libc::sigemptyset(&mut set);
                match libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut()) {
                    0 => Ok(()),
                    error => Err(io::Error::from_raw_os_error(error)),
                }
            });
        }
        let child = command.spawn().context("start renderer")?;
        Ok(Self {
            generation,
            request_id,
            presented,
            fallbacks,
            has_web,
            child,
            ready,
            started: Instant::now(),
            require_readiness: false,
            validate_ready: None,
            on_promote,
            restore_on_failure: None,
        })
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        _ = self.child.kill();
        _ = self.child.wait();
        _ = fs::remove_file(&self.ready);
    }
}

fn before_presenting_message<D>(
    status: ExitStatus,
    has_web: bool,
    kept_previous: bool,
    diagnose: &mut D,
) -> String
where
    D: FnMut() -> RendererDiagnostic,
{
    let is_sigtrap =
        status.signal() == Some(libc::SIGTRAP) || status.code() == Some(128 + libc::SIGTRAP);
    if has_web && is_sigtrap {
        let diag = diagnose();
        if diag.is_cef_link_order_affected() {
            return diag.format_sigtrap_failure(kept_previous);
        }
    }
    if kept_previous {
        format!("Renderer exited before presenting ({status}); kept the previous wallpaper.")
    } else {
        format!("Renderer exited before presenting ({status}).")
    }
}

/// Supervises renderers until a stop request or an unreplaced renderer exits.
///
/// `take_request` claims any pending GUI apply correlation ID; `spawn` starts a
/// verified renderer for the given generation; `wait` blocks for events, for at
/// most the given timeout, and also returns early when a child exits; `report`
/// publishes lifecycle transitions; `diagnose` inspects renderer compatibility
/// when a web wallpaper traps during startup.
fn run<T, S, W, R, D>(
    mut take_request: T,
    mut spawn: S,
    mut wait: W,
    mut report: R,
    mut diagnose: D,
) -> Result<()>
where
    T: FnMut() -> Option<ApplyRequest>,
    S: FnMut(u64, Option<String>, Option<ExpectedApply>) -> Result<Instance>,
    W: FnMut(Option<Duration>) -> Result<Vec<Event>>,
    R: FnMut(StatusReport),
    D: FnMut() -> RendererDiagnostic,
{
    let mut current: Option<Instance> = None;
    let mut retry_topology = false;
    let mut generation: u64 = 1;
    let request = take_request();
    let request_id = request.as_ref().map(|r| r.id.clone());
    report(StatusReport {
        generation,
        request_id: request_id.clone(),
        state: SupervisorState::Starting,
        presented: Config::default(),
        fallbacks: Config::default(),
        message: None,
    });
    let mut pending = match spawn(
        generation,
        request_id.clone(),
        request
            .and_then(|r| r.expected)
            .map(super::RequestedApply::into_staged),
    ) {
        Ok(instance) => Some(instance),
        Err(error) => {
            let waiting_for_displays =
                request_id.is_none() && error.is::<super::NoConnectedAssignments>();
            retry_topology = request_id.is_none() && error.is::<OutputTopologyChanged>();
            report(StatusReport {
                generation,
                request_id,
                state: SupervisorState::Failed,
                presented: Config::default(),
                fallbacks: Config::default(),
                message: Some(format!("{error:#}")),
            });
            if !waiting_for_displays && !retry_topology {
                return Err(error);
            }
            None
        }
    };
    loop {
        let timeout = pending
            .as_ref()
            .map(|_| POLL)
            .or(retry_topology.then_some(TOPOLOGY_POLL));
        let events = wait(timeout)?;
        if events.contains(&Event::Stop) {
            return Ok(());
        }
        // Settle first, so a replacement that is already presenting is kept
        // rather than discarded by a newer request.
        let explicit_reload = events.contains(&Event::Reload);
        let retry_due = std::mem::take(&mut retry_topology);
        let reload = explicit_reload || retry_due || events.contains(&Event::TopologyChanged);
        if let Some(exit) = settle(&mut current, &mut pending, &mut report, &mut diagnose)? {
            match exit {
                RendererExit::TopologyChanged => retry_topology = true,
                RendererExit::Current(status) if !reload => return finished(status),
                RendererExit::BeforePresenting(message) if !reload => bail!("{message}"),
                RendererExit::Current(status) => eprintln!(
                    "wallpaperengine-start: renderer exited ({status}); starting the requested one"
                ),
                RendererExit::BeforePresenting(message) => {
                    eprintln!("wallpaperengine-start: {message} Starting the requested one")
                }
            }
        }
        if reload {
            // A newer request supersedes a renderer still starting.
            abandon(&mut pending, &current);
            retry_topology = false;
            generation += 1;
            let request = explicit_reload
                .then(&mut take_request)
                .flatten()
                .filter(|request| {
                    current
                        .as_ref()
                        .and_then(|shown| shown.request_id.as_deref())
                        != Some(&request.id)
                });
            let request_id = request.as_ref().map(|r| r.id.clone());
            let keep_on_failure = request.is_some();
            report(StatusReport {
                generation,
                request_id: request_id.clone(),
                state: SupervisorState::Starting,
                presented: Config::default(),
                fallbacks: Config::default(),
                message: None,
            });
            pending = match spawn(
                generation,
                request_id.clone(),
                request
                    .and_then(|r| r.expected)
                    .map(super::RequestedApply::into_staged),
            ) {
                Ok(instance) => Some(instance),
                Err(error) => {
                    let waiting_for_displays =
                        request_id.is_none() && error.is::<super::NoConnectedAssignments>();
                    retry_topology = request_id.is_none() && error.is::<OutputTopologyChanged>();
                    // A process-wide conflict (for example, after reconnecting a
                    // display) cannot be repaired by killing a presenting renderer.
                    let keep_current = current.is_some()
                        && (keep_on_failure
                            || retry_topology
                            || error.is::<super::PropertyPlanError>());
                    let (presented, fallbacks) = current
                        .as_ref()
                        .filter(|_| keep_current)
                        .map(|instance| (instance.presented.clone(), instance.fallbacks.clone()))
                        .unwrap_or_default();
                    report(StatusReport {
                        generation,
                        request_id,
                        state: SupervisorState::Failed,
                        presented,
                        fallbacks,
                        message: Some(format!("{error:#}")),
                    });
                    if waiting_for_displays {
                        current = None;
                    } else if !keep_current && !retry_topology {
                        return Err(error);
                    }
                    eprintln!("wallpaperengine-start: {error:#}");
                    None
                }
            };
        }
    }
}

/// Kills and reaps an unpromoted replacement, then lets the surviving renderer show again.
fn abandon(pending: &mut Option<Instance>, current: &Option<Instance>) {
    let restore = pending
        .as_mut()
        .and_then(|next| Some((next.restore_on_failure.take()?, next.child.id())));
    *pending = None;
    if let Some(survivor) = current
        && let Some((restore, abandoned)) = restore
        && let Err(e) = restore(survivor.child.id(), abandoned)
    {
        eprintln!("wallpaperengine-start: cannot show the previous wallpaper again: {e:#}");
    }
}

/// Reaps exited renderers and promotes a ready replacement, killing the one
/// it replaces. Returns the exit once no renderer is left.
fn settle<R, D>(
    current: &mut Option<Instance>,
    pending: &mut Option<Instance>,
    report: &mut R,
    diagnose: &mut D,
) -> Result<Option<RendererExit>>
where
    R: FnMut(StatusReport),
    D: FnMut() -> RendererDiagnostic,
{
    if let Some(shown) = current.as_mut()
        && let Some(status) = shown.child.try_wait()?
    {
        let generation = shown.generation;
        let request_id = shown.request_id.clone();
        *current = None;
        if pending.is_none() {
            if !status.success() {
                report(StatusReport {
                    generation,
                    request_id,
                    state: SupervisorState::Failed,
                    presented: Config::default(),
                    fallbacks: Config::default(),
                    message: Some(format!("Renderer exited ({status}).")),
                });
            }
            return Ok(Some(RendererExit::Current(status)));
        }
        eprintln!("wallpaperengine-start: renderer exited ({status}) while its replacement starts");
    }
    let Some(next) = pending.as_mut() else {
        return Ok(None);
    };
    let exited = next.child.try_wait()?;
    let ready = next.ready.exists();
    if exited.is_none() && !ready && next.started.elapsed() < READY_TIMEOUT {
        return Ok(None);
    }
    let require_readiness = next.require_readiness
        || current.as_ref().is_some_and(|active| {
            active.presented.has_properties() || active.presented.group.is_some()
        });
    let failure = if let Some(status) = exited {
        let topology_error = if next.request_id.is_none() {
            next.validate_ready
                .take()
                .and_then(|validate| validate().err())
                .filter(|error| error.is::<OutputTopologyChanged>())
        } else {
            None
        };
        Some(topology_error.unwrap_or_else(|| {
            anyhow::anyhow!(before_presenting_message(
                status,
                next.has_web,
                current.is_some(),
                diagnose,
            ))
        }))
    } else if !ready && require_readiness {
        Some(anyhow::anyhow!(
            "The replacement renderer did not become ready within {READY_TIMEOUT:?}."
        ))
    } else {
        next.validate_ready
            .take()
            .and_then(|validate| validate().err())
    };
    if let Some(error) = failure {
        let topology_changed = next.request_id.is_none() && error.is::<OutputTopologyChanged>();
        let mut message = format!("{error:#}");
        if current.is_some() && (exited.is_none() || topology_changed) {
            message.push_str(" The previous wallpaper is still running.");
        }
        if current.is_some() {
            eprintln!("wallpaperengine-start: {message}");
        }
        let generation = next.generation;
        let request_id = next.request_id.clone();
        abandon(pending, current);
        let (presented, fallbacks) = current
            .as_ref()
            .map(|instance| (instance.presented.clone(), instance.fallbacks.clone()))
            .unwrap_or_default();
        report(StatusReport {
            generation,
            request_id,
            state: SupervisorState::Failed,
            presented,
            fallbacks,
            message: Some(message.clone()),
        });
        return Ok(if topology_changed {
            Some(RendererExit::TopologyChanged)
        } else {
            current
                .is_none()
                .then_some(RendererExit::BeforePresenting(message))
        });
    }
    if !ready {
        eprintln!(
            "wallpaperengine-start: new renderer not ready after {READY_TIMEOUT:?}; replacing anyway"
        );
    }
    let mut promoted = pending.take().unwrap();
    let generation = promoted.generation;
    let request_id = promoted.request_id.clone();
    let presented = promoted.presented.clone();
    let fallbacks = promoted.fallbacks.clone();
    let on_promote = promoted.on_promote.take();
    // Dropping the previous renderer kills it.
    *current = Some(promoted);
    if let Some(shown) = current {
        _ = fs::remove_file(&shown.ready);
    }
    if let Some(record) = on_promote
        && let Err(e) = record()
    {
        eprintln!("wallpaperengine-start: cannot save last-safe assignments: {e:#}");
    }
    report(StatusReport {
        generation,
        request_id,
        state: SupervisorState::Presenting,
        presented,
        fallbacks,
        message: None,
    });
    Ok(None)
}

fn finished(status: ExitStatus) -> Result<()> {
    if !status.success() {
        bail!("renderer exited: {status}");
    }
    Ok(())
}

/// Blocked signals consumed synchronously, so none can arrive mid-update.
struct Signals(libc::sigset_t);

impl Signals {
    fn block() -> io::Result<Self> {
        // SAFETY: plain sigset manipulation on a local value.
        unsafe {
            let mut set = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            for signal in [libc::SIGHUP, libc::SIGTERM, libc::SIGINT, libc::SIGCHLD] {
                libc::sigaddset(&mut set, signal);
            }
            match libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) {
                0 => Ok(Self(set)),
                error => Err(io::Error::from_raw_os_error(error)),
            }
        }
    }
    fn wait(&self, timeout: Option<Duration>) -> Result<Vec<Event>> {
        let mut events = Vec::new();
        let mut timeout = timeout.map(timespec);
        loop {
            // SAFETY: the set is initialized and the info pointer may be null.
            let signal = unsafe {
                match &timeout {
                    Some(t) => libc::sigtimedwait(&self.0, std::ptr::null_mut(), t),
                    None => libc::sigwaitinfo(&self.0, std::ptr::null_mut()),
                }
            };
            if signal < 0 {
                let error = io::Error::last_os_error();
                match error.raw_os_error() {
                    Some(libc::EAGAIN) => return Ok(events),
                    Some(libc::EINTR) => continue,
                    _ => return Err(error).context("wait for signals"),
                }
            }
            match signal {
                libc::SIGHUP => events.push(Event::Reload),
                libc::SIGTERM | libc::SIGINT => events.push(Event::Stop),
                _ => {}
            }
            // Drain whatever else is already pending, then return.
            timeout = Some(timespec(Duration::ZERO));
        }
    }
}

fn timespec(d: Duration) -> libc::timespec {
    libc::timespec {
        tv_sec: d.as_secs() as libc::time_t,
        tv_nsec: d.subsec_nanos() as libc::c_long,
    }
}

fn validate_replacement(
    targets: &[crate::backend::Output],
    discover: impl FnOnce() -> Option<Vec<crate::backend::Output>>,
) -> Result<()> {
    let check = || {
        let outputs =
            discover().context("Cannot confirm that the displays are still connected.")?;
        crate::backend::confirm_endpoints(targets, &outputs)
    };
    check().map_err(|error| OutputTopologyChanged(error).into())
}

/// Verifies the assignments and starts a renderer that reports readiness.
fn spawn_renderer(
    dir: &Path,
    generation: u64,
    request_id: Option<String>,
    expected: Option<ExpectedApply>,
) -> Result<Instance> {
    let plan = super::plan(expected.as_ref(), true)?;
    let require_readiness =
        expected.is_some() || plan.selected.group.is_some() || plan.selected.has_properties();
    let selected_targets = plan.targets();
    let targets = (require_readiness
        || selected_targets
            .iter()
            .all(|output| output.lifetime.is_some()))
    .then_some(selected_targets);

    // BMP: the cheapest format to write for a one-off full-output capture.
    let ready = dir.join(format!("ready-{generation}.bmp"));
    let mut command = Command::new(&plan.args[0]);
    command
        .args(&plan.args[1..])
        .arg("--screenshot")
        .arg(&ready)
        .args(["--screenshot-delay", "5"]);
    let mut presented = plan.selected.clone();
    if let Some(expected) = &expected {
        // Planning accepted these snapshots after normalizing their values
        // for the renderer. Acknowledge the snapshots that Apply submitted.
        for target in &expected.targets {
            if let Some(assignment) = expected.assignments.effective(target) {
                presented.insert(target, assignment.clone());
            }
        }
        anyhow::ensure!(
            serde_json::to_vec(&presented)?.len() + serde_json::to_vec(&plan.fallbacks)?.len()
                <= 224 * 1024,
            "Combined wallpaper assignments are too large."
        );
    }
    let fallbacks = plan.fallbacks.clone();
    let has_web = plan.has_web;
    let on_promote: PromoteHook = Box::new(move || plan.record_last_safe());
    let candidate_id = request_id.clone();
    if let Some(targets) = &targets {
        validate_replacement(targets, crate::backend::discover)?;
    }
    // Read before the replacement starts and repoints the root background.
    let previous_background =
        crate::backend::session_is_x11().then(crate::backend::root_background);
    let mut instance = Instance::spawn(
        generation,
        request_id,
        presented,
        fallbacks,
        has_web,
        command,
        ready,
        Some(on_promote),
    )?;
    instance.require_readiness = require_readiness;
    if let Some(before) = previous_background {
        instance.restore_on_failure = Some(Box::new(move |survivor, abandoned| {
            crate::backend::restore_root_background(survivor, abandoned, before)
        }));
    }
    if let Some(targets) = targets {
        instance.validate_ready = Some(Box::new(move || {
            if let Some(expected) = expected {
                let _lock = crate::library::lock_config(&crate::library::config_path())?;
                expected.validate_config()?;
                validate_replacement(&targets, crate::backend::discover)?;
                anyhow::ensure!(
                    super::read_apply_request()
                        .is_some_and(|request| Some(request.id) == candidate_id),
                    "The Apply request expired before the replacement renderer became ready."
                );
                crate::library::write_config(&expected.config_path, &expected.assignments)?;
            } else {
                validate_replacement(&targets, crate::backend::discover)?;
            }
            Ok(())
        }));
    }
    Ok(instance)
}

pub fn launch() -> Result<()> {
    let signals = Signals::block().context("block signals")?;
    // A private directory: the renderer writes whatever path it is given.
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(std::env::temp_dir);
    let dir = tempfile::Builder::new()
        .prefix("wpe-gallery-")
        .tempdir_in(base)
        .context("create readiness directory")?;
    let process = super::current_process_id();
    let mut observed_outputs = crate::backend::discover();
    let mut next_topology_poll = Instant::now() + TOPOLOGY_POLL;
    let result = run(
        || {
            super::read_apply_request()
                .filter(|request| super::read_apply_result(&request.id).is_none())
        },
        |generation, request_id, expected| {
            spawn_renderer(dir.path(), generation, request_id, expected)
        },
        |timeout| {
            let idle = || next_topology_poll.saturating_duration_since(Instant::now());
            let mut events = signals.wait(Some(timeout.unwrap_or_else(idle)))?;
            if timeout.is_none() && events.is_empty() && Instant::now() >= next_topology_poll {
                if super::read_apply_request().is_none() {
                    let outputs = crate::backend::discover();
                    if observed_outputs != outputs {
                        observed_outputs = outputs;
                        events.push(Event::TopologyChanged);
                    }
                }
                next_topology_poll = Instant::now() + TOPOLOGY_POLL;
            }
            Ok(events)
        },
        |report| {
            let status = SupervisorStatus {
                process,
                generation: report.generation,
                request_id: report.request_id,
                state: report.state,
                presented: report.presented,
                fallbacks: report.fallbacks,
                message: report.message,
            };
            if let Err(e) = super::write_supervisor_status(&status) {
                eprintln!("wallpaperengine-start: cannot write supervisor status: {e:#}");
            }
        },
        compat::diagnose_default,
    );
    // Keep a failed status on disk so a waiting Apply call can read the error;
    // remove it on clean shutdown.
    if result.is_ok() {
        super::clear_supervisor_status();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    #[test]
    fn readiness_rejects_a_connector_replaced_after_spawn() {
        use crate::backend::{Output, OutputLifetime};

        let target = Output {
            name: "HEADLESS-2".into(),
            lifetime: Some(OutputLifetime {
                socket: (1, 2),
                global: 1,
                x11: None,
            }),
            ..Default::default()
        };
        let mut connected = target.clone();
        assert!(
            validate_replacement(std::slice::from_ref(&target), || Some(vec![
                connected.clone()
            ]))
            .is_ok()
        );
        connected.lifetime.as_mut().unwrap().global += 1;
        let error = validate_replacement(&[target], || Some(vec![connected])).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("HEADLESS-2 disconnected or changed")
        );
    }

    fn ok_diagnostic() -> RendererDiagnostic {
        RendererDiagnostic {
            renderer_path: PathBuf::from("/fixture/linux-wallpaperengine"),
            wrapper_script: None,
            resolved_binary: Some(PathBuf::from("/fixture/linux-wallpaperengine")),
            status: compat::CompatStatus::Ok,
            direct_needed: vec!["libcef.so".into(), "libc.so.6".into()],
            transitive_cef_via: None,
            bundled_libcef: None,
            upstream_issue: None,
            summary: "ok".into(),
            guidance: None,
        }
    }

    fn affected_diagnostic() -> RendererDiagnostic {
        RendererDiagnostic {
            renderer_path: PathBuf::from("/fixture/linux-wallpaperengine"),
            wrapper_script: None,
            resolved_binary: Some(PathBuf::from("/fixture/linux-wallpaperengine")),
            status: compat::CompatStatus::CefLinkOrderAffected,
            direct_needed: vec!["liblinux-wallpaperengine-lib.so".into(), "libc.so.6".into()],
            transitive_cef_via: Some("liblinux-wallpaperengine-lib.so".into()),
            bundled_libcef: Some(PathBuf::from("/fixture/libcef.so")),
            upstream_issue: Some(compat::UPSTREAM_ISSUE_URL.into()),
            summary: "affected".into(),
            guidance: Some(compat::safe_guidance_text().into()),
        }
    }

    /// A fake renderer: records its pid, becomes ready after `delay` seconds
    /// (or exits with `code` if given), then idles. `drawn-N` precedes the
    /// readiness file and `shown-N` follows it, so `shown-N` without `ready-N`
    /// means promoted.
    fn fake(
        dir: &Path,
        generation: u64,
        request_id: Option<String>,
        delay: &str,
        code: Option<i32>,
        on_promote: Option<PromoteHook>,
    ) -> Result<Instance> {
        fake_with_script(
            dir,
            generation,
            request_id,
            false,
            match code {
                Some(code) => format!("echo $$ > pid-{generation}; sleep {delay}; exit {code}"),
                None => format!(
                    "echo $$ > pid-{generation}; sleep {delay}; : > drawn-{generation}; : > \"$1\"; : > shown-{generation}; exec sleep 60"
                ),
            },
            on_promote,
        )
    }

    fn fake_with_script(
        dir: &Path,
        generation: u64,
        request_id: Option<String>,
        has_web: bool,
        script: String,
        on_promote: Option<PromoteHook>,
    ) -> Result<Instance> {
        let ready = dir.join(format!("ready-{generation}"));
        let mut command = Command::new("sh");
        command
            .current_dir(dir)
            .args(["-c", &script, "sh"])
            .arg(&ready);
        Instance::spawn(
            generation,
            request_id,
            Config::default(),
            Config::default(),
            has_web,
            command,
            ready,
            on_promote,
        )
    }
    fn pid(dir: &Path, generation: u64) -> Option<i32> {
        fs::read_to_string(dir.join(format!("pid-{generation}")))
            .ok()?
            .trim()
            .parse()
            .ok()
    }
    fn alive(pid: i32) -> bool {
        // SAFETY: signal 0 only checks for existence.
        unsafe { libc::kill(pid, 0) == 0 }
    }
    fn promoted(dir: &Path, generation: u64) -> bool {
        dir.join(format!("shown-{generation}")).exists()
            && !dir.join(format!("ready-{generation}")).exists()
    }
    fn wait_for(cond: impl Fn() -> bool) {
        let start = Instant::now();
        while !cond() {
            assert!(start.elapsed() < Duration::from_secs(10), "timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    /// A `wait` that polls instead of blocking and gives up after 10 s.
    fn poll(
        mut decide: impl FnMut() -> Vec<Event>,
    ) -> impl FnMut(Option<Duration>) -> Result<Vec<Event>> {
        let start = Instant::now();
        move |timeout| {
            assert!(start.elapsed() < Duration::from_secs(10), "timed out");
            std::thread::sleep(timeout.unwrap_or(POLL));
            Ok(decide())
        }
    }

    #[test]
    fn old_renderer_survives_until_new_one_presents() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let spawned = Cell::new(0u64);
        let recorded = Rc::new(RefCell::new(Vec::new()));
        let mut reloaded = false;
        run(
            || None,
            |generation, request_id, _| {
                spawned.set(generation);
                let recorded = recorded.clone();
                fake(
                    d,
                    generation,
                    request_id,
                    "0.3",
                    None,
                    Some(Box::new(move || {
                        recorded.borrow_mut().push(generation);
                        Ok(())
                    })),
                )
            },
            poll(|| {
                if !reloaded {
                    reloaded = promoted(d, 1);
                    return if reloaded {
                        vec![Event::Reload]
                    } else {
                        vec![]
                    };
                }
                if !d.join("drawn-2").exists() {
                    // Until the new renderer has drawn, the old one must live
                    // and last-safe must not have been updated for generation 2 yet.
                    assert!(pid(d, 1).is_some_and(alive), "old renderer killed early");
                    assert_eq!(*recorded.borrow(), vec![1]);
                    return vec![];
                }
                match pid(d, 1).is_some_and(alive) {
                    true => vec![],
                    false => vec![Event::Stop],
                }
            }),
            |_| {},
            ok_diagnostic,
        )
        .unwrap();
        assert_eq!(spawned.get(), 2);
        assert_eq!(*recorded.borrow(), vec![1, 2]);
        let p = pid(d, 2).unwrap();
        wait_for(|| !alive(p));
    }

    #[test]
    fn keeps_current_renderer_and_last_safe_when_replacement_fails() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let recorded = Rc::new(RefCell::new(Vec::new()));
        let reports = RefCell::new(Vec::new());
        let mut reloaded = false;
        let mut req_seq = 0;
        run(
            || {
                req_seq += 1;
                Some(ApplyRequest {
                    id: format!("req-{req_seq}"),
                    expected: None,
                })
            },
            |generation, request_id, _| {
                let recorded = recorded.clone();
                let hook: PromoteHook = Box::new(move || {
                    recorded.borrow_mut().push(generation);
                    Ok(())
                });
                match generation {
                    1 => fake(d, 1, request_id, "0", None, Some(hook)),
                    _ => fake(d, 2, request_id, "0", Some(3), Some(hook)),
                }
            },
            poll(|| {
                if !reloaded {
                    reloaded = promoted(d, 1);
                    return if reloaded {
                        vec![Event::Reload]
                    } else {
                        vec![]
                    };
                }
                // Stop once the failed replacement has been reaped and reported.
                match pid(d, 2) {
                    Some(failed) if !alive(failed) => {
                        assert!(pid(d, 1).is_some_and(alive), "current renderer was killed");
                        if reports
                            .borrow()
                            .iter()
                            .any(|(g, _, s)| *g == 2 && *s == SupervisorState::Failed)
                        {
                            vec![Event::Stop]
                        } else {
                            vec![]
                        }
                    }
                    _ => vec![],
                }
            }),
            |report| {
                reports
                    .borrow_mut()
                    .push((report.generation, report.request_id, report.state))
            },
            ok_diagnostic,
        )
        .unwrap();
        assert_eq!(*recorded.borrow(), vec![1]);
        assert_eq!(
            *reports.borrow(),
            vec![
                (1, Some("req-1".into()), SupervisorState::Starting),
                (1, Some("req-1".into()), SupervisorState::Presenting),
                (2, Some("req-2".into()), SupervisorState::Starting),
                (2, Some("req-2".into()), SupervisorState::Failed),
            ]
        );
        let p = pid(d, 1).unwrap();
        wait_for(|| !alive(p));
    }

    #[test]
    fn abandoned_replacements_let_the_surviving_renderer_show_again() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let restored = Rc::new(RefCell::new(Vec::new()));
        let seen = restored.clone();
        let mut step = 0;
        run(
            || None,
            |generation, request_id, _| {
                let mut instance = match generation {
                    2 => fake(d, 2, request_id, "0", Some(3), None),
                    3 => fake(d, 3, request_id, "30", None, None),
                    _ => fake(d, generation, request_id, "0", None, None),
                }?;
                let restored = restored.clone();
                let dir = d.to_owned();
                instance.restore_on_failure = Some(Box::new(move |survivor, abandoned| {
                    // The abandoned renderer is gone before the root is repointed.
                    assert_eq!(pid(&dir, generation), Some(abandoned as i32));
                    assert!(!alive(abandoned as i32));
                    assert_eq!(pid(&dir, 1), Some(survivor as i32));
                    restored.borrow_mut().push(generation);
                    Ok(())
                }));
                Ok(instance)
            },
            poll(|| {
                let reload = match step {
                    // Generation 2 exits before presenting.
                    0 => promoted(d, 1),
                    // Generation 3 is superseded while it starts.
                    1 => seen.borrow().contains(&2),
                    2 => pid(d, 3).is_some(),
                    _ => {
                        return if promoted(d, 4) {
                            vec![Event::Stop]
                        } else {
                            vec![]
                        };
                    }
                };
                if reload {
                    step += 1;
                    vec![Event::Reload]
                } else {
                    vec![]
                }
            }),
            |_| {},
            ok_diagnostic,
        )
        .unwrap();
        assert_eq!(*restored.borrow(), vec![2, 3]);
    }

    #[test]
    fn property_readiness_timeout_keeps_the_current_renderer() {
        let dir = tempfile::tempdir().unwrap();
        let mut active = fake(dir.path(), 1, None, "0", None, None).unwrap();
        active.presented.outputs.insert(
            "TEST-1".into(),
            crate::library::Assignment {
                wallpaper_id: "42".into(),
                properties: crate::properties::Overrides::from([(
                    "visible".into(),
                    serde_json::json!(true),
                )]),
            },
        );
        active.fallbacks = active.presented.clone();
        let mut current = Some(active);
        let mut replacement = fake_with_script(
            dir.path(),
            2,
            Some("properties".into()),
            false,
            "exec sleep 60".into(),
            None,
        )
        .unwrap();
        replacement.started -= READY_TIMEOUT;
        let mut pending = Some(replacement);
        let mut reports = Vec::new();
        let result = settle(
            &mut current,
            &mut pending,
            &mut |report| reports.push(report),
            &mut ok_diagnostic,
        );
        assert!(result.unwrap().is_none());
        assert!(pending.is_none());
        let active = current.unwrap();
        assert_eq!(active.generation, 1);
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].presented, active.presented);
        assert_eq!(reports[0].fallbacks, active.fallbacks);
        assert_eq!(reports[0].request_id.as_deref(), Some("properties"));
        assert_eq!(reports[0].state, SupervisorState::Failed);
    }

    #[test]
    fn replacement_exit_reports_the_surviving_last_safe_assignment() {
        let dir = tempfile::tempdir().unwrap();
        let mut active = fake(dir.path(), 1, None, "0", None, None).unwrap();
        active.presented.outputs.insert(
            "TEST-1".into(),
            crate::library::Assignment {
                wallpaper_id: "42".into(),
                properties: crate::properties::Overrides::from([(
                    "visible".into(),
                    serde_json::json!(true),
                )]),
            },
        );
        active.fallbacks = active.presented.clone();
        let mut current = Some(active);

        let mut replacement =
            fake(dir.path(), 2, Some("reset".into()), "0", Some(3), None).unwrap();
        assert!(!replacement.child.wait().unwrap().success());
        let mut pending = Some(replacement);
        let mut reports = Vec::new();
        let result = settle(
            &mut current,
            &mut pending,
            &mut |report| reports.push(report),
            &mut ok_diagnostic,
        );
        assert!(result.unwrap().is_none());
        assert!(pending.is_none());
        let active = current.unwrap();
        assert_eq!(active.generation, 1);
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].request_id.as_deref(), Some("reset"));
        assert_eq!(reports[0].state, SupervisorState::Failed);
        assert_eq!(reports[0].presented, active.presented);
        assert_eq!(reports[0].fallbacks, active.fallbacks);
    }

    #[test]
    fn reports_renderer_failure() {
        let dir = tempfile::tempdir().unwrap();
        let recorded = Rc::new(Cell::new(false));
        let flag = recorded.clone();
        let error = run(
            || None,
            |generation, request_id, _| {
                let flag = flag.clone();
                fake(
                    dir.path(),
                    generation,
                    request_id,
                    "0",
                    Some(7),
                    Some(Box::new(move || {
                        flag.set(true);
                        Ok(())
                    })),
                )
            },
            poll(Vec::new),
            |_| {},
            ok_diagnostic,
        )
        .unwrap_err();
        assert!(format!("{error}").contains("exit status: 7"), "{error}");
        assert!(
            !recorded.get(),
            "failed initial renderer must not record last-safe"
        );
    }

    #[test]
    fn zero_exit_before_presenting_is_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let reports = RefCell::new(Vec::new());
        let error = run(
            || {
                Some(ApplyRequest {
                    id: "req-zero".into(),
                    expected: None,
                })
            },
            |generation, request_id, _| {
                fake(dir.path(), generation, request_id, "0", Some(0), None)
            },
            poll(Vec::new),
            |report| reports.borrow_mut().push((report.request_id, report.state)),
            ok_diagnostic,
        )
        .unwrap_err();
        assert!(format!("{error}").contains("before presenting"), "{error}");
        assert_eq!(
            reports.borrow().last(),
            Some(&(Some("req-zero".into()), SupervisorState::Failed))
        );
    }

    #[test]
    fn failed_verification_on_reload_stops_current_renderer() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let reports = RefCell::new(Vec::new());
        let error = run(
            || None,
            |generation, request_id, _| match generation {
                1 => fake(d, 1, request_id, "0", None, None),
                _ => bail!("no reviewed-safe assignment"),
            },
            poll(|| match promoted(d, 1) {
                true => vec![Event::Reload],
                false => vec![],
            }),
            |report| reports.borrow_mut().push((report.generation, report.state)),
            ok_diagnostic,
        )
        .unwrap_err();
        assert!(format!("{error}").contains("reviewed-safe"));
        assert_eq!(reports.borrow().last(), Some(&(2, SupervisorState::Failed)));
        let p = pid(d, 1).unwrap();
        wait_for(|| !alive(p));
    }

    /// A real SIGTRAP counts like the wrapper's exit code 133. The stubs
    /// below only use the exit code: a trapped stub goes through the
    /// machine's crash handler, which can take seconds under load and leaves
    /// a crash record for every run.
    #[test]
    fn a_trap_signal_counts_as_sigtrap() {
        use std::os::unix::process::ExitStatusExt as _;
        let trapped = ExitStatus::from_raw(libc::SIGTRAP);
        let message = before_presenting_message(trapped, true, false, &mut affected_diagnostic);
        assert!(message.contains("upstream #628"), "{message}");
        let message = before_presenting_message(trapped, false, false, &mut affected_diagnostic);
        assert!(!message.contains("upstream #628"), "{message}");
    }

    #[test]
    fn enriches_sigtrap_failure_only_for_web_plan_on_affected_renderer() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let reports = RefCell::new(Vec::new());
        let mut reloaded = false;
        run(
            || {
                Some(ApplyRequest {
                    id: "req-web-trap".into(),
                    expected: None,
                })
            },
            |generation, request_id, _| match generation {
                1 => fake(d, 1, request_id, "0", None, None),
                _ => fake_with_script(
                    d,
                    generation,
                    request_id,
                    true,
                    format!("echo $$ > pid-{generation}; exit 133"),
                    None,
                ),
            },
            poll(|| {
                if !reloaded {
                    reloaded = promoted(d, 1);
                    return if reloaded {
                        vec![Event::Reload]
                    } else {
                        vec![]
                    };
                }
                if reports
                    .borrow()
                    .iter()
                    .any(|(g, s, _)| *g == 2 && *s == SupervisorState::Failed)
                {
                    assert!(
                        pid(d, 1).is_some_and(alive),
                        "current renderer must stay alive"
                    );
                    vec![Event::Stop]
                } else {
                    vec![]
                }
            }),
            |report| {
                reports
                    .borrow_mut()
                    .push((report.generation, report.state, report.message))
            },
            affected_diagnostic,
        )
        .unwrap();

        let failure_msg = reports
            .borrow()
            .iter()
            .find(|(g, s, _)| *g == 2 && *s == SupervisorState::Failed)
            .and_then(|(_, _, msg)| msg.clone())
            .expect("missing SIGTRAP failure report");
        assert!(failure_msg.contains("SIGTRAP"), "{failure_msg}");
        assert!(failure_msg.contains("upstream #628"), "{failure_msg}");
        assert!(
            failure_msg.contains("do not disable the browser sandbox"),
            "{failure_msg}"
        );
        assert!(
            failure_msg.contains("kept the previous wallpaper"),
            "{failure_msg}"
        );
        let p = pid(d, 1).unwrap();
        wait_for(|| !alive(p));

        // Non-web SIGTRAP must not falsely attribute the crash to CEF link order.
        let non_web_err = run(
            || None,
            |generation, request_id, _| {
                fake_with_script(d, generation, request_id, false, "exit 133".into(), None)
            },
            poll(Vec::new),
            |_| {},
            affected_diagnostic,
        )
        .unwrap_err();
        assert!(!format!("{non_web_err}").contains("upstream #628"));

        // Initial web SIGTRAP (exit code 133 via wrapper) enriches without "kept the previous".
        let initial_web_err = run(
            || None,
            |generation, request_id, _| {
                fake_with_script(d, generation, request_id, true, "exit 133".into(), None)
            },
            poll(Vec::new),
            |_| {},
            affected_diagnostic,
        )
        .unwrap_err();
        let initial_msg = format!("{initial_web_err}");
        assert!(initial_msg.contains("upstream #628"), "{initial_msg}");
        assert!(
            initial_msg.contains("global loader overrides"),
            "{initial_msg}"
        );
        assert!(
            !initial_msg.contains("kept the previous wallpaper"),
            "{initial_msg}"
        );

        // Web SIGTRAP on an unaffected (Ok) renderer stays generic.
        let ok_renderer_err = run(
            || None,
            |generation, request_id, _| {
                fake_with_script(d, generation, request_id, true, "exit 133".into(), None)
            },
            poll(Vec::new),
            |_| {},
            ok_diagnostic,
        )
        .unwrap_err();
        assert!(!format!("{ok_renderer_err}").contains("upstream #628"));

        // Non-SIGTRAP failure on a web plan stays generic.
        let exit1_err = run(
            || None,
            |generation, request_id, _| {
                fake_with_script(d, generation, request_id, true, "exit 1".into(), None)
            },
            poll(Vec::new),
            |_| {},
            affected_diagnostic,
        )
        .unwrap_err();
        assert!(!format!("{exit1_err}").contains("upstream #628"));
    }
}
