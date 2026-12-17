//! The Live audio dialog: what the running wallpaper's sound is doing now.
use super::playback::open_playback_dialog;
use super::{WARN_FG, muted};
use crate::AudioProbeFn;
use gpui::{prelude::*, *};
use gpui_component::{
    StyledExt,
    button::{Button, ButtonVariant},
    dialog::DialogButtonProps,
    divider::Divider,
    label::Label,
    v_flex,
};
use std::{cell::RefCell, rc::Rc, sync::Arc};
use wpe_gallery::renderer::audio::{Flags, Level, Output, RendererAudio, Status};

#[derive(Default)]
struct Check {
    running: bool,
    status: Option<Status>,
}

/// Runs the probe off the UI thread; a check already running is not repeated.
fn check(probe: &Arc<AudioProbeFn>, state: &Rc<RefCell<Check>>, window: &mut Window, cx: &mut App) {
    if std::mem::replace(&mut state.borrow_mut().running, true) {
        return;
    }
    let probe = probe.clone();
    let job = cx.background_executor().spawn(async move { probe() });
    let state = state.clone();
    window
        .spawn(cx, async move |cx| {
            let status = job.await;
            *state.borrow_mut() = Check {
                running: false,
                status: Some(status),
            };
            _ = cx.update(|window, _| window.refresh());
        })
        .detach();
    window.refresh();
}

/// One line per audio output: device, system volume, mute and level.
fn output_details(output: &Output) -> String {
    let volume = match output.volume.as_slice() {
        [] => None,
        [first, rest @ ..] if rest.iter().all(|v| v == first) => Some(format!("{first}%")),
        all => Some(
            all.iter()
                .map(|v| format!("{v}%"))
                .collect::<Vec<_>>()
                .join(" / "),
        ),
    };
    let mut parts = vec![format!("Output: {}", output.sink)];
    parts.extend(volume.map(|volume| format!("System volume {volume}")));
    if output.muted {
        parts.push("Muted in the system mixer".into());
    }
    parts.push(
        if output.paused {
            "Paused"
        } else {
            match output.level {
                Level::Sound => "Sound now",
                Level::Silent => "Silent now",
                Level::NotChecked => "Sound not checked",
            }
        }
        .into(),
    );
    parts.join(" · ")
}

/// Names the renderers while one replaces the other.
fn heading(index: usize, count: usize) -> Option<&'static str> {
    (count > 1).then_some(if index + 1 < count {
        "Previous renderer, closing"
    } else {
        "New renderer"
    })
}

/// The saved settings the running renderer started with.
fn started_with(flags: Flags) -> String {
    let mut parts = Vec::new();
    if flags.silent {
        // Other apps' sound does not matter while the wallpaper is muted.
        parts.push("sound off".to_string());
    } else {
        parts.extend(flags.volume.map(|volume| format!("volume {volume}%")));
        parts.push(
            if flags.automute {
                "mute while other apps have audio"
            } else {
                "keep sound with other apps"
            }
            .into(),
        );
    }
    if !flags.audio_processing {
        parts.push("audio processing off".into());
    }
    format!("Started with: {}", parts.join(", "))
}

fn renderer_section(index: usize, count: usize, renderer: &RendererAudio) -> Div {
    v_flex()
        .gap_2()
        .debug_selector(move || format!("live-audio-renderer-{index}"))
        .when_some(heading(index, count), |body, heading| {
            body.child(Label::new(heading).text_xs().font_semibold())
        })
        .child(Label::new(renderer.summary.message()).text_sm())
        .children(renderer.outputs.iter().map(|output| {
            v_flex()
                .gap_0p5()
                .child(Label::new(output.label.clone()).text_xs().font_semibold())
                .child(muted(output_details(output)).text_xs())
        }))
        .children(
            renderer
                .captures
                .iter()
                .map(|source| muted(format!("Reacts to: {source}")).text_xs()),
        )
        .child(muted(started_with(renderer.started_with)).text_xs())
}

/// Opens Live audio over the current dialog and checks right away.
pub(super) fn open_live_audio(probe: Arc<AudioProbeFn>, window: &mut Window, cx: &mut App) {
    let state = Rc::new(RefCell::new(Check::default()));
    check(&probe, &state, window, cx);
    open_playback_dialog("Live audio", window, cx, move |dialog, _, _| {
        let current = state.borrow();
        let body: AnyElement = match &current.status {
            None => div()
                .debug_selector(|| "live-audio-checking".into())
                .child(muted("Checking…"))
                .into_any_element(),
            Some(Status::Ready { renderers }) => {
                let count = renderers.len();
                v_flex()
                    .gap_3()
                    .children(renderers.iter().enumerate().flat_map(|(index, renderer)| {
                        [
                            (index > 0).then(|| Divider::horizontal().into_any_element()),
                            Some(renderer_section(index, count, renderer).into_any_element()),
                        ]
                        .into_iter()
                        .flatten()
                    }))
                    .into_any_element()
            }
            Some(status) => {
                let kind = status.kind();
                let detail = match status {
                    Status::ServerUnavailable { detail } => Some(detail.clone()),
                    _ => None,
                };
                v_flex()
                    .gap_1()
                    .debug_selector(move || format!("live-audio-{kind}"))
                    .child(
                        Label::new(status.message().unwrap_or_default())
                            .text_sm()
                            .text_color(rgb(WARN_FG)),
                    )
                    .when_some(detail, |body, detail| body.child(muted(detail).text_xs()))
                    .into_any_element()
            }
        };
        let running = current.running;
        let refresh_probe = probe.clone();
        let refresh_state = state.clone();
        dialog
            .width(px(488.))
            .footer(move |_, cancel, window, cx| {
                let probe = refresh_probe.clone();
                let state = refresh_state.clone();
                // Stays enabled while checking: a disabled button drops focus
                // out of the dialog. `check` ignores repeats.
                let refresh = Button::new("live-audio-refresh")
                    .label(if running {
                        "Checking…"
                    } else {
                        "Check again"
                    })
                    .on_click(move |_, window, cx| check(&probe, &state, window, cx));
                let refresh = div()
                    .debug_selector(|| "live-audio-refresh".into())
                    .child(refresh);
                vec![refresh.into_any_element(), cancel(window, cx)]
            })
            .button_props(
                DialogButtonProps::default()
                    .cancel_text("Close")
                    .cancel_variant(ButtonVariant::Primary),
            )
            .child(body)
    });
}

#[cfg(test)]
mod tests {
    // Not a glob: gpui's prelude would shadow `#[test]`.
    use super::{Flags, Level, Output, heading, output_details, started_with};

    fn output(volume: Vec<u32>, muted: bool, paused: bool, level: Level) -> Output {
        Output {
            label: "Scene sound (all displays)".into(),
            sink: "Speakers".into(),
            volume,
            muted,
            paused,
            level,
        }
    }

    #[test]
    fn output_lines_name_device_volume_and_state() {
        let line =
            |volume, muted, paused, level| output_details(&output(volume, muted, paused, level));
        assert_eq!(
            line(vec![50, 50], false, false, Level::Sound),
            "Output: Speakers · System volume 50% · Sound now"
        );
        assert_eq!(
            line(vec![40, 60], true, false, Level::Silent),
            "Output: Speakers · System volume 40% / 60% · Muted in the system mixer · Silent now"
        );
        assert_eq!(
            line(vec![100], false, true, Level::NotChecked),
            "Output: Speakers · System volume 100% · Paused"
        );
        assert_eq!(
            line(Vec::new(), false, false, Level::NotChecked),
            "Output: Speakers · Sound not checked"
        );
    }

    #[test]
    fn switching_renderers_are_told_apart() {
        assert_eq!(heading(0, 1), None);
        assert_eq!(heading(0, 2), Some("Previous renderer, closing"));
        assert_eq!(heading(1, 2), Some("New renderer"));
    }

    #[test]
    fn started_with_reflects_the_command_line() {
        let flags = |silent, automute, volume, audio_processing| Flags {
            silent,
            automute,
            volume,
            audio_processing,
        };
        assert_eq!(
            started_with(flags(false, true, Some(50), true)),
            "Started with: volume 50%, mute while other apps have audio"
        );
        assert_eq!(
            started_with(flags(false, false, None, false)),
            "Started with: keep sound with other apps, audio processing off"
        );
        assert_eq!(
            started_with(flags(true, true, None, true)),
            "Started with: sound off"
        );
    }
}
