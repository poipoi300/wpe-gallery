use super::*;
use crate::{inspector::sheet, widgets::*};
use gpui_component::{IconName, StyledExt, h_flex, v_flex};
use serde_json::json;
use wpe_gallery::properties::{self, Kind};

#[derive(Clone, Copy)]
pub enum Channel {
    Zoom,
    Rate,
    Amount(usize),
    Color(usize, usize),
}

fn channels(e: &Editor, index: usize) -> [u8; 3] {
    let def = &e.controls[index];
    let hex =
        properties::color_hex(&e.settings.value(def)).unwrap_or_else(|| "#000000".to_string());
    [1, 3, 5].map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(0))
}

fn swatch([r, g, b]: [u8; 3]) -> Div {
    div()
        .rounded_full()
        .size(px(32.))
        .border_1()
        .border_color(rgba(0xffffff77))
        .bg(rgb(u32::from_be_bytes([0, r, g, b])))
}

impl Gallery {
    pub fn slider(&self, channel: Channel, fraction: f32, color: u32) -> Div {
        let targets = self.gestures.targets.clone();
        let fraction = fraction.clamp(0., 1.);
        h_flex()
            .w_full()
            .relative()
            .h(px(48.))
            .px(px(12.))
            .flex_shrink_0()
            .cursor_pointer()
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(6.))
                    .bg(rgb(0x444947))
                    .rounded_full()
                    .child(
                        div()
                            .w(relative(fraction))
                            .h_full()
                            .rounded_full()
                            .bg(rgb(color)),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(relative(fraction))
                            .ml(px(-11.))
                            .top(px(-8.))
                            .size(px(22.))
                            .rounded_full()
                            .bg(rgb(INK))
                            .border_2()
                            .border_color(rgb(color)),
                    ),
            )
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, _, _| {
                        targets.borrow_mut().push((bounds, channel));
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
    }

    pub fn slide(&mut self, channel: Channel, fraction: f32, cx: &mut Context<Self>) {
        let Some(e) = &mut self.editor else { return };
        let fraction = fraction.clamp(0., 1.);
        match channel {
            Channel::Zoom => {
                let Some(picture) = &e.picture else { return };
                let bounds = self.gestures.viewport.get();
                let size = [bounds.size.width.into(), bounds.size.height.into()];
                let center = [size[0] * 0.5, size[1] * 0.5];
                e.settings.crop = e.settings.crop.transformed(
                    inspector::source_size(picture),
                    size,
                    center,
                    center,
                    1. + 3. * fraction,
                );
            }
            Channel::Rate => e.settings.fps = (1. + 14. * fraction).round() as u8,
            Channel::Amount(index) => {
                let Some(def) = e.controls.get(index) else {
                    return;
                };
                let Kind::Slider { min, max, step } = def.kind else {
                    return;
                };
                let value = if fraction == 1. {
                    max
                } else {
                    (min + (((max - min) * fraction) / step).round() * step).clamp(min, max)
                };
                if (e.settings.value(def).as_f64().unwrap_or_default() as f32) == value {
                    return;
                }
                e.settings.change(def, json!(value));
                self.render_frame(true, cx);
            }
            Channel::Color(index, component) => {
                if index >= e.controls.len() {
                    return;
                }
                let mut rgb = channels(e, index);
                let value = (255. * fraction).round() as u8;
                if rgb[component] == value {
                    return;
                }
                rgb[component] = value;
                self.set_color(index, rgb, cx);
            }
        }
        cx.notify();
    }

    fn set_color(&mut self, index: usize, [r, g, b]: [u8; 3], cx: &mut Context<Self>) {
        if let Some(e) = &mut self.editor
            && let Some(def) = e.controls.get(index)
        {
            e.settings
                .change(def, json!(format!("#{r:02X}{g:02X}{b:02X}")));
            self.render_frame(true, cx);
        }
    }

    fn property(&self, e: &Editor, index: usize, cx: &mut Context<Self>) -> Div {
        let def = &e.controls[index];
        let value = e.settings.value(def);
        let mut header = h_flex().w_full().gap(px(9.)).min_h(px(44.)).child(
            label(def.label.clone(), 16.)
                .flex_1()
                .min_w_0()
                .whitespace_normal(),
        );
        let edited = e.settings.properties.contains_key(&def.key);
        if edited {
            header = header.child(
                tool(("reset", index), IconName::Undo2)
                    .text_color(rgb(TINT))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if let Some(e) = &mut this.editor
                            && let Some(def) = e.controls.get(index)
                        {
                            e.settings.properties.remove(&def.key);
                            this.render_frame(true, cx);
                        }
                    })),
            );
        }
        let row = v_flex()
            .w_full()
            .flex_shrink_0()
            .border_b_1()
            .border_color(rgb(EDGE))
            .py(px(5.));
        match &def.kind {
            Kind::Slider { min, max, .. } => {
                let number = value.as_f64().unwrap_or_default() as f32;
                let caption = format!("{number:.3}");
                row.child(
                    header.child(
                        label(
                            caption
                                .trim_end_matches('0')
                                .trim_end_matches('.')
                                .to_owned(),
                            15.,
                        )
                        .font_semibold()
                        .text_color(rgb(PEARL)),
                    ),
                )
                .child(self.slider(
                    Channel::Amount(index),
                    (number - min) / (max - min),
                    TINT,
                ))
            }
            Kind::Boolean => {
                let on = value.as_bool().unwrap_or_default();
                let toggle = switch(on);
                row.child(
                    header
                        .id(("toggle", index))
                        .min_h(px(51.))
                        .cursor_pointer()
                        .child(toggle)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(e) = &mut this.editor
                                && let Some(def) = e.controls.get(index)
                            {
                                e.settings.change(def, json!(!on));
                                this.render_frame(true, cx);
                            }
                        })),
                )
            }
            Kind::Color => row.child(
                header
                    .id(("color", index))
                    .min_h(px(51.))
                    .cursor_pointer()
                    .child(swatch(channels(e, index)))
                    .child(icon(IconName::ChevronRight, 17.).text_color(rgb(MUTED)))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.show(Some(Sheet::Color(index)), cx)),
                    ),
            ),
            Kind::Choice(options) => {
                let caption = options
                    .iter()
                    .find(|(option, _)| value.as_str() == Some(option.as_str()))
                    .map(|(_, name)| name.clone())
                    .unwrap_or_default();
                row.child(
                    header
                        .id(("combo", index))
                        .min_h(px(51.))
                        .cursor_pointer()
                        .child(
                            label(caption, 15.)
                                .max_w(relative(0.43))
                                .text_color(rgb(PEARL))
                                .truncate(),
                        )
                        .child(icon(IconName::ChevronRight, 17.).text_color(rgb(MUTED)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.show(Some(Sheet::Choice(index)), cx)
                        })),
                )
            }
            Kind::File => row,
        }
    }

    fn palette(&self, e: &Editor, index: usize, cx: &mut Context<Self>) -> Div {
        let [r, g, b] = channels(e, index);
        let mut body = v_flex()
            .w_full()
            .flex_shrink_0()
            .child(
                h_flex()
                    .w_full()
                    .h(px(58.))
                    .gap(px(12.))
                    .child(swatch([r, g, b]))
                    .child(
                        label(format!("#{r:02X}{g:02X}{b:02X}"), 17.)
                            .pl(px(10.))
                            .flex_1()
                            .font_semibold(),
                    )
                    .child(
                        button("reset-color")
                            .text_color(rgb(TINT))
                            .child("Reset")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(e) = &mut this.editor
                                    && let Some(def) = e.controls.get(index)
                                {
                                    e.settings.properties.remove(&def.key);
                                    this.render_frame(true, cx);
                                }
                            })),
                    ),
            )
            .child(
                h_flex().w_full().justify_between().flex_wrap().children(
                    [
                        [251, 240, 213],
                        [255, 184, 47],
                        [255, 82, 99],
                        [180, 108, 254],
                        [57, 165, 255],
                        [73, 221, 181],
                        [17, 25, 35],
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(i, color)| {
                        button(("swatch", i)).p_0().child(swatch(color)).on_click(
                            cx.listener(move |this, _, _, cx| this.set_color(index, color, cx)),
                        )
                    }),
                ),
            );
        for (component, (name, value, tint)) in [
            ("Red", r, 0xe08e82),
            ("Green", g, 0x8ddeab),
            ("Blue", b, 0x89b4ef),
        ]
        .into_iter()
        .enumerate()
        {
            body = body
                .child(
                    h_flex()
                        .mt(px(7.))
                        .justify_between()
                        .child(label(name, 15.))
                        .child(label(value.to_string(), 15.).font_semibold()),
                )
                .child(self.slider(Channel::Color(index, component), value as f32 / 255., tint));
        }
        body
    }

    fn choices(&self, e: &Editor, index: usize, cx: &mut Context<Self>) -> Div {
        let def = &e.controls[index];
        let value = e.settings.value(def);
        let Kind::Choice(options) = &def.kind else {
            return div();
        };
        v_flex()
            .w_full()
            .flex_shrink_0()
            .children(
                options
                    .iter()
                    .cloned()
                    .enumerate()
                    .map(|(i, (key, caption))| {
                        let selected = value.as_str() == Some(key.as_str());
                        button(("choose", i))
                            .h(px(56.))
                            .justify_between()
                            .child(label(caption, 16.).truncate().flex_1())
                            .when(selected, |b| {
                                b.bg(rgb(0x34453b)).child(icon(IconName::Check, 21.))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(e) = &mut this.editor
                                    && let Some(def) = e.controls.get(index)
                                {
                                    e.settings.change(def, json!(key));
                                    this.show(Some(Sheet::Adjust), cx);
                                    this.render_frame(false, cx);
                                }
                            }))
                    }),
            )
    }

    pub fn sheet_height(e: &Editor, h: f32) -> f32 {
        // Preserve the whole crop above the panel. Short menus leave room
        // for the art, longer panels scroll below a fixed Done action.
        let maximum = (h * 0.54).clamp(245., 540.).min(h);
        let preferred = match e.sheet {
            Some(Sheet::Color(_)) => 438.,
            Some(Sheet::Choice(i)) => match &e.controls[i].kind {
                Kind::Choice(options) => 88. + 56. * options.len() as f32,
                _ => maximum,
            },
            _ => e.controls.iter().fold(251., |sum, def| {
                sum + if matches!(def.kind, Kind::Slider { .. }) {
                    106.
                } else {
                    62.
                }
            }),
        };
        preferred.min(maximum)
    }

    pub fn adjustments(&self, e: &Editor, window: &Window, cx: &mut Context<Self>) -> Div {
        let (title, body) = match e.sheet {
            Some(Sheet::Color(i)) => (e.controls[i].label.clone(), self.palette(e, i, cx)),
            Some(Sheet::Choice(i)) => (e.controls[i].label.clone(), self.choices(e, i, cx)),
            _ => {
                let fps = e.settings.fps;
                let mut body = v_flex()
                    .w_full()
                    .flex_shrink_0()
                    .children((0..e.controls.len()).map(|index| self.property(e, index, cx)))
                    .child(
                        h_flex()
                            .w_full()
                            .mt(px(16.))
                            .justify_between()
                            .child(label("Frame rate", 16.))
                            .child(
                                label(format!("{fps} fps"), 15.)
                                    .font_semibold()
                                    .text_color(rgb(PEARL)),
                            ),
                    )
                    .child(self.slider(Channel::Rate, (fps as f32 - 1.) / 14., TINT))
                    .child(muted("Lower frame rates use less power."));
                if !e.settings.properties.is_empty() || fps != 12 {
                    body = body.child(
                        button("reset-all")
                            .mt(px(10.))
                            .bg(rgb(PANE))
                            .child("Restore defaults")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(e) = &mut this.editor {
                                    e.settings.fps = 12;
                                    e.settings.properties.clear();
                                    this.render_frame(false, cx);
                                }
                            })),
                    );
                }
                ("Adjust wallpaper".to_string(), body)
            }
        };
        let mut container = sheet()
            .h(px(Self::sheet_height(
                e,
                window.viewport_size().height.into(),
            )))
            .child(
                h_flex()
                    .w_full()
                    .px(px(9.))
                    .pb(px(7.))
                    .gap(px(4.))
                    .border_b_1()
                    .border_color(rgb(EDGE))
                    .when(e.sheet != Some(Sheet::Adjust), |row| {
                        row.child(tool("back-properties", IconName::ArrowLeft).on_click(
                            cx.listener(|this, _, _, cx| this.show(Some(Sheet::Adjust), cx)),
                        ))
                    })
                    .child(
                        label(title, 19.)
                            .pl(px(8.))
                            .font_semibold()
                            .flex_1()
                            .truncate(),
                    )
                    .when(e.preview.is_some(), |row| row.child(muted("Updating…")))
                    .child(
                        button("finish")
                            .text_color(rgb(PEARL))
                            .child("Done")
                            .on_click(cx.listener(|this, _, _, cx| this.show(None, cx))),
                    ),
            );
        if let Some(error) = e.error {
            container = container.child(
                label(error, 14.)
                    .text_color(rgb(0xf0d5bd))
                    .px(px(MARGIN))
                    .py(px(7.)),
            );
        }
        container.child(
            v_flex()
                .id("settings-list")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.panel)
                .px(px(MARGIN))
                .pb(px(20.))
                .child(body),
        )
    }
}
