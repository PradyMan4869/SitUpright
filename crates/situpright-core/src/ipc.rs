use std::io::{Read, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::ConfigV1;
use crate::geometry::{Landmark, PoseFrame};
use crate::lighting::LightingMetrics;
use crate::state::{CameraState, PostureState};

/// Safety limit for a single IPC message frame (1 MiB).
pub const MAX_IPC_FRAME_BYTES: usize = 1024 * 1024;

/// Errors returned while encoding or decoding length-prefixed JSON-line IPC frames.
#[derive(Debug, Error)]
pub enum IpcCodecError {
    #[error("IPC frame size {len} exceeds limit {max}")]
    FrameTooLarge { len: usize, max: usize },
    #[error("IPC I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("IPC JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Compact landmark DTO sent over IPC (no raw pixels ever cross IPC).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LandmarkDto {
    pub x: f32,
    pub y: f32,
    pub conf: f32,
}

impl From<Landmark> for LandmarkDto {
    fn from(lm: Landmark) -> Self {
        Self {
            x: lm.x,
            y: lm.y,
            conf: lm.conf,
        }
    }
}

/// Compact upper-body skeleton coordinates for live calibration preview.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PosePreviewDto {
    pub nose: LandmarkDto,
    pub left_eye: LandmarkDto,
    pub right_eye: LandmarkDto,
    pub left_shoulder: LandmarkDto,
    pub right_shoulder: LandmarkDto,
}

impl From<&PoseFrame> for PosePreviewDto {
    fn from(f: &PoseFrame) -> Self {
        Self {
            nose: f.nose.into(),
            left_eye: f.left_eye.into(),
            right_eye: f.right_eye.into(),
            left_shoulder: f.left_shoulder.into(),
            right_shoulder: f.right_shoulder.into(),
        }
    }
}

/// Scalar lighting summary sent over IPC (zero raw image pixels).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LightingSnapshotDto {
    pub face_luma: f32,
    pub background_luma: f32,
    pub spatial_variance: f32,
    pub noise_floor_proxy: f32,
    pub is_occluded: bool,
    pub is_dark: bool,
    pub used_noise_floor_fallback: bool,
}

impl From<LightingMetrics> for LightingSnapshotDto {
    fn from(m: LightingMetrics) -> Self {
        Self {
            face_luma: m.face_luma,
            background_luma: m.background_luma,
            spatial_variance: m.spatial_variance,
            noise_floor_proxy: m.noise_floor_proxy,
            is_occluded: m.is_occluded,
            is_dark: m.is_dark,
            used_noise_floor_fallback: m.used_noise_floor_fallback,
        }
    }
}

/// Snapshot of daemon runtime state pushed to the ephemeral UI subprocess.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DaemonStateSnapshot {
    pub camera_state: CameraState,
    pub posture_state: PostureState,
    pub paused: bool,
    pub active_baseline: Option<String>,
    pub stale_baselines: Vec<String>,
    pub stand_up_remaining_secs: f32,
    pub slouch_acc_secs: f32,
    pub config: ConfigV1,
    pub lighting: Option<LightingSnapshotDto>,
    pub pose_preview: Option<PosePreviewDto>,
}

/// Messages sent from the background daemon to the ephemeral `--ui` subprocess.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DaemonToUi {
    StateSnapshot(DaemonStateSnapshot),
    PosePreview(PosePreviewDto),
    CalibrationProgress {
        name: String,
        collected: usize,
        required: usize,
        elapsed_secs: f32,
    },
    CalibrationComplete {
        name: String,
    },
    CalibrationFailed {
        reason: String,
    },
    ConfigSaved,
    Error {
        message: String,
    },
    Ack,
}

/// Commands sent from the ephemeral `--ui` subprocess to the background daemon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum UiToDaemon {
    RequestState,
    SaveConfig(ConfigV1),
    StartCalibration { name: String },
    AbortCalibration,
    SwitchBaseline { name: String },
    DeleteBaseline { name: String },
    CalibrateLighting,
    ResetTimer,
    Snooze,
    PauseToggle,
    QuitDaemon,
}

/// Encodes a message as a 4-byte big-endian length prefix followed by UTF-8 JSON line.
pub fn encode_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>, IpcCodecError> {
    let mut json = serde_json::to_vec(msg)?;
    json.push(b'\n');
    if json.len() > MAX_IPC_FRAME_BYTES {
        return Err(IpcCodecError::FrameTooLarge {
            len: json.len(),
            max: MAX_IPC_FRAME_BYTES,
        });
    }
    let len = (json.len() as u32).to_be_bytes();
    let mut buf = Vec::with_capacity(4 + json.len());
    buf.extend_from_slice(&len);
    buf.extend_from_slice(&json);
    Ok(buf)
}

/// Decodes a single length-prefixed JSON-line frame from a byte slice.
pub fn decode_frame<T: DeserializeOwned>(payload: &[u8]) -> Result<T, IpcCodecError> {
    if payload.len() > MAX_IPC_FRAME_BYTES {
        return Err(IpcCodecError::FrameTooLarge {
            len: payload.len(),
            max: MAX_IPC_FRAME_BYTES,
        });
    }
    let trimmed = payload.strip_suffix(b"\n").unwrap_or(payload);
    Ok(serde_json::from_slice(trimmed)?)
}

/// Writes a length-prefixed JSON-line frame to `writer`.
pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> Result<(), IpcCodecError> {
    let encoded = encode_frame(msg)?;
    writer.write_all(&encoded)?;
    writer.flush()?;
    Ok(())
}

/// Reads a single length-prefixed JSON-line frame from `reader`.
pub fn read_frame<R: Read, T: DeserializeOwned>(reader: &mut R) -> Result<T, IpcCodecError> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf)?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_IPC_FRAME_BYTES {
        return Err(IpcCodecError::FrameTooLarge {
            len,
            max: MAX_IPC_FRAME_BYTES,
        });
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    decode_frame(&payload)
}
