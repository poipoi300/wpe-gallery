//! Header and inspector menus and popovers that open from the keyboard.
//!
//! gpui-component 0.5.1 opens a `Popover`, and the dropdown menu built on
//! it, only on a mouse press on the trigger, and keeps the open state where
//! the gallery can't reach it before the first open. So the gallery runs
//! them as controlled popovers: `on_open_change` records which are open, and
//! the gallery opens one itself on a keyboard click of its trigger (Enter or
//! Space), or on Down for a menu. The menus are the kit's dropdown menu
//! rebuilt on a controlled popover.
//!
//! Remove this module, with [`super::Modality`], once an upgraded kit opens
//! popovers and dropdown menus from a keyboard click of the trigger and
//! passes menus the real click. Kit 0.10 and later need gpui-pre. Until
//! then, a kit update must keep the menu action `ui::SelectDown`, which
//! this module builds by name.

use super::focus_scroll::FocusTarget;
use crate::{Down, Gallery};
use gpui::{
    AnyElement, App, ClickEvent, Context, Corner, DismissEvent, Div, Entity, FocusHandle,
    Focusable, InteractiveElement, IntoElement, ParentElement, WeakFocusHandle, Window, div,
};
use gpui_component::{
    button::Button,
    menu::PopupMenu,
    popover::{Popover, PopoverState},
};
use std::rc::Rc;

/// A header or inspector menu or popover. Menus are drawn with
/// [`Gallery::menu`], popovers with [`Gallery::popover`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Popup {
    ScopeMenu,
    SortMenu,
    DisplayMenu,
    Filters,
    Diagnostics,
    Settings,
}

impl Popup {
    /// The focus target around the trigger.
    fn target(self) -> &'static str {
        match self {
            Self::ScopeMenu => "header/scope-menu",
            Self::SortMenu => "header/sort-menu",
            Self::DisplayMenu => "inspector/display",
            Self::Filters => "header/filters",
            Self::Diagnostics => "header/diagnostics",
            Self::Settings => "inspector/settings",
        }
    }

    /// The element id of its kit popover.
    fn id(self) -> &'static str {
        match self {
            Self::ScopeMenu => "gallery-scope-menu",
            Self::SortMenu => "gallery-sort-menu",
            Self::DisplayMenu => "gallery-display-menu",
            Self::Filters => "gallery-filters",
            Self::Diagnostics => "gallery-diagnostics",
            Self::Settings => "gallery-settings",
        }
    }

    /// Whether it is a menu, which returns focus through
    /// [`Gallery::focus_menu`] rather than [`Gallery::popover_toggled`].
    fn is_menu(self) -> bool {
        matches!(self, Self::ScopeMenu | Self::SortMenu | Self::DisplayMenu)
    }
}

/// Which menus and popovers are open, for their controlled `Popover`s.
#[derive(Default)]
pub(crate) struct Popups {
    /// A set: one mouse press can close a popover and open another, in
    /// either order.
    open: Vec<Popup>,
    /// The menu built for each menu since it last opened.
    menus: Vec<(Popup, Entity<PopupMenu>)>,
    /// Opened by keyboard and not drawn yet: its first draw takes focus.
    focus_pending: Option<Popup>,
    /// The focus of each open popover's kit state, as last drawn.
    popover_focus: Vec<(Popup, WeakFocusHandle)>,
}

impl Popups {
    fn is_open(&self, popup: Popup) -> bool {
        self.open.contains(&popup)
    }

    /// Whether any menu or popover is open; focus is in it then.
    pub(crate) fn any_open(&self) -> bool {
        !self.open.is_empty()
    }

    fn set_open(&mut self, popup: Popup, open: bool) {
        self.open.retain(|&p| p != popup);
        if open {
            self.open.push(popup);
            // Built afresh on each open, with the current items. The last
            // one stays until then: a menu closing as its popover closes
            // still has its DismissEvent to deliver.
            self.menus.retain(|(p, _)| *p != popup);
        } else {
            self.popover_focus.retain(|(p, _)| *p != popup);
            if self.focus_pending == Some(popup) {
                self.focus_pending = None;
            }
        }
    }

    /// Opens `popup` from the keyboard: its first draw takes focus.
    fn open_by_keyboard(&mut self, popup: Popup) {
        self.set_open(popup, true);
        self.focus_pending = Some(popup);
    }

    fn menu(&self, popup: Popup) -> Option<Entity<PopupMenu>> {
        self.menus
            .iter()
            .find(|(p, _)| *p == popup)
            .map(|(_, menu)| menu.clone())
    }

    /// Whether `popup`, being drawn, takes focus: once after a keyboard
    /// open.
    fn take_focus(&mut self, popup: Popup) -> bool {
        let take = self.focus_pending == Some(popup);
        if take {
            self.focus_pending = None;
        }
        take
    }

    /// Whether the popover `popup`, drawn with its kit state's `focus`,
    /// takes focus: after a keyboard open, or when the kit made a new
    /// state while focus was inside the old one, whose controls go too.
    /// Kit state is keyed by its place among the elements, and a window
    /// resize changes it. The old state lives until this frame is drawn.
    fn popover_drawn(
        &mut self,
        popup: Popup,
        focus: &FocusHandle,
        window: &Window,
        cx: &App,
    ) -> bool {
        let at = self.popover_focus.iter().position(|(p, _)| *p == popup);
        let last = at.map(|at| std::mem::replace(&mut self.popover_focus[at].1, focus.downgrade()));
        if at.is_none() {
            self.popover_focus.push((popup, focus.downgrade()));
        }
        let replaced = last
            .and_then(|last| last.upgrade())
            .is_some_and(|last| last != *focus && last.contains_focused(window, cx));
        self.take_focus(popup) || replaced
    }
}

impl Gallery {
    /// The popover `popup`, opened by `trigger` with the mouse or the
    /// keyboard, inside its focus target. Closed by keyboard, it returns
    /// focus to its opener, by mouse to the grid
    /// ([`Gallery::popover_toggled`]).
    pub(super) fn popover<E: IntoElement>(
        &self,
        popup: Popup,
        anchor: Corner,
        trigger: Button,
        content: impl Fn(&mut PopoverState, &mut Window, &mut Context<PopoverState>) -> E + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        let gallery = cx.entity().downgrade();
        let popover =
            self.controlled(popup, trigger, cx)
                .anchor(anchor)
                .content(move |state, window, cx| {
                    let focus = state.focus_handle(cx);
                    let take = gallery.update(cx, |this, cx| {
                        this.popups.popover_drawn(popup, &focus, window, cx)
                    });
                    if take.unwrap_or(false) {
                        // A controlled popover opens without focusing itself.
                        focus.focus(window);
                    }
                    content(state, window, cx)
                });
        div().focus_target(popup.target()).child(popover)
    }

    /// The menu `popup`, opened by `trigger` with the mouse, or with the
    /// keyboard (Enter, Space or Down) with its first item selected, inside
    /// its focus target. `build` fills the menu each time it opens, as with
    /// the kit's `dropdown_menu`. Its first item must be clickable: the kit
    /// selects item 0 whatever it is, and Enter then runs it.
    pub(super) fn menu(
        &self,
        popup: Popup,
        anchor: Corner,
        trigger: Button,
        build: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        let gallery = cx.entity().downgrade();
        let build = Rc::new(build);
        let popover = self
            .controlled(popup, trigger, cx)
            .appearance(false)
            .overlay_closable(false)
            .anchor(anchor)
            .content(move |_, window, cx| -> AnyElement {
                let Some(this) = gallery.upgrade() else {
                    return div().into_any_element();
                };
                let menu = match this.read(cx).popups.menu(popup) {
                    Some(menu) => menu,
                    None => {
                        let build = build.clone();
                        let menu = PopupMenu::build(window, cx, move |menu, window, cx| {
                            build(menu, window, cx)
                        });
                        menu.focus_handle(cx).focus(window);
                        // The menu closes its popover, which forgets it.
                        let popover = cx.entity();
                        window
                            .subscribe(&menu, cx, move |_, _: &DismissEvent, window, cx| {
                                popover.update(cx, |state, cx| state.dismiss(window, cx));
                            })
                            .detach();
                        this.update(cx, |this, _| this.popups.menus.push((popup, menu.clone())));
                        menu
                    }
                };
                if this.update(cx, |this, _| this.popups.take_focus(popup)) {
                    menu.focus_handle(cx).focus(window);
                    select_first(window, cx);
                }
                menu.into_any_element()
            });
        let gallery = cx.entity().downgrade();
        div()
            .focus_target(popup.target())
            .on_action(move |_: &Down, window, cx| {
                _ = gallery.update(cx, |this, cx| this.open_popup(popup, window, cx));
            })
            .child(popover)
    }

    /// The kit popover behind `popup`, open as the gallery records it, with
    /// `trigger` opening it from the keyboard too.
    fn controlled(&self, popup: Popup, trigger: Button, cx: &mut Context<Self>) -> Popover {
        let toggled = cx.entity().downgrade();
        let clicked = cx.entity().downgrade();
        Popover::new(popup.id())
            .open(self.popups.is_open(popup))
            .on_open_change(move |open, window, cx| {
                _ = toggled.update(cx, |this, _| {
                    this.popups.set_open(popup, *open);
                    if !popup.is_menu() {
                        this.popover_toggled(*open, window);
                    }
                });
            })
            // The kit opens the popover on a mouse press; a mouse click
            // lands after that.
            .trigger(trigger.on_click(move |event: &ClickEvent, window, cx| {
                if event.is_keyboard() {
                    _ = clicked.update(cx, |this, cx| this.open_popup(popup, window, cx));
                }
            }))
    }

    /// Opens `popup` from the keyboard, with the focused trigger as its
    /// opener, and moves focus into it on its first draw. Already open, as
    /// for a held Down, it stays as it is.
    fn open_popup(&mut self, popup: Popup, window: &mut Window, cx: &mut Context<Self>) {
        if self.popups.is_open(popup) {
            return;
        }
        self.press_focus = window.focused(cx).map(|handle| handle.downgrade());
        self.popups.open_by_keyboard(popup);
        // The kit reports only presses on the trigger.
        if !popup.is_menu() {
            self.popover_toggled(true, window);
        }
        cx.notify();
    }

    /// Forgets the popovers that are not drawn, whose kit state is gone, so
    /// they don't come back open without focus. Only Diagnostics is drawn
    /// conditionally.
    pub(super) fn forget_undrawn_popups(&mut self) {
        if !self.has_diagnostics() {
            self.popups.set_open(Popup::Diagnostics, false);
        }
    }
}

/// Selects the first item of the focused menu once it has been drawn.
fn select_first(window: &mut Window, cx: &mut App) {
    // Kit 0.5.1 keeps its menu actions in a private module, so it is built
    // by name.
    match cx.build_action("ui::SelectDown", None) {
        // Runs after the frame being drawn, which holds the menu.
        Ok(action) => window.dispatch_action(action, cx),
        Err(err) => log::error!("no first menu item selected: {err}"),
    }
}
