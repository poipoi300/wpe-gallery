use super::{
    PEARL, WARN_FG,
    dialogs::tab_within,
    focus_scroll::{FocusScroll, FocusTarget},
    muted, section,
};
use crate::{Gallery, preferences::Preferences};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, IconName, Selectable, Sizable, StyledExt, WindowExt,
    button::{Button, ButtonVariants},
    divider::Divider,
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    scroll::ScrollableElement as _,
    v_flex,
};
use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Duration};
use wpe_gallery::{
    editor,
    projects::{Asset, Assets, Draft, ProjectList, Store},
};

const WEB_TITLE: &str = "Untitled web wallpaper";

#[cfg(test)]
mod tests;

#[cfg(test)]
thread_local! {
    /// The last opened panel, so gallery-level tests can inspect it.
    static OPENED: RefCell<Option<WeakEntity<Projects>>> = const { RefCell::new(None) };
}

struct Projects {
    source: Entity<InputState>,
    title: Entity<InputState>,
    description: Entity<InputState>,
    /// A file to add to the selected draft or to replace the selected asset with.
    asset_source: Entity<InputState>,
    editor: Entity<InputState>,
    _input_subscriptions: [Subscription; 3],
    metadata_subscriptions: [Subscription; 2],
    preferences: PathBuf,
    /// Store folder used instead of the user's data folder, for tests.
    root: Option<PathBuf>,
    /// The saved editor command.
    editor_command: String,
    editor_open: bool,
    launch_window: Duration,
    store: Option<Store>,
    rows: ProjectList,
    selected: Option<usize>,
    assets: Option<Result<Assets, String>>,
    asset: Option<usize>,
    /// Discards asset listings started before the latest change.
    assets_generation: u64,
    confirm_remove: bool,
    busy: bool,
    launching: bool,
    message: String,
    detail: String,
    failed: bool,
    exported: Option<PathBuf>,
    /// Scroll areas that keep the focused control in view.
    content_scroll: FocusScroll,
    list_scroll: FocusScroll,
    asset_scroll: FocusScroll,
}

impl Projects {
    fn new(
        preferences: PathBuf,
        root: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let source =
            cx.new(|cx| InputState::new(window, cx).placeholder("/path/to/file-or-folder"));
        let title = cx.new(|cx| InputState::new(window, cx));
        let description = cx.new(|cx| InputState::new(window, cx).multi_line(true));
        let asset_source = cx.new(|cx| InputState::new(window, cx).placeholder("/path/to/file"));
        let editor_command = Preferences::read(&preferences)
            .map(|prefs| prefs.editor_command)
            .unwrap_or_else(|error| {
                log::warn!("Cannot read the editor command: {error:#}");
                editor::DEFAULT_COMMAND.to_owned()
            });
        let editor = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(editor::DEFAULT_COMMAND)
                .default_value(editor_command.clone())
        });
        let input_subscriptions = [
            Self::observe_input(&source, cx),
            Self::on_enter(&asset_source, window, cx, |this, window, cx| {
                if this.can_add(cx) {
                    this.add_asset(window, cx);
                }
            }),
            Self::on_enter(&editor, window, cx, |this, window, cx| {
                if !this.busy {
                    this.save_editor(false, window, cx);
                }
            }),
        ];
        let metadata_subscriptions =
            [&title, &description].map(|input| Self::observe_input(input, cx));
        Self {
            source,
            title,
            description,
            asset_source,
            editor,
            _input_subscriptions: input_subscriptions,
            metadata_subscriptions,
            preferences,
            root,
            editor_command,
            editor_open: false,
            launch_window: editor::LAUNCH_WINDOW,
            store: None,
            rows: Vec::new(),
            selected: None,
            assets: None,
            asset: None,
            assets_generation: 0,
            confirm_remove: false,
            busy: false,
            launching: false,
            message: String::new(),
            detail: String::new(),
            failed: false,
            exported: None,
            content_scroll: FocusScroll::new("local-project-content"),
            list_scroll: FocusScroll::new("local-project-list"),
            asset_scroll: FocusScroll::new("project-asset-list"),
        }
    }

    fn observe_input(input: &Entity<InputState>, cx: &mut Context<Self>) -> Subscription {
        cx.subscribe(input, |_, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
    }

    /// Notifies on edits and runs `enter` when Enter is pressed in `input`.
    fn on_enter(
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
        enter: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Subscription {
        cx.subscribe_in(
            input,
            window,
            move |this, _, event, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => enter(this, window, cx),
                _ => (),
            },
        )
    }

    fn dirty(&self, cx: &App) -> bool {
        self.draft().is_some_and(|draft| {
            self.title.read(cx).value().as_ref() != draft.title
                || self.description.read(cx).value().as_ref() != draft.description
        })
    }

    fn can_add(&self, cx: &App) -> bool {
        !self.busy
            && !self.dirty(cx)
            && self.draft().is_some()
            && !self.asset_source.read(cx).value().trim().is_empty()
    }

    fn draft(&self) -> Option<&Draft> {
        let index = self.selected?;
        self.rows[index].1.as_ref().ok()
    }

    fn select(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let focused_field = [&self.title, &self.description]
            .iter()
            .position(|input| input.read(cx).focus_handle(cx).is_focused(window));
        self.selected = index;
        let (title, description) = self
            .draft()
            .map(|draft| (draft.title.clone(), draft.description.clone()))
            .unwrap_or_default();
        self.title = cx.new(|cx| InputState::new(window, cx).default_value(title));
        self.description = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .default_value(description)
        });
        self.metadata_subscriptions =
            [&self.title, &self.description].map(|input| Self::observe_input(input, cx));
        if let Some(index) = focused_field {
            let input = if self.draft().is_some() {
                [&self.title, &self.description][index]
            } else {
                &self.source
            };
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        self.exported = None;
        self.failed = false;
        self.message.clear();
        self.detail.clear();
        self.assets = None;
        self.asset = None;
        self.confirm_remove = false;
        self.load_assets(None, cx);
        cx.notify();
    }

    fn selected_asset(&self) -> Option<&Asset> {
        self.assets.as_ref()?.as_ref().ok()?.items.get(self.asset?)
    }

    /// Lists the selected draft's files, then selects `keep` if it is still there.
    fn load_assets(&mut self, keep: Option<String>, cx: &mut Context<Self>) {
        self.assets_generation += 1;
        let generation = self.assets_generation;
        let (Some(store), Some(draft)) = (self.store.clone(), self.draft()) else {
            return;
        };
        let id = draft.id().to_owned();
        let work = cx
            .background_executor()
            .spawn(async move { store.assets(&id) });
        cx.spawn(async move |panel, cx| {
            let result = work.await;
            _ = panel.update(cx, |panel, cx| {
                if panel.assets_generation == generation {
                    panel.show_assets(result.map_err(|error| format!("{error:#}")), keep);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn show_assets(&mut self, assets: Result<Assets, String>, keep: Option<String>) {
        self.assets_generation += 1;
        self.asset = keep.and_then(|path| {
            let items = &assets.as_ref().ok()?.items;
            items.iter().position(|asset| asset.path == path)
        });
        self.assets = Some(assets);
        self.confirm_remove = false;
    }

    fn select_asset(&mut self, index: usize, cx: &mut Context<Self>) {
        self.asset = Some(index);
        self.confirm_remove = false;
        cx.notify();
    }

    fn fail(&mut self, error: anyhow::Error) {
        let text = format!("{error:#}");
        let (message, detail) = text.split_once('\n').unwrap_or((&text, ""));
        self.failed = true;
        self.message = message.to_owned();
        self.detail = detail.to_owned();
    }

    fn run<T: Send + 'static>(
        &mut self,
        pending: &'static str,
        work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.busy = true;
        self.failed = false;
        self.message = pending.to_owned();
        self.detail.clear();
        self.exported = None;
        self.confirm_remove = false;
        cx.notify();

        let work = cx.background_executor().spawn(async move { work() });
        cx.spawn_in(window, async move |panel, cx| {
            let result = work.await;
            _ = panel.update_in(cx, |panel, window, cx| {
                panel.busy = false;
                panel.message.clear();
                match result {
                    Ok(value) => done(panel, value, window, cx),
                    Err(error) => panel.fail(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let initial = self.store.is_none();
        let previous = self.selected.map(|index| self.rows[index].0.clone());
        let root = self.root.clone();
        self.run(
            "Reading local projects…",
            move || {
                let store = root.map_or_else(Store::local, |root| Ok(Store::new(root)))?;
                let rows = store.list()?;
                Ok((store, rows))
            },
            move |panel, (store, rows), window, cx| {
                let index = previous.and_then(|path| rows.iter().position(|row| row.0 == path));
                panel.store = Some(store);
                panel.rows = rows;
                panel.select(
                    index.or_else(|| (!panel.rows.is_empty()).then_some(0)),
                    window,
                    cx,
                );
                if initial {
                    panel.source.update(cx, |input, cx| input.focus(window, cx));
                }
            },
            window,
            cx,
        );
    }

    fn add(&mut self, import: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = self.store.clone() else {
            return;
        };
        let path = PathBuf::from(self.source.read(cx).value().as_ref());
        self.run(
            if import {
                "Importing project…"
            } else {
                "Creating draft…"
            },
            move || {
                if import {
                    store.import(&path)
                } else {
                    store.create(&path)
                }
            },
            move |panel, draft, window, cx| {
                panel.push(draft, window, cx);
                panel
                    .source
                    .update(cx, |input, cx| input.set_value("", window, cx));
                panel.message = if import {
                    "Project imported."
                } else {
                    "Draft created."
                }
                .into();
            },
            window,
            cx,
        );
    }

    fn push(&mut self, draft: Draft, window: &mut Window, cx: &mut Context<Self>) {
        let index = self.rows.len();
        self.rows.push((draft.folder.clone(), Ok(draft)));
        self.select(Some(index), window, cx);
    }

    fn create_web(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = self.store.clone() else {
            return;
        };
        self.run(
            "Creating web draft…",
            move || store.create_web(WEB_TITLE),
            |panel, draft, window, cx| {
                panel.push(draft, window, cx);
                panel.title.update(cx, |input, cx| input.focus(window, cx));
                panel.message = "Web draft created. Open index.html to edit it.".into();
            },
            window,
            cx,
        );
    }

    /// Runs a change to the selected draft's files, then lists them again.
    fn change_assets<T: Send + 'static>(
        &mut self,
        pending: &'static str,
        work: impl FnOnce(&Store, &str) -> anyhow::Result<T> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) -> Option<String> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(store), Some(draft)) = (self.store.clone(), self.draft()) else {
            return;
        };
        let id = draft.id().to_owned();
        self.run(
            pending,
            move || work(&store, &id),
            move |panel, value, window, cx| {
                let keep = done(panel, value, window, cx);
                panel.load_assets(keep, cx);
            },
            window,
            cx,
        );
    }

    fn add_asset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = PathBuf::from(self.asset_source.read(cx).value().as_ref());
        self.change_assets(
            "Copying file…",
            move |store, id| store.add_asset(id, &path),
            |panel, asset, window, cx| {
                panel
                    .asset_source
                    .update(cx, |input, cx| input.set_value("", window, cx));
                panel.focus_asset_source(window, cx);
                panel.message = format!("Added {}.", asset.path);
                Some(asset.path)
            },
            window,
            cx,
        );
    }

    fn replace_asset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.selected_asset().cloned() else {
            return;
        };
        let path = PathBuf::from(self.asset_source.read(cx).value().as_ref());
        self.change_assets(
            "Copying file…",
            move |store, id| store.replace_asset(id, &target, &path),
            |panel, asset, window, cx| {
                panel
                    .asset_source
                    .update(cx, |input, cx| input.set_value("", window, cx));
                panel.focus_asset_source(window, cx);
                panel.message = format!("Replaced {}.", asset.path);
                Some(asset.path)
            },
            window,
            cx,
        );
    }

    fn set_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(target), Some(index)) = (self.selected_asset().cloned(), self.selected) else {
            return;
        };
        let path = target.path.clone();
        self.change_assets(
            "Saving preview…",
            move |store, id| store.set_preview(id, &target),
            move |panel, draft, window, cx| {
                panel.rows[index].1 = Ok(draft);
                panel.focus_asset_source(window, cx);
                panel.message = format!("{path} is now the preview.");
                Some(path)
            },
            window,
            cx,
        );
    }

    /// The first press asks for confirmation; the second removes the file.
    fn remove_asset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.selected_asset().cloned() else {
            return;
        };
        if !self.confirm_remove {
            self.confirm_remove = true;
            self.failed = false;
            self.message = format!(
                "Remove {}? This permanently deletes it from the draft folder.",
                target.path
            );
            self.detail.clear();
            cx.notify();
            return;
        }
        let next = self.assets.as_ref().and_then(|assets| {
            let items = &assets.as_ref().ok()?.items;
            let index = self.asset?;
            items
                .get(index + 1)
                .or_else(|| index.checked_sub(1).and_then(|index| items.get(index)))
                .map(|asset| asset.path.clone())
        });
        let path = target.path.clone();
        self.change_assets(
            "Removing file…",
            move |store, id| store.remove_asset(id, &target),
            move |panel, (), window, cx| {
                panel.focus_asset_source(window, cx);
                panel.message = format!("Removed {path}.");
                next
            },
            window,
            cx,
        );
    }

    fn cancel_remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_remove = false;
        self.message.clear();
        self.focus_asset_source(window, cx);
        cx.notify();
    }

    /// Buttons that just ran are often disabled or gone afterwards; the path
    /// field below the file actions stays, so keyboard focus lands there.
    fn focus_asset_source(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.asset_source
            .update(cx, |input, cx| input.focus(window, cx));
    }

    /// Opens a project folder or file with the saved editor command.
    fn open_in_editor(&mut self, target: PathBuf, label: String, cx: &mut Context<Self>) {
        let argv = match editor::parse(&self.editor_command) {
            Ok(argv) => argv,
            Err(error) => {
                self.fail(error.context(format!("Couldn't open {label}")));
                cx.notify();
                return;
            }
        };
        self.launching = true;
        self.failed = false;
        self.confirm_remove = false;
        self.message = format!("Opening {label}…");
        self.detail.clear();
        cx.notify();
        let program = argv[0].clone();
        let window = self.launch_window;
        let work = cx.background_executor().spawn({
            let target = target.clone();
            async move { editor::launch(&argv, &target, window) }
        });
        cx.spawn(async move |panel, cx| {
            let result = work.await;
            _ = panel.update(cx, |panel, cx| {
                panel.launching = false;
                match result {
                    Ok(_) => panel.message = format!("Sent {label} to {program}."),
                    Err(error) => {
                        log::warn!("Cannot open {} with {program}: {error:#}", target.display());
                        panel.fail(error.context(format!("Couldn't open {label}")));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_folder(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.draft() else {
            return;
        };
        let folder = draft.folder.clone();
        self.open_in_editor(folder, "the project folder".into(), cx);
    }

    fn open_asset(&mut self, cx: &mut Context<Self>) {
        let (Some(draft), Some(asset)) = (self.draft(), self.selected_asset()) else {
            return;
        };
        let path = draft.folder.join(&asset.path);
        let label = asset.path.clone();
        self.open_in_editor(path, label, cx);
    }

    fn toggle_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor_open = !self.editor_open;
        if self.editor_open {
            let command = self.editor_command.clone();
            self.editor.update(cx, |input, cx| {
                input.set_value(command, window, cx);
                input.focus(window, cx);
            });
        }
        cx.notify();
    }

    /// Saves the editor command; an empty field restores the default.
    fn save_editor(&mut self, default: bool, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.editor.read(cx).value().trim().to_owned();
        let command = if default || value.is_empty() {
            editor::DEFAULT_COMMAND.to_owned()
        } else {
            value
        };
        self.failed = false;
        self.detail.clear();
        if let Err(error) = editor::parse(&command).and_then(|_| {
            Preferences::update(&self.preferences, |prefs| {
                prefs.editor_command = command.clone();
            })
        }) {
            self.fail(error.context("Editor command not saved"));
        } else {
            self.editor
                .update(cx, |input, cx| input.set_value(command.clone(), window, cx));
            self.message = format!("Editor command saved: {command}");
            self.editor_command = command;
        }
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(store), Some(draft), Some(index)) =
            (self.store.clone(), self.draft().cloned(), self.selected)
        else {
            return;
        };
        let title = self.title.read(cx).value();
        let description = self.description.read(cx).value();
        self.run(
            "Saving metadata…",
            move || store.save_metadata(&draft, &title, &description),
            move |panel, draft, window, cx| {
                panel.rows[index].1 = Ok(draft);
                panel.select(Some(index), window, cx);
                panel.title.update(cx, |input, cx| input.focus(window, cx));
                panel.message = "Metadata saved.".into();
            },
            window,
            cx,
        );
    }

    fn validate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(store), Some(draft), Some(index)) =
            (self.store.clone(), self.draft(), self.selected)
        else {
            return;
        };
        let id = draft.id().to_owned();
        let keep = self.selected_asset().map(|asset| asset.path.clone());
        self.run(
            "Checking project files…",
            move || Ok((store.validate(&id)?, store.assets(&id)?)),
            move |panel, (draft, assets), window, cx| {
                panel.rows[index].1 = Ok(draft);
                panel.select(Some(index), window, cx);
                let unreferenced = assets.unreferenced.clone().unwrap_or_default();
                panel.show_assets(Ok(assets), keep);
                panel.message = match unreferenced.as_slice() {
                    [] => "Manifest and local file checks passed.".into(),
                    [one] => format!(
                        "Manifest and local file checks passed. {one} may not be referenced by the project."
                    ),
                    many => format!(
                        "Manifest and local file checks passed. {} files may not be referenced by the project.",
                        many.len()
                    ),
                };
            },
            window,
            cx,
        );
    }

    fn export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(store), Some(draft)) = (self.store.clone(), self.draft()) else {
            return;
        };
        let id = draft.id().to_owned();
        self.run(
            "Exporting project copy…",
            move || store.export(&id),
            |panel, path, _, _| {
                panel.message = format!("Exported to {}", path.display());
                panel.exported = Some(path);
            },
            window,
            cx,
        );
    }
}

fn project_button(id: impl Into<ElementId>) -> Button {
    Button::new(id)
        .small()
        .focus(|style| style.border_color(rgb(PEARL)))
}

fn field(label: &'static str, input: Input) -> Div {
    v_flex()
        .debug_selector(move || format!("field-{label}"))
        .gap_1()
        .child(Label::new(label).text_sm().font_medium())
        .child(input)
        .focus_target(format!("projects/field-{label}"))
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut size = bytes as f64 / 1024.;
    let mut unit = 0;
    while size >= 1024. && unit + 1 < UNITS.len() {
        size /= 1024.;
        unit += 1;
    }
    format!("{size:.1} {}", UNITS[unit])
}

fn asset_label(asset: &Asset, unreferenced: bool) -> String {
    let mut label = format!(
        "{}  ·  {} · {}",
        asset.path,
        asset.kind.label(),
        human_size(asset.size)
    );
    for (on, tag) in [
        (asset.main, "Main"),
        (asset.preview, "Preview"),
        (unreferenced, "Not referenced"),
    ] {
        if on {
            label.push_str(" · ");
            label.push_str(tag);
        }
    }
    label
}

impl Projects {
    fn render_assets(&self, dirty: bool, cx: &Context<Self>) -> Div {
        let mut body = v_flex().gap_2();
        let Some(assets) = &self.assets else {
            return body.child(muted("Reading files…").text_xs());
        };
        let assets = match assets {
            Ok(assets) => assets,
            Err(message) => {
                return body.child(
                    Label::new(message.clone())
                        .text_sm()
                        .text_color(rgb(WARN_FG)),
                );
            }
        };
        let unreferenced = assets.unreferenced.as_deref().unwrap_or_default();
        let rows = assets.items.iter().enumerate().map(|(index, asset)| {
            let label = asset_label(asset, unreferenced.contains(&asset.path));
            let button = project_button(("project-asset", index))
                .label(label)
                .w_full()
                .justify_start()
                .selected(self.asset == Some(index))
                .when(self.asset == Some(index), |button| button.primary())
                .disabled(self.busy)
                .on_click(cx.listener(move |this, _, _, cx| this.select_asset(index, cx)));
            div()
                .child(button)
                .focus_target(format!("projects/asset-{index}"))
        });
        body = body
            .child(section("FILES"))
            .when(assets.items.is_empty(), |body| {
                body.child(muted("This project has no files besides project.json.").text_xs())
            })
            .when(!assets.items.is_empty(), |body| {
                body.child(
                    div()
                        .child(
                            self.asset_scroll
                                .area("project-asset-list", v_flex().gap_1().children(rows))
                                .debug_selector(|| "project-asset-list".into())
                                .max_h(px(140.)),
                        )
                        .focus_target("projects/asset-list"),
                )
            })
            .children(assets.missing.iter().map(|missing| {
                Label::new(missing.clone())
                    .text_xs()
                    .text_color(rgb(WARN_FG))
            }));
        let asset = self.selected_asset();
        let change_disabled = self.busy || dirty || asset.is_none();
        let path_empty = self.asset_source.read(cx).value().trim().is_empty();
        let confirm = self.confirm_remove;
        body.child(
            h_flex()
                .flex_wrap()
                .gap_2()
                .child(
                    project_button("open-project-asset")
                        .icon(IconName::ExternalLink)
                        .label("Open file")
                        .tooltip(format!("Open with {}", self.editor_command))
                        .disabled(self.busy || self.launching || asset.is_none())
                        .on_click(cx.listener(|this, _, _, cx| this.open_asset(cx))),
                )
                .child(
                    project_button("preview-project-asset")
                        .label("Set as preview")
                        .disabled(
                            change_disabled
                                || !asset.is_some_and(|asset| {
                                    asset.kind == wpe_gallery::projects::AssetKind::Image
                                        && !asset.preview
                                }),
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.set_preview(window, cx))),
                )
                .child(
                    project_button("remove-project-asset")
                        .label(match (confirm, asset) {
                            (true, Some(asset)) => format!("Remove {}", asset.name()),
                            _ => "Remove".to_owned(),
                        })
                        .when(confirm, |button| button.danger())
                        .disabled(change_disabled || asset.is_some_and(|asset| asset.main))
                        .on_click(cx.listener(|this, _, window, cx| this.remove_asset(window, cx))),
                )
                .when(confirm, |row| {
                    row.child(
                        project_button("cancel-remove-asset")
                            .label("Keep file")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.cancel_remove(window, cx)),
                            ),
                    )
                })
                .focus_target("projects/asset-actions"),
        )
        .child(field(
            "File to add or replace with",
            Input::new(&self.asset_source).disabled(self.busy),
        ))
        .child(
            h_flex()
                .flex_wrap()
                .gap_2()
                .child(
                    project_button("add-project-asset")
                        .label("Add file")
                        .disabled(!self.can_add(cx))
                        .on_click(cx.listener(|this, _, window, cx| this.add_asset(window, cx))),
                )
                .child(
                    project_button("replace-project-asset")
                        .label("Replace selected")
                        .disabled(change_disabled || path_empty)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.replace_asset(window, cx)),
                        ),
                )
                .focus_target("projects/asset-changes"),
        )
    }

    fn render_editor(&self, cx: &Context<Self>) -> Div {
        let toggle = project_button("toggle-editor-command")
            .icon(if self.editor_open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .label(format!("Editor command: {}", self.editor_command))
            .ghost()
            .disabled(self.busy)
            .on_click(cx.listener(|this, _, window, cx| this.toggle_editor(window, cx)));
        v_flex()
            .gap_2()
            .child(h_flex().child(toggle).focus_target("projects/editor-toggle"))
            .when(self.editor_open, |body| {
            body.child(field("Editor command", Input::new(&self.editor).disabled(self.busy)))
                .child(muted("The file or folder is added as the last argument. No shell is used: quote arguments with spaces, and $HOME or ~ stay as written. xdg-open uses your desktop's default app for each file type.").text_xs())
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            project_button("save-editor-command")
                                .label("Save command")
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_editor(false, window, cx)
                                })),
                        )
                        .child(
                            project_button("default-editor-command")
                                .label("Use default")
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_editor(true, window, cx)
                                })),
                        )
                        .focus_target("projects/editor-actions"),
                )
        })
    }
}

impl Render for Projects {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for scroll in [&self.content_scroll, &self.list_scroll, &self.asset_scroll] {
            scroll.follow(window, cx);
        }
        let dirty = self.dirty(cx);
        let add_disabled = self.busy
            || dirty
            || self.store.is_none()
            || self.source.read(cx).value().trim().is_empty();
        let action_disabled = self.busy || dirty;
        let rows = self.rows.iter().enumerate().map(|(index, (path, row))| {
            let title = row
                .as_ref()
                .map(|draft| draft.title.clone())
                .unwrap_or_else(|_| {
                    path.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                });
            let button = project_button(("local-project", index))
                .label(title)
                .w_full()
                .justify_start()
                .selected(self.selected == Some(index))
                .when(self.selected == Some(index), |button| button.primary())
                .disabled(action_disabled)
                .on_click(
                    cx.listener(move |this, _, window, cx| this.select(Some(index), window, cx)),
                );
            div()
                .child(button)
                .focus_target(format!("projects/project-{index}"))
        });
        let mut detail = v_flex().gap_2();
        if let Some(index) = self.selected {
            let (folder, row) = &self.rows[index];
            let path = folder.to_string_lossy().into_owned();
            detail = detail
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            project_button("copy-project-folder")
                                .label("Copy folder path")
                                .disabled(self.busy)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
                                    this.message = "Project folder path copied.".into();
                                    this.failed = false;
                                    this.detail.clear();
                                    cx.notify();
                                })),
                        )
                        .child(
                            project_button("open-project-folder")
                                .icon(IconName::FolderOpen)
                                .label("Open folder")
                                .tooltip(format!("Open with {}", self.editor_command))
                                .disabled(self.busy || self.launching || row.is_err())
                                .on_click(cx.listener(|this, _, _, cx| this.open_folder(cx))),
                        )
                        .focus_target("projects/folder-actions"),
                )
                .child(muted(folder.display().to_string()).text_xs());
            match row {
                Ok(draft) => {
                    let kind = match draft.kind.as_str() {
                        "image" => "Image draft",
                        "scene" => "Scene draft",
                        "video" => "Video draft",
                        _ => "Web draft",
                    };
                    detail = detail
                        .child(Label::new(kind).font_semibold())
                        .child(field("Title", Input::new(&self.title).disabled(self.busy)))
                        .child(field(
                            "Description",
                            Input::new(&self.description).h(px(64.)).disabled(self.busy),
                        ))
                        .child(self.render_assets(dirty, cx));
                }
                Err(message) => {
                    detail = detail.child(
                        Label::new(message.clone())
                            .text_sm()
                            .text_color(rgb(WARN_FG)),
                    );
                }
            }
        }
        let has_draft = self.draft().is_some();
        let status_lines = !self.message.is_empty() as u8 + !self.detail.is_empty() as u8;
        let footer_space =
            180. + 60. * f32::from(status_lines.min(1)) + if has_draft { 36. } else { 0. };
        v_flex().gap_3()
            .child(self.content_scroll.area("local-project-content", v_flex().gap_3()
                    .child(muted("Drafts are stored outside the installed library. Open them in your own tools to edit their files."))
                    .child(field("Local file or project folder", Input::new(&self.source).disabled(self.busy)))
                    .child(h_flex().flex_wrap().gap_2()
                        .child(project_button("create-local-project").label("Create from image or video")
                            .disabled(add_disabled)
                            .on_click(cx.listener(|this, _, window, cx| this.add(false, window, cx))))
                        .child(project_button("import-local-project").label("Import project folder")
                            .disabled(add_disabled)
                            .on_click(cx.listener(|this, _, window, cx| this.add(true, window, cx))))
                        .child(project_button("create-web-project").label("Create web project")
                            .disabled(action_disabled || self.store.is_none())
                            .on_click(cx.listener(|this, _, window, cx| this.create_web(window, cx))))
                        .child(project_button("reload-projects").label("Refresh from disk")
                            .disabled(action_disabled)
                            .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx))))
                        .focus_target("projects/add-actions"))
                    .child(Divider::horizontal())
                    .when(self.store.is_some() && self.rows.is_empty() && !self.busy, |body| body.child(muted("No local projects yet.")))
                    .when(!self.rows.is_empty(), |body| body.child(div()
                        .child(self.list_scroll.area("local-project-list", v_flex().gap_1().children(rows))
                                .debug_selector(|| "local-project-list".into()).max_h(px(112.)))
                        .focus_target("projects/project-list"))
                        .child(detail))
                    .when(dirty, |body| body.child(muted("Save or discard edits before switching projects, changing files, validating or exporting. Closing discards edits.").text_xs()))
                    .child(Divider::horizontal())
                    .child(self.render_editor(cx)))
                .debug_selector(|| "local-project-content".into())
                .pr_2()
                .max_h((window.viewport_size().height - px(footer_space)).max(px(180.))))
            .when(has_draft, |panel| panel.child(h_flex().flex_wrap().gap_2()
                .child(project_button("save-project").label("Save metadata").primary()
                    .disabled(self.busy || !dirty)
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))))
                .child(project_button("reset-project").label("Discard edits")
                    .disabled(self.busy || !dirty)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.select(this.selected, window, cx);
                        this.title.update(cx, |input, cx| input.focus(window, cx));
                    })))
                .child(project_button("validate-project").label("Validate files")
                    .disabled(action_disabled)
                    .on_click(cx.listener(|this, _, window, cx| this.validate(window, cx))))
                .child(project_button("export-project").label("Export copy")
                    .disabled(action_disabled)
                    .on_click(cx.listener(|this, _, window, cx| this.export(window, cx))))))
            .when(!self.message.is_empty(), |body| body.child(
                div().id("project-status").max_h(px(76.)).overflow_y_scrollbar()
                    .child(Label::new(self.message.clone()).text_sm()
                        .when(self.failed, |label| label.text_color(rgb(WARN_FG))))
                    .when(!self.detail.is_empty(), |status| status.child(muted(self.detail.clone()).text_xs()))))
            .child(h_flex().gap_2().justify_end()
                .when_some(self.exported.clone(), |footer, path| footer.child(
                    project_button("copy-export-folder").label("Copy export path").on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(path.to_string_lossy().into_owned()));
                    })))
                .child(project_button("close-projects").label("Close")
                    .disabled(self.busy)
                    .on_click(|_, window, cx| window.close_dialog(cx))))
    }
}

impl Gallery {
    pub(crate) fn open_local_projects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window);
        let preferences = self.env.preferences_path.clone();
        let root = self.env.projects_root.clone();
        let panel = cx.new(|cx| Projects::new(preferences, root, window, cx));
        #[cfg(test)]
        OPENED.with(|opened| *opened.borrow_mut() = Some(panel.downgrade()));
        let content = panel.clone();
        let keys = Rc::new(RefCell::new(None));
        let close = keys.clone();
        window.open_dialog(cx, move |dialog, window, _| {
            let close = close.clone();
            dialog
                .title("Local projects")
                .width(px(616.).min(window.viewport_size().width - px(32.)))
                .margin_top(px(20.))
                .overlay_closable(false)
                .close_button(false)
                .keyboard(false)
                .child(content.clone())
                .on_close(move |_, _, _| {
                    close.borrow_mut().take();
                })
        });
        if let Some(focus) = window.focused(cx) {
            let view = panel.downgrade();
            let owner = window.window_handle().window_id();
            *keys.borrow_mut() = Some(cx.intercept_keystrokes(move |event, window, cx| {
                if window.window_handle().window_id() != owner || !window.has_active_dialog(cx) {
                    return;
                }
                let Some(panel) = view.upgrade() else {
                    return;
                };
                let stroke = &event.keystroke;
                let modifiers = Modifiers {
                    shift: stroke.modifiers.shift,
                    ..Default::default()
                };
                if stroke.key == "tab" && stroke.modifiers == modifiers {
                    if !focus.contains_focused(window, cx) {
                        focus.focus(window);
                    }
                    tab_within(&focus, stroke.modifiers.shift, window, cx);
                    cx.stop_propagation();
                } else if stroke.key == "escape" && stroke.modifiers == Modifiers::default() {
                    if panel.read(cx).confirm_remove {
                        panel.update(cx, |panel, cx| panel.cancel_remove(window, cx));
                    } else if !panel.read(cx).busy {
                        window.close_dialog(cx);
                    }
                    cx.stop_propagation();
                } else if stroke.key == "enter" && !focus.contains_focused(window, cx) {
                    focus.focus(window);
                    cx.stop_propagation();
                }
            }));
        }
        panel.update(cx, |panel, cx| panel.reload(window, cx));
    }
}
