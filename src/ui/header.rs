use super::{
    EDGE, INK, MUTED, WARN_BG, WARN_EDGE, WARN_FG, focus_scroll::FocusTarget, friendly_kind, muted,
    section, workshop,
};
use crate::{Gallery, browse};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Icon, IconName, Selectable, Sizable, StyledExt,
    button::{Button, ButtonVariants},
    divider::Divider,
    h_flex,
    input::Input,
    label::Label,
    menu::{DropdownMenu, PopupMenuItem},
    popover::Popover,
    v_flex,
};

fn truncate_chars(text: &str, max: usize) -> String {
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

impl Gallery {
    pub(super) fn header(&self, cx: &mut Context<Self>) -> Div {
        let count_label = format!("{} of {}", self.visible.len(), self.items.len());
        let search = h_flex()
            .key_context("SearchInput")
            .flex_1()
            .min_w(px(170.))
            .max_w(px(320.))
            .child(
                Input::new(&self.search_input)
                    .small()
                    .cleanable(true)
                    .prefix(Icon::new(IconName::Search).small().text_color(rgb(MUTED))),
            );

        h_flex()
            .w_full()
            .min_h(px(52.))
            .py(px(12.))
            .pb(px(14.))
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(search)
            .child(self.scope_menu(cx))
            .child(self.filters_popover(cx))
            .child(self.sort_controls(cx))
            .child(self.refresh_button(cx))
            .when(self.has_diagnostics(), |row| {
                row.child(self.diagnostics_popover(cx))
            })
            .child(workshop::link(
                "browse-workshop",
                "Browse Steam Workshop",
                "Open Wallpaper Engine’s Workshop in your browser (Alt+W)",
                workshop::BROWSE_URL,
            ))
            .child(
                div()
                    .ml_auto()
                    .flex_shrink_0()
                    .child(muted(count_label).text_xs()),
            )
    }

    fn scope_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let gallery = cx.entity().downgrade();
        let (icon, caption) = match &self.query.scope {
            browse::Scope::All => (IconName::Folder, "All wallpapers".to_owned()),
            browse::Scope::Favourites => (IconName::Star, "Favourites".to_owned()),
            browse::Scope::Collection(name) => (IconName::FolderOpen, truncate_chars(name, 22)),
        };
        let active = !matches!(self.query.scope, browse::Scope::All);
        Button::new("scope-menu")
            .small()
            .icon(icon)
            .label(caption)
            .dropdown_caret(true)
            .when(active, |b| b.primary())
            .dropdown_menu_with_anchor(Corner::TopLeft, move |mut menu, _, cx| {
                let Some(gallery) = gallery.upgrade() else {
                    return menu;
                };
                let state = gallery.read(cx);
                menu = menu.action_context(state.focus.clone());
                let collections_unavailable = state.collections_error.is_some();
                let all_count = state.scope_counts.all;
                let fav_count = state.scope_counts.favourites;
                let current_scope = state.query.scope.clone();
                let collection_names: Vec<(String, usize)> = state
                    .collections
                    .collections
                    .keys()
                    .map(|name| {
                        let c = state.scope_counts.collections.get(name).copied().unwrap_or(0);
                        (name.clone(), c)
                    })
                    .collect();

                let g_all = gallery.downgrade();
                menu = menu.item(
                    PopupMenuItem::new(format!("All wallpapers ({all_count})"))
                        .checked(matches!(current_scope, browse::Scope::All))
                        .on_click(move |_, window, cx| {
                            _ = g_all.update(cx, |this, cx| {
                                this.set_scope(browse::Scope::All, cx);
                                this.focus.focus(window);
                            });
                        }),
                );

                let g_fav = gallery.downgrade();
                let fav_label = if collections_unavailable {
                    "Favourites (unavailable)".to_owned()
                } else {
                    format!("Favourites ({fav_count})")
                };
                menu = menu.item(
                    PopupMenuItem::new(fav_label)
                        .checked(matches!(current_scope, browse::Scope::Favourites))
                        .disabled(collections_unavailable)
                        .on_click(move |_, window, cx| {
                            _ = g_fav.update(cx, |this, cx| {
                                this.set_scope(browse::Scope::Favourites, cx);
                                this.focus.focus(window);
                            });
                        }),
                );

                if !collection_names.is_empty() {
                    menu = menu.separator();
                    for (name, count) in collection_names {
                        let checked =
                            matches!(&current_scope, browse::Scope::Collection(cur) if cur == &name);
                        let g_col = gallery.downgrade();
                        let target = name.clone();
                        menu = menu.item(
                            PopupMenuItem::new(format!("{} ({count})", truncate_chars(&name, 36)))
                                .checked(checked)
                                .disabled(collections_unavailable)
                                .on_click(move |_, window, cx| {
                                    _ = g_col.update(cx, |this, cx| {
                                        this.set_scope(browse::Scope::Collection(target.clone()), cx);
                                        this.focus.focus(window);
                                    });
                                }),
                        );
                    }
                }

                menu = menu.separator();
                let g_new = gallery.downgrade();
                menu = menu.item(
                    PopupMenuItem::new("New collection…")
                        .icon(IconName::Plus)
                        .disabled(collections_unavailable)
                        .on_click(move |_, window, cx| {
                            let g_new = g_new.clone();
                            window.defer(cx, move |window, cx| {
                                _ = g_new.update(cx, |this, cx| {
                                    this.new_collection_from_menu(window, cx);
                                });
                            });
                        }),
                );

                if let browse::Scope::Collection(active_name) = current_scope {
                    let g_rename = gallery.downgrade();
                    let rename_target = active_name.clone();
                    menu = menu.item(
                        PopupMenuItem::new("Rename collection…")
                            .disabled(collections_unavailable)
                            .on_click(move |_, window, cx| {
                                let g_rename = g_rename.clone();
                                let rename_target = rename_target.clone();
                                window.defer(cx, move |window, cx| {
                                    _ = g_rename.update(cx, |this, cx| {
                                        this.open_rename_collection_dialog(
                                            rename_target,
                                            window,
                                            cx,
                                        );
                                    });
                                });
                            }),
                    );
                    let g_delete = gallery.downgrade();
                    menu = menu.item(
                        PopupMenuItem::new("Delete collection…")
                            .disabled(collections_unavailable)
                            .on_click(move |_, window, cx| {
                                let g_delete = g_delete.clone();
                                let delete_target = active_name.clone();
                                window.defer(cx, move |window, cx| {
                                    _ = g_delete.update(cx, |this, cx| {
                                        this.open_delete_collection_dialog(
                                            delete_target,
                                            window,
                                            cx,
                                        );
                                    });
                                });
                            }),
                    );
                }

                menu
            })
    }

    fn filters_popover(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity().downgrade();
        let focus = self.focus.clone();
        let active_count = self.query.active_filter_count();
        let label = if active_count == 0 {
            "Filters".to_owned()
        } else {
            format!("Filters · {active_count}")
        };
        Popover::new("gallery-filters")
            .on_open_change(move |open, window, _| {
                if !open {
                    focus.focus(window);
                }
            })
            .anchor(Corner::TopLeft)
            .trigger(
                Button::new("filters-trigger")
                    .small()
                    .icon(IconName::Settings2)
                    .label(label)
                    .when(active_count > 0, |b| b.primary()),
            )
            .content(move |_, _, cx| {
                let Some(view) = view.upgrade() else {
                    return v_flex();
                };
                let gallery = view.read(cx);
                let has_filters = gallery.query.has_active_filters();

                let mut kind_chips = h_flex().flex_wrap().gap_1p5();
                for (kind, count) in &gallery.facets.kinds {
                    let selected = gallery.query.kinds.contains(kind);
                    let view = view.downgrade();
                    let value = kind.clone();
                    kind_chips = kind_chips.child(
                        Button::new(SharedString::from(format!("filter-kind-{kind}")))
                            .xsmall()
                            .compact()
                            .label(format!("{} ({count})", friendly_kind(kind)))
                            .selected(selected)
                            .when(selected, |b| b.primary())
                            .on_click(move |_, _, cx| {
                                _ = view.update(cx, |this, cx| {
                                    this.toggle_kind_filter(&value, cx);
                                });
                            }),
                    );
                }

                let mut rating_chips = h_flex().flex_wrap().gap_1p5();
                for (rating, count) in &gallery.facets.ratings {
                    let selected = gallery.query.ratings.contains(rating);
                    let view = view.downgrade();
                    let value = rating.clone();
                    let rating_id = match rating {
                        browse::ContentRating::Everyone => "filter-rating-everyone".to_owned(),
                        browse::ContentRating::Questionable => {
                            "filter-rating-questionable".to_owned()
                        }
                        browse::ContentRating::Mature => "filter-rating-mature".to_owned(),
                        browse::ContentRating::Other(s) => format!("filter-rating-other-{s}"),
                        browse::ContentRating::Unrated => "filter-rating-unrated".to_owned(),
                    };
                    rating_chips = rating_chips.child(
                        Button::new(SharedString::from(rating_id))
                            .xsmall()
                            .compact()
                            .label(format!("{} ({count})", rating.label()))
                            .selected(selected)
                            .when(selected, |b| b.primary())
                            .on_click(move |_, _, cx| {
                                _ = view.update(cx, |this, cx| {
                                    this.toggle_rating_filter(value.clone(), cx);
                                });
                            }),
                    );
                }

                let mut resolution_chips = h_flex().flex_wrap().gap_1p5();
                for (res, count) in &gallery.facets.resolutions {
                    let selected = gallery.query.resolutions.contains(res);
                    let view = view.downgrade();
                    let value = *res;
                    resolution_chips = resolution_chips.child(
                        Button::new(SharedString::from(format!("filter-res-{}", res.label())))
                            .xsmall()
                            .compact()
                            .label(format!("{} ({count})", res.label()))
                            .selected(selected)
                            .when(selected, |b| b.primary())
                            .on_click(move |_, _, cx| {
                                _ = view.update(cx, |this, cx| {
                                    this.toggle_resolution_filter(value, cx);
                                });
                            }),
                    );
                }

                let mut tag_chips = h_flex().flex_wrap().gap_1p5();
                for (tag, count) in &gallery.facets.tags {
                    let selected = gallery.query.tags.contains(tag);
                    let view = view.downgrade();
                    let value = tag.clone();
                    tag_chips = tag_chips.child(
                        Button::new(SharedString::from(format!("filter-tag-{tag}")))
                            .xsmall()
                            .compact()
                            .label(format!("{tag} ({count})"))
                            .selected(selected)
                            .when(selected, |b| b.primary())
                            .on_click(move |_, _, cx| {
                                _ = view.update(cx, |this, cx| {
                                    this.toggle_tag_filter(&value, cx);
                                });
                            }),
                    );
                }

                let clear_view = view.downgrade();
                let header = h_flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(Label::new("Filters").font_semibold())
                    .child(
                        Button::new("clear-filters")
                            .xsmall()
                            .ghost()
                            .label("Clear filters")
                            .disabled(!has_filters)
                            .on_click(move |_, _, cx| {
                                _ = clear_view.update(cx, |this, cx| {
                                    this.clear_filters(cx);
                                });
                            }),
                    );

                let body = v_flex()
                    .id("filters-scroll")
                    .max_h(px(400.))
                    .overflow_y_scroll()
                    .gap_3()
                    .when(!gallery.facets.kinds.is_empty(), |s| {
                        s.child(v_flex().gap_1p5().child(section("TYPE")).child(kind_chips))
                    })
                    .when(!gallery.facets.ratings.is_empty(), |s| {
                        s.child(
                            v_flex()
                                .gap_1p5()
                                .child(section("CONTENT RATING"))
                                .child(rating_chips),
                        )
                    })
                    .when(!gallery.facets.resolutions.is_empty(), |s| {
                        s.child(
                            v_flex()
                                .gap_1p5()
                                .child(section("RESOLUTION"))
                                .child(resolution_chips),
                        )
                    })
                    .when(!gallery.facets.tags.is_empty(), |s| {
                        s.child(v_flex().gap_1p5().child(section("TAGS")).child(tag_chips))
                    })
                    .when(
                        gallery.facets.kinds.is_empty()
                            && gallery.facets.ratings.is_empty()
                            && gallery.facets.resolutions.is_empty()
                            && gallery.facets.tags.is_empty(),
                        |s| s.child(muted("No filter options for the current selection.")),
                    );

                v_flex()
                    .w(px(340.))
                    .p_3()
                    .gap_3()
                    .child(header)
                    .child(Divider::horizontal())
                    .child(body)
            })
    }

    fn sort_controls(&self, cx: &mut Context<Self>) -> Div {
        let gallery = cx.entity().downgrade();
        let current_key = self.prefs.sort_key;
        let descending = self.prefs.sort_descending;
        let sort_menu = Button::new("sort-menu")
            .small()
            .icon(if descending {
                IconName::SortDescending
            } else {
                IconName::SortAscending
            })
            .label(current_key.label())
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Corner::TopLeft, move |mut menu, _, cx| {
                if let Some(gallery) = gallery.upgrade() {
                    let state = gallery.read(cx);
                    menu = menu.action_context(state.focus.clone());
                    let current = state.prefs.sort_key;
                    for key in browse::SortKey::ALL {
                        let g = gallery.downgrade();
                        menu = menu.item(
                            PopupMenuItem::new(key.label())
                                .checked(key == current)
                                .on_click(move |_, window, cx| {
                                    _ = g.update(cx, |this, cx| {
                                        this.set_sort_key(key, cx);
                                        this.focus.focus(window);
                                    });
                                }),
                        );
                    }
                }
                menu
            });

        let dir_button = Button::new("sort-direction")
            .small()
            .icon(if descending {
                IconName::ArrowDown
            } else {
                IconName::ArrowUp
            })
            .tooltip(if descending {
                "Descending (click for ascending)"
            } else {
                "Ascending (click for descending)"
            })
            // Space or Enter keeps focus here; a mouse click returns
            // keyboard focus to the grid.
            .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                this.toggle_sort_direction(cx);
                if !event.is_keyboard() {
                    this.focus.focus(window);
                }
            }));

        h_flex().items_center().gap_1().child(sort_menu).child(
            div()
                .focus_target("header/sort-direction")
                .child(dir_button),
        )
    }

    fn refresh_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let button = Button::new("refresh-library")
            .small()
            .icon(IconName::Redo2)
            .loading(self.refreshing)
            .tooltip(if self.refreshing {
                "Refreshing installed wallpapers…"
            } else {
                "Refresh installed wallpapers (Ctrl+R)"
            })
            .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                this.refresh_library(cx);
                if !event.is_keyboard() {
                    this.focus.focus(window);
                }
            }));
        div().focus_target("header/refresh").child(button)
    }

    fn diagnostics_popover(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity().downgrade();
        let focus = self.focus.clone();
        let skipped_count = self.skipped.len();
        let has_coll_err = self.collections_error.is_some();
        let has_renderer_warn = self.has_renderer_web_warning();
        let extra = usize::from(has_coll_err) + usize::from(has_renderer_warn);
        let label = match (skipped_count, has_coll_err, has_renderer_warn) {
            (0, true, false) => "Collections error".to_owned(),
            (0, false, true) => "Renderer warning".to_owned(),
            (n, false, false) => format!("{n} skipped"),
            (n, _, _) => format!("{} warnings", n + extra),
        };
        Popover::new("gallery-diagnostics")
            .on_open_change(move |open, window, _| {
                if !open {
                    focus.focus(window);
                }
            })
            .anchor(Corner::TopRight)
            .trigger(
                Button::new("diagnostics-trigger")
                    .small()
                    .warning()
                    .icon(IconName::TriangleAlert)
                    .label(label),
            )
            .content(move |_, _, cx| {
                let Some(view) = view.upgrade() else {
                    return v_flex();
                };
                let gallery = view.read(cx);
                let mut body = v_flex()
                    .id("diagnostics-scroll")
                    .max_h(px(360.))
                    .overflow_y_scroll()
                    .gap_3();

                if let Some(err) = &gallery.collections_error {
                    body = body.child(
                        v_flex()
                            .gap_1()
                            .p_2()
                            .rounded(px(7.))
                            .bg(rgb(WARN_BG))
                            .border_1()
                            .border_color(rgb(WARN_EDGE))
                            .child(
                                Label::new("Collections file could not be loaded")
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(rgb(WARN_FG)),
                            )
                            .child(Label::new(err.clone()).text_xs().text_color(rgb(WARN_FG)))
                            .child(
                                muted("Writes are disabled until the file is fixed and refreshed.")
                                    .text_xs(),
                            ),
                    );
                }

                if let Some(diag) = gallery
                    .has_renderer_web_warning()
                    .then(|| gallery.renderer_web_diagnostic())
                    .flatten()
                {
                    let binary_note = diag
                        .resolved_binary
                        .as_ref()
                        .map(|p| p.display().to_string());
                    body = body.child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap_1p5()
                            .child(section("RENDERER"))
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap_2()
                                    .p_3()
                                    .rounded(px(7.))
                                    .bg(rgb(WARN_BG))
                                    .border_1()
                                    .border_color(rgb(WARN_EDGE))
                                    .child(
                                        h_flex()
                                            .min_w_0()
                                            .items_start()
                                            .gap_2()
                                            .child(
                                                Icon::new(IconName::TriangleAlert)
                                                    .small()
                                                    .flex_shrink_0()
                                                    .mt(px(1.))
                                                    .text_color(rgb(WARN_FG)),
                                            )
                                            .child(
                                                div().min_w_0().flex_1().child(
                                                    Label::new("Web wallpaper startup issue")
                                                        .text_xs()
                                                        .font_semibold()
                                                        .text_color(rgb(WARN_FG)),
                                                ),
                                            ),
                                    )
                                    .child(
                                        Label::new(diag.summary.clone())
                                            .text_xs()
                                            .text_color(rgb(WARN_FG)),
                                    )
                                    .when_some(binary_note, |card, path| {
                                        card.child(
                                            div()
                                                .w_full()
                                                .min_w_0()
                                                .px_2()
                                                .py_1()
                                                .rounded(px(5.))
                                                .bg(rgb(0x1e2020))
                                                .child(
                                                    Label::new(path)
                                                        .font_family("monospace")
                                                        .text_xs()
                                                        .text_color(rgb(INK)),
                                                ),
                                        )
                                    })
                                    .child(
                                        Label::new(diag.guidance_text().to_owned())
                                            .text_xs()
                                            .text_color(rgb(WARN_FG)),
                                    ),
                            ),
                    );
                }

                if !gallery.skipped.is_empty() {
                    let mut rows = v_flex().gap_2();
                    let total = gallery.skipped.len();
                    for (i, item) in gallery.skipped.iter().enumerate() {
                        rows = rows.child(
                            v_flex()
                                .gap_0p5()
                                .when(i + 1 < total, |row| {
                                    row.pb_2().border_b_1().border_color(rgb(EDGE))
                                })
                                .child(
                                    Label::new(item.path.display().to_string())
                                        .text_xs()
                                        .font_family("monospace"),
                                )
                                .child(muted(item.reason.clone()).text_xs()),
                        );
                    }
                    body = body.child(
                        v_flex()
                            .gap_1p5()
                            .child(section("SKIPPED ITEMS"))
                            .child(rows),
                    );
                }

                v_flex()
                    .w(px(380.))
                    .p_3()
                    .gap_3()
                    .child(Label::new("Library diagnostics").font_semibold())
                    .child(Divider::horizontal())
                    .child(body)
            })
    }
}
