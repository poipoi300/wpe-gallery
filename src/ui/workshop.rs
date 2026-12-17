use gpui::{Div, InteractiveElement, ParentElement, SharedString, div};
use gpui_component::{IconName, Sizable, button::Button};
use std::num::NonZeroU64;

pub(super) const BROWSE_URL: &str = "https://steamcommunity.com/app/431960/workshop/";

pub(super) fn item_url(id: &str) -> Option<String> {
    if !id.bytes().all(|digit| digit.is_ascii_digit()) {
        return None;
    }
    let id: NonZeroU64 = id.parse().ok()?;
    Some(format!(
        "https://steamcommunity.com/sharedfiles/filedetails/?id={id}"
    ))
}

/// Opens the item's Workshop page in the Steam app, where a signed-in
/// owner can subscribe, unsubscribe and rate it.
pub(super) fn steam_url(id: &str) -> Option<String> {
    item_url(id).map(|url| format!("steam://openurl/{url}"))
}

pub(super) fn link(
    id: &'static str,
    label: &'static str,
    tooltip: &'static str,
    url: impl Into<SharedString>,
) -> Div {
    let url = url.into();
    div()
        .key_context("WorkshopLink")
        .debug_selector(move || id.into())
        .child(
            Button::new(id)
                .small()
                .icon(IconName::ExternalLink)
                .label(label)
                .tooltip(tooltip)
                .on_click(move |_, _, cx| cx.open_url(&url)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_links_fit_only_positive_decimal_published_file_ids() {
        assert_eq!(
            item_url("00042").as_deref(),
            Some("https://steamcommunity.com/sharedfiles/filedetails/?id=42")
        );
        assert_eq!(
            item_url("18446744073709551615").as_deref(),
            Some("https://steamcommunity.com/sharedfiles/filedetails/?id=18446744073709551615")
        );
        for id in [
            "",
            "0",
            "+42",
            " 42",
            "４２",
            "42&x=y",
            "18446744073709551616",
        ] {
            assert_eq!(item_url(id), None, "{id:?}");
            assert_eq!(steam_url(id), None, "{id:?}");
        }
    }

    #[test]
    fn steam_links_open_the_same_page_in_the_steam_app() {
        assert_eq!(
            steam_url("00042").as_deref(),
            Some("steam://openurl/https://steamcommunity.com/sharedfiles/filedetails/?id=42")
        );
    }
}
