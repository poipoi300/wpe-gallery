use super::{EDGE, PEARL, WARN_FG, focus_scroll::FocusTarget, muted, section};
use crate::{
    Gallery,
    library::Wallpaper,
    properties::{self, Definition, Kind, Overrides, Store},
};
use anyhow::{Result, ensure};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Sizable, StyledExt,
    button::Button,
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    menu::{DropdownMenu, PopupMenuItem},
    slider::{Slider, SliderEvent, SliderState},
    v_flex,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

pub(crate) struct PropertyEditor {
    saved: std::result::Result<Store, String>,
    drafts: BTreeMap<String, Draft>,
    widgets: Option<Widgets>,
    focus: FocusHandle,
}

struct Draft {
    base: Overrides,
    values: Overrides,
}

struct Widgets {
    id: String,
    generation: u64,
    rows: Vec<Row>,
    unsupported: bool,
}

struct Row {
    definition: Definition,
    widget: Widget,
}

enum Widget {
    Input(Entity<InputState>, Subscription),
    Slider(Entity<SliderState>, Subscription),
    Stateless,
}

impl PropertyEditor {
    pub(crate) fn new(path: &Path, cx: &mut Context<Gallery>) -> Self {
        Self {
            saved: Self::read(path),
            drafts: BTreeMap::new(),
            widgets: None,
            focus: cx.focus_handle(),
        }
    }

    fn read(path: &Path) -> std::result::Result<Store, String> {
        properties::read(path).map_err(|e| format!("{e:#}"))
    }

    pub(crate) fn reload(&mut self, path: &Path) {
        let saved = Self::read(path);
        let selected = self.widgets.as_ref().map(|widgets| widgets.id.as_str());
        let values = |store: &std::result::Result<Store, String>| {
            selected
                .and_then(|id| store.as_ref().ok()?.get(id))
                .cloned()
        };
        if values(&saved) != values(&self.saved) || saved.is_ok() != self.saved.is_ok() {
            self.widgets = None;
        }
        self.saved = saved;
    }

    pub(crate) fn has_draft(&self, id: &str) -> bool {
        self.drafts.contains_key(id)
    }

    fn saved_values(&self, id: &str) -> Option<&Overrides> {
        self.saved.as_ref().ok()?.get(id)
    }

    fn values(&self, id: &str) -> Option<&Overrides> {
        self.drafts
            .get(id)
            .map(|draft| &draft.values)
            .or_else(|| self.saved_values(id))
    }

    fn draft(&mut self, id: &str) -> &mut Draft {
        let base = self.saved_values(id).cloned().unwrap_or_default();
        self.drafts.entry(id.into()).or_insert_with(|| Draft {
            values: base.clone(),
            base,
        })
    }
}

fn to_position(value: f32, min: f32, max: f32) -> f32 {
    if min == max {
        return 0.0;
    }
    ((f64::from(value) - f64::from(min)) / (f64::from(max) - f64::from(min))) as f32
}

fn from_position(position: f32, min: f32, max: f32, step: f32) -> f32 {
    if position <= 0.0 {
        return min;
    }
    if position >= 1.0 {
        return max;
    }
    let (min, max, step) = (f64::from(min), f64::from(max), f64::from(step));
    let offset = (max - min) * f64::from(position);
    let snapped = if step > 0.0 {
        (offset / step).round() * step
    } else {
        offset
    };
    (min + snapped).clamp(min, max) as f32
}

fn step_slider(current: f32, min: f32, max: f32, step: f32, direction: f64) -> f32 {
    if step <= 0.0 {
        return current;
    }
    let (min, max, step) = (f64::from(min), f64::from(max), f64::from(step));
    let position = (f64::from(current) - min) / step;
    let nearest = position.round();
    let next = if (min + nearest * step) as f32 == current {
        nearest + direction
    } else if direction < 0.0 {
        position.floor()
    } else {
        position.ceil()
    };
    (min + next * step).clamp(min, max) as f32
}

fn display(definition: &Definition, value: &Value) -> String {
    match &definition.kind {
        Kind::Boolean => if value.as_bool() == Some(true) {
            "On"
        } else {
            "Off"
        }
        .into(),
        Kind::Slider { .. } => value
            .as_f64()
            .map(|v| (v as f32).to_string())
            .unwrap_or_default(),
        Kind::Choice(items) => items
            .iter()
            .find(|(v, _)| Some(v.as_str()) == value.as_str())
            .map_or_else(|| "Choose an option".into(), |(_, label)| label.clone()),
        Kind::Color => {
            let raw = value.as_str().unwrap_or("");
            properties::color_hex(value)
                .filter(|hex| definition.normalize(&json!(hex)).is_ok_and(|v| v == *value))
                .unwrap_or_else(|| raw.to_owned())
        }
        Kind::File => if properties::file_path(value) == Some("") {
            "No file"
        } else {
            "Wallpaper file"
        }
        .into(),
    }
}

impl Gallery {
    pub(super) fn sync_property_widgets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.selected_visible() else {
            self.property_editor.widgets = None;
            return;
        };
        let item = &self.items[index];
        if self
            .property_editor
            .widgets
            .as_ref()
            .is_some_and(|w| w.id == item.id && w.generation == self.library_generation)
        {
            return;
        }
        let id = item.id.clone();
        let definitions = if item.kind.eq_ignore_ascii_case("scene") {
            properties::controls(&item.properties)
        } else {
            Vec::new()
        };
        let count = item.properties.as_object().map_or(0, |entries| {
            entries
                .values()
                .filter(|v| !matches!(v["type"].as_str(), Some("group" | "text")))
                .count()
        });
        let unsupported = count > definitions.len();
        let values = self
            .property_editor
            .values(&id)
            .cloned()
            .unwrap_or_default();
        let rows = definitions
            .into_iter()
            .map(|definition| {
                let value = values.get(&definition.key).unwrap_or(&definition.default);
                let key = definition.key.clone();
                let wallpaper = id.clone();
                let is_file = definition.kind == Kind::File;
                let widget = match definition.kind {
                    Kind::Slider { min, max, step } => {
                        let current = value.as_f64().unwrap_or(0.0) as f32;
                        let position = to_position(current.clamp(min, max), min, max);
                        let entity = cx.new(|_| {
                            SliderState::new()
                                .min(0.0)
                                .max(1.0)
                                .step(0.0001)
                                .default_value(position)
                        });
                        let subscription = cx.subscribe_in(
                            &entity,
                            window,
                            move |this, slider, event, window, cx| {
                                let SliderEvent::Change(position) = event;
                                let position = position.start();
                                if !position.is_finite() || !this.editing(&wallpaper) {
                                    return;
                                }
                                let value = from_position(position, min, max, step);
                                slider.update(cx, |slider, cx| {
                                    slider.set_value(to_position(value, min, max), window, cx)
                                });
                                this.change_property(&wallpaper, &key, json!(f64::from(value)), cx);
                            },
                        );
                        Widget::Slider(entity, subscription)
                    }
                    Kind::Color | Kind::File => {
                        let (text, placeholder) = if definition.kind == Kind::Color {
                            (display(&definition, value), "#RRGGBB")
                        } else {
                            (
                                values
                                    .get(&definition.key)
                                    .and_then(properties::file_path)
                                    .unwrap_or("")
                                    .into(),
                                "Absolute file path",
                            )
                        };
                        let entity = cx.new(|cx| {
                            InputState::new(window, cx)
                                .placeholder(placeholder)
                                .validate(|text, _| !text.chars().any(char::is_control))
                                .default_value(text)
                        });
                        let subscription =
                            cx.subscribe_in(&entity, window, move |this, input, event, _, cx| {
                                if matches!(event, InputEvent::Change) {
                                    let text = input.read(cx).value().to_string();
                                    let value = if is_file {
                                        json!({"file": text})
                                    } else {
                                        json!(text)
                                    };
                                    this.change_property(&wallpaper, &key, value, cx);
                                }
                            });
                        Widget::Input(entity, subscription)
                    }
                    _ => Widget::Stateless,
                };
                Row { definition, widget }
            })
            .collect();
        self.property_editor.widgets = Some(Widgets {
            id,
            generation: self.library_generation,
            rows,
            unsupported,
        });
    }

    pub(super) fn focus_properties(&self, window: &mut Window) {
        if self
            .property_editor
            .widgets
            .as_ref()
            .is_some_and(|w| !w.rows.is_empty())
        {
            self.property_editor.focus.focus(window);
            window.focus_next();
            // Also when the row already had focus and was scrolled away.
            self.inspector_scroll.reveal();
            window.refresh();
        }
    }

    fn editing(&self, id: &str) -> bool {
        self.selected_visible()
            .is_some_and(|i| self.items[i].id == id)
            && self.property_editor.saved.is_ok()
            && self
                .property_editor
                .widgets
                .as_ref()
                .is_some_and(|w| w.id == id && w.generation == self.library_generation)
    }

    fn change_property(&mut self, id: &str, key: &str, value: Value, cx: &mut Context<Self>) {
        if self.editing(id) {
            self.property_editor
                .draft(id)
                .values
                .insert(key.into(), value);
            cx.notify();
        }
    }

    fn property_values(&self, item: &Wallpaper) -> Result<Overrides> {
        if let Err(error) = &self.property_editor.saved {
            let has_controls = item.kind.eq_ignore_ascii_case("scene")
                && item
                    .properties
                    .as_object()
                    .is_some_and(|map| !map.is_empty());
            let has_assignment_overrides = self
                .assignments
                .outputs
                .values()
                .chain(self.assignments.displays.values())
                .any(|a| a.wallpaper_id == item.id && !a.properties.is_empty());
            ensure!(
                !has_controls && !has_assignment_overrides,
                "Saved properties are unavailable. {error}"
            );
            return Ok(Overrides::new());
        }
        let Some(values) = self.property_editor.values(&item.id) else {
            return Ok(Overrides::new());
        };
        ensure!(
            values.is_empty() || item.kind.eq_ignore_ascii_case("scene"),
            "This wallpaper no longer supports property overrides. Reset its properties."
        );
        properties::normalize(&item.properties, values, false)
    }

    pub(super) fn properties_invalid(&self, item: &Wallpaper) -> bool {
        self.property_values(item).is_err()
    }

    pub(crate) fn property_values_for_apply(&mut self, index: usize) -> Result<Overrides> {
        let item = &self.items[index];
        let values = self.property_values(item)?;
        if let Some(draft) = self.property_editor.drafts.get(&item.id) {
            self.property_editor.saved = Ok(properties::save(
                &self.env.properties_path,
                &item.id,
                &item.properties,
                &values,
                &draft.base,
            )?);
            self.property_editor.drafts.remove(&item.id);
            self.property_editor.widgets = None;
        }
        Ok(values)
    }

    fn save_properties(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(index) = self.selected_visible().filter(|&i| self.items[i].id == id) {
            self.status = match self.property_values_for_apply(index) {
                Ok(_) => "Properties saved. Apply to update the wallpaper.".into(),
                Err(e) => format!("{e:#}"),
            };
            cx.notify();
        }
    }

    pub(super) fn properties_section(
        &self,
        item: &Wallpaper,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let editor = &self.property_editor;
        let widgets = editor.widgets.as_ref().filter(|w| w.id == item.id)?;
        let values = editor.values(&item.id);
        let draft = editor.drafts.get(&item.id);
        if widgets.rows.is_empty()
            && !widgets.unsupported
            && values.is_none()
            && editor.saved.is_ok()
        {
            return None;
        }
        // The heading, not the whole section, takes focus: a click on a row's
        // label would otherwise focus the tall section and scroll to its top.
        let section = v_flex()
            .id("wallpaper-properties")
            .key_context("WallpaperProperties")
            .gap_3()
            .min_w_0()
            .child(
                div()
                    .focus_target("inspector/properties")
                    .id("wallpaper-properties-heading")
                    .track_focus(&editor.focus.clone().tab_stop(true))
                    .child(section("PROPERTIES")),
            );
        if let Err(error) = &editor.saved {
            return Some(
                v_flex().child(
                    section.child(
                        muted(format!("Saved properties are unavailable. {error}")).text_xs(),
                    ),
                ),
            );
        }
        let id = item.id.clone();
        let reset_id = id.clone();
        let can_reset = values.is_some_and(|v| !v.is_empty()) || draft.is_some();
        let invalid = self.property_values(item).err();
        let output = self.selected_output();
        let other_displays = output.is_some_and(|selected| {
            self.outputs.iter().any(|o| {
                o.name != selected.name
                    && self
                        .assignments
                        .get(o)
                        .is_some_and(|a| a.wallpaper_id == id)
            })
        });
        let body = section
            .when(!widgets.rows.is_empty() && self.outputs.len() > 1, |s| {
                s.child(
                    muted(if other_displays {
                        "Apply also updates connected displays using this wallpaper."
                    } else {
                        "Overrides are shared by displays using this wallpaper."
                    })
                    .text_xs(),
                )
            })
            .children(widgets.rows.iter().map(|row| {
                self.property_row(row, &id, values, cx)
                    .focus_target(format!("inspector/property-row/{}", row.definition.key))
            }))
            .when(widgets.unsupported, |s| {
                s.child(
                    muted(if item.kind.eq_ignore_ascii_case("scene") {
                        "Some properties are unavailable or have invalid definitions."
                    } else {
                        "Property editing is available for scene wallpapers."
                    })
                    .text_xs(),
                )
            })
            .when_some(invalid.as_ref(), |s, error| {
                s.child(
                    Label::new(format!("{error:#}"))
                        .text_xs()
                        .text_color(rgb(WARN_FG)),
                )
            })
            .when(draft.is_some(), |s| {
                s.child(muted("Unsaved edits").text_xs())
            })
            .when(draft.is_none() && can_reset, |s| {
                s.child(muted("Saved overrides").text_xs())
            })
            .when(can_reset, |s| {
                s.child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .focus_target("inspector/property-actions")
                        .child(
                            Button::new("reset-properties")
                                .small()
                                .label("Reset all")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if !this.editing(&reset_id) {
                                        return;
                                    }
                                    this.property_editor.drafts.remove(&reset_id);
                                    this.property_editor.draft(&reset_id).values.clear();
                                    this.property_editor.widgets = None;
                                    this.focus.focus(window);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("save-properties")
                                .small()
                                .label("Save properties")
                                .disabled(draft.is_none() || invalid.is_some())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.save_properties(&id, cx);
                                    this.focus.focus(window);
                                })),
                        ),
                )
            });
        Some(v_flex().child(body))
    }

    fn property_row(
        &self,
        row: &Row,
        id: &str,
        values: Option<&Overrides>,
        cx: &mut Context<Self>,
    ) -> Div {
        let def = &row.definition;
        let override_value = values.and_then(|values| values.get(&def.key));
        let canonical_choice = if matches!(def.kind, Kind::Choice(_)) {
            override_value.and_then(|value| def.normalize(value).ok())
        } else {
            None
        };
        let value = canonical_choice
            .as_ref()
            .or(override_value)
            .unwrap_or(&def.default);
        let key = def.key.clone();
        let id = id.to_owned();
        let reset_id = id.clone();
        let reset_key = key.clone();
        let heading = h_flex()
            .w_full()
            .gap_2()
            .items_start()
            .justify_between()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Label::new(def.label.clone()).font_medium()),
            )
            .when(override_value.is_some(), |s| {
                s.child(
                    Button::new(SharedString::from(format!("reset-property-{key}")))
                        .small()
                        .compact()
                        .label("Reset")
                        .flex_shrink_0()
                        .tooltip(format!("Reset {}", def.label))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if !this.editing(&reset_id) {
                                return;
                            }
                            this.property_editor
                                .draft(&reset_id)
                                .values
                                .remove(&reset_key);
                            this.property_editor.widgets = None;
                            this.focus.focus(window);
                            cx.notify();
                        })),
                )
            });
        let block = v_flex().gap_1p5().min_w_0().child(heading);
        let mut default = format!("Default: {}", display(def, &def.default));
        if def.kind == Kind::File
            && properties::file_path(&def.default).is_some_and(|p| !p.is_empty())
            && override_value.and_then(properties::file_path) == Some("")
        {
            default.push_str(" · Using no file");
        }
        match (&def.kind, &row.widget) {
            (Kind::Boolean, _) => block.child(
                Checkbox::new(SharedString::from(format!("property-bool-{key}")))
                    .label(display(def, value))
                    .checked(value.as_bool() == Some(true))
                    .on_click(cx.listener(move |this, checked, _, cx| {
                        this.change_property(&id, &key, json!(checked), cx)
                    })),
            ),
            (Kind::Slider { min, max, step }, Widget::Slider(slider, _subscription)) => {
                let (min, max, step) = (*min, *max, *step);
                let current = value.as_f64().unwrap_or(f64::from(min));
                let stepper = |direction: f64, text: &'static str, cx: &mut Context<Self>| {
                    let (id, key, slider) = (id.clone(), key.clone(), slider.clone());
                    let next = step_slider(current as f32, min, max, step, direction);
                    Button::new(SharedString::from(format!("step-{text}-{key}")))
                        .small()
                        .compact()
                        .label(text)
                        .tooltip(format!(
                            "{} {}",
                            if direction < 0.0 {
                                "Decrease"
                            } else {
                                "Increase"
                            },
                            def.label
                        ))
                        .disabled(f64::from(next) == current)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if !this.editing(&id) {
                                return;
                            }
                            slider.update(cx, |slider, cx| {
                                slider.set_value(to_position(next, min, max), window, cx)
                            });
                            this.change_property(&id, &key, json!(f64::from(next)), cx);
                        }))
                };
                block
                    .child(
                        h_flex()
                            .gap_2()
                            .child(stepper(-1.0, "−", cx))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .child(Slider::new(slider).disabled(min == max)),
                            )
                            .child(stepper(1.0, "+", cx)),
                    )
                    .child(Label::new(display(def, value)).text_sm())
            }
            (Kind::Choice(choices), _) => {
                let selected = value.as_str().unwrap_or("").to_owned();
                let view = cx.entity().downgrade();
                let choices = choices.clone();
                block.child(
                    Button::new(SharedString::from(format!("property-choice-{key}")))
                        .small()
                        .w_full()
                        .dropdown_caret(true)
                        .label(display(def, value))
                        .overflow_hidden()
                        .dropdown_menu_with_anchor(Corner::TopRight, move |mut menu, _, _| {
                            menu = menu.max_w(px(220.)).max_h(px(260.)).scrollable(true);
                            for (value, name) in &choices {
                                let (view, id, key, value) =
                                    (view.clone(), id.clone(), key.clone(), value.clone());
                                let checked = value == selected;
                                menu = menu.item(
                                    PopupMenuItem::new(name.clone()).checked(checked).on_click(
                                        move |_, _, cx| {
                                            _ = view.update(cx, |this, cx| {
                                                this.change_property(&id, &key, json!(value), cx)
                                            });
                                        },
                                    ),
                                );
                            }
                            menu
                        }),
                )
            }
            (Kind::Color | Kind::File, Widget::Input(input, _subscription)) => {
                let color = (def.kind == Kind::Color)
                    .then(|| properties::color_hex(value))
                    .flatten();
                let swatch = color
                    .as_deref()
                    .and_then(|s| s.get(1..7))
                    .and_then(|s| u32::from_str_radix(s, 16).ok());
                block.child(
                    h_flex()
                        .gap_2()
                        .min_w_0()
                        .when_some(swatch, |s, color| {
                            s.child(
                                div()
                                    .size(px(24.))
                                    .flex_shrink_0()
                                    .rounded(px(5.))
                                    .border_1()
                                    .border_color(rgb(EDGE))
                                    .bg(rgb(color)),
                            )
                        })
                        .child(div().min_w_0().flex_1().child(Input::new(input).small())),
                )
            }
            _ => block,
        }
        .child(muted(default).text_xs())
        .when(override_value.is_some(), |s| {
            s.border_l_1().border_color(rgb(PEARL)).pl_2()
        })
    }
}
