use crate::config::{
    BaselineFeatureMads, BaselineFeatureMeans, BaselineFingerprint, BaselineProfile,
};
use crate::geometry::{EDGE_CLIP_MARGIN, MIN_LANDMARK_CONF, PoseFrame};
use crate::lighting::median;

/// Default upright hold duration for baseline calibration.
pub const DEFAULT_CALIBRATION_DURATION_SECS: f32 = 5.0;

/// Minimum number of valid frames required to finalize a baseline.
pub const MIN_CALIBRATION_FRAMES: usize = 10;

/// Number of initial capture frames discarded to allow camera AE/AWB to settle.
pub const WARMUP_DISCARD_FRAMES: usize = 10;

/// Default MAD stability limit expressed as a fraction of the feature mean.
pub const DEFAULT_MAX_MAD_RATIO: f32 = 0.12;

/// Computes the Median Absolute Deviation (MAD) of a slice.
pub fn median_absolute_deviation(values: &[f32]) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    let mut copy = values.to_vec();
    let med = median(&mut copy);
    let mut devs: Vec<f32> = values.iter().map(|v| (v - med).abs()).collect();
    median(&mut devs)
}

/// Current state or outcome of a calibration capture session.
#[derive(Debug, Clone, PartialEq)]
pub enum CalibrationStatus {
    Collecting {
        collected: usize,
        required: usize,
        elapsed_secs: f32,
    },
    Ready(BaselineProfile),
    RejectedTooMuchMovement {
        max_mad_ratio: f32,
        limit: f32,
    },
    RejectedInsufficientFrames {
        collected: usize,
        required: usize,
    },
}

/// Accumulates upright frames over a 5 s window and validates stability via MAD.
#[derive(Debug, Clone)]
pub struct CalibrationSession {
    name: String,
    fingerprint: BaselineFingerprint,
    duration_secs: f32,
    min_frames: usize,
    max_mad_ratio: f32,
    flip_x: bool,
    min_conf: f32,
    clip_margin: f32,

    elapsed_secs: f32,
    d_eye: Vec<f32>,
    d_shoulder: Vec<f32>,
    head_to_shoulder_y: Vec<f32>,
    theta_eye_rad: Vec<f32>,
    theta_shoulder_rad: Vec<f32>,
    mid_shoulder_y: Vec<f32>,
}

impl CalibrationSession {
    pub fn new(name: impl Into<String>, fingerprint: BaselineFingerprint, flip_x: bool) -> Self {
        Self {
            name: name.into(),
            fingerprint,
            duration_secs: DEFAULT_CALIBRATION_DURATION_SECS,
            min_frames: MIN_CALIBRATION_FRAMES,
            max_mad_ratio: DEFAULT_MAX_MAD_RATIO,
            flip_x,
            min_conf: MIN_LANDMARK_CONF,
            clip_margin: EDGE_CLIP_MARGIN,
            elapsed_secs: 0.0,
            d_eye: Vec::new(),
            d_shoulder: Vec::new(),
            head_to_shoulder_y: Vec::new(),
            theta_eye_rad: Vec::new(),
            theta_shoulder_rad: Vec::new(),
            mid_shoulder_y: Vec::new(),
        }
    }

    pub fn with_thresholds(
        mut self,
        duration_secs: f32,
        min_frames: usize,
        max_mad_ratio: f32,
    ) -> Self {
        self.duration_secs = duration_secs.max(0.1);
        self.min_frames = min_frames.max(1);
        self.max_mad_ratio = max_mad_ratio.max(0.01);
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn collected(&self) -> usize {
        self.d_eye.len()
    }

    pub fn elapsed_secs(&self) -> f32 {
        self.elapsed_secs
    }

    pub fn abort(&mut self) {
        self.elapsed_secs = 0.0;
        self.d_eye.clear();
        self.d_shoulder.clear();
        self.head_to_shoulder_y.clear();
        self.theta_eye_rad.clear();
        self.theta_shoulder_rad.clear();
        self.mid_shoulder_y.clear();
    }

    /// Feeds a pose frame into the session. Invalid frames are ignored without failing.
    pub fn push_frame(&mut self, frame: &PoseFrame, dt_secs: f32) -> CalibrationStatus {
        self.elapsed_secs += dt_secs.max(0.0);
        let norm = frame.normalize_mirror(self.flip_x);
        let features = norm.extract_features(self.min_conf, self.clip_margin);

        if let (Some(d_eye), Some(head_y), Some(theta_eye), Some(mid_y)) = (
            features.d_eye,
            features.head_to_shoulder_y,
            features.theta_eye_rad,
            features.mid_shoulder_y,
        ) {
            self.d_eye.push(d_eye);
            self.head_to_shoulder_y.push(head_y);
            self.theta_eye_rad.push(theta_eye);
            self.mid_shoulder_y.push(mid_y);
            if let (Some(d_sh), Some(theta_sh)) = (features.d_shoulder, features.theta_shoulder_rad)
            {
                self.d_shoulder.push(d_sh);
                self.theta_shoulder_rad.push(theta_sh);
            }
        }

        if self.elapsed_secs >= self.duration_secs {
            self.finalize("calibration")
        } else {
            CalibrationStatus::Collecting {
                collected: self.d_eye.len(),
                required: self.min_frames,
                elapsed_secs: self.elapsed_secs,
            }
        }
    }

    /// Finalizes the accumulated samples into a `BaselineProfile`, applying the MAD movement gate.
    pub fn finalize(&self, created_at: impl Into<String>) -> CalibrationStatus {
        let collected = self.d_eye.len();
        if collected < self.min_frames {
            return CalibrationStatus::RejectedInsufficientFrames {
                collected,
                required: self.min_frames,
            };
        }

        let mean_d_eye = mean(&self.d_eye);
        let mean_head_y = mean(&self.head_to_shoulder_y);
        let mean_theta_eye = mean(&self.theta_eye_rad);
        let mean_mid_y = mean(&self.mid_shoulder_y);
        let mad_d_eye = median_absolute_deviation(&self.d_eye);
        let mad_head_y = median_absolute_deviation(&self.head_to_shoulder_y);
        let mad_theta_eye = median_absolute_deviation(&self.theta_eye_rad);
        let mad_mid_y = median_absolute_deviation(&self.mid_shoulder_y);

        let eye_mad_ratio = if mean_d_eye.abs() > f32::EPSILON {
            mad_d_eye / mean_d_eye.abs()
        } else {
            0.0
        };
        let head_mad_ratio = if mean_head_y.abs() > f32::EPSILON {
            mad_head_y / mean_head_y.abs()
        } else {
            0.0
        };
        let max_mad_ratio = eye_mad_ratio.max(head_mad_ratio);

        if max_mad_ratio > self.max_mad_ratio {
            return CalibrationStatus::RejectedTooMuchMovement {
                max_mad_ratio,
                limit: self.max_mad_ratio,
            };
        }

        let (mean_d_sh, mad_d_sh, mean_theta_sh, mad_theta_sh) =
            if self.d_shoulder.len() >= self.min_frames {
                (
                    Some(mean(&self.d_shoulder)),
                    Some(median_absolute_deviation(&self.d_shoulder)),
                    Some(mean(&self.theta_shoulder_rad)),
                    Some(median_absolute_deviation(&self.theta_shoulder_rad)),
                )
            } else {
                (None, None, None, None)
            };

        CalibrationStatus::Ready(BaselineProfile {
            name: self.name.clone(),
            feature_means: BaselineFeatureMeans {
                d_eye: mean_d_eye,
                d_shoulder: mean_d_sh,
                head_to_shoulder_y: mean_head_y,
                theta_eye_rad: mean_theta_eye,
                theta_shoulder_rad: mean_theta_sh,
                mid_shoulder_y: mean_mid_y,
            },
            feature_mads: BaselineFeatureMads {
                d_eye: mad_d_eye,
                d_shoulder: mad_d_sh,
                head_to_shoulder_y: mad_head_y,
                theta_eye_rad: mad_theta_eye,
                theta_shoulder_rad: mad_theta_sh,
                mid_shoulder_y: mad_mid_y,
            },
            fingerprint: self.fingerprint.clone(),
            created_at: created_at.into(),
        })
    }
}

fn mean(values: &[f32]) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    values.iter().copied().sum::<f32>() / values.len() as f32
}
