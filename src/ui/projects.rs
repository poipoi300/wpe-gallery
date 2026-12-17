use super::{PEARL, WARN_FG, dialogs::tab_within, muted};
use crate::Gallery;
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Selectable, Sizable, StyledExt, WindowExt,
    button::{Button, ButtonVariants},
    divider::Divider,
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    scroll::ScrollableElement as _,
    v_flex,
};
use std::{cell::RefCell, path::PathBuf, rc::Rc};
use wpe_gallery::projects::{Draft, ProjectList, Store};

#[cfg(test)]
mod tests;

struct Projects {
    source: Entity<InputState>,
    title: Entity<InputState>,
    description: Entity<InputState>,
    _source_subscription: Subscription,
    metadata_subscriptions: [Subscription; 2],
    store: Option<Store>,
    rows: ProjectList,
    selected: Option<usize>,
    busy: bool,
    message: String,
    failed: bool,
    exported: Option<PathBuf>,
}

impl Projects {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let source =
            cx.new(|cx| InputState::new(window, cx).placeholder("/path/to/file-or-folder"));
        let title = cx.new(|cx| InputState::new(window, cx));
        let description = cx.new(|cx| InputState::new(window, cx).multi_line(true));
        let source_subscription = Self::observe_input(&source, cx);
        let metadata_subscriptions =
            [&title, &description].map(|input| Self::observe_input(input, cx));
        Self {
            source,
            title,
            description,
            _source_subscription: source_subscription,
            metadata_subscriptions,
            store: None,
            rows: Vec::new(),
            selected: None,
            busy: false,
            message: String::new(),
            failed: false,
            exported: None,
        }
    }

    fn observe_input(input: &Entity<InputState>, cx: &mut Context<Self>) -> Subscription {
        cx.subscribe(input, |_, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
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
        cx.notify();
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
        self.exported = None;
        cx.notify();

        let work = cx.background_executor().spawn(async move { work() });
        cx.spawn_in(window, async move |panel, cx| {
            let result = work.await;
            _ = panel.update_in(cx, |panel, window, cx| {
                panel.busy = false;
                panel.message.clear();
                match result {
                    Ok(value) => done(panel, value, window, cx),
                    Err(error) => {
                        panel.failed = true;
                        panel.message = format!("{error:#}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let initial = self.store.is_none();
        let previous = self.selected.map(|index| self.rows[index].0.clone());
        self.run(
            "Reading local projects…",
            || {
                let store = Store::local()?;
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
                let index = panel.rows.len();
                panel.rows.push((draft.folder.clone(), Ok(draft)));
                panel.select(Some(index), window, cx);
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
        self.run(
            "Checking project files…",
            move || store.validate(&id),
            move |panel, draft, window, cx| {
                panel.rows[index].1 = Ok(draft);
                panel.select(Some(index), window, cx);
                panel.message = "Manifest and local file checks passed.".into();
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
        .gap_1()
        .child(Label::new(label).text_sm().font_medium())
        .child(input)
}

impl Render for Projects {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dirty = self.draft().is_some_and(|draft| {
            self.title.read(cx).value().as_ref() != draft.title
                || self.description.read(cx).value().as_ref() != draft.description
        });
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
            project_button(("local-project", index))
                .label(title)
                .w_full()
                .justify_start()
                .selected(self.selected == Some(index))
                .when(self.selected == Some(index), |button| button.primary())
                .disabled(action_disabled)
                .on_click(
                    cx.listener(move |this, _, window, cx| this.select(Some(index), window, cx)),
                )
        });
        let mut detail = v_flex().gap_2();
        if let Some(index) = self.selected {
            let (folder, row) = &self.rows[index];
            let path = folder.to_string_lossy().into_owned();
            detail = detail
                .child(
                    h_flex().child(
                        project_button("copy-project-folder")
                            .label("Copy folder path")
                            .disabled(self.busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
                                this.message = "Project folder path copied.".into();
                                this.failed = false;
                                cx.notify();
                            })),
                    ),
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
                        ));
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
        let footer_space =
            if self.message.is_empty() { 180. } else { 240. } + if has_draft { 36. } else { 0. };
        v_flex().gap_3()
            .child(div().id("local-project-content")
                .pr_2()
                .max_h((window.viewport_size().height - px(footer_space)).max(px(180.)))
                .overflow_y_scrollbar()
                .child(v_flex().gap_3()
                    .child(muted("Drafts are stored outside the installed library. Copy a folder path to edit its assets in your own tools."))
                    .child(field("Local file or project folder", Input::new(&self.source).disabled(self.busy)))
                    .child(h_flex().flex_wrap().gap_2()
                        .child(project_button("create-local-project").label("Create from image or video")
                            .disabled(add_disabled)
                            .on_click(cx.listener(|this, _, window, cx| this.add(false, window, cx))))
                        .child(project_button("import-local-project").label("Import project folder")
                            .disabled(add_disabled)
                            .on_click(cx.listener(|this, _, window, cx| this.add(true, window, cx))))
                        .child(project_button("reload-projects").label("Refresh from disk")
                            .disabled(action_disabled)
                            .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx)))))
                    .child(Divider::horizontal())
                    .when(self.store.is_some() && self.rows.is_empty() && !self.busy, |body| body.child(muted("No local projects yet.")))
                    .when(!self.rows.is_empty(), |body| body.child(div().id("local-project-list")
                        .max_h(px(112.)).overflow_y_scrollbar().child(v_flex().gap_1().children(rows)))
                        .child(detail))
                    .when(dirty, |body| body.child(muted("Save or discard edits before switching projects, validating or exporting. Closing discards edits.").text_xs()))))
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
                div().id("project-status").max_h(px(56.)).overflow_y_scrollbar()
                    .child(Label::new(self.message.clone()).text_sm()
                        .when(self.failed, |label| label.text_color(rgb(WARN_FG))))))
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
        let panel = cx.new(|cx| Projects::new(window, cx));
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
                    if !panel.read(cx).busy {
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
