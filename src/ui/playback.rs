use super::dialogs::tab_within;
use super::{PEARL, WARN_FG, muted};
use crate::Gallery;
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Selectable, Sizable, StyledExt, WindowExt,
    button::{Button, ButtonVariants},
    dialog::{Dialog, DialogButtonProps},
    divider::Divider,
    h_flex,
    input::{Input, InputState},
    label::Label,
    scroll::ScrollableElement as _,
    v_flex,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use wpe_gallery::renderer::playback::Settings;

fn row(title: &'static str, hint: &'static str, control: impl IntoElement) -> Div {
    h_flex()
        .justify_between()
        .gap_4()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(Label::new(title).text_sm().font_semibold())
                .child(muted(hint).text_xs()),
        )
        .child(control)
}

fn choice(
    id: &'static str,
    labels: [&'static str; 2],
    draft: &Rc<Cell<Settings>>,
    field: fn(&mut Settings) -> &mut bool,
    enabled: bool,
) -> Div {
    let selected = *field(&mut draft.get());
    h_flex()
        .gap_1()
        .children(labels.into_iter().enumerate().map(|(index, label)| {
            let draft = draft.clone();
            let value = index != 0;
            Button::new((id, index))
                .small()
                .label(label)
                .selected(value == selected)
                .when(value == selected, |button| button.primary())
                .disabled(!enabled)
                .on_click(move |_, window, _| {
                    let mut settings = draft.get();
                    *field(&mut settings) = value;
                    draft.set(settings);
                    window.refresh();
                })
        }))
}

fn open_playback_dialog(
    window: &mut Window,
    cx: &mut App,
    build: impl Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static,
) {
    let dialog_keys = Rc::new(RefCell::new(None));
    let close_guard = dialog_keys.clone();
    let dialog_focus = Rc::new(RefCell::new(None::<FocusHandle>));
    let initial_focus = dialog_focus.clone();
    window.open_dialog(cx, move |dialog, window, cx| {
        let root_focused = initial_focus
            .borrow()
            .as_ref()
            .is_some_and(|focus| focus.is_focused(window));
        let dialog = dialog
            .title("Wallpaper playback")
            .when(root_focused, |dialog| dialog.border_color(rgb(PEARL)));
        let close_guard = close_guard.clone();
        build(dialog, window, cx).on_close(move |_, _, _| {
            close_guard.borrow_mut().take();
        })
    });
    if let Some(focus) = window.focused(cx) {
        *dialog_focus.borrow_mut() = Some(focus.clone());
        *dialog_keys.borrow_mut() = Some(cx.intercept_keystrokes(move |event, window, cx| {
            if !focus.contains_focused(window, cx) {
                return;
            }
            let stroke = &event.keystroke;
            let tab_modifiers = Modifiers {
                shift: stroke.modifiers.shift,
                ..Default::default()
            };
            if stroke.key == "enter" {
                // Focused buttons handle Enter on key up.
                cx.stop_propagation();
            } else if stroke.key == "tab" && stroke.modifiers == tab_modifiers {
                // Keep Tab within the dialog instead of reaching the gallery.
                tab_within(&focus, stroke.modifiers.shift, window, cx);
                cx.stop_propagation();
            }
        }));
    }
}

impl Gallery {
    pub(crate) fn open_playback_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !cfg!(target_os = "linux") {
            return;
        }
        let path = self.env.playback_path.clone();
        let original = match Settings::read(&path) {
            Ok(settings) => settings,
            Err(error) => {
                let message = format!("Cannot read {}: {error:#}", path.display());
                open_playback_dialog(window, cx, move |dialog, _, _| {
                    dialog.alert().child(muted(message.clone()))
                });
                return;
            }
        };

        let draft = Rc::new(Cell::new(original));
        let error = Rc::new(RefCell::new(None::<String>));
        let support = Rc::new(RefCell::new(None));
        let probe_state = support.clone();
        let probe = self.env.playback_probe.clone();
        let job = cx
            .background_executor()
            .spawn(async move { probe().map_err(|e| format!("{e:#}")) });
        cx.spawn_in(window, async move |_, cx| {
            *probe_state.borrow_mut() = Some(job.await);
            _ = cx.update(|window, _| window.refresh());
        })
        .detach();

        let fps = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Inherit")
                .default_value(original.fps.map(|fps| fps.to_string()).unwrap_or_default())
        });
        let volume = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("0")
                .default_value(original.volume.to_string())
        });
        open_playback_dialog(window, cx, move |dialog, window, cx| {
            let probe = support.borrow();
            let ready = probe.is_some();
            let capabilities = probe
                .as_ref()
                .and_then(|result| result.as_ref().ok())
                .copied()
                .unwrap_or_default();
            // Kit's disabled inputs retain their tab stops.
            fps.read(cx).focus_handle(cx).tab_stop(capabilities.fps);
            volume
                .read(cx)
                .focus_handle(cx)
                .tab_stop(capabilities.volume);
            let probe_status = match probe.as_ref() {
                None => Some("Checking renderer options…".into()),
                Some(Err(message)) => Some(message.clone()),
                Some(Ok(_)) => None,
            };
            let hint = |supported, text| {
                if supported {
                    text
                } else {
                    "Unavailable with this renderer."
                }
            };
            let fps_field = row(
                "Frame limit (FPS)",
                hint(capabilities.fps, "Blank uses WPE_FPS, or 30 if unset."),
                div()
                    .w(px(120.))
                    .child(Input::new(&fps).small().disabled(!capabilities.fps)),
            );
            let fullscreen_field = row(
                "Fullscreen apps",
                hint(
                    capabilities.fullscreen,
                    "Pause for active fullscreen apps on supported compositors.",
                ),
                choice(
                    "fullscreen-pause",
                    ["Pause", "Keep playing"],
                    &draft,
                    |s| &mut s.keep_playing_fullscreen,
                    capabilities.fullscreen,
                ),
            );
            let particles_field = row(
                "Scene particles",
                hint(
                    capabilities.particles,
                    "Hide particles to reduce scene work.",
                ),
                choice(
                    "scene-particles",
                    ["Show", "Hide"],
                    &draft,
                    |s| &mut s.disable_particles,
                    capabilities.particles,
                ),
            );
            let volume_field = row(
                "Scene and video volume (%)",
                hint(
                    capabilities.volume,
                    "0 requests mute. Older renderers can still play video sound.",
                ),
                div()
                    .w(px(120.))
                    .child(Input::new(&volume).small().disabled(!capabilities.volume)),
            );
            let audio_field = row(
                "Audio processing",
                hint(
                    capabilities.audio_processing,
                    "Reacts to the renderer’s automatic audio source.",
                ),
                choice(
                    "audio-processing",
                    ["Default", "Off"],
                    &draft,
                    |s| &mut s.disable_audio_processing,
                    capabilities.audio_processing,
                ),
            )
            .key_context("PlaybackAudioProcessing");
            let reset_draft = draft.clone();
            let reset_fps = fps.clone();
            let reset_volume = volume.clone();
            let reset_error = error.clone();
            let save_draft = draft.clone();
            let save_error = error.clone();
            let save_fps = fps.clone();
            let save_volume = volume.clone();
            let path = path.clone();
            let height = window.viewport_size().height;
            let compact = height < px(640.);
            let status_space = if probe_status.is_some() || error.borrow().is_some() {
                px(32.)
            } else {
                px(0.)
            };

            dialog.width(px(488.))
                .when(compact, |dialog| dialog.margin_top(px(12.)))
                .confirm()
                .button_props(DialogButtonProps::default().ok_text("Save settings").cancel_text("Cancel"))
                .footer(move |ok, cancel, window, cx| {
                    let reset_draft = reset_draft.clone();
                    let reset_fps = reset_fps.clone();
                    let reset_volume = reset_volume.clone();
                    let reset_error = reset_error.clone();
                    let defaults = Button::new("playback-defaults").label("Restore defaults")
                        .on_click(move |_, window, cx| {
                            reset_draft.set(Settings::default());
                            reset_fps.update(cx, |input, cx| input.set_value("", window, cx));
                            reset_volume.update(cx, |input, cx| input.set_value("0", window, cx));
                            *reset_error.borrow_mut() = None;
                            window.refresh();
                        });
                    vec![defaults.into_any_element(), cancel(window, cx), ok(window, cx)]
                })
                .child(
                    v_flex().gap_3()
                        .child(muted("For all displays, on the next Apply or renderer start."))
                        .when_some(probe_status, |body, message| body.child(muted(message)))
                        .child(
                            v_flex().id("playback-options").gap_3()
                                .when(compact, |options| options.gap_2())
                                .max_h(if compact { height - px(250.) - status_space } else { height * 0.72 - px(135.) })
                                .overflow_y_scrollbar()
                                .child(fps_field)
                                .child(fullscreen_field)
                                .child(particles_field)
                                .child(Divider::horizontal())
                                .child(volume_field)
                                .child(audio_field),
                        )
                        .child(muted("Live playback, audio source selection and additional pause rules are unavailable.").text_xs())
                        .when_some(error.borrow().clone(), |body, message| {
                            body.child(Label::new(message).text_sm().text_color(rgb(WARN_FG)))
                        }),
                )
                .on_ok(move |_, window, cx| {
                    let result = (|| -> anyhow::Result<()> {
                        anyhow::ensure!(ready, "Checking renderer options…");
                        let mut settings = save_draft.get();
                        let fps = save_fps.read(cx).value();
                        settings.fps = if fps.trim().is_empty() { None } else {
                            Some(fps.trim().parse().map_err(|_| anyhow::anyhow!("Enter a frame limit from 1 to 1000, or leave it blank."))?)
                        };
                        settings.volume = save_volume.read(cx).value().trim().parse().map_err(|_| anyhow::anyhow!("Enter a wallpaper volume from 0 to 100."))?;
                        anyhow::ensure!(settings.unavailable(capabilities).is_empty(), "Some saved options are unavailable. Restore defaults to clear them.");
                        settings.save(&path, original)
                    })();
                    match result {
                        Ok(()) => true,
                        Err(error) => {
                            *save_error.borrow_mut() = Some(format!("{error:#}"));
                            window.refresh();
                            false
                        }
                    }
                })
        });
    }
}
