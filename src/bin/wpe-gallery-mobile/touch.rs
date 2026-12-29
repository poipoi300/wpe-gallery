//! One contact scrolls or pans. In the crop view, two contacts scale the
//! picture around their midpoint. Taps use GPUI's normal button handlers.
use super::*;
use crate::controls::Channel;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
    time::Instant,
};

pub type SliderTarget = (Bounds<Pixels>, Channel);

#[derive(Default)]
pub struct Gestures {
    pub targets: Rc<RefCell<Vec<SliderTarget>>>,
    pub viewport: Cell<Bounds<Pixels>>,
    contacts: BTreeMap<i32, Point<Pixels>>,
    drag: Option<Drag>,
    velocity: f32,
    last: Option<Instant>,
    coast: u64,
}

struct Drag {
    origin: Point<Pixels>,
    slider: Option<(Bounds<Pixels>, Channel)>,
    scroll: Option<ScrollHandle>,
    moving: bool,
}

impl Gestures {
    pub fn stop(&mut self) {
        self.coast = self.coast.wrapping_add(1);
        self.velocity = 0.;
        self.last = None;
        self.drag = None;
        self.contacts.clear();
    }

    fn target(&self, p: Point<Pixels>) -> Option<(Bounds<Pixels>, Channel)> {
        self.targets
            .borrow()
            .iter()
            .rev()
            .find(|(bounds, _)| bounds.contains(&p))
            .copied()
    }
}

fn fraction(x: Pixels, bounds: Bounds<Pixels>) -> f32 {
    (x - bounds.left() - px(12.)) / (bounds.size.width - px(24.)).max(px(1.))
}

fn scroll(handle: &ScrollHandle, delta: f32) -> bool {
    let old = handle.offset();
    let next = (old.y + px(delta)).clamp(-handle.max_offset().height, px(0.));
    handle.set_offset(point(old.x, next));
    next != old.y
}

fn midpoint(a: Point<Pixels>, b: Point<Pixels>) -> Point<Pixels> {
    point((a.x + b.x) * 0.5, (a.y + b.y) * 0.5)
}

impl Gallery {
    pub fn input_layer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let owner = cx.weak_entity();
        canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                let raw = owner.clone();
                window.on_mouse_event(move |event: &TouchEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = raw.update(cx, |this, cx| this.touch(*event, window, cx));
                    }
                });
                // A mouse can also drag tracks or the crop preview. Touch taps
                // arrive as a single matching mouse press and release.
                let down = owner.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                        let _ = down.update(cx, |this, cx| {
                            if let Some((bounds, channel)) = this.slider_at(event.position) {
                                this.slide(channel, fraction(event.position.x, bounds), cx);
                            }
                            this.start_drag(-1, event.position);
                        });
                    }
                });
                let motion = owner.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture && event.dragging() {
                        let _ = motion.update(cx, |this, cx| this.motion(-1, event.position, cx));
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                        let _ = owner.update(cx, |this, _| {
                            this.gestures.contacts.remove(&-1);
                            this.gestures.drag = None;
                        });
                    }
                });
            },
        )
        .absolute()
        .inset_0()
    }

    fn slider_at(&self, position: Point<Pixels>) -> Option<(Bounds<Pixels>, Channel)> {
        let sheet = self.editor.as_ref()?.sheet?;
        if sheet != Sheet::Crop && !self.panel.bounds().contains(&position) {
            return None;
        }
        self.gestures.target(position)
    }

    fn start_drag(&mut self, id: i32, position: Point<Pixels>) {
        if self.gestures.contacts.is_empty() {
            self.gestures.stop();
            let handle = if self.sync.open {
                self.sync.scroll()
            } else if self.editor.is_none() {
                self.grid.0.borrow().base_handle.clone()
            } else {
                self.panel.clone()
            };
            self.gestures.drag = Some(Drag {
                origin: position,
                slider: self.slider_at(position),
                scroll: handle.bounds().contains(&position).then_some(handle),
                moving: false,
            });
            self.gestures.last = Some(Instant::now());
        }
        self.gestures.contacts.insert(id, position);
    }

    fn touch(&mut self, event: TouchEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.cancelled {
            self.gestures.stop();
            return;
        }
        match event.phase {
            TouchPhase::Started => self.start_drag(event.id, event.position),
            TouchPhase::Moved if !event.tap => self.motion(event.id, event.position, cx),
            TouchPhase::Moved => {}
            TouchPhase::Ended => {
                self.gestures.contacts.remove(&event.id);
                if self.gestures.contacts.is_empty() {
                    let handle = self.gestures.drag.take().and_then(|d| d.scroll);
                    if let Some(handle) = handle
                        && self
                            .gestures
                            .last
                            .is_some_and(|t| t.elapsed() < Duration::from_millis(90))
                        && self.gestures.velocity.abs() > 120.
                    {
                        self.coast(handle, window, cx);
                    }
                }
            }
        }
    }

    fn coast(&mut self, handle: ScrollHandle, window: &Window, cx: &mut Context<Self>) {
        let stamp = self.gestures.coast;
        let owner = cx.weak_entity();
        let last = Instant::now();
        window.on_next_frame(move |window, cx| {
            let _ = owner.update(cx, |this, cx| {
                if stamp != this.gestures.coast {
                    return;
                }
                let dt = last.elapsed().as_secs_f32().min(0.055);
                let delta = this.gestures.velocity * dt;
                this.gestures.velocity *= (-5.8 * dt).exp();
                if scroll(&handle, delta) {
                    cx.notify();
                    if this.gestures.velocity.abs() > 38. {
                        this.coast(handle, window, cx);
                    }
                }
            });
        });
    }

    fn motion(&mut self, id: i32, position: Point<Pixels>, cx: &mut Context<Self>) {
        let g = &mut self.gestures;
        let Some(previous) = g.contacts.get_mut(&id) else {
            return;
        };
        let old = std::mem::replace(previous, position);
        let Some(drag) = g.drag.as_mut() else { return };
        let delta = position - drag.origin;
        if !drag.moving {
            if delta.magnitude() < 5. && g.contacts.len() == 1 {
                return;
            }
            drag.moving = true;
            if drag.slider.is_some() && delta.x.abs() >= delta.y.abs() {
                drag.scroll = None;
            } else if drag.scroll.is_some() {
                drag.slider = None;
            }
        }
        if let Some((bounds, channel)) = drag.slider {
            if g.contacts.len() == 1 {
                self.slide(channel, fraction(position.x, bounds), cx);
            }
            return;
        }
        if let Some(e) = self.editor.as_mut()
            && e.sheet == Some(Sheet::Crop)
            && let Some(picture) = &e.picture
        {
            let frame = g.viewport.get();
            if !frame.contains(&drag.origin) {
                return;
            }
            let other = g
                .contacts
                .iter()
                .find(|(key, _)| **key != id)
                .map(|(_, v)| *v);
            let (from, to, factor) = if let Some(b) = other {
                let factor = (position - b).magnitude() / (old - b).magnitude().max(6.);
                (midpoint(old, b), midpoint(position, b), factor as f32)
            } else {
                (old, position, 1.)
            };
            let local =
                |p: Point<Pixels>| [f32::from(p.x - frame.left()), f32::from(p.y - frame.top())];
            let crop = e.settings.crop;
            e.settings.crop = crop.transformed(
                inspector::source_size(picture),
                [frame.size.width.into(), frame.size.height.into()],
                local(from),
                local(to),
                crop.zoom * factor,
            );
            cx.notify();
            return;
        }
        if let Some(handle) = &drag.scroll
            && g.contacts.len() == 1
        {
            let now = Instant::now();
            let dt = g
                .last
                .replace(now)
                .map_or(0.016, |t| (now - t).as_secs_f32().clamp(0.004, 0.2));
            let dy = f32::from(position.y - old.y);
            let speed = (dy / dt).clamp(-3500., 3500.);
            g.velocity = g.velocity * 0.55 + speed * 0.45;
            if scroll(handle, dy) {
                cx.notify();
            }
        }
    }
}
