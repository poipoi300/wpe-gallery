use super::{
    WARN_FG,
    dialogs::tab_within,
    focus_scroll::{FocusScroll, FocusTarget},
    muted,
};
use crate::{Gallery, gallery_automation::niri_socket};
use anyhow::{Context as _, Result, ensure};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Selectable, Sizable, WindowExt,
    button::{Button, ButtonVariants},
    divider::Divider,
    h_flex,
    input::{Input, InputState},
    label::Label,
    menu::{DropdownMenu, PopupMenuItem},
    v_flex,
};
use wpe_gallery::{
    automation::{self, Playlist, Settings},
    library,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Playlists,
    Schedules,
    Applications,
}

#[derive(Clone, Copy)]
enum ProfileField {
    Schedule,
    Application,
    Shortcut,
}

struct Editor {
    gallery: WeakEntity<Gallery>,
    original: Settings,
    draft: Settings,
    profiles: Vec<String>,
    profile_error: Option<String>,
    playlist_name: Entity<InputState>,
    interval: Entity<InputState>,
    time: Entity<InputState>,
    app_id: Entity<InputState>,
    schedule_profile: Option<String>,
    application_profile: Option<String>,
    tab: Tab,
    message: Option<Result<(), String>>,
    _keys: Option<Subscription>,
    /// Keeps the focused control in view.
    scroll: FocusScroll,
}

fn field(label: &'static str, content: impl IntoElement) -> Div {
    v_flex()
        .gap_1()
        .min_w_0()
        .child(muted(label))
        .child(content)
        // Fields share wrapping rows that can be taller than the options area.
        .focus_target(format!("automation/field-{label}"))
}

impl Gallery {
    pub(crate) fn open_automation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !cfg!(target_os = "linux") {
            return;
        }
        self.focus.focus(window);
        let original = match Settings::read(&self.automation_path()) {
            Ok(settings) => settings,
            Err(error) => {
                let message = format!("{error:#}");
                window.open_dialog(cx, move |dialog, _, _| {
                    dialog
                        .title("Playlists and schedules")
                        .alert()
                        .child(muted(message.clone()))
                });
                return;
            }
        };
        let (profiles, profile_error) = match library::load_profiles(&self.env.assignments_path) {
            Ok(profiles) => (profiles.into_keys().collect(), None),
            Err(error) => (
                Vec::new(),
                Some(format!("Cannot load display profiles. {error:#}")),
            ),
        };
        let gallery = cx.entity();
        let editor = cx.new(|cx| {
            cx.observe(&gallery, |_, _, cx| cx.notify()).detach();
            let mut field = |cx: &mut Context<Editor>, placeholder, value| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(placeholder)
                        .default_value(value)
                })
            };
            let interval = original
                .playlist()
                .map(|list| list.interval_seconds.to_string())
                .unwrap_or_default();
            Editor {
                gallery: gallery.downgrade(),
                draft: original.clone(),
                original,
                profiles,
                profile_error,
                playlist_name: field(cx, "New playlist name", String::new()),
                interval: field(cx, "300", interval),
                time: field(cx, "HH:MM", String::new()),
                app_id: field(cx, "org.example.App", String::new()),
                schedule_profile: None,
                application_profile: None,
                tab: Tab::Playlists,
                message: None,
                _keys: None,
                scroll: FocusScroll::new("automation-options"),
            }
        });
        let content = editor.clone();
        window.open_dialog(cx, move |dialog, window, _| {
            dialog
                .title("Playlists and schedules")
                .width(px(560.).min(window.viewport_size().width - px(24.)))
                .when(window.viewport_size().height < px(650.), |dialog| {
                    dialog.margin_top(px(12.))
                })
                .child(content.clone())
        });
        if let Some(focus) = window.focused(cx) {
            let keys = cx.intercept_keystrokes(move |event, window, cx| {
                let stroke = &event.keystroke;
                let tab_modifiers = Modifiers {
                    shift: stroke.modifiers.shift,
                    ..Default::default()
                };
                if focus.contains_focused(window, cx)
                    && stroke.key == "tab"
                    && stroke.modifiers == tab_modifiers
                {
                    tab_within(&focus, stroke.modifiers.shift, window, cx);
                    cx.stop_propagation();
                }
            });
            editor.update(cx, |editor, _| editor._keys = Some(keys));
        }
    }
}

impl Editor {
    fn update_interval(&mut self, cx: &App) -> Result<()> {
        if let Some(name) = &self.draft.selected_playlist {
            let list = self
                .draft
                .playlists
                .get_mut(name)
                .expect("selected playlist");
            list.interval_seconds = self
                .interval
                .read(cx)
                .value()
                .trim()
                .parse()
                .context("Enter an interval from 10 to 86400 seconds.")?;
            ensure!(
                (10..=86_400).contains(&list.interval_seconds),
                "Enter an interval from 10 to 86400 seconds."
            );
        }
        Ok(())
    }

    fn set_playlist(&mut self, name: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.draft.selected_playlist = name;
        let seconds = self
            .draft
            .playlist()
            .map(|list| list.interval_seconds.to_string())
            .unwrap_or_default();
        self.interval
            .update(cx, |input, cx| input.set_value(seconds, window, cx));
        self.message = None;
        cx.notify();
    }

    fn playlist(&mut self) -> Option<&mut Playlist> {
        self.draft
            .playlists
            .get_mut(self.draft.selected_playlist.as_ref()?)
    }

    fn edit(&mut self, result: Result<()>, cx: &mut Context<Self>) {
        self.message = result.err().map(|error| Err(format!("{error:#}")));
        cx.notify();
    }

    fn add_list(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<()> {
        self.update_interval(cx)?;
        let name = self.playlist_name.read(cx).value().trim().to_owned();
        ensure!(!name.is_empty(), "Enter a playlist name.");
        ensure!(
            !self.draft.playlists.contains_key(&name),
            "A playlist with that name already exists."
        );
        self.draft
            .playlists
            .insert(name.clone(), Playlist::default());
        self.set_playlist(Some(name), window, cx);
        self.playlist_name
            .update(cx, |input, cx| input.set_value("", window, cx));
        Ok(())
    }

    fn save(&mut self, cx: &mut Context<Self>) -> Result<()> {
        self.update_interval(cx)?;
        let gallery = self.gallery.upgrade().context("Gallery closed.")?;
        if self.draft != self.original {
            self.draft
                .save(&gallery.read(cx).automation_path(), &self.original)?;
            self.original = self.draft.clone();
            gallery.update(cx, |gallery, cx| gallery.stop_automation(cx));
        }
        Ok(())
    }

    fn start(&mut self, cx: &mut Context<Self>) -> Result<()> {
        self.update_interval(cx)?;
        ensure!(
            self.draft == self.original,
            "Save changes before starting automation."
        );
        let gallery = self.gallery.upgrade().context("Gallery closed.")?;
        gallery.update(cx, |gallery, cx| gallery.start_automation(cx))
    }

    fn playlist_picker(&self, cx: &Context<Self>) -> impl IntoElement {
        let names: Vec<_> = self.draft.playlists.keys().cloned().collect();
        let selected = self.draft.selected_playlist.clone();
        let editor = cx.weak_entity();
        Button::new("choose-playlist")
            .small()
            .label(
                selected
                    .clone()
                    .unwrap_or_else(|| "No playlist selected".into()),
            )
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for name in std::iter::once(None).chain(names.iter().cloned().map(Some)) {
                    let editor = editor.clone();
                    let title = name.clone().unwrap_or_else(|| "No playlist".into());
                    menu = menu.item(
                        PopupMenuItem::new(title)
                            .checked(name == selected)
                            .on_click(move |_, window, cx| {
                                _ = editor.update(cx, |this, cx| match this.update_interval(cx) {
                                    Ok(()) => this.set_playlist(name.clone(), window, cx),
                                    Err(error) => this.edit(Err(error), cx),
                                });
                            }),
                    );
                }
                menu
            })
    }

    fn profile_picker(
        &self,
        id: &'static str,
        field: ProfileField,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let profiles = self.profiles.clone();
        let editor = cx.weak_entity();
        let selected = match field {
            ProfileField::Schedule => &self.schedule_profile,
            ProfileField::Application => &self.application_profile,
            ProfileField::Shortcut => &self.draft.shortcut_profile,
        }
        .clone();
        let shortcut = matches!(field, ProfileField::Shortcut);
        Button::new(id)
            .small()
            .label(selected.clone().unwrap_or_else(|| {
                if shortcut {
                    "No profile shortcut".into()
                } else {
                    "Choose profile".into()
                }
            }))
            .disabled(profiles.is_empty() && selected.is_none())
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for name in std::iter::once(None)
                    .filter(|_| shortcut)
                    .chain(profiles.iter().cloned().map(Some))
                {
                    let editor = editor.clone();
                    let title = name.clone().unwrap_or_else(|| "No profile shortcut".into());
                    menu = menu.item(
                        PopupMenuItem::new(title)
                            .checked(name == selected)
                            .on_click(move |_, _, cx| {
                                _ = editor.update(cx, |this, cx| {
                                    match field {
                                        ProfileField::Schedule => {
                                            this.schedule_profile = name.clone()
                                        }
                                        ProfileField::Application => {
                                            this.application_profile = name.clone()
                                        }
                                        ProfileField::Shortcut => {
                                            this.draft.shortcut_profile = name.clone()
                                        }
                                    }
                                    cx.notify();
                                });
                            }),
                    );
                }
                menu
            })
    }

    fn playlists(&self, cx: &mut Context<Self>) -> Div {
        let gallery = self.gallery.upgrade();
        let gallery = gallery.as_ref().map(|gallery| gallery.read(cx));
        let selected = gallery.and_then(|gallery| {
            gallery
                .selected_visible()
                .map(|index| &gallery.items[index])
        });
        let mut content = v_flex().gap_3().child(
            h_flex()
                .items_end()
                .gap_2()
                .child(field("Playlist to rotate", self.playlist_picker(cx)))
                .child(field("New playlist", Input::new(&self.playlist_name).small()).flex_1())
                .child(
                    Button::new("create-playlist")
                        .small()
                        .label("Create")
                        .on_click(cx.listener(|this, _, window, cx| {
                            let result = this.add_list(window, cx);
                            this.edit(result, cx);
                        })),
                )
                .focus_target("automation/playlist-create"),
        );
        let Some(list) = self.draft.playlist() else {
            return content.child(muted(
                "Create or choose a playlist to set its order and interval.",
            ));
        };
        let already_added =
            selected.is_some_and(|wallpaper| list.wallpapers.contains(&wallpaper.id));
        let add_id = selected
            .filter(|_| !already_added)
            .map(|wallpaper| wallpaper.id.clone());
        content = content
            .child(
                h_flex()
                    .gap_3()
                    .items_end()
                    .flex_wrap()
                    .child(field("Interval (s)", Input::new(&self.interval).small()).w(px(100.)))
                    .child(field(
                        "Order",
                        h_flex()
                            .gap_1()
                            .children([("In order", false), ("Shuffle", true)].map(
                                |(label, shuffled)| {
                                    Button::new(label)
                                        .small()
                                        .label(label)
                                        .selected(shuffled == list.shuffled)
                                        .when(shuffled == list.shuffled, |button| button.primary())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(list) = this.playlist() {
                                                list.shuffled = shuffled;
                                            }
                                            cx.notify();
                                        }))
                                },
                            )),
                    ))
                    .child(field(
                        "Display targets",
                        h_flex().gap_1().children(
                            [("Selected display", false), ("Synchronized", true)].map(
                                |(label, sync)| {
                                    Button::new(label)
                                        .small()
                                        .label(label)
                                        .selected(sync == list.synchronized)
                                        .when(sync == list.synchronized, |button| button.primary())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(list) = this.playlist() {
                                                list.synchronized = sync;
                                            }
                                            cx.notify();
                                        }))
                                },
                            ),
                        ),
                    ))
                    .focus_target("automation/playlist-settings"),
            )
            .child(
                muted(if list.synchronized {
                    "Uses connected displays or the current Clone or Span group at Start."
                } else {
                    "Uses the selected display at Start. Clone and Span require Synchronized."
                })
                .text_xs(),
            )
            .child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        Button::new("add-wallpaper")
                            .small()
                            .label(if already_added {
                                "Already in playlist"
                            } else {
                                "Add selected wallpaper"
                            })
                            .disabled(add_id.is_none())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let (Some(list), Some(id)) = (this.playlist(), &add_id) {
                                    list.wallpapers.push(id.clone());
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("delete-playlist")
                            .small()
                            .outline()
                            .label("Delete playlist")
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(name) = this.draft.selected_playlist.take() {
                                    this.draft.playlists.remove(&name);
                                }
                                this.set_playlist(None, window, cx);
                            })),
                    )
                    .focus_target("automation/playlist-actions"),
            )
            .when(selected.is_none(), |body| {
                body.child(muted("Select a wallpaper in the gallery to add it.").text_xs())
            });
        for (index, id) in list.wallpapers.iter().enumerate() {
            let wallpaper =
                gallery.and_then(|gallery| gallery.items.iter().find(|item| item.id == *id));
            let name = wallpaper.map_or_else(
                || format!("Workshop {id} · unavailable"),
                |item| item.title.clone(),
            );
            content = content.child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(Label::new(name).text_sm().flex_1().truncate())
                    .child(
                        Button::new(("move-up", index))
                            .small()
                            .label("Up")
                            .disabled(index == 0)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(list) = this.playlist() {
                                    list.wallpapers.swap(index, index - 1);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(("move-down", index))
                            .small()
                            .label("Down")
                            .disabled(index + 1 == list.wallpapers.len())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(list) = this.playlist() {
                                    list.wallpapers.swap(index, index + 1);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(("remove-wallpaper", index))
                            .small()
                            .label("Remove")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(list) = this.playlist() {
                                    list.wallpapers.remove(index);
                                }
                                cx.notify();
                            })),
                    )
                    .focus_target(format!("automation/playlist-{index}")),
            );
        }
        content
    }

    fn schedules(&self, cx: &mut Context<Self>) -> Div {
        let mut content = v_flex().gap_3()
            .child(muted("Uses local time. The latest scheduled profile applies at Start unless an application rule is active. Rotation waits one interval after a scheduled change."))
            .child(h_flex().items_end().gap_2().flex_wrap()
                .child(field("Daily time", Input::new(&self.time).small()).w(px(110.)))
                .child(field("Display profile", self.profile_picker("schedule-profile", ProfileField::Schedule, cx)))
                .child(Button::new("add-schedule").small().label("Add time").disabled(self.schedule_profile.is_none())
                    .on_click(cx.listener(|this, _, _, cx| {
                        let result = (|| {
                            let time = automation::parse_time(&this.time.read(cx).value())?;
                            let profile = this.schedule_profile.clone().context("Choose a display profile.")?;
                            ensure!(!this.draft.schedules.contains_key(&time), "A schedule already uses this time.");
                            this.draft.schedules.insert(time, profile);
                            Ok(())
                        })();
                        this.edit(result, cx);
                    }))).focus_target("automation/schedule-add"));
        for (&minute, profile) in &self.draft.schedules {
            content = content.child(
                h_flex()
                    .gap_2()
                    .child(
                        Label::new(automation::time_label(minute))
                            .text_sm()
                            .w(px(62.)),
                    )
                    .child(Label::new(profile.clone()).text_sm().flex_1().truncate())
                    .child(
                        Button::new(("remove-time", usize::from(minute)))
                            .small()
                            .label("Remove")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.draft.schedules.remove(&minute);
                                cx.notify();
                            })),
                    )
                    .focus_target(format!("automation/schedule-{minute}")),
            );
        }
        content
    }

    fn application_rules(&self, cx: &mut Context<Self>) -> Div {
        let app_rules_available = niri_socket().is_some();
        let mut content = v_flex().gap_3()
            .child(muted(if app_rules_available {
                "Matches the exact app ID of the focused niri window. A match takes priority over schedules and rotation."
            } else {
                "Application rules run on niri. You can edit rules here for use on niri."
            }))
            .child(h_flex().items_end().gap_2().flex_wrap()
                .child(field("Application ID", Input::new(&self.app_id).small()).flex_1())
                .child(field("Display profile", self.profile_picker("application-profile", ProfileField::Application, cx)))
                .child(Button::new("add-rule").small().label("Add rule").disabled(self.application_profile.is_none())
                    .on_click(cx.listener(|this, _, _, cx| {
                        let result = (|| {
                            let app = this.app_id.read(cx).value().trim().to_owned();
                            ensure!(!app.is_empty(), "Enter an app ID.");
                            let profile = this.application_profile.clone().context("Choose a display profile.")?;
                            ensure!(!this.draft.applications.contains_key(&app), "A rule already uses this app ID.");
                            this.draft.applications.insert(app, profile);
                            Ok(())
                        })();
                        this.edit(result, cx);
                    }))).focus_target("automation/rule-add"));
        for (index, (app, profile)) in self.draft.applications.iter().enumerate() {
            let app = app.clone();
            content = content.child(
                h_flex()
                    .gap_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(Label::new(app.clone()).text_sm().truncate())
                            .child(
                                muted(if app_rules_available {
                                    profile.clone()
                                } else {
                                    format!("{profile} · inactive here")
                                })
                                .text_xs(),
                            ),
                    )
                    .child(
                        Button::new(("remove-rule", index))
                            .small()
                            .label("Remove")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.draft.applications.remove(&app);
                                cx.notify();
                            })),
                    )
                    .focus_target(format!("automation/rule-{index}")),
            );
        }
        content
    }
}

impl Render for Editor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.scroll.follow(window, cx);
        let (running, status) = self
            .gallery
            .upgrade()
            .map(|gallery| {
                let gallery = gallery.read(cx);
                (gallery.automation_running(), gallery.status.clone())
            })
            .unwrap_or_default();
        let tabs = [
            (Tab::Playlists, "Playlists"),
            (Tab::Schedules, "Schedules"),
            (Tab::Applications, "Application rules"),
        ]
        .map(|(tab, label)| {
            Button::new(label)
                .small()
                .label(label)
                .selected(tab == self.tab)
                .when(tab == self.tab, |button| button.outline())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.tab = tab;
                    this.message = None;
                    cx.notify();
                }))
        });
        let controls = match self.tab {
            Tab::Playlists => self.playlists(cx),
            Tab::Schedules => self.schedules(cx),
            Tab::Applications => self.application_rules(cx),
        };
        v_flex()
            .gap_3()
            .child(muted(
                "Save settings before starting. Automation runs while the gallery is open.",
            ))
            .child(h_flex().gap_1().flex_wrap().children(tabs))
            .child(
                self.scroll
                    .area("automation-options", controls)
                    .debug_selector(|| "automation-options".into())
                    .pr_2()
                    .max_h((window.viewport_size().height - px(410.)).clamp(px(100.), px(420.))),
            )
            .child(Divider::horizontal())
            .child(
                h_flex()
                    .gap_5()
                    .items_end()
                    .flex_wrap()
                    .child(field(
                        "Restore profile · Ctrl+Shift+O",
                        self.profile_picker("shortcut-profile", ProfileField::Shortcut, cx),
                    ))
                    .child(field("Next wallpaper", muted("Ctrl+Shift+N").text_xs())),
            )
            .child(
                muted(self.profile_error.clone().unwrap_or_else(|| {
                    if self.profiles.is_empty() {
                        "Use Save display profile in the display menu to add profiles.".into()
                    } else {
                        "Shortcuts work in the gallery.".into()
                    }
                }))
                .text_xs(),
            )
            .when_some(self.message.clone(), |body, message| match message {
                Ok(()) => body.child(muted("Settings saved.")),
                Err(error) => body.child(Label::new(error).text_sm().text_color(rgb(WARN_FG))),
            })
            .when(
                !status.is_empty()
                    && (running
                        || status.starts_with("Automation")
                        || status.starts_with("Stopping automation")),
                |body| body.child(muted(status)),
            )
            .child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(
                        Button::new("start-stop-automation")
                            .small()
                            .label(if running {
                                "Stop automation"
                            } else {
                                "Start automation"
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if running {
                                    if let Some(gallery) = this.gallery.upgrade() {
                                        gallery
                                            .update(cx, |gallery, cx| gallery.stop_automation(cx));
                                    }
                                } else {
                                    let result = this.start(cx);
                                    this.edit(result, cx);
                                }
                            })),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("close-automation")
                                    .small()
                                    .label("Close")
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                            .child(
                                Button::new("save-automation")
                                    .small()
                                    .primary()
                                    .label("Save settings")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.message = Some(
                                            this.save(cx).map_err(|error| format!("{error:#}")),
                                        );
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
    }
}
