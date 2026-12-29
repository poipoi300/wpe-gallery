use super::*;
use crate::widgets::*;
use gpui_component::{IconName, StyledExt, h_flex, v_flex};

impl Gallery {
    fn toolbar(&self, e: &Editor, cx: &mut Context<Self>) -> Div {
        let item = &self.library.items[e.index];
        let favourite = self.collections.is_favourite(&item.id);
        let title = match e.sheet {
            Some(Sheet::Crop) => {
                let [w, h] = self.viewport.output();
                format!("Crop  ·  {w} × {h}")
            }
            _ => item.title.clone(),
        };
        let row = h_flex()
            .occlude()
            .absolute()
            .left_0()
            .right_0()
            .top_0()
            .h(px(83.))
            .pt(px(10.))
            .items_start()
            .px(px(12.))
            .gap(px(11.))
            .bg(linear_gradient(
                180.,
                linear_color_stop(rgba(0x090b0be8), 0.),
                linear_color_stop(rgba(0x090b0b00), 1.),
            ))
            .child(
                tool("back", IconName::ArrowLeft)
                    .bg(rgba(0x161717b8))
                    .on_click(cx.listener(|this, _, window, cx| this.back(window, cx))),
            )
            .child(
                label(title, 18.)
                    .pt(px(11.))
                    .font_semibold()
                    .flex_1()
                    .min_w_0()
                    .truncate(),
            );
        if e.sheet == Some(Sheet::Crop) {
            return row.child(
                button("recenter")
                    .bg(rgba(0x161717c9))
                    .child("Reset")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(e) = &mut this.editor {
                            e.settings.crop = Default::default();
                        }
                        cx.notify();
                    })),
            );
        }
        let playing = e.playback.is_some();
        let can_play = e.sheet.is_none()
            && e.preview.is_none()
            && e.picture.is_some()
            && e.error.is_none()
            && item.kind != "image";
        row.when(can_play, |row| {
            row.child(
                button("motion")
                    .bg(rgba(0x161717cf))
                    .rounded_full()
                    .px(px(13.))
                    .gap(px(5.))
                    .child(symbol(
                        if playing {
                            "mobile/pause.svg"
                        } else {
                            "mobile/play.svg"
                        },
                        19.,
                    ))
                    .child(if playing { "Pause" } else { "Play" })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_motion(cx))),
            )
        })
        .child(
            tool("favourite", IconName::Star)
                .bg(if favourite {
                    rgba(0xd8e8daff)
                } else {
                    rgba(0x161717b8)
                })
                .text_color(rgb(if favourite { DARK } else { INK }))
                .on_click(cx.listener(|this, _, _, cx| this.favourite(cx))),
        )
    }

    fn portrait(&self, e: &Editor, window: &Window, cx: &mut Context<Self>) -> Div {
        let size = window.viewport_size();
        let (w, h) = (f32::from(size.width), f32::from(size.height));
        let cropping = e.sheet == Some(Sheet::Crop);
        let customize = matches!(
            e.sheet,
            Some(Sheet::Adjust | Sheet::Choice(_) | Sheet::Color(_))
        );
        let (top, available) = if cropping {
            (68., (h - 238.).max(60.))
        } else if customize {
            (0., (h - Self::sheet_height(e, h)).max(20.))
        } else {
            (0., h)
        };
        let [width, height] = self.viewport.frame(w, available);
        let x = (w - width) * 0.5;
        let y = top + (available - height) * 0.5;
        let frame = Bounds::new(point(px(x), px(y)), gpui::size(px(width), px(height)));
        self.gestures.viewport.set(frame);
        let motion = e.playback.as_ref().and_then(|p| p.frame.clone());
        let crop = if motion.is_some() {
            settings::Crop::default()
        } else {
            e.settings.crop
        };
        let picture = motion
            .or_else(|| e.picture.clone())
            .or_else(|| self.tiles.get(&e.index)?.image.clone());
        let mut scene = div()
            .size_full()
            .relative()
            .bg(rgb(0x0e0f0f))
            .overflow_hidden();
        if let Some(picture) = picture {
            let [left, top, width_scaled, height_scaled] =
                crop.cover(source_size(&picture), [width, height]);
            if width + 1. < w {
                let pad = surface::SPILL_FRACTION;
                scene = scene.when_some(e.spill.clone(), |s, light| {
                    s.child(
                        img(light)
                            .absolute()
                            .left(px(x - pad * width))
                            .top(px(y - pad * height))
                            .w(px(width * (1. + 2. * pad)))
                            .h(px(height * (1. + 2. * pad)))
                            .object_fit(ObjectFit::Fill),
                    )
                });
            }
            scene = scene.child(
                div()
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(width))
                    .h(px(height))
                    .overflow_hidden()
                    .child(
                        img(picture)
                            .absolute()
                            .left(px(left))
                            .top(px(top))
                            .w(px(width_scaled))
                            .h(px(height_scaled))
                            .object_fit(ObjectFit::Fill),
                    )
                    .when(cropping, |frame| {
                        let mut grid = div()
                            .absolute()
                            .inset_0()
                            .border_1()
                            .border_color(rgba(0xffffffb0));
                        for part in [1. / 3., 2. / 3.] {
                            grid = grid
                                .child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .bottom_0()
                                        .left(relative(part))
                                        .w(px(0.65))
                                        .bg(rgba(0xffffff70)),
                                )
                                .child(
                                    div()
                                        .absolute()
                                        .left_0()
                                        .right_0()
                                        .top(relative(part))
                                        .h(px(0.65))
                                        .bg(rgba(0xffffff70)),
                                );
                        }
                        frame.child(grid)
                    }),
            );
        }
        if e.sheet.is_none() || e.sheet == Some(Sheet::Artwork) {
            let fullscreen = e.sheet == Some(Sheet::Artwork);
            scene = scene.child(
                div()
                    .id("show-art")
                    .absolute()
                    .inset_0()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.show((!fullscreen).then_some(Sheet::Artwork), cx);
                    })),
            );
        }
        scene
    }

    fn footer(&self, e: &Editor, cx: &mut Context<Self>) -> Div {
        let item = &self.library.items[e.index];
        let ready = e.picture.is_some() && e.preview.is_none() && e.error.is_none();
        let mut panel = v_flex()
            .occlude()
            .absolute()
            .bottom_0()
            .left_0()
            .right_0()
            .px(px(MARGIN))
            .pt(px(32.))
            .pb(px(18.))
            .gap(px(11.))
            .bg(linear_gradient(
                180.,
                linear_color_stop(rgba(0x0b0d0c00), 0.),
                linear_color_stop(rgba(0x0b0d0cf0), 1.),
            ));
        if let Some(reason) = &item.unsupported {
            return panel.child(
                label(reason.clone(), 15.)
                    .p(px(15.))
                    .rounded(px(14.))
                    .bg(rgba(0x242626eb)),
            );
        }
        if let Some(text) = e.error {
            panel = panel.child(
                h_flex()
                    .gap(px(10.))
                    .rounded(px(14.))
                    .px(px(13.))
                    .py(px(7.))
                    .bg(rgb(0x322a24))
                    .child(
                        label(text, 14.)
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_color(rgb(0xf0d5bd)),
                    )
                    .child(
                        button("retry")
                            .child("Retry")
                            .on_click(cx.listener(|this, _, _, cx| this.render_frame(false, cx))),
                    ),
            );
        }
        if e.playback.as_ref().is_some_and(|p| p.frame.is_none()) {
            panel = panel.child(
                label("Starting motion…", 14.)
                    .p(px(11.))
                    .bg(rgb(PANE))
                    .rounded(px(12.)),
            );
        }
        if let Some(status) = self.status.clone() {
            panel = panel.child(label(status, 14.).p(px(11.)).bg(rgb(PANE)).rounded(px(12.)));
        }
        let can_adjust = !e.controls.is_empty() || item.kind != "image";
        let mut actions = h_flex().w_full().gap(px(10.));
        if can_adjust {
            actions = actions.child(
                button("adjust")
                    .child(icon(IconName::Settings2, 19.))
                    .child("Adjust")
                    .h(px(50.))
                    .bg(rgba(0x1c201ff0))
                    .border_1()
                    .border_color(rgba(0xffffff29))
                    .flex_1()
                    .on_click(cx.listener(|this, _, _, cx| this.show(Some(Sheet::Adjust), cx))),
            );
        }
        actions = actions.child(
            button("crop")
                .child(icon(IconName::Frame, 19.))
                .child("Crop")
                .h(px(50.))
                .bg(rgba(0x1c201ff0))
                .border_1()
                .border_color(rgba(0xffffff29))
                .flex_1()
                .when(!ready, |b| b.opacity(0.65))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if ready {
                        this.show(Some(Sheet::Crop), cx);
                    }
                })),
        );
        let caption = if e.preview.is_some() {
            "Rendering preview…"
        } else {
            "Set wallpaper"
        };
        panel
            .child(actions)
            .child(
                primary("set", caption, ready).on_click(cx.listener(move |this, _, _, cx| {
                    if ready {
                        this.show(Some(Sheet::Target), cx);
                    }
                })),
            )
    }

    fn crop_controls(&self, e: &Editor, cx: &mut Context<Self>) -> Div {
        let zoom = e.settings.crop.zoom;
        v_flex()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .px(px(MARGIN))
            .pb(px(17.))
            .gap(px(5.))
            .child(
                h_flex()
                    .justify_between()
                    .child(muted("Drag to move · Pinch to zoom"))
                    .child(label(format!("{zoom:.2}×"), 15.).font_semibold()),
            )
            .child(self.slider(controls::Channel::Zoom, (zoom - 1.) / 3., PEARL))
            .child(
                primary("crop-done", "Done", true)
                    .on_click(cx.listener(|this, _, _, cx| this.show(None, cx))),
            )
    }

    fn select_saved(&self, editor: &Editor, cx: &mut Context<Self>) -> Div {
        let mut panel = sheet()
            .px(px(MARGIN))
            .pb(px(18.))
            .gap(px(9.))
            .child(
                h_flex()
                    .justify_between()
                    .child(label("Edit saved wallpaper", 21.).font_semibold())
                    .child(
                        tool("cancel-edit", IconName::Close)
                            .on_click(cx.listener(|this, _, window, cx| this.back(window, cx))),
                    ),
            )
            .child(muted("Choose which version to start from.").mb(px(6.)));
        for (lock, title, symbol, selection) in [
            (
                false,
                "Home screen",
                IconName::LayoutDashboard,
                Some(&editor.settings),
            ),
            (
                true,
                "Lock screen",
                IconName::Moon,
                editor.lock_settings.as_ref(),
            ),
        ] {
            let Some(selection) = selection else { continue };
            let mut detail = format!("{:.2}× zoom", selection.crop.zoom);
            if self.library.items[editor.index].kind != "image" {
                detail.push_str(&format!("  ·  {} fps", selection.fps));
            }
            panel = panel.child(
                button(("open-saved", usize::from(lock)))
                    .h(px(73.))
                    .justify_start()
                    .px(px(15.))
                    .gap(px(14.))
                    .bg(rgb(0x2a2d2c))
                    .child(icon(symbol, 22.).text_color(rgb(PEARL)))
                    .child(
                        v_flex()
                            .ml(px(12.))
                            .gap(px(3.))
                            .child(label(title, 16.))
                            .child(muted(detail).font_normal()),
                    )
                    .child(icon(IconName::ChevronRight, 19.).ml_auto())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let Some(e) = this.editor.as_mut() else {
                            return;
                        };
                        let Some(alternate) = e.lock_settings.take() else {
                            return;
                        };
                        if lock {
                            e.settings = alternate;
                        }
                        this.show(None, cx);
                        this.render_frame(false, cx);
                    })),
            );
        }
        panel
    }

    fn targets(&self, e: &Editor, cx: &mut Context<Self>) -> Div {
        let busy = e.saving.is_some();
        let mut panel = sheet().px(px(MARGIN)).pb(px(18.)).gap(px(9.)).child(
            h_flex()
                .justify_between()
                .child(
                    label(
                        if busy {
                            "Setting wallpaper…"
                        } else {
                            "Set wallpaper"
                        },
                        21.,
                    )
                    .font_semibold(),
                )
                .when(!busy, |row| {
                    row.child(
                        tool("cancel-target", IconName::Close)
                            .on_click(cx.listener(|this, _, _, cx| this.show(None, cx))),
                    )
                }),
        );
        if let Some(status) = &self.status {
            panel = panel.child(label(status.clone(), 14.).text_color(rgb(0xf0d5bd)));
        }
        for (target, title, symbol) in [
            ("home", "Home screen", IconName::LayoutDashboard),
            ("lock", "Lock screen", IconName::Moon),
            ("both", "Home and lock screens", IconName::PanelBottom),
        ] {
            panel = panel.child(
                button(target)
                    .h(px(57.))
                    .justify_start()
                    .px(px(15.))
                    .gap(px(12.))
                    .bg(rgb(0x2a2d2c))
                    .child(icon(symbol, 21.))
                    .child(title)
                    .child(icon(IconName::ChevronRight, 19.).ml_auto())
                    .when(busy, |row| row.opacity(0.45))
                    .on_click(cx.listener(move |this, _, _, cx| this.apply(target, cx))),
            );
        }
        panel
    }

    pub fn inspector(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let e = self.editor.as_ref().expect("an open inspector");
        let scene = self.portrait(e, window, cx);
        match e.sheet {
            None => scene.child(self.toolbar(e, cx)).child(self.footer(e, cx)),
            Some(Sheet::Artwork) => scene,
            Some(Sheet::Crop) => scene
                .child(self.toolbar(e, cx))
                .child(self.crop_controls(e, cx)),
            Some(Sheet::Target) => scene.child(self.targets(e, cx)),
            Some(Sheet::SelectSaved) => scene.child(self.select_saved(e, cx)),
            Some(_) => scene.child(self.adjustments(e, window, cx)),
        }
    }
}

pub fn sheet() -> Div {
    v_flex()
        .occlude()
        .absolute()
        .bottom_0()
        .left_0()
        .right_0()
        .rounded_t(px(22.))
        .pt(px(11.))
        .bg(rgba(0x1b1d1dfc))
        .border_t_1()
        .border_color(rgba(0xffffff20))
}

pub fn source_size(picture: &Picture) -> [f32; 2] {
    let dimensions = picture.size(0);
    [dimensions.width.0 as f32, dimensions.height.0 as f32]
}
