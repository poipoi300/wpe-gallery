use super::*;
use crate::widgets::*;
use gpui_component::{IconName, StyledExt, h_flex, input::Input, v_flex};

impl Tile {
    pub(super) fn release(self, cx: &mut App) {
        for image in [self.image, self.light].into_iter().flatten() {
            cx.drop_image(image, None);
        }
    }
}

impl Gallery {
    pub(super) fn thumbnail(&mut self, index: usize, cx: &mut Context<Self>) -> Option<&Tile> {
        if self.tiles.contains_key(&index) {
            let tile = self.tiles.get_mut(&index)?;
            tile.used = self.frame;
            return Some(tile);
        }
        if !self.loading_tiles.contains_key(&index) {
            let item = &self.library.items[index];
            let answer = self
                .workers
                .tile(item.directory.clone(), item.preview.clone()?)?;
            let task = cx.spawn(async move |this, cx| {
                let image = answer.await.ok().and_then(Result::ok);
                let light = image.as_deref().map(surface::caption);
                let _ = this.update(cx, |this, cx| {
                    this.loading_tiles.remove(&index);
                    this.tiles.insert(
                        index,
                        Tile {
                            image,
                            light,
                            used: this.frame,
                        },
                    );
                    this.trim_tiles(cx);
                    cx.notify();
                });
            });
            self.loading_tiles.insert(index, task);
        }
        None
    }

    fn trim_tiles(&mut self, cx: &mut App) {
        let mut bytes: usize = self
            .tiles
            .values()
            .filter_map(|t| t.image.as_ref()?.as_bytes(0))
            .map(|b| b.len())
            .sum();
        while bytes > 64 * 1024 * 1024 || self.tiles.len() > 20 {
            let Some(index) = self
                .tiles
                .iter()
                .filter(|(_, t)| t.used != self.frame)
                .min_by_key(|(index, t)| (t.used, **index))
                .map(|(index, _)| *index)
            else {
                break;
            };
            if let Some(tile) = self.tiles.remove(&index) {
                bytes -= tile
                    .image
                    .as_ref()
                    .and_then(|i| i.as_bytes(0))
                    .map_or(0, |b| b.len());
                tile.release(cx);
            }
        }
    }

    fn tile(
        &mut self,
        index: usize,
        width: f32,
        height: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let frame = self.thumbnail(index, cx);
        let image = frame.and_then(|t| t.image.clone());
        let light = frame.and_then(|t| t.light.clone());
        let item = &self.library.items[index];
        let assigned = self.assignments.badge(&item.id);
        let favourite = self.collections.is_favourite(&item.id);
        let disabled = item.unsupported.is_some();
        let ready = image.is_some();
        let radius = px(13.);
        let mut art = h_flex()
            .relative()
            .justify_center()
            .w_full()
            .h(px(height))
            .bg(rgb(0x111212))
            .overflow_hidden()
            .rounded_t(radius);
        art = match image {
            Some(picture) => art.child(
                img(picture)
                    .size_full()
                    .rounded_t(radius)
                    .object_fit(ObjectFit::Cover),
            ),
            None => art.child(icon(IconName::GalleryVerticalEnd, 30.).text_color(rgb(EDGE))),
        };
        if disabled || assigned.is_some() {
            art = art.child(
                div()
                    .absolute()
                    .top(px(9.))
                    .left(px(9.))
                    .child(if disabled {
                        chip("Desktop only", 0xf0d5bd, 0x322a24eb)
                    } else {
                        chip(assigned.unwrap_or_default(), PEARL, 0x19251dea)
                    }),
            );
        }
        if favourite {
            art = art.child(
                h_flex()
                    .absolute()
                    .top(px(8.))
                    .right(px(8.))
                    .size(px(29.))
                    .rounded_full()
                    .justify_center()
                    .bg(rgba(0x19251de8))
                    .text_color(rgb(PEARL))
                    .child(icon(IconName::Star, 16.)),
            );
        }
        let caption = h_flex()
            .w_full()
            .relative()
            .h(px(39.))
            .px(px(11.))
            .when_some(light, |row, light| {
                row.child(
                    img(light)
                        .object_fit(ObjectFit::Fill)
                        .absolute()
                        .inset_0()
                        .size_full()
                        .rounded_b(radius),
                )
            })
            .child(
                label(item.title.clone(), 14.)
                    .font_medium()
                    .truncate()
                    .w_full(),
            );
        v_flex()
            .id(("tile", index))
            .w(px(width))
            .flex_shrink_0()
            .rounded(radius)
            .bg(rgb(0x222423))
            .overflow_hidden()
            .cursor_pointer()
            .when(ready, |tile| tile.active(|s| s.opacity(0.8)))
            .when(assigned.is_some(), |tile| {
                tile.border_1().border_color(rgb(TINT))
            })
            .child(art)
            .child(caption)
            .on_click(cx.listener(move |this, _, window, cx| this.open(index, window, cx)))
    }

    fn header(&self, cx: &mut Context<Self>) -> Div {
        let recent = self.sort.key == browse::SortKey::Updated;
        let value = self.query.text.clone();
        let mut search = h_flex()
            .h(px(49.))
            .w_full()
            .gap(px(5.))
            .pl(px(14.))
            .pr(px(3.))
            .rounded(px(14.))
            .bg(rgb(PANE))
            .border_1()
            .border_color(rgb(EDGE))
            .child(icon(IconName::Search, 20.).text_color(rgb(MUTED)))
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.search)
                        .appearance(false)
                        .bordered(false)
                        .focus_bordered(false)
                        .h(px(46.))
                        .text_size(px(16.)),
                ),
            );
        if !value.is_empty() {
            search = search.child(
                tool("clear", IconName::CircleX)
                    .text_color(rgb(MUTED))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.search
                            .update(cx, |input, cx| input.set_value("", window, cx));
                    })),
            );
        }
        v_flex()
            .w_full()
            .flex_shrink_0()
            .px(px(MARGIN))
            .pt(px(12.))
            .pb(px(14.))
            .gap(px(9.))
            .child(
                h_flex()
                    .w_full()
                    .h(px(49.))
                    .gap(px(5.))
                    .child(label("WPE Gallery", 27.).font_semibold().truncate())
                    .child(
                        h_flex()
                            .ml(px(3.))
                            .px(px(7.))
                            .min_w(px(25.))
                            .h(px(25.))
                            .rounded_full()
                            .justify_center()
                            .bg(rgb(PANE))
                            .child(
                                label(self.visible.len().to_string(), 13.)
                                    .font_medium()
                                    .text_color(rgb(MUTED)),
                            ),
                    )
                    .child(
                        button("sort")
                            .ml_auto()
                            .text_color(rgb(PEARL))
                            .child(icon(
                                if recent {
                                    IconName::SortDescending
                                } else {
                                    IconName::SortAscending
                                },
                                19.,
                            ))
                            .child(if recent { "Recent" } else { "A–Z" })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.focus.focus(window);
                                this.sort = if recent {
                                    browse::Sort::default()
                                } else {
                                    browse::Sort {
                                        key: browse::SortKey::Updated,
                                        descending: true,
                                    }
                                };
                                this.filter(true, cx);
                            })),
                    )
                    .child(
                        button("refresh")
                            .size(px(48.))
                            .p_0()
                            .rounded_full()
                            .child(symbol("mobile/reload.svg", 23.))
                            .mr(px(-9.))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.focus.focus(window);
                                this.reload(cx);
                            })),
                    ),
            )
            .child(search)
    }

    pub(super) fn navigation(&self, cx: &mut Context<Self>) -> Div {
        let favourite = self.query.scope == browse::Scope::Favourites;
        let active = if self.sync.open {
            3
        } else if self.assigned_only {
            2
        } else {
            usize::from(favourite)
        };
        h_flex()
            .w_full()
            .flex_shrink_0()
            .bg(rgba(0x1d201ffc))
            .border_t_1()
            .border_color(rgb(EDGE))
            .py(px(7.))
            .px(px(8.))
            .children(
                [
                    (IconName::GalleryVerticalEnd, "Library"),
                    (IconName::Star, "Favourites"),
                    (IconName::PanelBottom, "On screen"),
                    (IconName::Replace, "Sync"),
                ]
                .into_iter()
                .enumerate()
                .map(|(i, (symbol, name))| {
                    let selected = i == active;
                    v_flex()
                        .id(("tab", i))
                        .flex_1()
                        .h(px(59.))
                        .items_center()
                        .justify_center()
                        .gap(px(4.))
                        .rounded(px(12.))
                        .cursor_pointer()
                        .text_color(rgb(if selected { PEARL } else { MUTED }))
                        .when(selected, |tab| tab.bg(rgb(0x2f3d35)))
                        .child(icon(symbol, 21.))
                        .child(label(name, 12.).font_semibold())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.focus.focus(window);
                            if i == 3 {
                                this.sync_open(cx);
                                return;
                            }
                            this.sync_close();
                            this.query.scope = if i == 1 {
                                browse::Scope::Favourites
                            } else {
                                browse::Scope::All
                            };
                            this.assigned_only = i == 2;
                            this.saved_notice = None;
                            this.status = None;
                            this.filter(true, cx);
                        }))
                }),
            )
    }

    fn empty(&self, cx: &mut Context<Self>) -> Div {
        let searching = self.query.has_search_text();
        let (image, title, description) = if self.loading.is_some() {
            (
                IconName::LoaderCircle,
                "Opening library",
                "Reading local projects…",
            )
        } else if self.library.items.is_empty() {
            (
                IconName::FolderOpen,
                "No wallpapers yet",
                "Open Sync to find Steam downloads or connect a PC.",
            )
        } else if searching {
            (IconName::Search, "No matches", "Try another title or tag.")
        } else if self.assigned_only {
            (
                IconName::PanelBottom,
                "No wallpapers set",
                "Open a wallpaper and choose Set wallpaper.",
            )
        } else {
            (
                IconName::Star,
                "No favourites yet",
                "Tap the star in a preview to save it here.",
            )
        };
        v_flex()
            .w_full()
            .flex_1()
            .items_center()
            .justify_center()
            .gap(px(11.))
            .px(px(36.))
            .text_center()
            .child(icon(image, 38.).text_color(rgb(TINT)))
            .child(label(title, 21.).font_semibold())
            .child(muted(description))
            .when(self.loading.is_none(), |body| {
                body.child(
                    button("empty-action")
                        .mt(px(9.))
                        .bg(rgb(0x303e36))
                        .px(px(22.))
                        .text_color(rgb(PEARL))
                        .child(if searching {
                            "Clear search"
                        } else if self.library.items.is_empty() {
                            "Open Sync"
                        } else {
                            "Browse library"
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if searching {
                                this.search.update(cx, |i, cx| i.set_value("", window, cx));
                            } else if this.library.items.is_empty() {
                                this.sync_open(cx);
                            } else {
                                this.query.scope = browse::Scope::All;
                                this.assigned_only = false;
                                this.filter(true, cx);
                            }
                        })),
                )
            })
    }

    pub fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let w: f32 = window.viewport_size().width.into();
        let columns = ((w - 2. * MARGIN + GAP) / 165.).floor().clamp(1., 5.) as usize;
        let width = ((w - 2. * MARGIN - (columns - 1) as f32 * GAP) / columns as f32).floor();
        let height = width;
        let rows = self.visible.len().div_ceil(columns);
        let mut page = v_flex()
            .size_full()
            .relative()
            .overflow_hidden()
            .child(
                img(surface::grain())
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(ObjectFit::Cover),
            )
            .child(self.header(cx));
        if let Some(text) = self.saved_notice.clone().or_else(|| self.status.clone()) {
            page = page.child(
                h_flex()
                    .w_full()
                    .flex_shrink_0()
                    .pl(px(MARGIN))
                    .pr(px(5.))
                    .bg(rgb(0x2c3931))
                    .text_color(rgb(PEARL))
                    .child(
                        label(text, 14.)
                            .w(px((w - MARGIN - 56.).max(1.)))
                            .whitespace_normal()
                            .py(px(9.)),
                    )
                    .child(tool("dismiss", IconName::Close).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.saved_notice = None;
                            this.status = None;
                            cx.notify();
                        },
                    ))),
            );
        }
        if rows == 0 {
            page = page.child(self.empty(cx));
        } else {
            let list = uniform_list(
                "wallpapers",
                rows,
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    let subset = this
                        .visible
                        .get(
                            (range.start * columns).min(this.visible.len())
                                ..(range.end * columns).min(this.visible.len()),
                        )
                        .unwrap_or_default()
                        .to_vec();
                    if range.len() > 1 {
                        this.loading_tiles.retain(|i, _| subset.contains(i));
                    }
                    subset
                        .chunks(columns)
                        .map(|row| {
                            h_flex()
                                .w_full()
                                .h(px(height + 39. + GAP))
                                .items_start()
                                .px(px(MARGIN))
                                .gap(px(GAP))
                                .children(row.iter().map(|&i| this.tile(i, width, height, cx)))
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(self.grid.clone())
            .size_full();
            page = page.child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(list),
            );
        }
        page.child(self.navigation(cx))
    }
}
