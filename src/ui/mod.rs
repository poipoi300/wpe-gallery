#[cfg(target_os = "linux")]
mod audio;
mod automation;
mod dialogs;
pub(crate) mod focus_scroll;
mod header;
mod inspector;
mod playback;
pub(crate) mod popup;
#[cfg(target_os = "linux")]
mod projects;
mod property_editor;
mod workshop;
pub(crate) use property_editor::PropertyEditor;

use super::*;
use crate::preferences::{MAX_SIDEBAR, MIN_SIDEBAR, ThumbnailSize};
use gpui::prelude::*;
use gpui_component::{
    ActiveTheme, Icon, IconName, Root, Sizable, StyledExt, Theme, ThemeMode, WindowExt,
    button::Button,
    h_flex,
    label::Label,
    list::ListItem,
    menu::PopupMenu,
    resizable::{ResizableState, h_resizable, resizable_panel},
    tag::Tag,
    v_flex, v_virtual_list,
};
use std::rc::Rc;

pub(super) const INK: u32 = 0xf2f1ed;
pub(super) const MUTED: u32 = 0xaaaead;
pub(super) const EDGE: u32 = 0x373937;
pub(super) const PEARL: u32 = 0xd8e8da;
pub(super) const WARN_BG: u32 = 0x322a24;
pub(super) const WARN_FG: u32 = 0xf0d5bd;
pub(super) const WARN_EDGE: u32 = 0x665647;

/// Key context of the browsing and inspector panes. The grid's focus handle
/// sits on the root above them, so focus inside a pane is on a control.
/// `bind_gallery_keys` runs Enter and Tab as grid shortcuts only outside this
/// context, and Escape returns to the grid only inside it: any new focusable
/// area outside the panes needs it too.
pub(super) const PANE: &str = "GalleryPane";

pub(crate) fn init(cx: &mut App) {
    gpui_component::init(cx);
    Theme::change(ThemeMode::Dark, None, cx);
    let theme = Theme::global_mut(cx);
    theme.font_family = "Inter".into();
    theme.radius = px(7.);
    theme.background = rgb(0x141515).into();
    theme.foreground = rgb(INK).into();
    theme.muted = rgb(0x1e2020).into();
    theme.muted_foreground = rgb(MUTED).into();
    theme.border = rgb(EDGE).into();
    theme.input = rgb(EDGE).into();
    theme.caret = rgb(PEARL).into();
    theme.selection = rgba(0x3a4d3f99).into();
    theme.popover = rgb(0x1e2020).into();
    theme.popover_foreground = rgb(INK).into();
    theme.overlay = rgba(0x0b0c0ca8).into();
    theme.accent = rgb(0x2d322e).into();
    theme.accent_foreground = rgb(INK).into();
    theme.primary = rgb(PEARL).into();
    theme.slider_bar = rgb(PEARL).into();
    theme.slider_thumb = rgb(0x19251d).into();
    theme.primary_hover = rgb(0xe8f1e9).into();
    theme.primary_active = rgb(0xbacdbd).into();
    theme.primary_foreground = rgb(0x19251d).into();
    theme.secondary = rgb(0x292b2a).into();
    theme.secondary_hover = rgb(0x333633).into();
    theme.secondary_active = rgb(0x3b3f3c).into();
    theme.secondary_foreground = rgb(INK).into();
    theme.list = rgb(0x1e2020).into();
    theme.list_hover = rgb(0x373a38).into();
    theme.list_active = rgb(0x252c28).into();
    theme.list_active_border = rgb(0xb1ccb6).into();
    theme.ring = rgb(PEARL).into();
    theme.warning = rgb(WARN_BG).into();
    theme.warning_hover = rgb(0x3d332b).into();
    theme.warning_active = rgb(0x473b32).into();
    theme.warning_foreground = rgb(WARN_FG).into();
    theme.danger = rgb(0x522626).into();
    theme.danger_hover = rgb(0x632d2d).into();
    theme.danger_active = rgb(0x703434).into();
    theme.danger_foreground = rgb(0xf6d8d8).into();
}

pub(super) fn muted(text: impl Into<SharedString>) -> Label {
    Label::new(text).text_sm().text_color(rgb(MUTED))
}

pub(super) fn section(text: &'static str) -> Label {
    Label::new(text)
        .text_size(px(11.))
        .font_semibold()
        .text_color(rgb(MUTED))
}

pub(super) fn friendly_kind(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => "Unknown".into(),
    }
}

impl Gallery {
    fn tile(
        &mut self,
        index: usize,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ListItem {
        let source = self.thumb(index, cx);
        let light = source
            .as_ref()
            .filter(|_| self.prefs.artwork_lighting)
            .map(|f| f.reflection.clone());
        let compact_tile = self.prefs.thumbnail_size != ThumbnailSize::Large;
        let selected = index == self.selected;
        let item_id = self.items[index].id.clone();
        let assigned = self.target_assignment().filter(|(_, id)| *id == item_id);
        let favourite = self.collections_error.is_none() && self.collections.is_favourite(&item_id);
        let status = &self.safety[index];
        let unsupported = self.items[index].unsupported.is_some();
        let warning_tag = |label: &'static str| {
            Tag::custom(
                rgb(WARN_BG).into(),
                rgb(WARN_FG).into(),
                rgb(WARN_EDGE).into(),
            )
            .small()
            .child(label)
        };
        let hovered = self
            .hovered
            .filter(|(i, _)| *i == index)
            .map(|(_, since)| since);
        let caption = title::caption(
            &self.items[index].title,
            width - 26.,
            hovered,
            &self.marquee_wake,
            window,
            cx,
        );
        let show_top_row = !status.allowed || unsupported || favourite;
        let art = v_flex()
            .relative()
            .items_center()
            .justify_center()
            .w_full()
            .h(px((width * 9. / 16.).round()))
            .bg(rgb(0x111212))
            .overflow_hidden()
            .map(|art| match source {
                Some(source) => art.child(
                    img(source.image)
                        .size_full()
                        .rounded_t(px(8.))
                        .object_fit(ObjectFit::Cover),
                ),
                None => art.child(Icon::new(IconName::GalleryVerticalEnd).text_color(rgb(MUTED))),
            })
            .child(
                v_flex()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .h(px(25.))
                    .bg(linear_gradient(
                        180.,
                        linear_color_stop(rgba(0x15171600), 0.),
                        linear_color_stop(rgba(0x15171690), 1.),
                    )),
            )
            .when_some(assigned, |s, (display, _)| {
                s.child(
                    h_flex().absolute().bottom_2().left_2().child(
                        Tag::custom(
                            rgb(0x19251d).into(),
                            rgb(PEARL).into(),
                            rgb(0x516356).into(),
                        )
                        .small()
                        .child(format!("On {display}")),
                    ),
                )
            })
            .when(show_top_row, |s| {
                s.child(
                    h_flex()
                        .absolute()
                        .top_2()
                        .left_2()
                        .right_2()
                        .items_start()
                        .justify_between()
                        .gap_1()
                        .child(
                            h_flex()
                                .min_w_0()
                                .flex_wrap()
                                .gap_1()
                                .when(!status.allowed, |row| row.child(warning_tag(status.label)))
                                .when(unsupported, |row| row.child(warning_tag("Unsupported"))),
                        )
                        .when(favourite, |row| {
                            row.child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .justify_center()
                                    .px(px(5.))
                                    .py(px(3.))
                                    .rounded(px(6.))
                                    .bg(rgb(0x19251d))
                                    .border_1()
                                    .border_color(rgb(0x516356))
                                    .child(
                                        Icon::new(IconName::Star).xsmall().text_color(rgb(PEARL)),
                                    ),
                            )
                        }),
                )
            });
        let click_id = item_id.clone();
        ListItem::new(("tile", index))
            .selected(selected)
            .w(px(width))
            .flex_shrink_0()
            .p_0()
            .rounded(px(9.))
            .overflow_hidden()
            .bg(rgb(0x202221))
            .border_1()
            .border_color(if selected { rgb(0xb1ccb6) } else { rgb(EDGE) })
            .child(
                v_flex()
                    .id(("artwork", index))
                    .w(px(width - 2.))
                    .min_w_0()
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.focus.focus(window);
                            if let Some(current) =
                                this.items.iter().position(|item| item.id == click_id)
                                && this.visible.contains(&current)
                            {
                                this.choose(current, cx);
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .on_hover(cx.listener(|_, _, _, cx| cx.notify()))
                    .child(art)
                    .child(
                        h_flex()
                            .h(px(40.))
                            // Cover the last raster row of the cropped image. At
                            // fractional scales its sprite can outpaint the fade.
                            .when(compact_tile, |footer| {
                                footer.mt(px(-1.)).h(px(41.)).bg(if selected {
                                    cx.theme().list_active
                                } else if hovered.is_some() {
                                    cx.theme().list_hover
                                } else {
                                    rgb(0x202221).into()
                                })
                            })
                            .px(px(12.))
                            .rounded_b(px(8.))
                            .gap_2()
                            .relative()
                            .overflow_hidden()
                            .when_some(light, |s, light| {
                                s.child(
                                    img(light)
                                        .absolute()
                                        .inset_0()
                                        .size_full()
                                        // Sample inside the reflection's first texel
                                        // instead of across its atlas boundary.
                                        .when(compact_tile, |light| light.top(px(-2.)).h(px(43.)))
                                        .object_fit(ObjectFit::Fill),
                                )
                            })
                            .child(caption),
                    ),
            )
    }

    fn empty_state(&self, cx: &mut Context<Self>) -> Div {
        let container = v_flex().items_start().gap_3().py_4();

        // 1. Whitelist verification failure is never masked by search/filter/scope states.
        if let Verification::Failed(_) = &self.verification {
            return container.child(muted(
                self.verification.empty_message(!self.items.is_empty()),
            ));
        }
        // 2. Refresh or verification still in progress.
        if self.refreshing {
            return container.child(muted("Refreshing library…"));
        }
        if let Verification::Checking { .. } = &self.verification {
            return container.child(muted(
                self.verification.empty_message(!self.items.is_empty()),
            ));
        }
        // 3. No installed wallpapers at all.
        if self.items.is_empty() {
            return container.child(muted(self.verification.empty_message(false)));
        }
        // 4. Safe only hides every installed wallpaper.
        if self.safe_only && self.scope_counts.all == 0 {
            return container.child(muted(self.verification.empty_message(true)));
        }
        // 5. Active search or facet filters produced zero matches.
        if self.query.has_search_or_filters() {
            return container
                .child(muted("No wallpapers match the current search or filters."))
                .child(
                    Button::new("clear-search-filters")
                        .small()
                        .label("Clear search and filters")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.clear_search_and_filters(window, cx);
                            this.focus.focus(window);
                        })),
                );
        }
        // 6. Empty Favourites or named collection scope.
        match &self.query.scope {
            browse::Scope::Favourites => {
                let message = if self.collections.favourites.is_empty() {
                    "No favourites yet. Star a wallpaper in the inspector or press Ctrl+D."
                } else if self.safe_only {
                    "No safe installed favourites match. Turn off Safe only in Gallery settings to inspect unreviewed favourites."
                } else {
                    "None of your favourited wallpapers are currently installed."
                };
                container.child(muted(message)).child(
                    Button::new("show-all-from-favs")
                        .small()
                        .label("Show all wallpapers")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.set_scope(browse::Scope::All, cx);
                            this.focus.focus(window);
                        })),
                )
            }
            browse::Scope::Collection(name) => {
                let total_saved = self
                    .collections
                    .collections
                    .get(name)
                    .map_or(0, |s| s.len());
                let message = if total_saved == 0 {
                    format!("Collection \"{name}\" is empty. Add wallpapers from the inspector.")
                } else if self.safe_only {
                    format!(
                        "No safe installed wallpapers in \"{name}\". Turn off Safe only in Gallery settings to inspect unreviewed items."
                    )
                } else {
                    format!("None of the wallpapers in \"{name}\" are currently installed.")
                };
                container.child(muted(message)).child(
                    Button::new("show-all-from-coll")
                        .small()
                        .label("Show all wallpapers")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.set_scope(browse::Scope::All, cx);
                            this.focus.focus(window);
                        })),
                )
            }
            browse::Scope::All => container.child(muted(self.verification.empty_message(true))),
        }
    }

    /// Keeps keyboard focus where the gallery shortcuts reach it.
    ///
    /// When the focused control stops being drawn (Review details for an
    /// unreviewed wallpaper, Apply while a change is applying), the grid
    /// takes focus, unless a dialog or sheet is open: focus is theirs then.
    ///
    /// gpui clicks the focused element on the key-up of Enter or Space. This
    /// records which element had focus at the first key-down of each press,
    /// so the key-up clicks only that one ([`Gallery::end_key_press`]).
    /// A dialog that Enter closes on key-down hands focus back to the button
    /// that opened it, and the key-up would otherwise open the dialog again.
    /// Key repeats while the key is held belong to the same press, and Enter
    /// and Space are tracked apart. A press counts whatever modifiers it
    /// began with: gpui clicks on any release without them.
    ///
    /// A key held long enough to repeat sends more key-downs, of the last
    /// key pressed only, without key-ups between them; X11 marks none of
    /// them held. A repeat does nothing once focus has moved since its
    /// press began: Escape that closes a popover would otherwise go on to
    /// run the trigger's Escape, and Enter that chooses a menu item would
    /// apply on the grid it returns to. Each key-down of another key
    /// replaces the press this tracks, so a press whose key-up never came
    /// can only make the next press of the same key count as a repeat. Only
    /// named keys are tracked ([`is_tracked_key`]).
    ///
    /// A key-up travels only along the focus path, so it reaches the gallery
    /// only while focus is inside it. A press that begins with focus
    /// elsewhere (on nothing, or on a control no longer drawn) is not
    /// recorded. Losing focus ends every Enter and Space press under way,
    /// since the next press of that key would otherwise be dropped. When the
    /// grid then takes focus, key-ups reach the gallery again, so the held
    /// key keeps its press and its repeats stop there; behind a dialog or
    /// sheet focus stays on nothing, and the held key's press ends too.
    ///
    /// Every key-down in the window also makes the keyboard the last input
    /// ([`Modality`]).
    pub(crate) fn watch_focus(window: &mut Window, cx: &mut Context<Self>) -> [Subscription; 2] {
        let lost = cx.on_focus_lost(window, |this, window, cx| {
            this.click_presses.clear();
            if !window.has_active_dialog(cx) && !window.has_active_sheet(cx) {
                this.focus.focus(window);
            } else {
                this.held = None;
            }
        });
        let gallery = cx.entity().downgrade();
        let home = window.window_handle();
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            let key = &event.keystroke;
            if window.window_handle() != home {
                return;
            }
            let focus = window.focused(cx);
            let moved = gallery.update(cx, |this, cx| {
                this.modality = Modality::Keyboard;
                if let Some(held) = this.held.as_ref().filter(|held| held.key == key.key) {
                    return held.focus.as_ref().and_then(WeakFocusHandle::upgrade) != focus;
                }
                let inside = this.focus.contains_focused(window, cx);
                let press = || KeyPress {
                    key: key.key.clone(),
                    focus: focus.as_ref().map(FocusHandle::downgrade),
                };
                this.held = (inside && is_tracked_key(&key.key)).then(press);
                if is_click_key_name(&key.key)
                    && inside
                    && !this.click_presses.iter().any(|press| press.key == key.key)
                {
                    this.click_presses.push(press());
                }
                false
            });
            if moved.unwrap_or(false) {
                cx.stop_propagation();
            }
        });
        [lost, keys]
    }

    /// Ends the press of a released key, and stops the key-up click of an
    /// Enter or Space whose press began on another element; see
    /// [`Gallery::watch_focus`].
    fn end_key_press(&mut self, event: &KeyUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if self.held.as_ref().is_some_and(|held| held.key == key.key) {
            self.held = None;
        }
        // Any release ends the press, even one with a modifier now held,
        // which clicks nothing.
        let press = self
            .click_presses
            .iter()
            .position(|press| press.key == key.key)
            .map(|at| self.click_presses.swap_remove(at));
        if !is_click_key(key) {
            return;
        }
        let pressed = press.and_then(|press| press.focus?.upgrade());
        if pressed != window.focused(cx) {
            window.prevent_default();
        }
    }

    /// Records each mouse press: the last input becomes the pointer, and
    /// the focus it found is the opener of any menu or popover it opens.
    /// The listener sees every press, even inside a popover, which hides
    /// the panes from hit tests. While a menu or popover is open, focus is
    /// in it and about to vanish, so the press records no opener.
    fn pointer_watch(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let gallery = cx.entity().downgrade();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let down = gallery.clone();
                window.on_mouse_event(move |_: &MouseDownEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        let focus = window.focused(cx).map(|handle| handle.downgrade());
                        _ = down.update(cx, |this, _| {
                            this.modality = Modality::Pointer;
                            this.press_focus = focus.filter(|_| !this.popups.any_open());
                        });
                    }
                });
                // Kit menu items act on the release, so the release counts
                // too, in case a key went down between press and release.
                let up = gallery.clone();
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        _ = up.update(cx, |this, _| this.modality = Modality::Pointer);
                    }
                });
            },
        )
        .absolute()
        .size_0()
    }

    /// The element that held focus before the menu or popover now opening
    /// took it: the focus at the mouse press or keyboard click that opened
    /// it ([`popup`]), else the grid.
    /// Menus return focus there when they close (`focus_menu`), and
    /// popovers when closed by keyboard (`popover_toggled`).
    fn opener(&self) -> FocusHandle {
        self.press_focus
            .as_ref()
            .and_then(WeakFocusHandle::upgrade)
            .unwrap_or_else(|| self.focus.clone())
    }

    /// Sets up `menu`, a header or inspector menu that `gallery` builds.
    /// The menu returns focus to its opener when it closes. Closed by mouse,
    /// with a choice or without, it sends focus on to the grid, unless the
    /// choice opened a dialog or the press focused something else, such as
    /// another popover: that keeps focus then.
    pub(crate) fn focus_menu(
        gallery: &Entity<Self>,
        menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let weak = gallery.downgrade();
        let this = cx.entity();
        let opener = gallery.read(cx).opener();
        let returned = opener.downgrade();
        // Kit emits DismissEvent, then focuses the opener; subscribers run
        // after both, after a dialog that the choice deferred, and after
        // the rest of the press that closed the menu.
        cx.subscribe_in(&this, window, move |_, _, _: &DismissEvent, window, cx| {
            if window.has_active_dialog(cx) {
                return;
            }
            let focused = window.focused(cx).map(|handle| handle.downgrade());
            if focused.is_some_and(|focused| focused != returned) {
                return;
            }
            _ = weak.update(cx, |gallery, _| {
                if gallery.modality == Modality::Pointer {
                    gallery.focus.focus(window);
                }
            });
        })
        .detach();
        menu.action_context(opener)
    }

    /// The click handler of a menu item of `gallery` that runs `choose`.
    /// Focus is the menu's ([`Gallery::focus_menu`]).
    pub(crate) fn menu_choice(
        gallery: &WeakEntity<Self>,
        choose: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let gallery = gallery.clone();
        move |_, _, cx| {
            _ = gallery.update(cx, |this, cx| choose(this, cx));
        }
    }

    /// Opens a dialog from a menu item of `gallery`. Chosen by keyboard,
    /// the dialog closes back to the menu's opener; by mouse, to the grid.
    pub(crate) fn open_from_menu(
        gallery: &WeakEntity<Self>,
        window: &mut Window,
        cx: &mut App,
        open: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let gallery = gallery.clone();
        // After the menu has closed and returned focus to its opener, so
        // the dialog records that focus to return to.
        window.defer(cx, move |window, cx| {
            _ = gallery.update(cx, |this, cx| {
                if this.modality == Modality::Pointer {
                    this.focus.focus(window);
                }
                open(this, window, cx);
            });
        });
    }

    /// `Popover::on_open_change` of the header and inspector popovers. An
    /// opening popover remembers its opener. Closed by keyboard (Escape, or
    /// a button inside pressed with Space or Enter), it returns focus
    /// there; closed by mouse, to the grid.
    pub(crate) fn popover_toggled(&mut self, open: bool, window: &mut Window) {
        if open {
            self.popover_opener = Some(self.opener().downgrade());
            return;
        }
        let target = match self.modality {
            Modality::Keyboard => self
                .popover_opener
                .as_ref()
                .and_then(WeakFocusHandle::upgrade),
            Modality::Pointer => None,
        };
        target.unwrap_or_else(|| self.focus.clone()).focus(window);
    }
}

/// The device of the last key or mouse press in the gallery window, set by
/// `watch_focus` and `pointer_watch`.
///
/// gpui-component 0.5.1 reports every menu choice as a keyboard click
/// (`PopupMenu::confirm` passes `ClickEvent::default()`), and a popover's
/// `on_open_change` doesn't say how it closed, so their handlers ask this
/// instead. Kit 0.10 passes menus the real click. Remove this together
/// with [`popup`], the keyboard opening of menus and popovers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Modality {
    #[default]
    Keyboard,
    Pointer,
}

/// A key press: its key and the element focused when it went down.
pub(crate) struct KeyPress {
    key: String,
    focus: Option<WeakFocusHandle>,
}

/// Enter or Space without modifiers: the keys that click a focused element.
fn is_click_key(keystroke: &Keystroke) -> bool {
    is_click_key_name(&keystroke.key) && !keystroke.modifiers.modified()
}

/// Enter or Space, the keys whose presses `watch_focus` records until
/// their key-up.
fn is_click_key_name(key: &str) -> bool {
    matches!(key, "enter" | "space")
}

/// The keys whose repeats `watch_focus` stops once focus moves: named keys,
/// like Enter, Escape, the arrows and F6, but not Tab, held to move on
/// through the controls. A one-character key can change its name while it
/// is down (Shift turns "1" into "!"), or never send a key-up (a key-down
/// made from an input method's text), so its key-up could miss its press;
/// those keys type text or run shortcuts that don't move focus.
fn is_tracked_key(key: &str) -> bool {
    key.chars().nth(1).is_some() && key != "tab"
}

impl Render for Gallery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.forget_undrawn_popups();
        #[cfg(test)]
        {
            self.renders += 1;
        }
        self.sync_property_widgets(window, cx);
        // The focus path comes from the last drawn frame; the first has none.
        if self.frame > 0 {
            self.inspector_scroll.follow(window, cx);
        }
        // Runs after `follow`, which still measures the previous wallpaper's
        // frame, so another wallpaper always opens at the top. An empty
        // inspector, as while a reload is reviewed, keeps the last ID.
        if let Some(index) = self.selected_visible()
            && self.inspector_shown_id.as_deref() != Some(self.items[index].id.as_str())
        {
            self.inspector_shown_id = Some(self.items[index].id.clone());
            self.inspector_scroll.scroll_to_top();
        }
        self.frame += 1;
        self.cancel_offscreen_thumbnails();
        let viewport = window.viewport_size();
        let window_width = f32::from(viewport.width);
        let max_sidebar = (window_width - 280.).clamp(MIN_SIDEBAR, MAX_SIDEBAR);
        let sidebar = self.sidebar_width.clamp(MIN_SIDEBAR, max_sidebar);
        let grid = grid::GridLayout::new(
            window_width - sidebar,
            viewport.height.into(),
            self.prefs.thumbnail_size.width(),
        );
        let columns = grid.columns;
        let pixels = (grid.tile_width * window.scale_factor()).ceil() as u32;
        let tile_pixels = pixels.div_ceil(128).clamp(1, 8) * 128;
        if tile_pixels != self.tile_pixels {
            self.tile_pixels = tile_pixels;
            self.thumbnail_tasks.clear();
            for (_, thumbnail) in self.thumbnails.drain() {
                if let Some(frame) = thumbnail.preview {
                    frame.release(cx);
                }
            }
        }
        self.cache_limit = grid.cache_limit(tile_pixels);
        if columns != self.last_columns {
            self.scroll_selection = true;
            self.last_columns = columns;
        }
        if self.scroll_selection {
            if let Some(position) = self.visible.iter().position(|i| *i == self.selected) {
                self.scroll
                    .scroll_to_item(position / columns, ScrollStrategy::Center);
            }
            self.scroll_selection = false;
        }
        let rows = self.visible.len().div_ceil(columns);
        let tile_width = grid.tile_width;
        let row_height = grid.row_height;
        let row_size = size(px(0.), px(row_height));
        if self.row_sizes.len() != rows || self.row_sizes.first().is_some_and(|s| *s != row_size) {
            self.row_sizes = Rc::new(vec![row_size; rows]);
        }
        let list = v_virtual_list(
            cx.entity(),
            "wallpapers",
            self.row_sizes.clone(),
            move |this, range, window, cx| {
                let viewport = this.scroll.bounds();
                let pointer = window.mouse_position();
                let local = pointer - viewport.origin - this.scroll.offset();
                let hovered = (window.is_window_hovered() && viewport.contains(&pointer))
                    .then(|| grid.position_at(local.x.into(), local.y.into()))
                    .flatten()
                    .and_then(|pos| this.visible.get(pos).copied());
                if this.hovered.map(|(i, _)| i) != hovered {
                    this.hovered = hovered.map(|i| (i, Instant::now()));
                    this.marquee_wake.borrow_mut().take();
                }

                let elements =
                    range
                        .clone()
                        .map(|row| {
                            let end = ((row + 1) * columns).min(this.visible.len());
                            h_flex()
                                .items_start()
                                .gap(px(grid::GAP))
                                .h(px(row_height))
                                .children((row * columns..end).map(|pos| {
                                    this.tile(this.visible[pos], tile_width, window, cx)
                                }))
                        })
                        .collect();
                this.prefetch(range, columns, cx);
                elements
            },
        )
        .track_scroll(&self.scroll)
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .w_full()
        .flex_1()
        .min_h_0();

        let gallery = v_flex()
            .key_context(PANE)
            .w_full()
            .min_w_0()
            .h_full()
            .px(px(grid::GUTTER))
            .child(self.header(cx))
            .when(self.visible.is_empty(), |s| s.child(self.empty_state(cx)))
            .when(!self.visible.is_empty(), |s| {
                s.when(self.refreshing, |s| {
                    s.child(v_flex().pb_2().child(muted("Refreshing library…")))
                })
                .when_some(self.verification.progress(), |s, msg| {
                    s.child(v_flex().pb_2().child(muted(msg)))
                })
                .when(matches!(self.verification, Verification::Failed(_)), |s| {
                    s.child(
                        v_flex()
                            .pb_2()
                            .child(muted(self.verification.empty_message(true))),
                    )
                })
            })
            .child(list);

        let view = cx.entity().downgrade();
        let measured_width = self.sidebar_width;
        let inspector = v_flex()
            .key_context(PANE)
            .size_full()
            .child(self.details(cx))
            .on_children_prepainted(move |bounds, _, cx| {
                if let Some(bounds) = bounds.first() {
                    let width = f32::from(bounds.size.width);
                    if width > 0. && (width - measured_width).abs() > 0.25 {
                        _ = view.update(cx, |this, cx| {
                            this.sidebar_width = width;
                            cx.notify();
                        });
                    }
                }
            });
        let view = cx.entity().downgrade();
        let preferred = self.prefs.sidebar_width.clamp(MIN_SIDEBAR, max_sidebar);
        // Each window width gets a fresh layout, which places the panels
        // at the saved inspector width instead of scaling them with the
        // window as the kit does. The split's own id stays fixed, so the
        // controls inside keep their state and keyboard focus through a
        // resize.
        let layout = window.use_keyed_state(
            ("library-split-layout", window_width.round() as usize),
            cx,
            |_, _| ResizableState::default(),
        );
        let split = h_resizable("library-split")
            .with_state(&layout)
            .child(
                resizable_panel()
                    .size(px((window_width - preferred).max(280.)))
                    .size_range(px(280.)..Pixels::MAX)
                    .child(gallery),
            )
            .child(
                resizable_panel()
                    .size(px(preferred))
                    .size_range(px(MIN_SIDEBAR)..px(max_sidebar))
                    .child(inspector),
            )
            .on_resize(move |state, _, cx| {
                let width = f32::from(state.read(cx).sizes()[1])
                    .round()
                    .clamp(MIN_SIDEBAR, max_sidebar);
                _ = view.update(cx, |this, _| {
                    this.set_preference(|p| p.sidebar_width = width);
                });
            });
        v_flex()
            .relative()
            .track_focus(&self.focus)
            .key_context("Gallery")
            .capture_key_up(cx.listener(Self::end_key_press))
            .child(self.pointer_watch(cx))
            .size_full()
            .bg(rgb(0x161717))
            .font_family("Inter")
            .text_sm()
            .text_color(rgb(INK))
            .on_action(|_: &Quit, _, cx| cx.quit())
            .on_action(cx.listener(|this, _: &Apply, _, cx| this.apply(cx)))
            .on_action(cx.listener(|this, _: &FocusProperties, window, _| {
                this.focus_properties(window);
            }))
            .on_action(
                cx.listener(|this, _: &Next, _, cx| this.move_selection(grid::Step::Next, cx)),
            )
            .on_action(cx.listener(|this, _: &Previous, _, cx| {
                this.move_selection(grid::Step::Previous, cx)
            }))
            .on_action(cx.listener(|this, _: &Up, _, cx| this.move_selection(grid::Step::Up, cx)))
            .on_action(
                cx.listener(|this, _: &Down, _, cx| this.move_selection(grid::Step::Down, cx)),
            )
            .on_action(cx.listener(|this, _: &NextOutput, _, cx| {
                this.next_output(cx);
            }))
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                this.focus_search(window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusGrid, window, _| {
                this.focus.focus(window);
            }))
            .on_action(cx.listener(|this, _: &ClearOrBlurSearch, window, cx| {
                this.clear_or_blur_search(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleFavourite, _, cx| {
                this.toggle_selected_favourite(cx);
            }))
            .on_action(cx.listener(|this, _: &RefreshLibrary, _, cx| {
                this.refresh_library(cx);
            }))
            .on_action(|_: &BrowseWorkshop, _, cx| cx.open_url(workshop::BROWSE_URL))
            .on_action(cx.listener(|this, _: &OpenWorkshopItem, _, cx| {
                if let Some(url) = this
                    .selected_visible()
                    .and_then(|index| workshop::item_url(&this.items[index].id))
                {
                    cx.open_url(&url);
                }
            }))
            .on_action(cx.listener(|this, _: &TogglePreviewMotion, _, cx| {
                this.toggle_preview_motion(cx);
            }))
            .on_action(cx.listener(|this, _: &OpenPlaybackSettings, window, cx| {
                if cfg!(target_os = "linux") {
                    this.focus.focus(window);
                    this.open_playback_settings(window, cx);
                }
            }))
            .when(cfg!(target_os = "linux"), |root| {
                #[cfg(target_os = "linux")]
                let root = root.on_action(cx.listener(
                    |this, _: &crate::OpenLocalProjects, window, cx| {
                        // A shortcut's dialog closes back to the grid.
                        this.focus.focus(window);
                        this.open_local_projects(window, cx);
                    },
                ));
                root
            })
            .on_action(cx.listener(|this, _: &OpenAutomation, window, cx| {
                // A shortcut's dialog closes back to the grid.
                this.focus.focus(window);
                this.open_automation(window, cx);
            }))
            .on_action(cx.listener(|this, _: &NextPlaylistWallpaper, _, cx| {
                this.next_playlist_wallpaper(cx);
            }))
            .on_action(cx.listener(|this, _: &RestoreShortcutProfile, _, cx| {
                this.restore_shortcut_profile(cx);
            }))
            .child(
                img(surface::grain())
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(ObjectFit::Fill),
            )
            .child(split)
            .children(Root::render_dialog_layer(window, cx))
    }
}
