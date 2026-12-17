use crate::{Gallery, Verification};
use anyhow::{Context as _, Result, ensure};
use gpui::*;
use std::{path::PathBuf, time::Instant};
use wpe_gallery::{
    automation::{self, Action, Rotation, Settings},
    backend, properties, renderer,
};

pub(crate) const STOPPING: &str = "Stopping automation…";

type ManualApply = Box<dyn FnOnce() -> Result<Vec<backend::Output>> + Send>;
type ManualChange = (ManualApply, Option<(String, bool)>);

#[derive(Default)]
pub(crate) struct Automation {
    session: Option<Session>,
    timer: Option<Task<()>>,
    pub(crate) in_flight: bool,
    pub(crate) pending_manual: Option<ManualChange>,
}

struct Session {
    rotation: Rotation,
    targets: Option<backend::RotationTargets>,
    revision: backend::AssignmentRevision,
    permit: renderer::ApplyPermit,
    focused_app: Option<String>,
}

pub(crate) fn display_names(outputs: &[backend::Output]) -> String {
    outputs
        .iter()
        .map(backend::Output::label)
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn niri_socket() -> Option<PathBuf> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    std::env::var_os("NIRI_SOCKET")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

impl Gallery {
    pub(crate) fn automation_running(&self) -> bool {
        self.automation.session.is_some()
    }

    pub(crate) fn manual_change_busy(&self) -> bool {
        self.busy && (!self.automation.in_flight || self.automation.pending_manual.is_some())
    }

    pub(crate) fn automation_path(&self) -> PathBuf {
        self.env.assignments_path.with_file_name("playlists.json")
    }

    pub(crate) fn stop_automation(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.automation.session.take() else {
            return;
        };
        // The supervisor sees the permit disappear before worker cleanup.
        drop(session);
        self.automation.timer.take();
        self.status = if self.automation.in_flight {
            STOPPING
        } else {
            "Automation stopped."
        }
        .into();
        cx.notify();
    }

    pub(crate) fn start_automation(&mut self, cx: &mut Context<Self>) -> Result<()> {
        ensure!(
            cfg!(target_os = "linux"),
            "Automation requires Linux Wayland."
        );
        ensure!(!self.busy, "Wait for the current Apply to finish.");
        ensure!(!self.automation_running(), "Automation is already running.");
        ensure!(
            !self.outputs.is_empty(),
            "Connect a Wayland display to start automation."
        );
        let mut settings = Settings::read(&self.automation_path())?;
        let socket = niri_socket().filter(|_| !settings.applications.is_empty());
        let apps_unavailable = socket.is_none() && !settings.applications.is_empty();
        if apps_unavailable {
            settings.applications.clear();
        }
        let (assignments, revision) = backend::assignment_snapshot(&self.env.assignments_path)?;
        let targets = settings
            .playlist()
            .map(|list| self.rotation_targets(list, &assignments))
            .transpose()?;
        ensure!(
            targets.is_some() || !settings.schedules.is_empty() || socket.is_some(),
            if apps_unavailable {
                "Application rules require niri. Select a playlist or add a schedule to start."
            } else {
                "Select a playlist or add a schedule or application rule."
            }
        );
        let permit = renderer::ApplyPermit::new()?;
        self.automation.session = Some(Session {
            rotation: Rotation::new(settings, Instant::now()),
            targets,
            revision,
            permit,
            focused_app: None,
        });
        self.status = if apps_unavailable {
            "Automation running. Application rules require niri."
        } else {
            "Automation running."
        }
        .into();
        cx.notify();

        self.automation.timer = Some(cx.spawn(async move |gallery, cx| {
            loop {
                let observation = if let Some(path) = &socket {
                    let path = path.clone();
                    cx.background_executor()
                        .spawn(async move { automation::focused_app(&path) })
                        .await
                } else {
                    Ok(None)
                };
                let delay = gallery.update(cx, |this, cx| {
                    let session = this.automation.session.as_mut()?;
                    match observation {
                        Ok(app) => session.focused_app = app,
                        Err(error) => {
                            this.fail_automation(error, cx);
                            return None;
                        }
                    }
                    this.poll_automation(false, cx);
                    this.automation
                        .session
                        .as_ref()
                        .map(|session| session.rotation.next_poll(Instant::now()))
                });
                let Ok(Some(delay)) = delay else { break };
                cx.background_executor().timer(delay).await;
            }
        }));
        Ok(())
    }

    fn rotation_targets(
        &self,
        list: &automation::Playlist,
        assignments: &wpe_gallery::library::Config,
    ) -> Result<backend::RotationTargets> {
        ensure!(
            !list.wallpapers.is_empty(),
            "Add wallpapers to the selected playlist."
        );
        ensure!(
            matches!(self.verification, Verification::Ready),
            "Wait for wallpaper verification or reload reviews."
        );
        backend::RotationTargets::capture(
            assignments,
            &self.outputs,
            self.selected_output(),
            list.synchronized,
        )
    }

    fn fail_automation(&mut self, error: anyhow::Error, cx: &mut Context<Self>) {
        self.stop_automation(cx);
        self.status = format!("Automation stopped. {error:#}");
        cx.notify();
    }

    pub(crate) fn next_playlist_wallpaper(&mut self, cx: &mut Context<Self>) {
        let notice = match self.automation.session.as_ref() {
            _ if self.busy => Some("Wait for the current Apply to finish."),
            _ if self.refreshing || matches!(self.verification, Verification::Checking { .. }) => {
                Some("Wait for wallpaper verification to finish.")
            }
            Some(session) if session.rotation.app_holds_profile() => {
                Some("An application rule is holding a display profile.")
            }
            Some(session) if session.targets.is_some() => None,
            _ => Some("Start a playlist to use Next wallpaper."),
        };
        if let Some(notice) = notice {
            self.status = notice.into();
            cx.notify();
        } else {
            self.poll_automation(true, cx);
        }
    }

    pub(crate) fn restore_shortcut_profile(&mut self, cx: &mut Context<Self>) {
        match Settings::read(&self.automation_path()) {
            Ok(settings) => match settings.shortcut_profile {
                Some(name) => self.restore_display_profile(name, cx),
                None => {
                    self.status = "Choose a shortcut profile in Playlists and schedules.".into();
                    cx.notify();
                }
            },
            Err(error) => {
                self.status = format!("{error:#}");
                cx.notify();
            }
        }
    }

    fn poll_automation(&mut self, skip_wait: bool, cx: &mut Context<Self>) {
        if self.busy
            || self.refreshing
            || matches!(self.verification, Verification::Checking { .. })
        {
            return;
        }
        let Some(session) = &mut self.automation.session else {
            return;
        };
        let items = &self.items;
        let statuses = &self.safety;
        let decision = session.rotation.decide(
            Instant::now(),
            automation::local_time(),
            session.focused_app.as_deref(),
            skip_wait,
            |id| {
                items.iter().zip(statuses).any(|(item, status)| {
                    item.id == id && item.unsupported.is_none() && status.allowed
                })
            },
            &mut rand::rng(),
        );
        let action = match decision {
            Ok(Some(action)) => action,
            Ok(None) => return,
            Err(error) => {
                self.fail_automation(error, cx);
                return;
            }
        };

        let automatic = backend::AutomaticApply {
            revision: session.revision,
            permit: session.permit.key(),
        };
        let targets = session.targets.clone();
        let outputs = self.outputs.clone();
        let properties_path = self.env.properties_path.clone();
        let action_label = match &action {
            Action::Wallpaper(id) => items
                .iter()
                .find(|item| item.id == *id)
                .map(|item| item.title.as_str())
                .unwrap_or(id)
                .to_owned(),
            Action::Profile(name) => name.clone(),
        };
        self.busy = true;
        self.automation.in_flight = true;
        self.status = format!("Automation is applying {action_label}…");
        cx.notify();

        let job = cx.background_executor().spawn(async move {
            let result = (|| match &action {
                Action::Wallpaper(id) => {
                    let targets = targets.context("No displays selected for rotation.")?;
                    let properties = properties::read(&properties_path)?;
                    let values = properties.get(id).cloned().unwrap_or_default();
                    backend::Platform.rotate(targets, id, &values, &automatic)
                }
                Action::Profile(name) => {
                    backend::Platform.restore_profile_with(name, &outputs, Some(&automatic))
                }
            })();
            (action, result)
        });
        cx.spawn(async move |this, cx| {
            let (action, result) = job.await;
            _ = this.update(cx, |this, cx| {
                this.finish_automatic_apply(action, action_label, result, cx);
            });
        })
        .detach();
    }

    fn finish_automatic_apply(
        &mut self,
        action: Action,
        label: String,
        result: Result<backend::Applied>,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        self.automation.in_flight = false;
        self.assignments = Self::read_assignments_at(&self.env.assignments_path);
        if let Some((apply, edited)) = self.automation.pending_manual.take() {
            self.run_display_change(apply, edited, cx);
            return;
        }
        if let Some(session) = self.automation.session.as_mut() {
            match result {
                Ok(applied) => {
                    session.revision = applied.revision;
                    session.rotation.confirmed(action, Instant::now());
                    self.status = format!("Applied {label} to {}", display_names(&applied.outputs));
                }
                Err(error) => {
                    if let Action::Wallpaper(id) = action {
                        self.recheck_by_id(&id, cx);
                    }
                    self.fail_automation(error, cx);
                }
            }
        } else if self.status == STOPPING {
            self.status = "Automation stopped.".into();
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::Action;
    use crate::tests::{open_gallery, test_env};
    use gpui::TestAppContext;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[gpui::test]
    fn pending_manual_apply_runs_once_after_automatic_result(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (_, gallery) = open_gallery(cx, Vec::new(), Vec::new(), None, test_env(dir.path()));
        let calls = Arc::new(AtomicUsize::new(0));
        let manual = calls.clone();
        gallery.update(cx, |gallery, cx| {
            gallery.display_mode_draft = Some(Some(wpe_gallery::library::GroupMode::Span));
            gallery.busy = true;
            gallery.automation.in_flight = true;
            gallery.run_display_change(
                move || {
                    manual.fetch_add(1, Ordering::Relaxed);
                    anyhow::bail!("Fixture manual Apply failed")
                },
                None,
                cx,
            );
        });
        cx.run_until_parked();
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        gallery.update(cx, |gallery, cx| {
            gallery.finish_automatic_apply(
                Action::Profile("Fixture".into()),
                "Fixture".into(),
                Err(anyhow::anyhow!("Automatic Apply stopped.")),
                cx,
            );
            assert_eq!(
                gallery.display_mode(),
                Some(wpe_gallery::library::GroupMode::Span)
            );
        });
        cx.run_until_parked();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(
            gallery.read_with(cx, |gallery, _| gallery.status.clone()),
            "Fixture manual Apply failed"
        );
    }
}
