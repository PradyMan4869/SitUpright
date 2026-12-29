//! Pure platform-independent logic for SitUpright.
//!
//! This crate intentionally has zero OS, camera, ML, audio, or GUI dependencies.

pub mod calibration;
pub mod config;
pub mod geometry;
pub mod ipc;
pub mod lighting;
pub mod state;

pub use calibration::{
    CalibrationSession, CalibrationStatus, DEFAULT_CALIBRATION_DURATION_SECS,
    MIN_CALIBRATION_FRAMES, WARMUP_DISCARD_FRAMES, median_absolute_deviation,
};
pub use config::{
    BaselineFeatureMads, BaselineFeatureMeans, BaselineFingerprint, BaselineProfile,
    CURRENT_SCHEMA_VERSION, ConfigError, ConfigLoadResult, ConfigV1, LightingBaseline,
    default_config_path, load_config, parse_and_migrate_toml, save_config_atomic,
};
pub use geometry::{
    EDGE_CLIP_MARGIN, EmaSmoother, FEATURE_FORMULA_VERSION, Landmark, MIN_LANDMARK_CONF,
    PoseFeatures, PoseFrame, PostureAssessment, PostureDeltas, PostureScorer, PostureThresholds,
};
pub use ipc::{
    DaemonStateSnapshot, DaemonToUi, IpcCodecError, LandmarkDto, LightingSnapshotDto,
    MAX_IPC_FRAME_BYTES, PosePreviewDto, UiToDaemon, decode_frame, encode_frame, read_frame,
    write_frame,
};
pub use lighting::{
    ExposureMetaCore, LightingMetrics, NormalizedRect, evaluate_lighting,
    laplacian_variance_proxy, median, normalize_video_range_y, nv12_limited_to_luma,
    rgb24_to_luma, rgb_rec709_luma, spatial_variance, yuyv_limited_to_luma,
};
pub use state::{
    AlertEvent, AlertKind, CameraState, MonitorStateMachine, PostureState, TickInput, TickOutput,
    YieldBackoff,
};
