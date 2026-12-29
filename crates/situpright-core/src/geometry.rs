use serde::{Deserialize, Serialize};

use crate::config::BaselineFeatureMeans;

/// Bumped whenever posture feature definitions or sign conventions change.
pub const FEATURE_FORMULA_VERSION: u32 = 1;

/// Minimum landmark confidence required before using a keypoint.
pub const MIN_LANDMARK_CONF: f32 = 0.50;

/// Fraction of frame edge within which a shoulder keypoint is treated as clipped.
pub const EDGE_CLIP_MARGIN: f32 = 0.02;

/// Normalized 2D pose landmark in `[0.0, 1.0]` frame coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Landmark {
    pub x: f32,
    pub y: f32,
    pub conf: f32,
}

impl Landmark {
    pub const fn new(x: f32, y: f32, conf: f32) -> Self {
        Self { x, y, conf }
    }

    pub fn is_confident(&self, min_conf: f32) -> bool {
        self.conf.is_finite() && self.conf >= min_conf && self.x.is_finite() && self.y.is_finite()
    }

    pub fn is_clipped(&self, margin: f32) -> bool {
        self.x < margin || self.x > (1.0 - margin) || self.y < margin || self.y > (1.0 - margin)
    }

    pub fn is_valid(&self, min_conf: f32, margin: f32) -> bool {
        self.is_confident(min_conf) && !self.is_clipped(margin)
    }
}

/// Compact upper-body pose landmarks for a single sampled frame.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PoseFrame {
    pub nose: Landmark,
    pub left_eye: Landmark,
    pub right_eye: Landmark,
    pub left_shoulder: Landmark,
    pub right_shoulder: Landmark,
    pub aspect_ratio: f32,
    pub timestamp_ms: u64,
}

impl PoseFrame {
    /// Applies horizontal mirror normalization when `flip_x` is true.
    ///
    /// Maps `x' = 1.0 - x` AND swaps anatomical left/right pairs so the
    /// roll angle sign convention `atan2(y_R - y_L, x_R - x_L)` stays consistent
    /// instead of flipping by `±π`.
    pub fn normalize_mirror(&self, flip_x: bool) -> PoseFrame {
        if !flip_x {
            return *self;
        }
        let mirror = |lm: Landmark| Landmark {
            x: 1.0 - lm.x,
            y: lm.y,
            conf: lm.conf,
        };
        PoseFrame {
            nose: mirror(self.nose),
            left_eye: mirror(self.right_eye),
            right_eye: mirror(self.left_eye),
            left_shoulder: mirror(self.right_shoulder),
            right_shoulder: mirror(self.left_shoulder),
            aspect_ratio: self.aspect_ratio,
            timestamp_ms: self.timestamp_ms,
        }
    }

    /// Returns true if a person is reliably detected (nose + both eyes, or both shoulders).
    pub fn has_person(&self, min_conf: f32) -> bool {
        let eyes_ok = self.left_eye.is_confident(min_conf) && self.right_eye.is_confident(min_conf);
        let nose_ok = self.nose.is_confident(min_conf);
        let shoulders_ok =
            self.left_shoulder.is_confident(min_conf) && self.right_shoulder.is_confident(min_conf);
        (nose_ok && eyes_ok) || (nose_ok && shoulders_ok)
    }

    /// Extracts raw, non-confounded posture geometry features.
    ///
    /// No cross-metric fallback substitution is performed: if eyes are occluded
    /// (`conf < min_conf`), `d_eye` and `theta_eye_rad` are `None`.
    pub fn extract_features(&self, min_conf: f32, clip_margin: f32) -> PoseFeatures {
        let eyes_ok = self.left_eye.is_confident(min_conf) && self.right_eye.is_confident(min_conf);
        let nose_ok = self.nose.is_confident(min_conf);
        let shoulders_valid = self.left_shoulder.is_valid(min_conf, clip_margin)
            && self.right_shoulder.is_valid(min_conf, clip_margin);

        let d_eye = if eyes_ok {
            Some(euclidean(self.left_eye, self.right_eye))
        } else {
            None
        };

        let theta_eye_rad = if eyes_ok {
            Some(roll_angle(self.left_eye, self.right_eye))
        } else {
            None
        };

        let (d_shoulder, theta_shoulder_rad, mid_shoulder_y) = if shoulders_valid {
            (
                Some(euclidean(self.left_shoulder, self.right_shoulder)),
                Some(roll_angle(self.left_shoulder, self.right_shoulder)),
                Some((self.left_shoulder.y + self.right_shoulder.y) * 0.5),
            )
        } else {
            (None, None, None)
        };

        let head_to_shoulder_y = match (nose_ok, mid_shoulder_y) {
            (true, Some(mid_y)) => Some(mid_y - self.nose.y),
            _ => None,
        };

        PoseFeatures {
            d_eye,
            d_shoulder,
            head_to_shoulder_y,
            mid_shoulder_y,
            theta_eye_rad,
            theta_shoulder_rad,
            shoulders_valid,
        }
    }
}

/// Extracted single-frame geometry features prior to baseline comparison.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PoseFeatures {
    pub d_eye: Option<f32>,
    pub d_shoulder: Option<f32>,
    pub head_to_shoulder_y: Option<f32>,
    pub mid_shoulder_y: Option<f32>,
    pub theta_eye_rad: Option<f32>,
    pub theta_shoulder_rad: Option<f32>,
    pub shoulders_valid: bool,
}

/// Tunable thresholds for posture evaluation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PostureThresholds {
    /// Forward-lean trigger when `d_eye / baseline.d_eye - 1.0 >= this` (default +20%).
    pub forward_lean_eye_scale_delta: f32,
    /// Forward-lean trigger when `head_to_shoulder_y / baseline.head_to_shoulder_y - 1.0 <= this` (default -15%).
    pub forward_lean_vertical_drop_delta: f32,
    /// Lateral tilt trigger in degrees (default ±12°).
    pub lateral_tilt_deg: f32,
    /// Rounded-shoulder contraction trigger when `(d_shoulder/base) - (d_eye/base) <= this` (default -12%).
    pub rounded_shoulder_contraction_delta: f32,
    /// Optional shoulder elevation delta normalized by `baseline.head_to_shoulder_y`.
    pub rounded_shoulder_elevation_delta: f32,
    pub min_confidence: f32,
    pub edge_clip_margin: f32,
    pub ema_alpha: f32,
}

impl Default for PostureThresholds {
    fn default() -> Self {
        Self {
            forward_lean_eye_scale_delta: 0.20,
            forward_lean_vertical_drop_delta: -0.15,
            lateral_tilt_deg: 12.0,
            rounded_shoulder_contraction_delta: -0.12,
            rounded_shoulder_elevation_delta: 0.10,
            min_confidence: MIN_LANDMARK_CONF,
            edge_clip_margin: EDGE_CLIP_MARGIN,
            ema_alpha: 0.30,
        }
    }
}

/// Relative deltas compared against a saved baseline profile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct PostureDeltas {
    /// `d_eye / baseline.d_eye - 1.0`
    pub eye_scale_delta: Option<f32>,
    /// `head_to_shoulder_y / baseline.head_to_shoulder_y - 1.0`
    pub head_drop_delta: Option<f32>,
    /// `theta_eye_rad - baseline.theta_eye_rad`
    pub eye_tilt_delta_rad: Option<f32>,
    /// `theta_shoulder_rad - baseline.theta_shoulder_rad`
    pub shoulder_tilt_delta_rad: Option<f32>,
    /// `(d_shoulder / baseline.d_shoulder) - (d_eye / baseline.d_eye)`
    pub rounded_shoulder_delta: Option<f32>,
    /// `(baseline.mid_shoulder_y - mid_shoulder_y) / baseline.head_to_shoulder_y`
    pub shoulder_elevation_delta: Option<f32>,
}

/// Computes raw posture deltas without cross-metric fallback substitution.
pub fn compute_deltas(features: &PoseFeatures, baseline: &BaselineFeatureMeans) -> PostureDeltas {
    let eye_ratio = match features.d_eye {
        Some(d_eye) if baseline.d_eye > f32::EPSILON => Some(d_eye / baseline.d_eye),
        _ => None,
    };
    let eye_scale_delta = eye_ratio.map(|r| r - 1.0);

    let head_drop_delta = match features.head_to_shoulder_y {
        Some(h) if baseline.head_to_shoulder_y.abs() > f32::EPSILON => {
            Some(h / baseline.head_to_shoulder_y - 1.0)
        }
        _ => None,
    };

    let eye_tilt_delta_rad = features
        .theta_eye_rad
        .map(|theta| normalize_angle_diff(theta - baseline.theta_eye_rad));

    let shoulder_tilt_delta_rad = match (features.theta_shoulder_rad, baseline.theta_shoulder_rad) {
        (Some(theta), Some(base_theta)) => Some(normalize_angle_diff(theta - base_theta)),
        _ => None,
    };

    // Rounded shoulders requires valid non-clipped shoulders AND eye scale ratio so
    // moving closer/farther from the webcam does not masquerade as shoulder rounding.
    let rounded_shoulder_delta =
        match (features.shoulders_valid, features.d_shoulder, baseline.d_shoulder, eye_ratio) {
            (true, Some(d_sh), Some(base_sh), Some(e_ratio)) if base_sh > f32::EPSILON => {
                Some((d_sh / base_sh) - e_ratio)
            }
            _ => None,
        };

    let shoulder_elevation_delta = match (features.shoulders_valid, features.mid_shoulder_y) {
        (true, Some(mid_y)) if baseline.head_to_shoulder_y.abs() > f32::EPSILON => {
            Some((baseline.mid_shoulder_y - mid_y) / baseline.head_to_shoulder_y)
        }
        _ => None,
    };

    PostureDeltas {
        eye_scale_delta,
        head_drop_delta,
        eye_tilt_delta_rad,
        shoulder_tilt_delta_rad,
        rounded_shoulder_delta,
        shoulder_elevation_delta,
    }
}

/// Exponential Moving Average (EMA) smoother.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EmaSmoother {
    alpha: f32,
    value: Option<f32>,
}

impl EmaSmoother {
    pub fn new(alpha: f32) -> Self {
        Self {
            alpha: alpha.clamp(0.01, 1.0),
            value: None,
        }
    }

    pub fn update(&mut self, sample: f32) -> f32 {
        let next = match self.value {
            None => sample,
            Some(prev) => self.alpha * sample + (1.0 - self.alpha) * prev,
        };
        self.value = Some(next);
        next
    }

    pub fn value(&self) -> Option<f32> {
        self.value
    }

    pub fn reset(&mut self) {
        self.value = None;
    }
}

impl Default for EmaSmoother {
    fn default() -> Self {
        Self::new(0.30)
    }
}

/// Evaluated posture result for a single sampled frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PostureAssessment {
    pub person_present: bool,
    pub is_slouching: bool,
    pub forward_lean: bool,
    pub lateral_tilt: bool,
    pub rounded_shoulders: bool,
    pub smoothed: PostureDeltas,
    pub raw: PostureDeltas,
    pub shoulders_suppressed: bool,
    pub eyes_suppressed: bool,
}

/// Stateful posture evaluator holding per-metric EMA smoothers.
#[derive(Debug, Clone)]
pub struct PostureScorer {
    thresholds: PostureThresholds,
    eye_scale_ema: EmaSmoother,
    head_drop_ema: EmaSmoother,
    eye_tilt_ema: EmaSmoother,
    shoulder_tilt_ema: EmaSmoother,
    rounded_shoulder_ema: EmaSmoother,
    shoulder_elevation_ema: EmaSmoother,
}

impl PostureScorer {
    pub fn new(thresholds: PostureThresholds) -> Self {
        let alpha = thresholds.ema_alpha;
        Self {
            thresholds,
            eye_scale_ema: EmaSmoother::new(alpha),
            head_drop_ema: EmaSmoother::new(alpha),
            eye_tilt_ema: EmaSmoother::new(alpha),
            shoulder_tilt_ema: EmaSmoother::new(alpha),
            rounded_shoulder_ema: EmaSmoother::new(alpha),
            shoulder_elevation_ema: EmaSmoother::new(alpha),
        }
    }

    pub fn set_thresholds(&mut self, thresholds: PostureThresholds) {
        let alpha_changed = (self.thresholds.ema_alpha - thresholds.ema_alpha).abs() > f32::EPSILON;
        self.thresholds = thresholds;
        if alpha_changed {
            self.reset();
        }
    }

    pub fn reset(&mut self) {
        let alpha = self.thresholds.ema_alpha;
        self.eye_scale_ema = EmaSmoother::new(alpha);
        self.head_drop_ema = EmaSmoother::new(alpha);
        self.eye_tilt_ema = EmaSmoother::new(alpha);
        self.shoulder_tilt_ema = EmaSmoother::new(alpha);
        self.rounded_shoulder_ema = EmaSmoother::new(alpha);
        self.shoulder_elevation_ema = EmaSmoother::new(alpha);
    }

    pub fn evaluate(
        &mut self,
        frame: &PoseFrame,
        baseline: &BaselineFeatureMeans,
        flip_x: bool,
    ) -> PostureAssessment {
        let normalized = frame.normalize_mirror(flip_x);
        let person_present = normalized.has_person(self.thresholds.min_confidence);
        if !person_present {
            return PostureAssessment {
                person_present: false,
                is_slouching: false,
                forward_lean: false,
                lateral_tilt: false,
                rounded_shoulders: false,
                smoothed: PostureDeltas::default(),
                raw: PostureDeltas::default(),
                shoulders_suppressed: true,
                eyes_suppressed: true,
            };
        }

        let features =
            normalized.extract_features(self.thresholds.min_confidence, self.thresholds.edge_clip_margin);
        let raw = compute_deltas(&features, baseline);

        let smoothed = PostureDeltas {
            eye_scale_delta: raw.eye_scale_delta.map(|v| self.eye_scale_ema.update(v)),
            head_drop_delta: raw.head_drop_delta.map(|v| self.head_drop_ema.update(v)),
            eye_tilt_delta_rad: raw.eye_tilt_delta_rad.map(|v| self.eye_tilt_ema.update(v)),
            shoulder_tilt_delta_rad: raw
                .shoulder_tilt_delta_rad
                .map(|v| self.shoulder_tilt_ema.update(v)),
            rounded_shoulder_delta: raw
                .rounded_shoulder_delta
                .map(|v| self.rounded_shoulder_ema.update(v)),
            shoulder_elevation_delta: raw
                .shoulder_elevation_delta
                .map(|v| self.shoulder_elevation_ema.update(v)),
        };

        let forward_lean = smoothed
            .eye_scale_delta
            .is_some_and(|d| d >= self.thresholds.forward_lean_eye_scale_delta)
            || smoothed
                .head_drop_delta
                .is_some_and(|d| d <= self.thresholds.forward_lean_vertical_drop_delta);

        let tilt_limit_rad = self.thresholds.lateral_tilt_deg.to_radians();
        let lateral_tilt = smoothed
            .eye_tilt_delta_rad
            .is_some_and(|d| d.abs() >= tilt_limit_rad)
            || smoothed
                .shoulder_tilt_delta_rad
                .is_some_and(|d| d.abs() >= tilt_limit_rad);

        let rounded_shoulders = smoothed
            .rounded_shoulder_delta
            .is_some_and(|d| d <= self.thresholds.rounded_shoulder_contraction_delta)
            && smoothed
                .shoulder_elevation_delta
                .map_or(true, |e| e >= -self.thresholds.rounded_shoulder_elevation_delta);

        let is_slouching = forward_lean || lateral_tilt || rounded_shoulders;

        PostureAssessment {
            person_present: true,
            is_slouching,
            forward_lean,
            lateral_tilt,
            rounded_shoulders,
            smoothed,
            raw,
            shoulders_suppressed: !features.shoulders_valid,
            eyes_suppressed: features.d_eye.is_none(),
        }
    }
}

fn euclidean(a: Landmark, b: Landmark) -> f32 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    (dx * dx + dy * dy).sqrt()
}

fn roll_angle(left: Landmark, right: Landmark) -> f32 {
    (right.y - left.y).atan2(right.x - left.x)
}

fn normalize_angle_diff(diff: f32) -> f32 {
    let mut a = diff;
    let pi = std::f32::consts::PI;
    while a > pi {
        a -= 2.0 * pi;
    }
    while a < -pi {
        a += 2.0 * pi;
    }
    a
}
