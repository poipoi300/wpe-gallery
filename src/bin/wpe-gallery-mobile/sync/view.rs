use super::{Page, Request, Source};
use crate::{Gallery, catalog::display_text, surface, widgets::*};
use gpui::{prelude::*, *};
use gpui_component::{IconName, StyledExt, h_flex, v_flex};

const MIB: u64 = 1 << 20;

fn amount(bytes: u64) -> String {
    if bytes >= 1024 * MIB {
        format!("{:.1} GiB", bytes as f64 / (1024 * MIB) as f64)
    } else if bytes >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else {
        format!("{} KiB", bytes.div_ceil(1024))
    }
}

fn header(title: impl Into<SharedString>) -> Div {
    label(title, 21.).font_semibold()
}

fn card() -> Div {
    v_flex()
        .w_full()
        .flex_shrink_0()
        .gap(px(11.))
        .p(px(16.))
        .rounded(px(17.))
        .bg(rgb(PANE))
}

fn divider() -> Div {
    div().w_full().h(px(1.)).bg(rgb(EDGE)).flex_shrink_0()
}

fn keypress(host: &mut String, key: &'static str) {
    let parts = host.matches('.').count();
    let previous = host.rsplit('.').next().unwrap_or_default();
    match key {
        "back" => {
            host.pop();
        }
        "." if !previous.is_empty() && parts < 3 => host.push('.'),
        "." => {}
        digit if previous != "0" && format!("{previous}{digit}").parse::<u8>().is_ok() => {
            host.push_str(digit)
        }
        _ => {}
    }
}

impl Gallery {
    fn dispatch_sync(
        &self,
        control: Stateful<Div>,
        action: Request,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        if self.sync.available(&action) {
            control
                .on_click(cx.listener(move |this, _, _, cx| this.sync_request(action.clone(), cx)))
        } else {
            control.opacity(0.5).cursor_default()
        }
    }

    fn sync_heading(&self, cx: &mut Context<Self>) -> Div {
        let data = &self.sync.data;
        let mut row = h_flex().h(px(55.)).w_full().gap(px(6.)).flex_shrink_0();
        let title = match self.sync.page {
            Page::Overview => "Sync",
            Page::Compare(_) | Page::Pair => "Pair PC",
            Page::Settings => "Transfer settings",
            Page::Forget => "Forget PC",
            Page::Remove { .. } => "Remove wallpaper",
        };
        if self.sync.page != Page::Overview {
            row = row.child(
                tool("sync-back", IconName::ArrowLeft)
                    .ml(px(-10.))
                    .on_click(cx.listener(|this, _, _, cx| this.sync_back(cx))),
            );
        }
        row = row.child(label(title, 26.).font_semibold().truncate().flex_1());
        if self.sync.pending {
            row = row.child(muted("Working…"));
        }
        if self.sync.page == Page::Overview {
            if data.source == Source::Pc && self.sync.ready {
                row = row
                    .child(tool("options", IconName::Settings2).on_click(
                        cx.listener(|this, _, _, cx| this.sync_view(Page::Settings, cx)),
                    ));
            }
            let action = if self.sync.catalog() && data.paired && !self.sync.busy() {
                Request::Refresh
            } else {
                Request::Status
            };
            row = row.child(
                self.dispatch_sync(
                    button("sync-refresh")
                        .size(px(48.))
                        .p_0()
                        .rounded_full()
                        .mr(px(-9.))
                        .child(symbol("mobile/reload.svg", 23.)),
                    action,
                    cx,
                ),
            );
        }
        row
    }

    fn sources(&self, cx: &mut Context<Self>) -> Div {
        let mut row = h_flex()
            .w_full()
            .flex_shrink_0()
            .rounded(px(15.))
            .p(px(4.))
            .gap(px(4.))
            .bg(rgb(PANE));
        for (id, name, option) in [
            ("steam", "Steam", Source::Steam),
            ("pc", "Private PC", Source::Pc),
        ] {
            let selected = self.sync.data.source == option;
            let tab = button(id).flex_1().child(name);
            row = row.child(if selected {
                tab.bg(rgb(0x3a4b40)).text_color(rgb(PEARL))
            } else {
                self.dispatch_sync(tab.text_color(rgb(MUTED)), Request::Source(option), cx)
            });
        }
        row
    }

    fn steam_panel(&mut self, cx: &mut Context<Self>) -> Div {
        let items: Vec<_> = self
            .library
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, w)| w.id.starts_with("steam-").then_some(i))
            .collect();
        let total = items.len();
        let mut panel = v_flex().w_full().flex_shrink_0().gap(px(18.));
        let mut local = card().child(
            h_flex()
                .justify_between()
                .child(header("Steam downloads"))
                .child(chip(
                    if self.watch.is_some() {
                        "Live"
                    } else {
                        "Offline"
                    },
                    PEARL,
                    0x3b4b41ff,
                )),
        );
        if total > 0 {
            let mut previews = h_flex().w_full().gap(px(7.)).h(px(120.));
            for index in items.into_iter().take(3) {
                let picture = self.thumbnail(index, cx).and_then(|t| t.image.clone());
                previews = previews.child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .bg(rgb(CANVAS))
                        .rounded(px(10.))
                        .overflow_hidden()
                        .justify_center()
                        .child(match picture {
                            Some(picture) => img(picture)
                                .size_full()
                                .rounded(px(10.))
                                .object_fit(ObjectFit::Cover)
                                .into_any_element(),
                            None => icon(IconName::GalleryVerticalEnd, 24.)
                                .text_color(rgb(MUTED))
                                .into_any_element(),
                        }),
                );
            }
            local = local.child(previews);
        }
        let noun = if total == 1 {
            "wallpaper"
        } else {
            "wallpapers"
        };
        local = local.child(label(format!("{total} {noun} in your library"), 16.).font_medium());
        if self.watch.is_some() {
            local = local.child(muted("Completed downloads appear here automatically. Gallery reads them directly from Steam without making copies."));
        } else {
            local = local.child(muted(
                "Live updates are unavailable. Refresh the library to check for new downloads.",
            ));
        }
        local = local.child(
            button("show-library")
                .w_full()
                .text_color(rgb(PEARL))
                .bg(rgb(0x344239))
                .child("Show in Library")
                .child(icon(IconName::ArrowRight, 18.))
                .on_click(cx.listener(|this, _, window, cx| this.show_library(window, cx))),
        );
        panel =
            panel
                .child(local)
                .child(v_flex().gap(px(8.)).child(header("Manage in Steam")).child(
                muted("Subscribe to wallpapers and manage your download queue in the Steam app."),
            ));
        if !self.sync.data.persistent {
            panel = panel.child(
                label("Steam needs permanent storage on this device.", 14.)
                    .text_color(rgb(0xf0d5bd)),
            );
        }
        panel.child(
            self.dispatch_sync(
                primary("open-steam", "Open Steam", true)
                    .w_full()
                    .child(icon(IconName::ExternalLink, 19.)),
                Request::OpenSteam,
                cx,
            ),
        )
    }

    fn pair_panel(&self, cx: &mut Context<Self>) -> Div {
        let host = self.sync.host.clone();
        let mut panel = v_flex().w_full().gap(px(13.)).flex_shrink_0()
            .child(header("Connect a PC"))
            .child(muted("Start sharing on your PC. Enter its local IPv4 address while both devices are on the same network."))
            .child(h_flex().w_full().h(px(61.)).px(px(14.)).rounded(px(14.))
                .bg(rgb(PANE)).border_1().border_color(rgb(EDGE))
                .child(if host.is_empty() {
                    label("PC address", 20.).text_color(rgb(MUTED))
                } else {
                    label(host.clone(), 24.).font_medium()
                }));
        for (row, values) in [
            ["1", "2", "3"],
            ["4", "5", "6"],
            ["7", "8", "9"],
            [".", "0", "back"],
        ]
        .into_iter()
        .enumerate()
        {
            let mut line = h_flex().w_full().gap(px(9.));
            for (column, key) in values.into_iter().enumerate() {
                let mut pad = button(("ip-key", row * 3 + column))
                    .h(px(55.))
                    .flex_1()
                    .bg(rgb(PANE));
                pad = if key == "back" {
                    pad.child(icon(IconName::Delete, 23.))
                } else {
                    pad.child(label(key, 22.))
                };
                line = line.child(pad.on_click(cx.listener(move |this, _, _, cx| {
                    if !this.sync.pending {
                        keypress(&mut this.sync.host, key);
                        this.sync.error = None;
                        cx.notify();
                    }
                })));
            }
            panel = panel.child(line);
        }
        panel.child(
            self.dispatch_sync(
                primary("get-code", "Get pairing code", true)
                    .w_full()
                    .mt(px(5.)),
                Request::Pair(host),
                cx,
            ),
        )
    }

    fn confirmation(&self, cx: &mut Context<Self>) -> Div {
        let (title, description, confirm, action) = match &self.sync.page {
            Page::Compare(code) => (
                code.clone(),
                "Compare all four groups with the code on your PC. If they match, confirm on the PC first.",
                "Codes match",
                Request::Trust,
            ),
            Page::Remove { id, title } => (
                title.clone(),
                "Remove this copy and exclude it from sync? The original stays on the PC.",
                "Remove copy",
                Request::Remove(id.clone()),
            ),
            Page::Forget => (
                "Disconnect this PC?".into(),
                "Transfers will stop. Pair the PC again to resume syncing.",
                "Forget PC",
                Request::Forget,
            ),
            _ => return div(),
        };
        let pairing = matches!(self.sync.page, Page::Compare(_));
        card()
            .gap(px(17.))
            .child(label(title, if pairing { 23. } else { 19. }).font_semibold())
            .child(label(description, 16.).text_color(rgb(MUTED)))
            .child(
                self.dispatch_sync(
                    primary("confirm", confirm, true)
                        .w_full()
                        .when(!pairing, |b| b.bg(rgb(0xeac1b7)).text_color(rgb(0x361d17))),
                    action,
                    cx,
                ),
            )
            .child(
                button("cancel")
                    .w_full()
                    .child("Cancel")
                    .on_click(cx.listener(|this, _, _, cx| this.sync_back(cx))),
            )
    }

    fn options_panel(&self, cx: &mut Context<Self>) -> Div {
        let data = &self.sync.data;
        let limit = data.limit_mib.clamp(64, 65536);
        let mut step = |id, icon, next| {
            self.dispatch_sync(tool(id, icon).bg(rgb(0x363936)), Request::Limit(next), cx)
        };
        let budget = card()
            .child(header("Storage limit"))
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .child(step("less-space", IconName::Minus, limit / 2))
                    .child(label(amount(u64::from(limit) * MIB), 23.).font_medium())
                    .child(step("more-space", IconName::Plus, limit * 2)),
            )
            .child(muted(format!(
                "{} available on this device",
                amount(data.free)
            )));
        let mut toggle = |id, text: &'static str, on, request| {
            self.dispatch_sync(
                button(id)
                    .px_0()
                    .h(px(54.))
                    .w_full()
                    .justify_between()
                    .child(label(text, 16.).font_normal())
                    .child(switch(on)),
                request,
                cx,
            )
        };
        let mut controls = card()
            .gap(px(5.))
            .child(toggle(
                "wifi",
                "Wi-Fi only",
                data.wifi_only,
                Request::Wifi(!data.wifi_only),
            ))
            .child(divider())
            .child(toggle(
                "auto-sync",
                "Sync automatically",
                data.automatic,
                Request::Auto(!data.automatic),
            ));
        if !data.persistent {
            controls = controls.child(muted("Automatic sync needs permanent storage."));
        } else if !data.paired {
            controls = controls.child(muted("Pair a PC to enable automatic sync."));
        }
        v_flex()
            .w_full()
            .flex_shrink_0()
            .gap(px(15.))
            .child(budget)
            .child(controls)
            .when(data.paired, |panel| {
                panel.child(
                    button("forget")
                        .w_full()
                        .text_color(rgb(0xeac1b7))
                        .child("Forget PC")
                        .on_click(cx.listener(|this, _, _, cx| this.sync_view(Page::Forget, cx))),
                )
            })
            .child(
                primary("done-sync", "Done", true)
                    .w_full()
                    .on_click(cx.listener(|this, _, _, cx| this.sync_back(cx))),
            )
    }

    fn catalog_row(&self, index: usize, cx: &mut Context<Self>) -> Div {
        let Some(item) = self.sync.data.items.get(index) else {
            return div();
        };
        let id = item.id.clone();
        let title = display_text(&item.title, 180);
        let title = if title.trim().is_empty() {
            "Untitled wallpaper".to_string()
        } else {
            title
        };
        let mut detail = amount(item.bytes);
        if !item.available {
            detail.push_str("  ·  Local copy only");
        } else if item.update {
            detail.push_str("  ·  Update");
        } else if item.installed {
            detail.push_str("  ·  Installed");
        }
        if !item.variant.is_empty() {
            detail.push_str("  ·  ");
            detail.push_str(&display_text(&item.variant, 36));
        }
        let checked = item.selected && item.available;
        let box_icon = h_flex()
            .size(px(24.))
            .rounded(px(7.))
            .justify_center()
            .flex_shrink_0()
            .border_1()
            .border_color(rgb(if checked { PEARL } else { MUTED }))
            .when(checked, |c| {
                c.bg(rgb(PEARL))
                    .child(icon(IconName::Check, 17.).text_color(rgb(DARK)))
            });
        let mut select = h_flex()
            .id(("pick", index))
            .h_full()
            .gap(px(13.))
            .flex_1()
            .min_w_0()
            .when(item.available, |b| b.cursor_pointer().child(box_icon))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.))
                    .child(label(title.clone(), 16.).font_medium().truncate())
                    .child(muted(detail).truncate()),
            );
        let edit = !self.sync.busy() && !self.sync.pending;
        if edit && item.available {
            let item_id = id.clone();
            select = select.on_click(cx.listener(move |this, _, _, cx| {
                this.sync_request(this.sync.data.toggle(&item_id), cx);
            }));
        }
        h_flex()
            .w_full()
            .h(px(75.))
            .border_b_1()
            .border_color(rgb(EDGE))
            .child(select)
            .when(item.installed && edit, |row| {
                row.child(
                    tool(("options", index), IconName::Ellipsis)
                        .mr(px(-6.))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.sync_view(
                                Page::Remove {
                                    id: id.clone(),
                                    title: title.clone(),
                                },
                                cx,
                            );
                        })),
                )
            })
    }

    fn pc_catalog(&self, cx: &mut Context<Self>) -> Div {
        let data = &self.sync.data;
        let total = data.items.len();
        let (count, bytes) = data.counts();
        let all = if data.all {
            Request::Select(vec![])
        } else {
            Request::All
        };
        let list = if total == 0 {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .child(icon(IconName::Inbox, 34.).text_color(rgb(TINT)))
                .child(header("No wallpapers yet"))
                .child(muted("Share wallpapers on the PC, then refresh."))
        } else {
            div().flex_1().min_h_0().w_full().overflow_hidden().child(
                uniform_list(
                    "pc-wallpapers",
                    total,
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        range
                            .map(|index| this.catalog_row(index, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(self.sync.list.clone())
                .size_full(),
            )
        };
        if !data.paired {
            return v_flex()
                .w_full()
                .flex_1()
                .min_h_0()
                .child(header("Saved copies"))
                .child(list)
                .child(
                    primary("connect-pc", "Connect a PC", true)
                        .w_full()
                        .my(px(12.))
                        .on_click(cx.listener(|this, _, _, cx| this.sync_view(Page::Pair, cx))),
                );
        }
        let (title, action) = if self.sync.busy() {
            ("Pause sync", Request::Pause)
        } else if data.paused {
            ("Resume sync", Request::Resume)
        } else {
            ("Sync selected", Request::Sync)
        };
        let limit = u64::from(data.limit_mib) * MIB;
        let ratio = (bytes as f64 / limit.max(1) as f64).min(1.) as f32;
        v_flex()
            .w_full()
            .flex_1()
            .min_h_0()
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .flex_shrink_0()
                    .child(header(format!("PC library  ·  {total}")))
                    .child(self.dispatch_sync(
                        button("all").text_color(rgb(PEARL)).child(if data.all {
                            "Clear all"
                        } else {
                            "Select all"
                        }),
                        all,
                        cx,
                    )),
            )
            .child(divider())
            .child(list)
            .child(
                v_flex()
                    .gap(px(9.))
                    .pt(px(13.))
                    .pb(px(15.))
                    .w_full()
                    .flex_shrink_0()
                    .child(
                        h_flex()
                            .justify_between()
                            .child(label(format!("{count} selected"), 15.).font_medium())
                            .child(muted(format!("{} of {}", amount(bytes), amount(limit)))),
                    )
                    .child(
                        div().w_full().h(px(5.)).rounded_full().bg(rgb(EDGE)).child(
                            div()
                                .w(relative(ratio))
                                .h_full()
                                .rounded_full()
                                .bg(rgb(if bytes > limit { 0xeac1b7 } else { TINT })),
                        ),
                    )
                    .child(muted(format!(
                        "{} free  ·  {}",
                        amount(data.free),
                        if data.wifi_only {
                            "Wi-Fi only"
                        } else {
                            "Any network"
                        }
                    )))
                    .child(self.dispatch_sync(
                        primary("transfer", title, true).w_full(),
                        action,
                        cx,
                    )),
            )
    }

    pub fn sync_page(&mut self, cx: &mut Context<Self>) -> Div {
        let mut body = v_flex()
            .size_full()
            .max_w(px(700.))
            .gap(px(12.))
            .min_h_0()
            .flex_1()
            .relative()
            .pt(px(9.))
            .px(px(MARGIN))
            .child(self.sync_heading(cx));
        if self.sync.ready && self.sync.page == Page::Overview {
            body = body.child(self.sources(cx));
        }
        let data = &self.sync.data;
        let message = self
            .sync
            .error
            .clone()
            .unwrap_or_else(|| display_text(&data.message, 220));
        let issue = self.sync.error.is_some() || !data.ok;
        if !message.is_empty() && (issue || self.sync.page == Page::Overview) {
            body = body.child(
                label(message, 14.)
                    .p(px(12.))
                    .w_full()
                    .rounded(px(12.))
                    .bg(rgb(if issue { 0x382c26 } else { 0x2a362f }))
                    .text_color(rgb(if issue { 0xf0d5bd } else { PEARL })),
            );
        }
        if self.sync.catalog() {
            body = body.child(self.pc_catalog(cx));
        } else {
            let section = match &self.sync.page {
                Page::Overview if !self.sync.ready => {
                    v_flex().w_full().when(!self.sync.pending, |panel| {
                        panel.child(
                            self.dispatch_sync(
                                button("retry-sync")
                                    .w_full()
                                    .bg(rgb(PANE))
                                    .child("Try again"),
                                Request::Status,
                                cx,
                            ),
                        )
                    })
                }
                Page::Overview if data.source == Source::Steam => self.steam_panel(cx),
                Page::Overview | Page::Pair => self.pair_panel(cx),
                Page::Settings => self.options_panel(cx),
                _ => self.confirmation(cx),
            };
            body = body.child(
                v_flex()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .id("sync-panel")
                    .track_scroll(&self.sync.panel)
                    .overflow_y_scroll()
                    .pt(px(6.))
                    .pb(px(20.))
                    .child(section),
            );
        }
        v_flex()
            .relative()
            .items_center()
            .size_full()
            .overflow_hidden()
            .child(
                img(surface::grain())
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(ObjectFit::Cover),
            )
            .child(body)
            .child(self.navigation(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::keypress;
    #[test]
    fn keypad_rejects_duplicate_dots_invalid_octets_and_extra_components() {
        let mut host = String::new();
        for key in [
            ".", "2", "5", "5", "9", ".", ".", "0", "8", ".", "1", ".", "7", ".",
        ] {
            keypress(&mut host, key);
        }
        assert_eq!(host.split('.').collect::<Vec<_>>(), ["255", "0", "1", "7"]);
        keypress(&mut host, "back");
        assert!(host.ends_with('.'));
    }
}
