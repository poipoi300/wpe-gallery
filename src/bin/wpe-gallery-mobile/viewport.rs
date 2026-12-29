//! Wallpaper geometry follows the display, even when the gallery is tiled
//! or an input method temporarily changes the visible window.
use gpui::{App, Pixels, Size, Window};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Viewport {
    screen: [u32; 2],
    window: [u32; 2],
}

fn physical(size: Size<Pixels>, scale: f32) -> [u32; 2] {
    [size.width, size.height].map(|edge| (f32::from(edge) * scale).round() as u32)
}

fn fit([width, height]: [u32; 2], scale: f64, limit: u32) -> [u32; 2] {
    let scale = scale.min(f64::from(limit) / f64::from(width.max(height)));
    [width, height].map(|edge| (f64::from(edge) * scale).round().max(1.) as u32)
}

impl Viewport {
    pub fn current(window: &Window, cx: &App) -> Self {
        let scale = window.scale_factor();
        let content = physical(window.viewport_size(), scale).map(|n| n.max(1));
        let display = window.display(cx).or_else(|| {
            let mut displays = cx.displays();
            if displays.len() == 1 {
                displays.pop()
            } else {
                None
            }
        });
        // GPUI's wl_output bounds use the compositor's integer output
        // scale. Fractional surface scaling applies to the window only.
        let display_scale = if cx.compositor_name() == "Wayland" {
            scale.ceil()
        } else {
            scale
        };
        let screen = display
            .map(|display| physical(display.bounds().size, display_scale))
            .filter(|size| !size.contains(&0))
            .unwrap_or(content);
        Self {
            screen,
            window: content,
        }
    }

    pub fn output(self) -> [u32; 2] {
        fit(self.screen, 1., 4096)
    }

    pub fn motion(self) -> [u32; 2] {
        fit(self.screen, 0.5, 1536)
    }

    pub fn frame(self, width: f32, available: f32) -> [f32; 2] {
        let [w, h] = self.output().map(|n| n as f32);
        let scale = (width / w).min(available / h);
        [w * scale, h * scale]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_target_screen_when_tiled_and_bounds_both_outputs() {
        let landscape = Viewport {
            screen: [7680, 4320],
            window: [480, 880],
        };
        assert_eq!(landscape.output(), [4096, 2304]);
        assert_eq!(landscape.motion(), [1536, 864]);
        assert_eq!(landscape.frame(480., 650.), [480., 270.]);
        let portrait = Viewport {
            screen: [1080, 2400],
            window: [1080, 2100],
        };
        assert_eq!(portrait.output(), [1080, 2400]);
        assert_eq!(portrait.motion(), [540, 1200]);
        assert_eq!(portrait.frame(360., 600.), [270., 600.]);
        assert_eq!(fit([1, 173], 0.5, 1536), [1, 87]);
    }
}
