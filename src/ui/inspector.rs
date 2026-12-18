use super::{
    EDGE, MUTED, WARN_BG, WARN_EDGE, WARN_FG, focus_scroll::FocusTarget, friendly_kind, muted,
    section, workshop,
};
use crate::{Gallery, media, preferences::ThumbnailSize, surface};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Icon, IconName, Selectable, Sizable, StyledExt,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    collapsible::Collapsible,
    divider::Divider,
    h_flex,
    label::Label,
    menu::{DropdownMenu, PopupMenuItem},
    popover::Popover,
    switch::Switch,
    tag::Tag,
    v_flex,
};
use wpe_gallery::library::{self, GroupMode};

fn detail_row(name: &'static str, value: String) -> Div {
    h_flex()
        .justify_between()
        .gap_2()
        .child(muted(name))
        .child(Label::new(value).text_sm())
}

impl Gallery {
    fn output_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let output = self.selected_output();
        let gallery = cx.entity().downgrade();
        let caption = output.map(|o| o.label().to_owned()).unwrap_or_else(|| {
            if self.output.is_some() {
                "Display disconnected".into()
            } else {
                "No connected displays".into()
            }
        });
        Button::new("output")
            .small()
            .label(caption)
            .tooltip(if let (None, Some(key)) = (output, &self.output) {
                format!("{} is disconnected", key.label())
            } else {
                "Display targets and profiles".into()
            })
            .icon(IconName::PanelBottom)
            .dropdown_caret(true)
            .disabled(self.manual_change_busy())
            .dropdown_menu_with_anchor(Corner::TopRight, move |mut menu, _, cx| {
                if let Some(gallery) = gallery.upgrade() {
                    let state = gallery.read(cx);
                    menu = menu.action_context(state.focus.clone());
                    for output in &state.outputs {
                        let key = output.key();
                        let selected = state.output.as_ref() == Some(&key);
                        let snapshot = output.clone();
                        let label = if output.label() == output.name {
                            output.name.clone()
                        } else {
                            format!("{}   ·   {}", output.label(), output.name)
                        };
                        let gallery = gallery.downgrade();
                        menu = menu.item(
                            PopupMenuItem::new(format!(
                                "{label}   ·   {} × {}",
                                output.width, output.height
                            ))
                            .checked(selected)
                            .on_click(move |_, window, cx| {
                                _ = gallery.update(cx, |this, cx| {
                                    if this.outputs.contains(&snapshot) {
                                        this.output = Some(key.clone());
                                    }
                                    this.focus.focus(window);
                                    cx.notify();
                                });
                            }),
                        );
                    }
                    if !state.outputs.is_empty() {
                        menu = menu.separator();
                    }
                    for (mode, title) in [
                        (None, "Independent"),
                        (Some(GroupMode::Clone), "Clone across connected displays"),
                        (Some(GroupMode::Span), "Span across connected displays"),
                    ] {
                        let gallery = gallery.downgrade();
                        menu = menu.item(
                            PopupMenuItem::new(title)
                                .checked(mode == state.display_mode())
                                .disabled(mode.is_some() && state.outputs.len() < 2)
                                .on_click(move |_, window, cx| {
                                    _ = gallery.update(cx, |this, cx| {
                                        this.display_mode_draft = Some(mode);
                                        this.focus.focus(window);
                                        cx.notify();
                                    });
                                }),
                        );
                    }
                    if state.assignments.group.is_some() {
                        let gallery = gallery.downgrade();
                        menu = menu.item(
                            PopupMenuItem::new("Restore independent assignments")
                                .disabled(
                                    !state
                                        .outputs
                                        .iter()
                                        .any(|out| state.assignments.get(out).is_some()),
                                )
                                .on_click(move |_, window, cx| {
                                    _ = gallery.update(cx, |this, cx| {
                                        this.focus.focus(window);
                                        let snapshot = this.outputs.clone();
                                        this.run_display_change(
                                            move || {
                                                crate::backend::Platform
                                                    .restore_independent(&snapshot)
                                            },
                                            None,
                                            cx,
                                        );
                                    });
                                }),
                        );
                    }
                    let save = gallery.downgrade();
                    menu = menu.separator().item(
                        PopupMenuItem::new("Save display profile…")
                            .disabled(state.assignments.is_empty())
                            .on_click(move |_, window, cx| {
                                let save = save.clone();
                                window.defer(cx, move |window, cx| {
                                    _ = save.update(cx, |this, cx| {
                                        this.open_display_profile_dialog(window, cx);
                                    });
                                });
                            }),
                    );
                    match library::load_profiles(&state.env.assignments_path) {
                        Ok(profiles) => {
                            for name in profiles.into_keys() {
                                let gallery = gallery.downgrade();
                                menu = menu.item(
                                    PopupMenuItem::new(format!("Restore profile “{name}”"))
                                        .disabled(state.outputs.is_empty())
                                        .on_click(move |_, window, cx| {
                                            _ = gallery.update(cx, |this, cx| {
                                                this.focus.focus(window);
                                                this.restore_display_profile(name.clone(), cx);
                                            });
                                        }),
                                );
                            }
                        }
                        Err(_) => {
                            menu = menu.item(
                                PopupMenuItem::new("Display profiles unavailable").disabled(true),
                            );
                        }
                    }
                }
                menu
            })
    }

    fn settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity().downgrade();
        let focus = self.focus.clone();
        Popover::new("gallery-settings")
            .on_open_change(move |open, window, _| {
                if !open {
                    focus.focus(window);
                }
            })
            .anchor(Corner::TopRight)
            .trigger(
                Button::new("settings-gear")
                    .small()
                    .ghost()
                    .icon(IconName::Settings)
                    .tooltip("Gallery settings"),
            )
            .content(move |_, _, cx| {
                let Some(view) = view.upgrade() else {
                    return v_flex();
                };
                let gallery = view.read(cx);
                let mut sizes = h_flex().gap_1();
                for (size, label) in [
                    (ThumbnailSize::Small, "Small"),
                    (ThumbnailSize::Medium, "Medium"),
                    (ThumbnailSize::Large, "Large"),
                ] {
                    let view = view.downgrade();
                    sizes = sizes.child(
                        Button::new(label)
                            .small()
                            .compact()
                            .label(label)
                            .selected(gallery.prefs.thumbnail_size == size)
                            .when(gallery.prefs.thumbnail_size == size, |b| b.primary())
                            .on_click(move |_, _, cx| {
                                _ = view.update(cx, |this, cx| {
                                    this.set_preference(|p| p.thumbnail_size = size);
                                    this.scroll_selection = true;
                                    cx.notify();
                                });
                            }),
                    );
                }
                let light_view = view.downgrade();
                let filter_view = view.downgrade();
                let reload_view = view.downgrade();
                let motion_view = view.downgrade();
                let playback_view = view.downgrade();
                let automation_view = view.downgrade();
                #[cfg(target_os = "linux")]
                let projects_view = view.downgrade();
                let popover = cx.weak_entity();
                v_flex()
                    .w(px(232.))
                    .p_3()
                    .gap_3()
                    .child(Label::new("Gallery settings").font_semibold())
                    .child(v_flex().gap_1().child(muted("Thumbnail size")).child(sizes))
                    .child(
                        Switch::new("artwork-light")
                            .small()
                            .label("Artwork edge lighting")
                            .checked(gallery.prefs.artwork_lighting)
                            .on_click(move |enable, _, cx| {
                                _ = light_view.update(cx, |this, cx| {
                                    this.set_preference(|p| p.artwork_lighting = *enable);
                                    cx.notify();
                                });
                            }),
                    )
                    .child(Divider::horizontal())
                    .child(
                        Switch::new("safe-filter")
                            .small()
                            .label("Safe only")
                            .checked(gallery.safe_only)
                            .on_click(move |enable, _, cx| {
                                _ = filter_view.update(cx, |this, cx| {
                                    this.safe_only = *enable;
                                    this.scroll_selection = true;
                                    this.rebuild_visible(cx);
                                });
                            }),
                    )
                    .child(
                        muted(format!(
                            "{} of {} wallpapers shown",
                            gallery.visible.len(),
                            gallery.items.len()
                        ))
                        .text_xs(),
                    )
                    .child(
                        Button::new("reload")
                            .small()
                            .label("Reload reviews")
                            .icon(IconName::Redo2)
                            .on_click(move |_, _, cx| {
                                _ = reload_view.update(cx, |this, cx| this.refresh_safety(cx));
                            }),
                    )
                    .child(Divider::horizontal())
                    .child(
                        h_flex()
                            .justify_between()
                            .gap_2()
                            .child(Label::new(if gallery.prefs.animate_preview {
                                "Preview motion on"
                            } else {
                                "Preview motion off"
                            }))
                            .child(
                                Button::new("preview-motion")
                                    .small()
                                    .compact()
                                    .label(if gallery.prefs.animate_preview {
                                        "Pause"
                                    } else {
                                        "Resume"
                                    })
                                    .tooltip("Toggle preview animation (Ctrl+Shift+M)")
                                    .on_click(move |_, _, cx| {
                                        _ = motion_view
                                            .update(cx, |this, cx| this.toggle_preview_motion(cx));
                                    }),
                            ),
                    )
                    .when(cfg!(target_os = "linux"), |settings| {
                        #[cfg(target_os = "linux")]
                        let settings = {
                            let projects_popover = popover.clone();
                            settings.child(
                                Button::new("local-projects")
                                    .small()
                                    .label("Local projects…")
                                    .tooltip("Local projects (Ctrl+Shift+J)")
                                    .on_click(move |_, window, cx| {
                                        _ = projects_popover
                                            .update(cx, |state, cx| state.dismiss(window, cx));
                                        _ = projects_view.update(cx, |this, cx| {
                                            this.open_local_projects(window, cx)
                                        });
                                    }),
                            )
                        };
                        let automation_popover = popover.clone();
                        settings
                            .child(
                                Button::new("automation-settings")
                                    .small()
                                    .label("Playlists and schedules…")
                                    .tooltip("Playlists and schedules (Ctrl+Shift+L)")
                                    .on_click(move |_, window, cx| {
                                        _ = automation_popover
                                            .update(cx, |state, cx| state.dismiss(window, cx));
                                        _ = automation_view.update(cx, |this, cx| {
                                            this.open_automation(window, cx)
                                        });
                                    }),
                            )
                            .child(
                                Button::new("playback-settings")
                                    .small()
                                    .label("Wallpaper playback…")
                                    .tooltip("Wallpaper playback settings (Ctrl+Shift+P)")
                                    .on_click(move |_, window, cx| {
                                        _ = popover
                                            .update(cx, |state, cx| state.dismiss(window, cx));
                                        _ = playback_view.update(cx, |this, cx| {
                                            this.focus.focus(window);
                                            this.open_playback_settings(window, cx);
                                        });
                                    }),
                            )
                    })
            })
    }

    fn review(&self, cx: &mut Context<Self>) -> AnyElement {
        let status = &self.safety[self.selected];
        if !status.allowed {
            return v_flex()
                .gap_1()
                .child(Label::new(format!("{} · Apply unavailable", status.label)).font_medium())
                .child(muted(status.reason.clone()))
                .into_any_element();
        }
        let Some(review) = &status.review else {
            return muted("Marked safe").into_any_element();
        };
        Collapsible::new()
            .open(self.review_open)
            .child(
                div().focus_target("inspector/review").child(
                    Button::new("review")
                        .ghost()
                        .compact()
                        .small()
                        .icon(if self.review_open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .label("Review details")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.review_open = !this.review_open;
                            cx.notify();
                        })),
                ),
            )
            .content(
                v_flex()
                    .gap_1()
                    .pt_2()
                    .child(muted(format!("{} · {}", review.reviewer, review.reviewed)))
                    .child(
                        muted(if review.notes.trim().is_empty() {
                            "No notes".to_owned()
                        } else {
                            review.notes.clone()
                        })
                        .text_sm(),
                    )
                    .child(section("SHA-256"))
                    .child(
                        muted(review.content_hash.clone())
                            .font_family("monospace")
                            .text_xs(),
                    ),
            )
            .into_any_element()
    }

    fn collections_section(&self, item_id: &str, cx: &mut Context<Self>) -> Div {
        let mut block = v_flex().items_start().gap_2().child(section("COLLECTIONS"));
        if self.collections_error.is_some() {
            return block.child(
                muted("Collections are unavailable until collections.json is fixed and refreshed.")
                    .text_xs(),
            );
        }
        if self.collections.collections.is_empty() {
            block = block.child(muted("No collections yet.").text_xs());
        } else {
            let mut list = v_flex().w_full().gap_1p5();
            for (name, members) in &self.collections.collections {
                let checked = members.contains(item_id);
                let coll_name = name.clone();
                let id = item_id.to_owned();
                let checkbox = Checkbox::new(SharedString::from(format!("coll-check-{name}")))
                    .label(name.clone())
                    .checked(checked);
                // Kit's own `on_click` hides whether the keyboard or the mouse
                // clicked. Space keeps focus on the checkbox; a mouse click
                // returns keyboard focus to the grid. This listener bypasses
                // Kit's disabled check: guard it if the checkbox ever becomes
                // `.disabled`.
                let checkbox = StatefulInteractiveElement::on_click(
                    checkbox,
                    cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.toggle_collection_membership(&coll_name, &id, cx);
                        if !event.is_keyboard() {
                            this.focus.focus(window);
                        }
                    }),
                );
                list = list.child(
                    div()
                        .focus_target(format!("inspector/collection-{name}"))
                        .child(checkbox),
                );
            }
            block = block.child(list);
        }
        let initial_id = item_id.to_owned();
        block.child(
            div().focus_target("inspector/new-collection").child(
                Button::new("new-collection")
                    .small()
                    .icon(IconName::Plus)
                    .label("New collection…")
                    // Opened by Space or Enter, the dialog returns focus
                    // here when it closes; opened by a click, to the grid.
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if !event.is_keyboard() {
                            this.focus.focus(window);
                        }
                        this.open_new_collection_dialog(Some(initial_id.clone()), window, cx);
                    })),
            ),
        )
    }

    fn stop_control(&self, cx: &mut Context<Self>) -> Div {
        h_flex()
            .justify_between()
            .gap_2()
            .child(muted("Automation running"))
            .child(
                Button::new("stop-automation-footer")
                    .small()
                    .label("Stop")
                    .on_click(cx.listener(|this, _, _, cx| this.stop_automation(cx))),
            )
    }

    pub(super) fn details(&self, cx: &mut Context<Self>) -> Div {
        let pane = v_flex()
            .relative()
            .h_full()
            .w_full()
            .min_w_0()
            .bg(rgba(0x2426269c));
        let tools = h_flex()
            .justify_between()
            .gap_2()
            .px_5()
            .h(px(52.))
            .flex_shrink_0()
            .child(self.output_menu(cx))
            .child(self.settings(cx));
        let Some(item) = self.selected_visible().map(|i| &self.items[i]) else {
            return pane.child(tools).child(
                v_flex()
                    .p_5()
                    .gap_2()
                    .child(muted("Select a wallpaper to inspect it."))
                    .when(self.automation_running(), |body| {
                        body.child(self.stop_control(cx))
                    })
                    .when(!self.status.is_empty(), |s| {
                        s.child(muted(self.status.clone()).text_xs())
                    }),
            );
        };
        let current = self.large.get(self.large_frame);
        let image = current
            .or_else(|| self.thumbnails.get(&self.selected)?.preview.as_ref())
            .map(|f| f.image.clone());
        let allowed = self.safety[self.selected].allowed;
        let unsupported = item.unsupported.as_deref();
        let renderer_warning = self.renderer_warning_for(item);
        let applicable = allowed && unsupported.is_none();
        let item_id = item.id.clone();
        let collections_unavailable = self.collections_error.is_some();
        let is_fav = !collections_unavailable && self.collections.is_favourite(&item_id);
        let preview_height = image.as_ref().map_or(180., |image| {
            let size = image.size(0);
            ((self.sidebar_width - 40.) * size.height.0 as f32 / size.width.0.max(1) as f32)
                .clamp(150., 300.)
        });
        let frame_width = (self.sidebar_width - 40.).max(1.);
        let gallery = cx.weak_entity();
        let generation = self.generation;
        let preview_visible = self.preview_visible;
        let art = v_flex()
            .relative()
            .w_full()
            .h(px(preview_height))
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .map(|s| match image {
                Some(image) => {
                    let size = image.size(0);
                    let ratio = size.width.0 as f32 / size.height.0.max(1) as f32;
                    let width = frame_width.min(preview_height * ratio);
                    let height = width / ratio;
                    let pad_x = width * surface::SPILL_FRACTION;
                    let pad_y = height * surface::SPILL_FRACTION;
                    let reflection = current.filter(|_| self.prefs.artwork_lighting);
                    s.child(
                        div()
                            .relative()
                            .w(px(width))
                            .h(px(height))
                            .when_some(reflection, |frame, selected| {
                                frame.child(
                                    img(selected.reflection.clone())
                                        .absolute()
                                        .left(px(-pad_x))
                                        .top(px(-pad_y))
                                        .w(px(width + 2. * pad_x))
                                        .h(px(height + 2. * pad_y))
                                        .object_fit(ObjectFit::Fill),
                                )
                            })
                            .child(
                                img(image)
                                    .id(("selected", generation))
                                    .size_full()
                                    .rounded(px(8.))
                                    .object_fit(ObjectFit::Contain),
                            )
                            .when(self.large.len() > 1, |frame| {
                                let (pad_x, pad_y) = if reflection.is_some() {
                                    (pad_x, pad_y)
                                } else {
                                    (0., 0.)
                                };
                                frame.child(
                                    canvas(
                                        move |bounds, window, cx| {
                                            let visible =
                                                bounds.intersects(&window.content_mask().bounds);
                                            if visible != preview_visible {
                                                window.defer(cx, move |_, cx| {
                                                    _ = gallery.update(cx, |this, cx| {
                                                        if this.generation == generation
                                                            && this.large.len() > 1
                                                        {
                                                            this.preview_visible = visible;
                                                            this.sync_preview_animation(cx);
                                                        }
                                                    });
                                                });
                                            }
                                        },
                                        |_, (), _, _| {},
                                    )
                                    .absolute()
                                    .left(px(-pad_x))
                                    .top(px(-pad_y))
                                    .w(px(width + 2. * pad_x))
                                    .h(px(height + 2. * pad_y)),
                                )
                            }),
                    )
                }
                None => s
                    .bg(rgb(0x171919))
                    .rounded(px(8.))
                    .child(muted("Preview unavailable")),
            });
        let tags = h_flex().flex_wrap().gap_1p5().children(
            item.tags
                .iter()
                .map(|t| Tag::secondary().outline().small().child(t.clone())),
        );
        let fav_id = item_id.clone();
        let title_row = h_flex()
            .items_start()
            .justify_between()
            .gap_2()
            .child(
                div().min_w_0().flex_1().child(
                    Label::new(item.title.clone())
                        .text_size(px(25.))
                        .line_height(px(31.))
                        .font_semibold(),
                ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .focus_target("inspector/favourite")
                    .child(
                        Button::new("toggle-favourite")
                            .small()
                            .flex_shrink_0()
                            .icon(
                                Icon::new(IconName::Star)
                                    .when(!is_fav, |i| i.text_color(rgb(MUTED))),
                            )
                            .selected(is_fav)
                            .when(is_fav, |b| b.primary())
                            .disabled(collections_unavailable)
                            .tooltip(if collections_unavailable {
                                "Favourites unavailable (collections.json error)"
                            } else if is_fav {
                                "Remove from favourites (Ctrl+D)"
                            } else {
                                "Add to favourites (Ctrl+D)"
                            })
                            // Space or Enter keeps focus here; a mouse
                            // click returns keyboard focus to the grid.
                            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                                this.toggle_favourite_id(&fav_id, cx);
                                if !event.is_keyboard() {
                                    this.focus.focus(window);
                                }
                            })),
                    ),
            );

        // Renderer gaps are confirmed for scenes only; web audio and input
        // were not tested.
        let scene = item.kind.eq_ignore_ascii_case("scene");
        let gaps = &self.renderer_gaps;
        let tested_build = gaps.tested_build.as_ref().filter(|_| scene);
        let audio_notice = tested_build.map(|build| {
            format!(
                "This renderer build ({build}) captures sound in mono, so left and right \
                 react the same, and particles set to swirl with sound stay still."
            )
        });
        let cursor_notice = if scene && item.cursor_events && gaps.cursor_events {
            Some("This renderer doesn’t send clicks or pointer movement to these scripts.".into())
        } else if item.cursor_button {
            tested_build.map(|build| {
                format!(
                    "This renderer build ({build}) never reports a pressed button to these \
                     scripts, so clicks and drags do nothing."
                )
            })
        } else {
            None
        };
        let fields = v_flex()
            .gap_2()
            .child(detail_row("Type", friendly_kind(&item.kind)))
            .when(scene && (item.cursor_events || item.cursor_button), |fields| {
                fields.child(
                    v_flex()
                        .gap_1()
                        .items_start()
                        .debug_selector(|| "pointer-reactive".into())
                        .child(detail_row("Pointer reactive", "Scripted in scene".into()).w_full())
                        .when_some(cursor_notice, |row, notice| {
                            row.child(
                                div()
                                    .debug_selector(|| "cursor-notice".into())
                                    .child(muted(notice).text_xs()),
                            )
                        }),
                )
            })
            .when(item.audio_reactive, |fields| {
                fields.child(
                    v_flex()
                        .gap_1()
                        .items_start()
                        .child(detail_row("Audio reactive", "Declared in project".into()).w_full())
                        .map(|row| match audio_notice {
                            Some(notice) => row.child(
                                div()
                                    .debug_selector(|| "audio-notice".into())
                                    .child(muted(notice).text_xs()),
                            ),
                            None => row.child(
                                div().debug_selector(|| "audio-hint".into()).child(
                                    muted("Audio response depends on the installed renderer.")
                                        .text_xs(),
                                ),
                            ),
                        })
                        .when(cfg!(target_os = "linux"), |row| {
                            row.child(
                                div().focus_target("inspector/playback").child(
                                div()
                                    .debug_selector(|| "audio-playback-link".into())
                                    .child(
                                        Button::new("audio-playback-settings")
                                            .small()
                                            .outline()
                                            .label("Wallpaper playback…")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.open_playback_settings(window, cx);
                                            })),
                                    ),
                            ))
                        }),
                )
            })
            .child(detail_row(
                "Content rating",
                item.meta.rating.label().to_owned(),
            ))
            .child(detail_row(
                "Resolution",
                media::format_resolution(item.resolution),
            ))
            .child(detail_row("Size", media::format_size(item.size)))
            .child(detail_row(
                "Updated",
                item.updated
                    .map(media::format_date)
                    .unwrap_or_else(|| "Unknown".into()),
            ))
            .child(detail_row(
                "Added",
                item.added
                    .map(media::format_date)
                    .unwrap_or_else(|| "Unknown".into()),
            ))
            .when_some(item.steam, |fields, steam| {
                fields
                    .child(
                        detail_row(
                            "Steam",
                            if steam.update_waiting {
                                "Update waiting"
                            } else {
                                "Downloaded"
                            }
                            .into(),
                        )
                        .debug_selector(|| "steam-download-state".into()),
                    )
                    .when(steam.update_waiting, |fields| {
                        fields.child(
                            div().debug_selector(|| "steam-update-hint".into()).child(
                                muted("Refresh (Ctrl\u{2060}+\u{2060}R) once Steam downloads it.")
                                    .text_xs(),
                            ),
                        )
                    })
            })
            .child(detail_row("Workshop ID", item.id.clone()))
            .when_some(
                workshop::item_url(&item.id).zip(workshop::steam_url(&item.id)),
                |fields, (url, steam_url)| {
                    fields.child(
                        h_flex()
                            .flex_wrap()
                            .gap_2()
                            .focus_target("inspector/workshop-links")
                            .child(workshop::link(
                                "open-workshop-item",
                                "Open Workshop page",
                                "Open this wallpaper’s Steam page in your browser (Alt+Shift+W)",
                                url,
                            ))
                            .child(workshop::link(
                                "open-in-steam",
                                "Open in Steam",
                                "Open this wallpaper’s page in the Steam app to subscribe, unsubscribe or rate it",
                                steam_url,
                            )),
                    )
                },
            )
            .child(detail_row(
                "Properties",
                item.properties
                    .as_object()
                    .map_or(0, |p| p.len())
                    .to_string(),
            ));
        let body = self
            .inspector_scroll
            .area(
                "inspector-body",
                v_flex()
                    .child(
                        v_flex().gap_4().px_5().pb_4().pt_4().child(art).child(
                            v_flex()
                                .gap_2()
                                .child(title_row)
                                .when(!item.tags.is_empty(), |s| s.child(tags)),
                        ),
                    )
                    .child(
                        v_flex()
                            .px_5()
                            .pb_5()
                            .gap_4()
                            .when_some(renderer_warning, |s, _diag| {
                                s.child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .gap_1p5()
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
                                                .mt(px(2.))
                                                .text_color(rgb(WARN_FG)),
                                        )
                                        .child(
                                            div().min_w_0().flex_1().child(
                                                Label::new("Web wallpaper startup issue")
                                                    .text_sm()
                                                    .font_semibold()
                                                    .text_color(rgb(WARN_FG)),
                                            ),
                                        ),
                                )
                                .child(
                                    Label::new(
                                        "This renderer build can crash starting web wallpapers \
                                         (upstream #628). Wait for an upstream fix; do not disable \
                                         the browser sandbox or set global loader overrides. Open \
                                         Renderer warning for details.",
                                    )
                                    .text_xs()
                                    .text_color(rgb(WARN_FG)),
                                ),
                        )
                            })
                            .child(Divider::horizontal())
                            .child(fields)
                            .child(Divider::horizontal())
                            .child(self.collections_section(&item_id, cx))
                            .when_some(self.properties_section(item, cx), |s, properties| {
                                s.child(Divider::horizontal()).child(properties)
                            })
                            .when(!item.description.trim().is_empty(), |s| {
                                s.child(Divider::horizontal()).child(
                                    v_flex()
                                        .gap_1()
                                        .child(section("DESCRIPTION"))
                                        .child(muted(item.description.clone())),
                                )
                            })
                            .child(Divider::horizontal())
                            .child(
                                v_flex()
                                    .items_start()
                                    .gap_1()
                                    .child(section("VERIFICATION"))
                                    .when(allowed, |s| {
                                        s.child(
                                            h_flex()
                                                .gap_2()
                                                .child(
                                                    Icon::new(IconName::CircleCheck)
                                                        .small()
                                                        .text_color(rgb(0xaacdb5)),
                                                )
                                                .child(Label::new("Verified safe")),
                                        )
                                    })
                                    .child(self.review(cx)),
                            )
                            .when_some(unsupported, |s, reason| {
                                s.child(Divider::horizontal()).child(
                                    v_flex()
                                        .gap_1()
                                        .child(section("COMPATIBILITY"))
                                        .child(
                                            Label::new("Unsupported · Apply unavailable")
                                                .font_medium(),
                                        )
                                        .child(muted(reason.to_owned())),
                                )
                            }),
                    ),
            )
            .debug_selector(|| "inspector-body".into())
            .min_h_0()
            .flex_1();
        let shared = self.display_mode().is_none()
            && self.selected_output().is_some_and(|target| {
                self.outputs.iter().any(|output| {
                    output.name != target.name
                        && self
                            .assignments
                            .get(output)
                            .is_some_and(|assignment| assignment.wallpaper_id == item.id)
                        && (item
                            .properties
                            .as_object()
                            .is_some_and(|map| !map.is_empty())
                            || self
                                .assignments
                                .get(output)
                                .is_some_and(|a| !a.properties.is_empty()))
                })
            });
        let footer = v_flex()
            .flex_shrink_0()
            .px_5()
            .py_4()
            .gap_2()
            .border_t_1()
            .border_color(rgb(EDGE))
            .when(shared, |s| {
                s.child(
                    muted(
                        "Apply shares these properties with other displays using this wallpaper.",
                    )
                    .text_xs(),
                )
            })
            .when(!self.status.is_empty(), |s| {
                s.child(muted(self.status.clone()))
            })
            .when(self.automation_running(), |footer| {
                footer.child(self.stop_control(cx))
            })
            .child(
                div().w_full().focus_target("inspector/apply").child(
                    Button::new("apply")
                        .primary()
                        .large()
                        .w_full()
                        .when(
                            !self.manual_change_busy()
                                && self.selected_output().is_some()
                                && (self.display_mode().is_none() || self.outputs.len() >= 2),
                            |button| button.icon(IconName::Check),
                        )
                        .label(if self.manual_change_busy() {
                            "Applying…".to_owned()
                        } else if self.display_mode().is_some() && self.outputs.len() < 2 {
                            "Connect another display".to_owned()
                        } else {
                            self.display_mode().map_or_else(
                                || {
                                    self.selected_output().map_or_else(
                                        || "Apply wallpaper".into(),
                                        |o| format!("Apply to {}", o.label()),
                                    )
                                },
                                |mode| {
                                    format!(
                                        "{} on {} displays",
                                        match mode {
                                            GroupMode::Clone => "Clone",
                                            GroupMode::Span => "Span",
                                        },
                                        self.outputs.len()
                                    )
                                },
                            )
                        })
                        .disabled(
                            self.manual_change_busy()
                                || !applicable
                                || self.selected_output().is_none()
                                || (self.display_mode().is_some() && self.outputs.len() < 2)
                                || self.properties_invalid(item),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.apply(cx))),
                ),
            );
        pane.child(tools).child(body).child(footer)
    }
}
