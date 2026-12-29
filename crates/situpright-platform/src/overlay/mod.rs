//! Expandable top-center click-through overlay pill.
//!
//! All platforms render into premultiplied RGBA using `tiny-skia` (`PillRenderer`)
//! and **completely destroy** their native surface/buffer when hidden to keep
//! idle RSS minimal.
//!
//! - Windows: `win32.rs` (`CreateDIBSection` + `UpdateLayeredWindow` with
//!   `AC_SRC_ALPHA` + `WDA_EXCLUDEFROMCAPTURE` gated on build >= 19041).
//! - Linux Wayland: `wayland.rs` (`zwlr_layer_shell_v1` + `wl_shm` + empty
//!   `wl_region` click-through).
//! - Linux X11: `x11.rs` (override-redirect + 32-bit ARGB visual + `put_image`
//!   + XFixes `ShapeInput`).
//! - Fallback: `fallback.rs` (`notify-rust` on Linux / toast log fallback).

pub mod fallback;
#[cfg(target_os = "linux")]
pub mod wayland;
#[cfg(target_os = "windows")]
pub mod win32;
#[cfg(target_os = "linux")]
pub mod x11;

use std::time::Duration;
use thiserror::Error;
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform};

/// Semantic category for an overlay pill notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayKind {
    Posture,
    StandUp,
    DarkRoom,
    Info,
    Warning,
}

impl OverlayKind {
    /// Accent RGBA color `(r, g, b, a)` for the pill indicator dot/ring.
    pub fn accent_rgba(self) -> (u8, u8, u8, u8) {
        match self {
            OverlayKind::Posture => (245, 158, 11, 255),  // amber-500
            OverlayKind::StandUp => (56, 189, 248, 255),  // sky-400
            OverlayKind::DarkRoom => (167, 139, 250, 255), // violet-400
            OverlayKind::Info => (52, 211, 153, 255),     // emerald-400
            OverlayKind::Warning => (248, 113, 113, 255), // red-400
        }
    }
}

/// Message displayed in the overlay pill (or desktop notification fallback).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayMessage {
    pub title: String,
    pub subtitle: Option<String>,
    pub kind: OverlayKind,
    pub duration: Duration,
}

impl OverlayMessage {
    pub fn new(title: impl Into<String>, kind: OverlayKind, duration: Duration) -> Self {
        Self {
            title: title.into(),
            subtitle: None,
            kind,
            duration,
        }
    }

    pub fn with_subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }
}

/// Errors produced by overlay pill backends.
#[derive(Debug, Error)]
pub enum OverlayError {
    #[error("overlay backend unavailable on this compositor/environment: {0}")]
    Unsupported(String),
    #[error("overlay rendering failed: {0}")]
    Render(String),
    #[error("overlay OS error: {0}")]
    Os(String),
}

/// Rendered premultiplied RGBA pixel buffer ready for direct OS upload.
#[derive(Debug, Clone)]
pub struct RenderedPill {
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA bytes (`width * height * 4`).
    pub rgba_premultiplied: Vec<u8>,
}

/// Platform surface capable of showing and destroying a click-through pill.
pub trait OverlaySurface: Send {
    /// Show (or update) the overlay pill with `msg`.
    fn show(&mut self, msg: &OverlayMessage) -> Result<(), OverlayError>;

    /// Hide and completely destroy the native surface/buffers to reclaim RAM.
    fn hide(&mut self);

    /// Short human-readable backend identifier (e.g. `"win32-layered"`, `"wlr-layer-shell"`).
    fn backend_name(&self) -> &'static str;
}

/// Pure-Rust `tiny-skia` renderer for the rounded top-center overlay pill.
#[derive(Debug, Clone, Copy)]
pub struct PillRenderer {
    pub bg_rgba: (u8, u8, u8, u8),
    pub border_rgba: (u8, u8, u8, u8),
}

impl Default for PillRenderer {
    fn default() -> Self {
        Self {
            bg_rgba: (22, 24, 30, 232),
            border_rgba: (255, 255, 255, 42),
        }
    }
}

impl PillRenderer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Render a smooth rounded pill with an accent icon badge into
    /// premultiplied RGBA bytes.
    ///
    /// Returns an empty `rgba_premultiplied` buffer safely if `width == 0` or
    /// `height == 0`.
    pub fn render(&self, width: u32, height: u32, kind: OverlayKind) -> RenderedPill {
        if width == 0 || height == 0 {
            return RenderedPill {
                width,
                height,
                rgba_premultiplied: Vec::new(),
            };
        }

        let Some(mut pixmap) = Pixmap::new(width, height) else {
            return RenderedPill {
                width: 0,
                height: 0,
                rgba_premultiplied: Vec::new(),
            };
        };

        let w = width as f32;
        let h = height as f32;
        let pad = 1.5_f32.min(w * 0.1).min(h * 0.1);
        let rx = (w - 2.0 * pad).max(0.0);
        let ry = (h - 2.0 * pad).max(0.0);
        let radius = (ry * 0.5).min(rx * 0.5);

        if let Some(pill_path) = rounded_rect_path(pad, pad, rx, ry, radius) {
            let mut fill_paint = Paint::default();
            fill_paint.anti_alias = true;
            fill_paint.set_color(Color::from_rgba8(
                self.bg_rgba.0,
                self.bg_rgba.1,
                self.bg_rgba.2,
                self.bg_rgba.3,
            ));
            pixmap.fill_path(&pill_path, &fill_paint, FillRule::Winding, Transform::identity(), None);

            let mut border_paint = Paint::default();
            border_paint.anti_alias = true;
            border_paint.set_color(Color::from_rgba8(
                self.border_rgba.0,
                self.border_rgba.1,
                self.border_rgba.2,
                self.border_rgba.3,
            ));
            let stroke = Stroke {
                width: 1.0,
                ..Stroke::default()
            };
            pixmap.stroke_path(&pill_path, &border_paint, &stroke, Transform::identity(), None);
        }

        // Accent icon badge on the left side of the pill.
        let icon_r = (ry * 0.24).clamp(2.0, 12.0);
        let icon_cx = pad + radius.max(icon_r + 6.0);
        let icon_cy = h * 0.5;
        if icon_cx + icon_r < w - pad {
            if let Some(circle) = circle_path(icon_cx, icon_cy, icon_r) {
                let (ar, ag, ab, aa) = kind.accent_rgba();
                let mut accent_paint = Paint::default();
                accent_paint.anti_alias = true;
                accent_paint.set_color(Color::from_rgba8(ar, ag, ab, aa));
                pixmap.fill_path(&circle, &accent_paint, FillRule::Winding, Transform::identity(), None);
            }
        }

        // Subtle text placeholder bars representing title + optional subtitle layout.
        let bar_x = (icon_cx + icon_r * 2.0).min(w - pad);
        let bar_max_w = (w - pad - radius * 0.4 - bar_x).max(0.0);
        if bar_max_w > 12.0 && h >= 20.0 {
            let mut text_paint = Paint::default();
            text_paint.anti_alias = true;
            text_paint.set_color(Color::from_rgba8(240, 242, 248, 220));
            let title_h = (ry * 0.16).clamp(3.0, 7.0);
            let title_y = h * 0.5 - title_h - 1.5;
            if let Some(r) = Rect::from_xywh(bar_x, title_y.max(pad + 2.0), bar_max_w * 0.72, title_h) {
                if let Some(p) = rounded_rect_path(r.x(), r.y(), r.width(), r.height(), title_h * 0.5) {
                    pixmap.fill_path(&p, &text_paint, FillRule::Winding, Transform::identity(), None);
                }
            }

            let mut sub_paint = Paint::default();
            sub_paint.anti_alias = true;
            sub_paint.set_color(Color::from_rgba8(180, 186, 200, 165));
            let sub_h = (ry * 0.11).clamp(2.0, 5.0);
            let sub_y = h * 0.5 + 2.0;
            if sub_y + sub_h < h - pad - 1.0 {
                if let Some(p) = rounded_rect_path(bar_x, sub_y, bar_max_w * 0.48, sub_h, sub_h * 0.5) {
                    pixmap.fill_path(&p, &sub_paint, FillRule::Winding, Transform::identity(), None);
                }
            }
        }

        // Convert `tiny-skia` owned data (already premultiplied RGBA8888).
        RenderedPill {
            width,
            height,
            rgba_premultiplied: pixmap.take(),
        }
    }
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let r = r.max(0.0).min(w * 0.5).min(h * 0.5);
    let k = 0.552_284_8 * r;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

fn circle_path(cx: f32, cy: f32, r: f32) -> Option<tiny_skia::Path> {
    if r <= 0.0 {
        return None;
    }
    let mut pb = PathBuilder::new();
    pb.push_circle(cx, cy, r);
    pb.finish()
}

/// Select the best available [`OverlaySurface`] for the current platform,
/// automatically falling back to desktop notifications when needed.
pub fn create_default_overlay() -> Box<dyn OverlaySurface> {
    #[cfg(target_os = "windows")]
    {
        Box::new(win32::Win32Overlay::new())
    }

    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            match wayland::WaylandOverlay::try_new() {
                Ok(w) => return Box::new(w),
                Err(err) => {
                    tracing::info!(error = %err, "Wayland layer-shell unavailable; trying X11 or notification fallback");
                }
            }
        }
        if std::env::var_os("DISPLAY").is_some() {
            match x11::X11Overlay::try_new() {
                Ok(x) => return Box::new(x),
                Err(err) => {
                    tracing::info!(error = %err, "X11 overlay unavailable; falling back to desktop notifications");
                }
            }
        }
        Box::new(fallback::NotificationFallback::new())
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        Box::new(fallback::NotificationFallback::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pill_renderer_has_non_empty_alpha_center_and_transparent_corners() {
        let renderer = PillRenderer::new();
        let pill = renderer.render(280, 44, OverlayKind::Posture);
        assert_eq!(pill.width, 280);
        assert_eq!(pill.height, 44);
        assert_eq!(pill.rgba_premultiplied.len(), (280 * 44 * 4) as usize);

        // Corners must be transparent (alpha == 0).
        let corner_alpha = |x: u32, y: u32| -> u8 {
            let idx = ((y * pill.width + x) * 4 + 3) as usize;
            pill.rgba_premultiplied[idx]
        };
        assert_eq!(corner_alpha(0, 0), 0);
        assert_eq!(corner_alpha(279, 0), 0);
        assert_eq!(corner_alpha(0, 43), 0);
        assert_eq!(corner_alpha(279, 43), 0);

        // Center of the pill must have non-zero alpha.
        let center_a = corner_alpha(140, 22);
        assert!(center_a > 200, "expected opaque pill center, got alpha={center_a}");
    }

    #[test]
    fn pill_renderer_handles_zero_dimensions_safely() {
        let renderer = PillRenderer::new();
        let p0 = renderer.render(0, 44, OverlayKind::Info);
        assert!(p0.rgba_premultiplied.is_empty());

        let p1 = renderer.render(280, 0, OverlayKind::StandUp);
        assert!(p1.rgba_premultiplied.is_empty());

        let p2 = renderer.render(0, 0, OverlayKind::DarkRoom);
        assert!(p2.rgba_premultiplied.is_empty());
    }
}
