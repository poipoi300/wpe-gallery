//! Keeps the focused control of a scrolling dialog area fully in view.
//!
//! Kit's `overflow_y_scrollbar` keeps its scroll handle private, so an area
//! built here owns its [`ScrollHandle`] and draws Kit's scrollbar over it.
//! Controls sit inside named targets: when focus moves, the area scrolls the
//! innermost target holding the focused element by the least amount that
//! shows it whole.

use gpui::{
    App, Bounds, Div, ElementId, InteractiveElement, IntoElement, KeyContext, ParentElement,
    Pixels, ScrollHandle, SharedString, Stateful, StatefulInteractiveElement, Styled,
    WeakFocusHandle, Window, div, point, px,
};
use gpui_component::scroll::Scrollbar;
use std::{cell::RefCell, collections::HashMap};

const AREA: &str = "focus_area";
const TARGET: &str = "focus_target";

thread_local! {
    /// Last painted bounds of each target, by name.
    static TARGETS: RefCell<HashMap<SharedString, Bounds<Pixels>>> = RefCell::default();
}

pub(crate) trait FocusTarget: Sized {
    /// Marks this element as one block to keep whole in view when focus is
    /// inside it. `name` must be unique among open dialogs. This sets the
    /// element's key context: put any other key context on a wrapper.
    fn focus_target(self, name: impl Into<SharedString>) -> Self;
}

impl FocusTarget for Div {
    fn focus_target(self, name: impl Into<SharedString>) -> Self {
        let name = name.into();
        let mut context = KeyContext::default();
        context.set(TARGET, name.clone());
        self.key_context(context)
            .on_children_prepainted(move |children, _, _| {
                let Some(first) = children.first() else {
                    return;
                };
                let bounds = children.iter().fold(*first, |all, child| all.union(child));
                TARGETS.with_borrow_mut(|targets| targets.insert(name.clone(), bounds));
            })
    }
}

/// A vertically scrolling area that follows keyboard focus.
pub(crate) struct FocusScroll {
    name: SharedString,
    handle: ScrollHandle,
    followed: RefCell<Option<WeakFocusHandle>>,
    /// Focus without a painted target, looked up again on the next frame.
    waiting: RefCell<Option<WeakFocusHandle>>,
}

impl FocusScroll {
    pub(crate) fn new(name: impl Into<SharedString>) -> Self {
        Self {
            name: name.into(),
            handle: ScrollHandle::new(),
            followed: RefCell::default(),
            waiting: RefCell::default(),
        }
    }

    /// The scrolling area around `content`. Size it on the returned element,
    /// as with `overflow_y_scrollbar`. Unlike Kit's area, `content` keeps its
    /// own style, is not stretched with `flex_1`, and the scrollbar stays
    /// while the inspector picks elements.
    pub(crate) fn area(
        &self,
        id: impl Into<ElementId>,
        content: impl IntoElement,
    ) -> Stateful<Div> {
        let mut context = KeyContext::default();
        context.set(AREA, self.name.clone());
        div()
            .id(id)
            .key_context(context)
            .w_full()
            .relative()
            .flex()
            .flex_col()
            .child(
                // Sized by its content and shrunk to the caller's max height,
                // whatever the parent's display.
                div()
                    .id("scroll-area")
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_h_0()
                    .flex_shrink()
                    .track_scroll(&self.handle)
                    .overflow_y_scroll()
                    .child(content),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .child(Scrollbar::vertical(&self.handle)),
            )
    }

    /// Makes the next `follow` scroll to the focused target even if focus
    /// stays where it was, for a command that moves focus to a control.
    pub(crate) fn reveal(&self) {
        self.followed.take();
    }

    /// Scrolls back to the top.
    pub(crate) fn scroll_to_top(&self) {
        self.handle.set_offset(point(px(0.), px(0.)));
    }

    /// Scrolls the focused target into view once per focus change. Call it
    /// while rendering the area.
    pub(crate) fn follow(&self, window: &mut Window, cx: &mut App) {
        let Some(focused) = window.focused(cx) else {
            self.followed.take();
            return;
        };
        if self
            .followed
            .borrow()
            .as_ref()
            .is_some_and(|followed| *followed == focused)
        {
            return;
        }
        // Contexts on the focused path from the last frame, outermost first.
        let stack = window.context_stack();
        let target = stack
            .iter()
            .position(|context| context.get(AREA) == Some(&self.name))
            .and_then(|area| {
                stack[area + 1..]
                    .iter()
                    .take_while(|context| !context.contains(AREA))
                    .filter_map(|context| context.get(TARGET))
                    .last()
            });
        let bounds =
            target.and_then(|target| TARGETS.with_borrow(|targets| targets.get(target).copied()));
        let Some(bounds) = bounds else {
            // A control focused before its first paint is missing from the
            // last frame's focus path, so look once more on the next frame
            // before treating the focus as outside this area.
            let waited = self
                .waiting
                .borrow()
                .as_ref()
                .is_some_and(|waiting| *waiting == focused);
            if waited {
                self.waiting.take();
                *self.followed.borrow_mut() = Some(focused.downgrade());
            } else {
                *self.waiting.borrow_mut() = Some(focused.downgrade());
                // After this frame is drawn, so the next one sees its path.
                window.defer(cx, |window, _| window.refresh());
            }
            return;
        };
        self.waiting.take();
        *self.followed.borrow_mut() = Some(focused.downgrade());
        let view = self.handle.bounds();
        let offset = self.handle.offset();
        let shift = if bounds.top() < view.top() || bounds.size.height > view.size.height {
            view.top() - bounds.top()
        } else if bounds.bottom() > view.bottom() {
            view.bottom() - bounds.bottom()
        } else {
            return;
        };
        let max = self.handle.max_offset().height;
        let y = (offset.y + shift).clamp(-max, px(0.));
        if y != offset.y {
            self.handle.set_offset(point(offset.x, y));
        }
    }
}

#[cfg(test)]
impl FocusScroll {
    /// How far the area is scrolled down, as a negative offset.
    pub(crate) fn offset(&self) -> Pixels {
        self.handle.offset().y
    }
}

/// The innermost target holding focus in the last frame, with its bounds.
#[cfg(test)]
pub(crate) fn focused_target(window: &Window) -> Option<(SharedString, Bounds<Pixels>)> {
    let name = window
        .context_stack()
        .iter()
        .rev()
        .find_map(|context| context.get(TARGET).cloned())?;
    let bounds = TARGETS.with_borrow(|targets| targets.get(&name).copied())?;
    Some((name, bounds))
}
