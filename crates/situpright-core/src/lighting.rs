use serde::{Deserialize, Serialize};

use crate::config::LightingBaseline;

/// Default spatial variance threshold below which a frame is treated as a closed privacy shutter.
pub const DEFAULT_SHUTTER_VARIANCE_THRESHOLD: f32 = 0.0005;

/// Default dark-room threshold on full-range normalized luma `[0.0, 1.0]`.
pub const DEFAULT_DARK_LUMA_THRESHOLD: f32 = 0.18;

/// Default high-pass Laplacian variance noise-floor proxy threshold when AE/gain is unavailable.
pub const DEFAULT_NOISE_FLOOR_THRESHOLD: f32 = 0.02;

/// Normalized rectangle in `[0.0, 1.0]` image coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NormalizedRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl NormalizedRect {
    pub fn contains_px(&self, px: usize, py: usize, width: usize, height: usize) -> bool {
        if width == 0 || height == 0 {
            return false;
        }
        let nx = (px as f32 + 0.5) / width as f32;
        let ny = (py as f32 + 0.5) / height as f32;
        nx >= self.x && nx <= (self.x + self.w) && ny >= self.y && ny <= (self.y + self.h)
    }
}

/// Hardware exposure/gain metadata supplied by capture backends when available.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ExposureMetaCore {
    pub exposure_abs: Option<f32>,
    pub gain: Option<f32>,
    pub auto_exposure: Option<bool>,
}

/// Evaluated ambient lighting and occlusion metrics for a sampled frame.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LightingMetrics {
    pub face_luma: f32,
    pub background_luma: f32,
    pub contrast_ratio: f32,
    pub spatial_variance: f32,
    pub noise_floor_proxy: f32,
    pub is_occluded: bool,
    pub is_dark: bool,
    pub used_noise_floor_fallback: bool,
}

/// Converts a video-range BT.601 Y byte (`[16..235]`) into full-range `[0.0, 1.0]`.
#[inline]
pub fn normalize_video_range_y(y: u8) -> f32 {
    ((y as f32 - 16.0) / 219.0).clamp(0.0, 1.0)
}

/// Computes full-range Rec. 709 luma `[0.0, 1.0]` from 8-bit RGB.
#[inline]
pub fn rgb_rec709_luma(r: u8, g: u8, b: u8) -> f32 {
    ((0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32) / 255.0).clamp(0.0, 1.0)
}

/// Extracts normalized luma plane `[0.0, 1.0]` from limited-range YUYV (4:2:2 packed).
pub fn yuyv_limited_to_luma(data: &[u8], width: usize, height: usize) -> Vec<f32> {
    let pixel_count = width.saturating_mul(height);
    let mut out = Vec::with_capacity(pixel_count);
    let mut i = 0;
    while out.len() < pixel_count && i + 3 < data.len() {
        out.push(normalize_video_range_y(data[i]));
        if out.len() < pixel_count {
            out.push(normalize_video_range_y(data[i + 2]));
        }
        i += 4;
    }
    out
}

/// Extracts normalized luma plane `[0.0, 1.0]` from limited-range NV12 (planar Y followed by UV).
pub fn nv12_limited_to_luma(data: &[u8], width: usize, height: usize) -> Vec<f32> {
    let pixel_count = width.saturating_mul(height).min(data.len());
    data[..pixel_count]
        .iter()
        .map(|&y| normalize_video_range_y(y))
        .collect()
}

/// Extracts normalized Rec. 709 luma plane `[0.0, 1.0]` from packed RGB24.
pub fn rgb24_to_luma(data: &[u8], width: usize, height: usize) -> Vec<f32> {
    let pixel_count = width.saturating_mul(height);
    let max_pixels = (data.len() / 3).min(pixel_count);
    let mut out = Vec::with_capacity(max_pixels);
    for chunk in data.chunks_exact(3).take(max_pixels) {
        out.push(rgb_rec709_luma(chunk[0], chunk[1], chunk[2]));
    }
    out
}

/// Computes the median of a mutable slice (returns `0.0` for empty input).
pub fn median(values: &mut [f32]) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        (values[mid - 1] + values[mid]) * 0.5
    }
}

/// Computes population spatial variance across a normalized luma plane.
pub fn spatial_variance(luma: &[f32]) -> f32 {
    if luma.is_empty() {
        return 0.0;
    }
    let n = luma.len() as f32;
    let mean = luma.iter().copied().sum::<f32>() / n;
    luma.iter()
        .map(|&v| {
            let d = v - mean;
            d * d
        })
        .sum::<f32>()
        / n
}

/// Computes high-pass discrete Laplacian variance as a noise-floor proxy.
///
/// Used when hardware AE/gain controls are unavailable or stale so boosted sensor
/// gain in a dark room is still distinguishable from a well-lit scene.
pub fn laplacian_variance_proxy(luma: &[f32], width: usize, height: usize) -> f32 {
    if width < 3 || height < 3 || luma.len() < width * height {
        return 0.0;
    }
    let mut responses = Vec::with_capacity((width - 2) * (height - 2));
    for y in 1..(height - 1) {
        for x in 1..(width - 1) {
            let c = luma[y * width + x];
            let up = luma[(y - 1) * width + x];
            let down = luma[(y + 1) * width + x];
            let left = luma[y * width + (x - 1)];
            let right = luma[y * width + (x + 1)];
            responses.push(up + down + left + right - 4.0 * c);
        }
    }
    spatial_variance(&responses)
}

/// Evaluates face-vs-background ROI median luma, privacy-shutter occlusion, and darkness.
pub fn evaluate_lighting(
    luma: &[f32],
    width: usize,
    height: usize,
    face_roi: Option<NormalizedRect>,
    baseline: Option<&LightingBaseline>,
    exposure: Option<&ExposureMetaCore>,
) -> LightingMetrics {
    let shutter_threshold = baseline
        .map(|b| b.shutter_variance_threshold)
        .unwrap_or(DEFAULT_SHUTTER_VARIANCE_THRESHOLD);
    let dark_threshold = baseline
        .map(|b| b.dark_threshold)
        .unwrap_or(DEFAULT_DARK_LUMA_THRESHOLD);
    let noise_threshold = baseline
        .map(|b| b.noise_floor_threshold)
        .unwrap_or(DEFAULT_NOISE_FLOOR_THRESHOLD);

    let variance = spatial_variance(luma);
    let noise_floor_proxy = laplacian_variance_proxy(luma, width, height);

    let mut face_samples = Vec::new();
    let mut bg_samples = Vec::new();

    if let Some(roi) = face_roi {
        for py in 0..height {
            for px in 0..width {
                let idx = py * width + px;
                if idx >= luma.len() {
                    break;
                }
                if roi.contains_px(px, py, width, height) {
                    face_samples.push(luma[idx]);
                } else {
                    bg_samples.push(luma[idx]);
                }
            }
        }
    } else {
        // Without landmarks, treat entire frame as background.
        bg_samples.extend_from_slice(luma);
    }

    let bg_luma = if bg_samples.is_empty() {
        median(&mut face_samples.clone())
    } else {
        median(&mut bg_samples)
    };
    let face_luma = if face_samples.is_empty() {
        bg_luma
    } else {
        median(&mut face_samples)
    };

    let contrast_ratio = if bg_luma > 0.001 {
        face_luma / bg_luma
    } else if face_luma > 0.001 {
        face_luma / 0.001
    } else {
        1.0
    };

    // Privacy shutter check: flat spatial variance suppresses dark-room alerts.
    let is_occluded = variance < shutter_threshold;

    // AE/gain awareness: prefer hardware exposure/gain ratio if available; otherwise
    // fall back to the Laplacian noise-floor proxy.
    let mut used_noise_floor_fallback = false;
    let exposure_boosted_dark = match (exposure, baseline) {
        (Some(exp), Some(base)) => {
            let gain_high = match (exp.gain, base.gain_ref) {
                (Some(g), Some(g_ref)) if g_ref > f32::EPSILON => g >= g_ref * 2.0,
                _ => false,
            };
            let exp_high = match (exp.exposure_abs, base.exposure_abs_ref) {
                (Some(e), Some(e_ref)) if e_ref > f32::EPSILON => e >= e_ref * 2.0,
                _ => false,
            };
            if exp.gain.is_none() && exp.exposure_abs.is_none() {
                used_noise_floor_fallback = true;
                noise_floor_proxy >= noise_threshold && bg_luma < dark_threshold * 1.35
            } else {
                gain_high || exp_high
            }
        }
        _ => {
            used_noise_floor_fallback = true;
            noise_floor_proxy >= noise_threshold && bg_luma < dark_threshold * 1.35
        }
    };

    // Background ROI governs dark-room detection so a bright monitor illuminating
    // the face does not hide a dark room.
    let is_dark = if is_occluded {
        false
    } else {
        bg_luma < dark_threshold || exposure_boosted_dark
    };

    LightingMetrics {
        face_luma,
        background_luma: bg_luma,
        contrast_ratio,
        spatial_variance: variance,
        noise_floor_proxy,
        is_occluded,
        is_dark,
        used_noise_floor_fallback,
    }
}
