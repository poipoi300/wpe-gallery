//! Make-before-break renderer supervision.
//!
//! The launcher stays the unit's main process and owns one renderer at a time.
//! SIGHUP (`systemctl reload`) re-verifies the assignments and starts a second
//! renderer; the old one is killed only once the new one has presented frames,
//! so the desktop never falls back to the bare background between wallpapers.
//! Wayland compositors (niri, wlroots) stack a newer layer surface above an
//! older one in the same layer, so the new wallpaper covers the old as soon as
//! it maps and killing the old one is invisible.
//!
//! Readiness comes from the renderer's own `--screenshot`: it captures after
//! `--screenshot-delay` (at most 5) Wayland dispatch rounds, which only happen
//! once the compositor answers the first frames. Measured under headless sway
//! and nested niri, the file appears 150-180 ms after the first visible frame.
use super::{SupervisorState, SupervisorStatus};
use crate::library::Config;
use anyhow::{Context, Result, bail};
use std::{
    fs, io,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
    time::{Duration, Instant},
};

/// How often a starting renderer's readiness file is checked.
const POLL: Duration = Duration::from_millis(25);
/// Longest wait before the old renderer is replaced regardless. A renderer
/// paused behind a fullscreen window never draws, so never becomes ready.
const READY_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(PartialEq)]
enum Event {
    Reload,
    Stop,
}

enum RendererExit {
    Current(ExitStatus),
    BeforePresenting(ExitStatus),
}

struct StatusReport {
    generation: u64,
    request_id: Option<String>,
    state: SupervisorState,
    presented: Config,
    fallbacks: Config,
    message: Option<String>,
}

type PromoteHook = Box<dyn FnOnce() -> Result<()>>;

/// A running renderer. Dropping it kills and reaps the process, so no exit
/// path of the supervisor can leave an orphaned renderer holding GPU memory.
struct Instance {
    generation: u64,
    request_id: Option<String>,
    presented: Config,
    fallbacks: Config,
    child: Child,
    ready: PathBuf,
    started: Instant,
    /// Runs once the renderer has presented and replaced the previous one.
    on_promote: Option<PromoteHook>,
}

impl Instance {
    /// Spawns `command`, which signals readiness by creating `ready`.
    fn spawn(
        generation: u64,
        request_id: Option<String>,
        presented: Config,
        fallbacks: Config,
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
            child,
            ready,
            started: Instant::now(),
            on_promote,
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

/// Supervises renderers until a stop request or an unreplaced renderer exits.
///
/// `take_request` claims any pending GUI apply correlation ID; `spawn` starts a
/// verified renderer for the given generation; `wait` blocks for events, for at
/// most the given timeout, and also returns early when a child exits; `report`
/// publishes lifecycle transitions.
fn run<T, S, W, R>(mut take_request: T, mut spawn: S, mut wait: W, mut report: R) -> Result<()>
where
    T: FnMut() -> Option<String>,
    S: FnMut(u64, Option<String>) -> Result<Instance>,
    W: FnMut(Option<Duration>) -> Result<Vec<Event>>,
    R: FnMut(StatusReport),
{
    let mut current: Option<Instance> = None;
    let mut generation: u64 = 1;
    let request_id = take_request();
    report(StatusReport {
        generation,
        request_id: request_id.clone(),
        state: SupervisorState::Starting,
        presented: Config::default(),
        fallbacks: Config::default(),
        message: None,
    });
    let mut pending = match spawn(generation, request_id.clone()) {
        Ok(instance) => Some(instance),
        Err(error) => {
            report(StatusReport {
                generation,
                request_id,
                state: SupervisorState::Failed,
                presented: Config::default(),
                fallbacks: Config::default(),
                message: Some(format!("{error:#}")),
            });
            return Err(error);
        }
    };
    loop {
        let events = wait(pending.as_ref().map(|_| POLL))?;
        if events.contains(&Event::Stop) {
            return Ok(());
        }
        // Settle first, so a replacement that is already presenting is kept
        // rather than discarded by a newer request.
        let reload = events.contains(&Event::Reload);
        if let Some(exit) = settle(&mut current, &mut pending, &mut report)? {
            if !reload {
                return match exit {
                    RendererExit::Current(status) => finished(status),
                    RendererExit::BeforePresenting(status) => {
                        bail!("renderer exited before presenting: {status}")
                    }
                };
            }
            let status = match exit {
                RendererExit::Current(s) | RendererExit::BeforePresenting(s) => s,
            };
            eprintln!(
                "wallpaperengine-start: renderer exited ({status}); starting the requested one"
            );
        }
        if reload {
            // A newer request supersedes a renderer still starting.
            drop(pending.take());
            generation += 1;
            let request_id = take_request();
            report(StatusReport {
                generation,
                request_id: request_id.clone(),
                state: SupervisorState::Starting,
                presented: Config::default(),
                fallbacks: Config::default(),
                message: None,
            });
            // Like a restart, a failed verification stops everything.
            pending = match spawn(generation, request_id.clone()) {
                Ok(instance) => Some(instance),
                Err(error) => {
                    report(StatusReport {
                        generation,
                        request_id,
                        state: SupervisorState::Failed,
                        presented: Config::default(),
                        fallbacks: Config::default(),
                        message: Some(format!("{error:#}")),
                    });
                    return Err(error);
                }
            };
        }
    }
}

/// Reaps exited renderers and promotes a ready replacement, killing the one
/// it replaces. Returns the exit once no renderer is left.
fn settle<R>(
    current: &mut Option<Instance>,
    pending: &mut Option<Instance>,
    report: &mut R,
) -> Result<Option<RendererExit>>
where
    R: FnMut(StatusReport),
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
    if let Some(status) = next.child.try_wait()? {
        let generation = next.generation;
        let request_id = next.request_id.clone();
        *pending = None;
        if current.is_none() {
            report(StatusReport {
                generation,
                request_id,
                state: SupervisorState::Failed,
                presented: Config::default(),
                fallbacks: Config::default(),
                message: Some(format!("Renderer exited before presenting ({status}).")),
            });
            return Ok(Some(RendererExit::BeforePresenting(status)));
        }
        eprintln!(
            "wallpaperengine-start: new renderer exited before presenting ({status}); keeping the current one"
        );
        report(StatusReport {
            generation,
            request_id,
            state: SupervisorState::Failed,
            presented: Config::default(),
            fallbacks: Config::default(),
            message: Some(format!(
                "Renderer exited before presenting ({status}); kept the previous wallpaper."
            )),
        });
        return Ok(None);
    }
    let ready = next.ready.exists();
    if !ready && next.started.elapsed() < READY_TIMEOUT {
        return Ok(None);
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

/// Verifies the assignments and starts a renderer that reports readiness.
fn spawn_renderer(dir: &Path, generation: u64, request_id: Option<String>) -> Result<Instance> {
    let plan = super::plan()?;
    // BMP: the cheapest format to write for a one-off full-output capture.
    let ready = dir.join(format!("ready-{generation}.bmp"));
    let mut command = Command::new(&plan.args[0]);
    command
        .args(&plan.args[1..])
        .arg("--screenshot")
        .arg(&ready)
        .args(["--screenshot-delay", "5"]);
    let presented = plan.selected.clone();
    let fallbacks = plan.fallbacks.clone();
    let on_promote: PromoteHook = Box::new(move || plan.record_last_safe());
    Instance::spawn(
        generation,
        request_id,
        presented,
        fallbacks,
        command,
        ready,
        Some(on_promote),
    )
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
    let result = run(
        || super::take_apply_request().map(|req| req.id),
        |generation, request_id| spawn_renderer(dir.path(), generation, request_id),
        |timeout| signals.wait(timeout),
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
        let ready = dir.join(format!("ready-{generation}"));
        let script = match code {
            Some(code) => format!("echo $$ > pid-{generation}; sleep {delay}; exit {code}"),
            None => format!(
                "echo $$ > pid-{generation}; sleep {delay}; : > drawn-{generation}; : > \"$1\"; : > shown-{generation}; exec sleep 60"
            ),
        };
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
            |generation, request_id| {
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
                Some(format!("req-{req_seq}"))
            },
            |generation, request_id| {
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
    fn reports_renderer_failure() {
        let dir = tempfile::tempdir().unwrap();
        let recorded = Rc::new(Cell::new(false));
        let flag = recorded.clone();
        let error = run(
            || None,
            |generation, request_id| {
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
            || Some("req-zero".into()),
            |generation, request_id| fake(dir.path(), generation, request_id, "0", Some(0), None),
            poll(Vec::new),
            |report| reports.borrow_mut().push((report.request_id, report.state)),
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
            |generation, request_id| match generation {
                1 => fake(d, 1, request_id, "0", None, None),
                _ => bail!("no reviewed-safe assignment"),
            },
            poll(|| match promoted(d, 1) {
                true => vec![Event::Reload],
                false => vec![],
            }),
            |report| reports.borrow_mut().push((report.generation, report.state)),
        )
        .unwrap_err();
        assert!(format!("{error}").contains("reviewed-safe"));
        assert_eq!(reports.borrow().last(), Some(&(2, SupervisorState::Failed)));
        let p = pid(d, 1).unwrap();
        wait_for(|| !alive(p));
    }
}
