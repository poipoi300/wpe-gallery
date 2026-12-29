use gpui::{prelude::*, *};
use gpui_component::{Icon, IconName, Sizable, StyledExt, Theme, ThemeMode, h_flex};

pub const CANVAS: u32 = 0x161717;
pub const PANE: u32 = 0x242626;
pub const INK: u32 = 0xf2f1ed;
pub const MUTED: u32 = 0xaaaead;
pub const EDGE: u32 = 0x373937;
pub const PEARL: u32 = 0xd8e8da;
pub const DARK: u32 = 0x19251d;
pub const TINT: u32 = 0xb1ccb6;
pub const MARGIN: f32 = 16.;
pub const GAP: f32 = 12.;

pub fn init(cx: &mut App) {
    gpui_component::init(cx);
    Theme::change(ThemeMode::Dark, None, cx);
    let theme = Theme::global_mut(cx);
    theme.font_family = "Inter".into();
    theme.radius = px(12.);
    theme.background = rgb(CANVAS).into();
    theme.foreground = rgb(INK).into();
    theme.muted_foreground = rgb(MUTED).into();
    theme.border = rgb(EDGE).into();
    theme.input = rgb(EDGE).into();
    theme.caret = rgb(PEARL).into();
    theme.selection = rgba(0x3a4d3f99).into();
    theme.primary = rgb(PEARL).into();
    theme.primary_foreground = rgb(DARK).into();
    theme.ring = rgb(TINT).into();
}

pub fn icon(name: IconName, size: f32) -> Icon {
    Icon::new(name).with_size(px(size))
}

pub fn button(id: impl Into<ElementId>) -> Stateful<Div> {
    h_flex()
        .id(id)
        .flex_shrink_0()
        .cursor_pointer()
        .justify_center()
        .items_center()
        .min_h(px(48.))
        .min_w(px(48.))
        .px(px(10.))
        .gap(px(8.))
        .rounded(px(13.))
        .font_semibold()
        .text_size(px(15.))
        .active(|b| b.bg(rgb(0x424744)))
}

pub fn tool(id: impl Into<ElementId>, name: IconName) -> Stateful<Div> {
    button(id)
        .size(px(48.))
        .p_0()
        .rounded_full()
        .child(icon(name, 22.))
}

pub fn chip(text: &'static str, fg: u32, bg: u32) -> Div {
    h_flex()
        .bg(rgba(bg))
        .rounded(px(7.))
        .px(px(8.))
        .h(px(25.))
        .text_size(px(12.))
        .font_semibold()
        .text_color(rgb(fg))
        .child(text)
}

pub fn primary(id: &'static str, label: &'static str, enabled: bool) -> Stateful<Div> {
    button(id)
        .bg(rgb(PEARL))
        .text_color(rgb(DARK))
        .h(px(54.))
        .active(|b| b.bg(rgb(TINT)))
        .when(!enabled, |b| b.opacity(0.55).cursor_default())
        .child(label)
}

pub fn label(text: impl Into<SharedString>, size: f32) -> Div {
    div()
        .text_size(px(size))
        .line_height(px(size * 1.35))
        .child(text.into())
}

pub fn muted(text: impl Into<SharedString>) -> Div {
    label(text, 14.).text_color(rgb(MUTED))
}

// Three mobile actions not present in the GPUI Kit icon set.
pub struct Assets;
const MOBILE_ICONS: [(&str, &[u8]); 3] = [
    ("mobile/reload.svg", br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24" fill="none" stroke="black" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M20 10a8.4 8.4 0 1 0-.5 6M20 5v5h-5"/></svg>"#),
    ("mobile/play.svg", br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24"><path d="M6 4.8Q6 2.8 8 4L20 11Q21.6 12 20 13L8 20Q6 21.2 6 19.2Z"/></svg>"#),
    ("mobile/pause.svg", br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24"><rect x="5" y="4" width="5" height="16" rx="1"/><rect x="14" y="4" width="5" height="16" rx="1"/></svg>"#),
];

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<std::borrow::Cow<'static, [u8]>>> {
        if let Some((_, data)) = MOBILE_ICONS.iter().find(|(key, _)| *key == path) {
            return Ok(Some(std::borrow::Cow::Borrowed(data)));
        }
        gpui_component_assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut assets = gpui_component_assets::Assets.list(path)?;
        assets.extend(
            MOBILE_ICONS
                .into_iter()
                .filter(|(key, _)| key.starts_with(path))
                .map(|(key, _)| SharedString::from(key)),
        );
        Ok(assets)
    }
}

pub fn symbol(path: &'static str, size: f32) -> Icon {
    Icon::empty().path(path).with_size(px(size))
}

pub fn switch(on: bool) -> Div {
    h_flex()
        .w(px(49.))
        .h(px(29.))
        .rounded_full()
        .px(px(4.))
        .bg(rgb(if on { PEARL } else { 0x454948 }))
        .when(on, |s| s.justify_end())
        .child(
            div()
                .size(px(21.))
                .rounded_full()
                .bg(rgb(if on { DARK } else { INK })),
        )
}
