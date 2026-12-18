use super::{WARN_FG, muted};
use crate::Gallery;
use gpui::{prelude::*, *};
use gpui_component::{
    WindowExt,
    button::ButtonVariant,
    dialog::DialogButtonProps,
    input::{Input, InputState},
    label::Label,
    v_flex,
};
use std::{cell::RefCell, rc::Rc};

pub(super) fn tab_within(dialog: &FocusHandle, reverse: bool, window: &mut Window, cx: &App) {
    let mut first_outside = None;
    loop {
        if reverse {
            window.focus_prev();
        } else {
            window.focus_next();
        }
        if dialog.contains_focused(window, cx) {
            break;
        }
        let Some(focused) = window.focused(cx) else {
            dialog.focus(window);
            break;
        };
        if first_outside.as_ref() == Some(&focused) {
            dialog.focus(window);
            break;
        }
        first_outside.get_or_insert(focused);
    }
}

impl Gallery {
    pub(crate) fn open_display_profile_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Display profile name"));
        let gallery = cx.entity().downgrade();
        self.focus.focus(window);
        let field = input.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let field = field.clone();
            let gallery = gallery.clone();
            dialog
                .title("Save display profile")
                .confirm()
                .button_props(DialogButtonProps::default().ok_text("Save"))
                .child(Input::new(&field))
                .on_ok(move |_, _, cx| {
                    let name = field.read(cx).value().trim().to_owned();
                    if name.is_empty() {
                        return false;
                    }
                    _ = gallery.update(cx, |this, cx| {
                        let path = this.env.assignments_path.clone();
                        let job = cx.background_executor().spawn(async move {
                            wpe_gallery::library::save_profile(&path, &name)
                                .map(|()| format!("Saved display profile {name}"))
                                .unwrap_or_else(|error| format!("{error:#}"))
                        });
                        cx.spawn(async move |gallery, cx| {
                            let status = job.await;
                            _ = gallery.update(cx, |this, cx| {
                                this.status = status;
                                cx.notify();
                            });
                        })
                        .detach();
                    });
                    true
                })
        });
        input.update(cx, |state, cx| state.focus(window, cx));
    }

    /// The scope menu's New collection…: the dialog returns focus to the
    /// grid when it closes.
    pub(crate) fn new_collection_from_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window);
        self.open_new_collection_dialog(None, window, cx);
    }

    /// Opens the New collection dialog. Unlike the other dialogs here, it
    /// leaves focus alone, so closing it returns focus to the element focused
    /// now (`Root::open_dialog` records it): the inspector's New collection…
    /// button when pressed from the keyboard.
    pub(crate) fn open_new_collection_dialog(
        &mut self,
        initial_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Collection name"));
        let error: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let gallery = cx.entity().downgrade();

        let dialog_input = input.clone();
        let dialog_error = error.clone();
        let ok_input = input.clone();
        let ok_error = error.clone();

        window.open_dialog(cx, move |dialog, _, _| {
            let err_msg = dialog_error.borrow().clone();
            let gallery_ok = gallery.clone();
            let ok_input = ok_input.clone();
            let ok_error = ok_error.clone();
            let initial_id = initial_id.clone();
            dialog
                .title("New collection")
                .confirm()
                .button_props(
                    DialogButtonProps::default()
                        .ok_text("Create")
                        .cancel_text("Cancel"),
                )
                .child(
                    v_flex()
                        .gap_2()
                        .child(muted(if initial_id.is_some() {
                            "Create a named collection and add the selected wallpaper to it."
                        } else {
                            "Create a named collection to organize your wallpapers."
                        }))
                        .child(Input::new(&dialog_input))
                        .when_some(err_msg, |s, msg| {
                            s.child(Label::new(msg).text_xs().text_color(rgb(WARN_FG)))
                        }),
                )
                .on_ok(move |_, window, cx| {
                    let raw = ok_input.read(cx).value().to_string();
                    let Some(gallery) = gallery_ok.upgrade() else {
                        return true;
                    };
                    let result = gallery.update(cx, |this, cx| {
                        this.create_collection(&raw, initial_id.as_deref(), cx)
                    });
                    match result {
                        Ok(()) => {
                            *ok_error.borrow_mut() = None;
                            true
                        }
                        Err(msg) => {
                            *ok_error.borrow_mut() = Some(msg);
                            window.refresh();
                            false
                        }
                    }
                })
        });

        input.update(cx, |state, cx| state.focus(window, cx));
    }

    pub(crate) fn open_rename_collection_dialog(
        &mut self,
        old_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("Collection name");
            state.set_value(old_name.clone(), window, cx);
            state
        });
        let error: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let gallery = cx.entity().downgrade();

        self.focus.focus(window);

        let dialog_input = input.clone();
        let dialog_error = error.clone();
        let ok_input = input.clone();
        let ok_error = error.clone();

        window.open_dialog(cx, move |dialog, _, _| {
            let err_msg = dialog_error.borrow().clone();
            let gallery_ok = gallery.clone();
            let ok_input = ok_input.clone();
            let ok_error = ok_error.clone();
            let old_name = old_name.clone();
            dialog
                .title("Rename collection")
                .confirm()
                .button_props(
                    DialogButtonProps::default()
                        .ok_text("Rename")
                        .cancel_text("Cancel"),
                )
                .child(
                    v_flex()
                        .gap_2()
                        .child(muted(format!("Rename \"{old_name}\":")))
                        .child(Input::new(&dialog_input))
                        .when_some(err_msg, |s, msg| {
                            s.child(Label::new(msg).text_xs().text_color(rgb(WARN_FG)))
                        }),
                )
                .on_ok(move |_, window, cx| {
                    let raw = ok_input.read(cx).value().to_string();
                    let Some(gallery) = gallery_ok.upgrade() else {
                        return true;
                    };
                    let result =
                        gallery.update(cx, |this, cx| this.rename_collection(&old_name, &raw, cx));
                    match result {
                        Ok(()) => {
                            *ok_error.borrow_mut() = None;
                            true
                        }
                        Err(msg) => {
                            *ok_error.borrow_mut() = Some(msg);
                            window.refresh();
                            false
                        }
                    }
                })
        });

        input.update(cx, |state, cx| state.focus(window, cx));
    }

    pub(crate) fn open_delete_collection_dialog(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let error: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let gallery = cx.entity().downgrade();
        self.focus.focus(window);
        let dialog_error = error.clone();
        let ok_error = error.clone();

        window.open_dialog(cx, move |dialog, _, _| {
            let err_msg = dialog_error.borrow().clone();
            let gallery_ok = gallery.clone();
            let ok_error = ok_error.clone();
            let name = name.clone();
            dialog
                .title("Delete collection")
                .confirm()
                .button_props(
                    DialogButtonProps::default()
                        .ok_text("Delete")
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text("Cancel"),
                )
                .child(
                    v_flex()
                        .gap_2()
                        .child(muted(format!(
                            "Delete the collection \"{name}\"? Your wallpapers will stay installed."
                        )))
                        .when_some(err_msg, |s, msg| {
                            s.child(Label::new(msg).text_xs().text_color(rgb(WARN_FG)))
                        }),
                )
                .on_ok(move |_, window, cx| {
                    let Some(gallery) = gallery_ok.upgrade() else {
                        return true;
                    };
                    let result = gallery.update(cx, |this, cx| this.delete_collection(&name, cx));
                    match result {
                        Ok(()) => {
                            *ok_error.borrow_mut() = None;
                            true
                        }
                        Err(msg) => {
                            *ok_error.borrow_mut() = Some(msg);
                            window.refresh();
                            false
                        }
                    }
                })
        });
    }
}
