use super::dialogs::tab_within;
use super::{
    PEARL, WARN_FG,
    focus_scroll::{FocusScroll, FocusTarget},
    muted,
};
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
    v_flex,
};
use std::{cell::RefCell, rc::Rc};
use wpe_gallery::renderer::playback::{Settings, VideoDecoding, parse_ignored_apps};

fn row(title: &'static str, hint: &'static str, control: impl IntoElement) -> Div {
    h_flex()
        .debug_selector(move || format!("row-{title}"))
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
        .focus_target(format!("playback/{title}"))
}

fn choice<T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: &[(&'static str, T)],
    draft: &Rc<RefCell<Settings>>,
    field: fn(&mut Settings) -> &mut T,
    enabled: bool,
) -> Div {
    let selected = *field(&mut draft.borrow_mut());
    choice_showing(id, options, draft, field, enabled, selected)
}

/// A choice that shows `selected`, such as a value another setting forces,
/// instead of the draft's own value.
fn choice_showing<T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: &[(&'static str, T)],
    draft: &Rc<RefCell<Settings>>,
    field: fn(&mut Settings) -> &mut T,
    enabled: bool,
    selected: T,
) -> Div {
    h_flex()
        .gap_1()
        .children(options.iter().enumerate().map(|(index, &(label, value))| {
            let draft = draft.clone();
            Button::new((id, index))
                .debug_selector(move || format!("{id}-{index}"))
                .small()
                .label(label)
                .selected(value == selected)
                .when(value == selected, |button| button.primary())
                .disabled(!enabled)
                .on_click(move |_, window, _| {
                    *field(&mut draft.borrow_mut()) = value;
                    window.refresh();
                })
        }))
}

/// Opens a dialog that keeps Tab inside it. Over another dialog, closing it
/// returns focus to the control that opened it.
pub(super) fn open_playback_dialog(
    title: &'static str,
    window: &mut Window,
    cx: &mut App,
    build: impl Fn(Dialog, &mut Window, &mut App) -> Dialog + 'static,
) {
    let dialog_keys = Rc::new(RefCell::new(None));
    let close_guard = dialog_keys.clone();
    let dialog_focus = Rc::new(RefCell::new(None::<FocusHandle>));
    let initial_focus = dialog_focus.clone();
    // Kit restores focus only when the last dialog closes.
    let opener = window
        .has_active_dialog(cx)
        .then(|| window.focused(cx))
        .flatten();
    window.open_dialog(cx, move |dialog, window, cx| {
        let root_focused = initial_focus
            .borrow()
            .as_ref()
            .is_some_and(|focus| focus.is_focused(window));
        let dialog = dialog
            .title(title)
            .when(root_focused, |dialog| dialog.border_color(rgb(PEARL)));
        let close_guard = close_guard.clone();
        let opener = opener.clone();
        build(dialog, window, cx).on_close(move |_, window, cx| {
            close_guard.borrow_mut().take();
            if let Some(opener) = opener.clone() {
                // After Kit focuses the dialog below.
                window.defer(cx, move |window, _| opener.focus(window));
            }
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
                open_playback_dialog("Wallpaper playback", window, cx, move |dialog, _, _| {
                    dialog.alert().child(muted(message.clone()))
                });
                return;
            }
        };

        let draft = Rc::new(RefCell::new(original.clone()));
        let scroll = FocusScroll::new("playback-options");
        let error = Rc::new(RefCell::new(None::<String>));
        let support = Rc::new(RefCell::new(None));
        let probe_state = support.clone();
        let probe = self.env.playback_probe.clone();
        #[cfg(target_os = "linux")]
        let audio_probe = self.env.audio_probe.clone();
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
        let ignored = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("mpv, org.mozilla.firefox")
                .default_value(original.ignored_fullscreen_apps.join(", "))
        });
        open_playback_dialog(
            "Wallpaper playback",
            window,
            cx,
            move |dialog, window, cx| {
                scroll.follow(window, cx);
                let probe = support.borrow();
                let ready = probe.is_some();
                let capabilities = probe
                    .as_ref()
                    .and_then(|result| result.as_ref().ok())
                    .copied()
                    .unwrap_or_default();
                let ignore_enabled =
                    capabilities.ignore_app && draft.borrow().pauses_for_fullscreen(capabilities);
                // The volume field is read on each render, so typing refreshes this.
                let audible = capabilities.volume
                    && volume
                        .read(cx)
                        .value()
                        .trim()
                        .parse::<u8>()
                        .is_ok_and(|volume| volume > 0);
                // Kit's disabled inputs retain their tab stops.
                fps.read(cx).focus_handle(cx).tab_stop(capabilities.fps);
                volume
                    .read(cx)
                    .focus_handle(cx)
                    .tab_stop(capabilities.volume);
                ignored.read(cx).focus_handle(cx).tab_stop(ignore_enabled);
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
                let decoding_field = row(
                    "Video decoding",
                    hint(
                        capabilities.hwdec,
                        "Video wallpapers only. Software uses more CPU.",
                    ),
                    choice(
                        "video-decoding",
                        &[
                            ("Automatic", VideoDecoding::Auto),
                            ("NVIDIA", VideoDecoding::NvdecCopy),
                            ("Software", VideoDecoding::Software),
                        ],
                        &draft,
                        |s| &mut s.video_decoding,
                        capabilities.hwdec,
                    ),
                );
                let fullscreen_field = row(
                    "Fullscreen apps",
                    hint(
                        capabilities.fullscreen,
                        "Pause for active fullscreen apps on supported compositors.",
                    ),
                    choice(
                        "fullscreen-pause",
                        &[("Pause", false), ("Keep playing", true)],
                        &draft,
                        |s| &mut s.keep_playing_fullscreen,
                        capabilities.fullscreen,
                    ),
                );
                let ignored_field = v_flex()
                .gap_1()
                .child(Label::new("Ignore fullscreen apps").text_sm().font_semibold())
                .child(
                    muted(if !capabilities.ignore_app {
                        "Unavailable with this renderer."
                    } else if !ignore_enabled {
                        "Unused while fullscreen apps keep playing."
                    } else {
                        "Comma-separated app IDs. Matches part of an ID, ignoring case. The gallery is always ignored."
                    })
                    .text_xs(),
                )
                .child(
                    h_flex().child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .debug_selector(|| "playback-ignore-input".into())
                            .child(Input::new(&ignored).small().disabled(!ignore_enabled)),
                    ),
                )
                .focus_target("playback/Ignore fullscreen apps");
                let particles_field = row(
                    "Scene particles",
                    hint(
                        capabilities.particles,
                        "Hide particles to reduce scene work.",
                    ),
                    choice(
                        "scene-particles",
                        &[("Show", false), ("Hide", true)],
                        &draft,
                        |s| &mut s.disable_particles,
                        capabilities.particles,
                    ),
                );
                let pointer_field = row(
                    "Pointer interaction",
                    hint(
                        capabilities.pointer(),
                        "Off stops wallpapers reacting to the pointer and clicks. Effects that follow it settle in a corner.",
                    ),
                    choice(
                        "pointer-interaction",
                        &[("On", false), ("Off", true)],
                        &draft,
                        |s| &mut s.disable_mouse,
                        capabilities.pointer(),
                    ),
                );
                // The renderer would feed parallax a fixed corner position, so
                // the row shows the forced Off and keeps the saved choice.
                let pointer_off = draft.borrow().pointer_off(capabilities);
                let parallax_field = row(
                    "Parallax",
                    if !capabilities.parallax {
                        "Unavailable with this renderer."
                    } else if pointer_off {
                        "Off while Pointer interaction is off."
                    } else {
                        "Off stops scenes shifting with the pointer."
                    },
                    choice_showing(
                        "scene-parallax",
                        &[("On", false), ("Off", true)],
                        &draft,
                        |s| &mut s.disable_parallax,
                        capabilities.parallax && !pointer_off,
                        pointer_off || draft.borrow().disable_parallax,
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
                let automute_field = row(
                    "Other apps’ sound",
                    if !capabilities.automute || !capabilities.volume {
                        "Unavailable with this renderer."
                    } else if !audible {
                        "Applies when Scene and video volume is above 0."
                    } else {
                        "Mute while another app has an audio stream open, even a paused or muted one."
                    },
                    choice(
                        "other-apps-sound",
                        &[("Mute", false), ("Keep sound", true)],
                        &draft,
                        |s| &mut s.keep_sound_with_other_audio,
                        capabilities.automute && audible,
                    ),
                );
                // The key context goes on a wrapper: the row's own is its focus target.
                let audio_field = div().key_context("PlaybackAudioProcessing").child(row(
                    "Audio processing",
                    hint(
                        capabilities.audio_processing,
                        "Reacts to the renderer’s automatic audio source.",
                    ),
                    choice(
                        "audio-processing",
                        &[("Default", false), ("Off", true)],
                        &draft,
                        |s| &mut s.disable_audio_processing,
                        capabilities.audio_processing,
                    ),
                ));
                #[cfg(target_os = "linux")]
                let live_field = {
                    let probe = audio_probe.clone();
                    div().key_context("PlaybackLiveAudio").child(row(
                        "Live audio",
                        "See whether the wallpaper is playing sound, and why not.",
                        Button::new("playback-live-audio")
                            .small()
                            .label("Check live audio…")
                            .on_click(move |_, window, cx| {
                                super::audio::open_live_audio(probe.clone(), window, cx)
                            }),
                    ))
                };
                #[cfg(not(target_os = "linux"))]
                let live_field = div();
                let reset_draft = draft.clone();
                let reset_fps = fps.clone();
                let reset_volume = volume.clone();
                let reset_ignored = ignored.clone();
                let reset_error = error.clone();
                let save_draft = draft.clone();
                let save_error = error.clone();
                let save_fps = fps.clone();
                let save_volume = volume.clone();
                let save_ignored = ignored.clone();
                let path = path.clone();
                let original = original.clone();
                let height = window.viewport_size().height;
                let compact = height < px(640.);
                // Room for the probe status line, an error of up to two lines and
                // the Live audio row.
                let status_space = px(32.) * usize::from(probe_status.is_some())
                    + px(56.) * usize::from(error.borrow().is_some())
                    + px(56.) * usize::from(cfg!(target_os = "linux"));

                dialog.width(px(488.))
                .when(compact, |dialog| dialog.margin_top(px(12.)))
                .confirm()
                .button_props(DialogButtonProps::default().ok_text("Save settings").cancel_text("Cancel"))
                .footer(move |ok, cancel, window, cx| {
                    let reset_draft = reset_draft.clone();
                    let reset_fps = reset_fps.clone();
                    let reset_volume = reset_volume.clone();
                    let reset_ignored = reset_ignored.clone();
                    let reset_error = reset_error.clone();
                    let defaults = Button::new("playback-defaults").label("Restore defaults")
                        .on_click(move |_, window, cx| {
                            *reset_draft.borrow_mut() = Settings::default();
                            reset_fps.update(cx, |input, cx| input.set_value("", window, cx));
                            reset_volume.update(cx, |input, cx| input.set_value("0", window, cx));
                            reset_ignored.update(cx, |input, cx| input.set_value("", window, cx));
                            *reset_error.borrow_mut() = None;
                            window.refresh();
                        });
                    let save = div().debug_selector(|| "playback-save".into()).child(ok(window, cx));
                    vec![defaults.into_any_element(), cancel(window, cx), save.into_any_element()]
                })
                .child(
                    v_flex().gap_3()
                        .child(muted("For all displays, on the next Apply or renderer start."))
                        .when_some(probe_status, |body, message| body.child(muted(message)))
                        .child(
                            scroll.area("playback-options", v_flex().gap_3()
                                .when(compact, |options| options.gap_2())
                                .child(fps_field)
                                .child(decoding_field)
                                .child(particles_field)
                                .child(pointer_field)
                                .child(parallax_field)
                                .child(fullscreen_field)
                                .child(ignored_field)
                                .child(Divider::horizontal())
                                .child(volume_field)
                                .child(automute_field)
                                .child(audio_field))
                                .debug_selector(|| "playback-options".into())
                                .max_h(if compact { height - px(280.) - status_space } else { height * 0.72 - px(135.) - status_space }),
                        )
                        // Outside the scrolling options so it is always in view.
                        .child(live_field)
                        .child(muted("Live pause, resume and stop, battery and focus pause rules, and audio source selection are unavailable with this renderer.").text_xs())
                        .when_some(error.borrow().clone(), |body, message| {
                            body.child(Label::new(message).text_sm().text_color(rgb(WARN_FG)))
                        }),
                )
                .on_ok(move |_, window, cx| {
                    let result = (|| -> anyhow::Result<()> {
                        anyhow::ensure!(ready, "Checking renderer options…");
                        let mut settings = save_draft.borrow().clone();
                        let fps = save_fps.read(cx).value();
                        settings.fps = if fps.trim().is_empty() { None } else {
                            Some(fps.trim().parse().map_err(|_| anyhow::anyhow!("Enter a frame limit from 1 to 1000, or leave it blank."))?)
                        };
                        settings.volume = save_volume.read(cx).value().trim().parse().map_err(|_| anyhow::anyhow!("Enter a wallpaper volume from 0 to 100."))?;
                        settings.ignored_fullscreen_apps = parse_ignored_apps(&save_ignored.read(cx).value())?;
                        anyhow::ensure!(settings.unavailable(capabilities).is_empty(), "Some saved options are unavailable. Restore defaults to clear them.");
                        settings.save(&path, original.clone())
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
            },
        );
    }
}
