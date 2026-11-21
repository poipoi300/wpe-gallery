use crate::renderer::{ProcessId, SupervisorState, SupervisorStatus};
use anyhow::{Context, Result};
use serde::Serialize;
use std::path::Path;
use std::time::{Duration, Instant};

const RELOAD_POLL: Duration = Duration::from_millis(25);
/// How long an idle supervisor has to acknowledge a reload before we conclude it did not receive it.
const ACK_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum total wait for a busy supervisor finishing a prior reload to acknowledge ours.
const BUSY_ACK_TIMEOUT: Duration = Duration::from_secs(60);
/// Bounded handoff window while a restarted supervisor replaces an exiting one.
const RESTART_HANDOFF: Duration = Duration::from_secs(5);
#[derive(Clone, Debug, Default, Serialize)]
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
}
impl Output {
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
#[derive(Debug, PartialEq, Eq)]
enum WaitOutcome {
    Presented(SupervisorStatus),
    Failed { message: String, rollback: bool },
}

fn wait_for_supervisor<R, A>(
    before: &SupervisorStatus,
    request_id: &str,
    ack_timeout: Duration,
    restart_handoff: Duration,
    mut read: R,
    mut alive: A,
) -> WaitOutcome
where
    R: FnMut() -> Option<SupervisorStatus>,
    A: FnMut(ProcessId) -> bool,
{
    let mut watched = before.process;
    let mut acknowledged: Option<u64> = None;
    let mut ack_deadline = Instant::now() + ack_timeout;
    let busy_ack_deadline = Instant::now() + BUSY_ACK_TIMEOUT.max(ack_timeout);
    let mut handoff_deadline: Option<Instant> = None;
    let finish_if_terminal = |status: SupervisorStatus, default_msg: &str| match status.state {
        SupervisorState::Presenting => Some(WaitOutcome::Presented(status)),
        SupervisorState::Failed => Some(WaitOutcome::Failed {
            message: status.message.unwrap_or_else(|| default_msg.into()),
            rollback: true,
        }),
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
                    return WaitOutcome::Failed {
                        message: "Apply was superseded by another reload.".into(),
                        rollback: false,
                    };
                }
                if status.process != watched {
                    return WaitOutcome::Failed {
                        message: "Wallpaper renderer service restarted before presenting.".into(),
                        rollback: status.request_id.is_none(),
                    };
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
                // This process already consumed request_id and exited without presenting.
                return WaitOutcome::Failed {
                    message: "Wallpaper renderer service stopped before presenting.".into(),
                    rollback: true,
                };
            }
            let deadline =
                *handoff_deadline.get_or_insert_with(|| Instant::now() + restart_handoff);
            if Instant::now() >= deadline {
                return WaitOutcome::Failed {
                    message: "Wallpaper renderer service stopped before presenting.".into(),
                    rollback: true,
                };
            }
        } else {
            handoff_deadline = None;
            let now = Instant::now();
            if acknowledged.is_none()
                && ((!supervisor_busy && now >= ack_deadline) || now >= busy_ack_deadline)
            {
                return WaitOutcome::Failed {
                    message: "Wallpaper renderer did not respond to reload.".into(),
                    rollback: true,
                };
            }
        }
        std::thread::sleep(RELOAD_POLL);
    }
}

fn verify_target_presented(
    status: &SupervisorStatus,
    output: &Output,
    wallpaper: &str,
) -> Result<()> {
    let applied = status
        .presented
        .get_exact(output)
        .is_some_and(|a| a.wallpaper_id == wallpaper)
        && status.fallbacks.get_exact(output).is_none();
    anyhow::ensure!(
        applied,
        "Wallpaper was not applied to {} (display disconnected or rejected by launcher).",
        output.label()
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn apply_with<B, F, W, C, R, A>(
    config_path: &Path,
    output: &Output,
    wallpaper: &str,
    request_id: &str,
    mut read_before: B,
    mut write_request: W,
    mut clear_request: C,
    mut reload_service: F,
    read_status: R,
    alive: A,
    ack_timeout: Duration,
    restart_handoff: Duration,
) -> Result<()>
where
    B: FnMut() -> Option<SupervisorStatus>,
    W: FnMut(&str) -> Result<()>,
    C: FnMut(&str),
    F: FnMut() -> Result<()>,
    R: FnMut() -> Option<SupervisorStatus>,
    A: FnMut(ProcessId) -> bool,
{
    let lock = crate::library::lock_config(config_path)?;
    let before = read_before();
    let undo = crate::library::save_assignment_locked(&lock, config_path, output, wallpaper)?;
    let rollback = || {
        if let Err(e) = crate::library::restore_assignment_locked(&lock, config_path, &undo) {
            log::warn!("Cannot restore previous assignment after apply failure: {e:#}");
        }
    };
    if before.is_some()
        && let Err(e) = write_request(request_id)
    {
        rollback();
        return Err(e);
    }
    if let Err(e) = reload_service() {
        if before.is_some() {
            clear_request(request_id);
        }
        rollback();
        return Err(e);
    }
    if let Some(before) = before {
        let outcome = wait_for_supervisor(
            &before,
            request_id,
            ack_timeout,
            restart_handoff,
            read_status,
            alive,
        );
        clear_request(request_id);
        match outcome {
            WaitOutcome::Presented(status) => {
                if let Err(e) = verify_target_presented(&status, output, wallpaper) {
                    rollback();
                    return Err(e);
                }
            }
            WaitOutcome::Failed {
                message,
                rollback: should_rollback,
            } => {
                if should_rollback {
                    rollback();
                }
                anyhow::bail!("{message}");
            }
        }
    }
    Ok(())
}

pub trait ApplyBackend {
    fn apply(&self, output: &Output, wallpaper: &str) -> Result<()>;
}
pub struct Platform;
impl ApplyBackend for Platform {
    fn apply(&self, output: &Output, wallpaper: &str) -> Result<()> {
        anyhow::ensure!(
            cfg!(target_os = "linux"),
            "Apply is currently supported on Linux only"
        );
        let path = crate::safety::verify(wallpaper)?;
        crate::library::check_runnable(&path)?;
        let config_path = crate::library::config_path();
        let request_id = crate::renderer::new_request_id();
        apply_with(
            &config_path,
            output,
            wallpaper,
            &request_id,
            crate::renderer::read_live_supervisor_status,
            crate::renderer::write_apply_request,
            crate::renderer::clear_apply_request_if,
            || {
                // Reload swaps renderers without a bare-background gap; units without
                // ExecReload, or not running, are restarted instead.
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
            crate::renderer::read_supervisor_status,
            crate::renderer::process_alive,
            ACK_TIMEOUT,
            RESTART_HANDOFF,
        )
    }
}
pub fn outputs() -> Vec<Output> {
    discover().unwrap_or_default()
}
/// The enabled outputs, or None when neither Wayland nor niri could be queried.
pub fn discover() -> Option<Vec<Output>> {
    let niri = niri_outputs();
    #[cfg(target_os = "linux")]
    let wayland = wayland::discover().ok();
    #[cfg(not(target_os = "linux"))]
    let wayland: Option<Vec<Output>> = None;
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
mod wayland {
    use super::*;
    use std::collections::BTreeMap;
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
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
                && interface == "wl_output"
                && version >= 4
            {
                state.outputs.insert(name, Output::default());
                registry.bind::<wl_output::WlOutput, _, _>(name, 4, q, name);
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
            let out = state.outputs.get_mut(id).unwrap();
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
    pub fn discover() -> Result<Vec<Output>> {
        let conn = Connection::connect_to_env()?;
        let mut queue = conn.new_event_queue();
        conn.display().get_registry(&queue.handle(), ());
        let mut state = State::default();
        queue.roundtrip(&mut state)?;
        queue.roundtrip(&mut state)?;
        Ok(state
            .outputs
            .into_values()
            .filter(|o| !o.name.is_empty() && o.width > 0)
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
            &before,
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
        );
        assert_eq!(
            outcome,
            WaitOutcome::Failed {
                message: "exit status: 1".into(),
                rollback: true,
            }
        );

        // R6: Restart handoff survives old PID exiting before new supervisor publishes Starting.
        let mut step = 0;
        let outcome = wait_for_supervisor(
            &before,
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
        );
        assert!(matches!(outcome, WaitOutcome::Presented(_)));

        // R7: Once acknowledged, supervisor owns the deadline beyond ack_timeout.
        let mut step = 0;
        let outcome = wait_for_supervisor(
            &before,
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
        );
        assert!(matches!(outcome, WaitOutcome::Presented(_)));

        // Supervisor dying after acknowledging request_id fails and rolls back even if a new
        // process immediately starts with request_id: None.
        let mut step = 0;
        let outcome = wait_for_supervisor(
            &before,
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
        );
        assert!(matches!(
            outcome,
            WaitOutcome::Failed { rollback: true, .. }
        ));
    }

    #[test]
    fn apply_with_rolls_back_on_service_error_and_omitted_or_fallback_target() {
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

        // R4 + R3: systemctl error rolls back first Apply by deleting assignments.json.
        let err = apply_with(
            &path,
            &target,
            "222",
            "req-cmd-fail",
            || Some(before.clone()),
            |_| Ok(()),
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

        // R2: Disconnected target omitted from presented config triggers error and rollback.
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
            &target,
            "222",
            "req-omitted",
            || Some(before.clone()),
            |_| Ok(()),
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

        // R2: Fallback on target display triggers error and rollback even if ID matched.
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
            &target,
            "222",
            "req-fallback",
            || Some(before.clone()),
            |_| Ok(()),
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
}
