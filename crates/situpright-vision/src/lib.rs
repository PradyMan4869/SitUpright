//! Local-only pose inference and lighting analysis worker for SitUpright.
//!
//! Architecture:
//! - Capture pushes frames into a bounded size-1 [`LatestFrameSlot`] (drop-oldest, non-blocking).
//! - [`VisionWorker`] runs on a low-priority background thread sampling at `sample_interval_ms`
//!   (typically 500–2000 ms / 0.5–1 Hz).
//! - Default builds are pure CPU with zero mandatory large binary downloads. Real ONNX Runtime
//!   (`ort`) execution is gated behind the optional `onnx` Cargo feature, and Windows DirectML
//!   acceleration with automatic CPU fallback is gated behind `gpu-directml`.
//! - No camera frames are ever saved to disk or logged.

use situpright_capture::{ExposureMeta, FrameBuffer, PixelFormat};
use situpright_core::{
    evaluate_lighting, nv12_limited_to_luma, rgb24_to_luma, yuyv_limited_to_luma,
    ExposureMetaCore, Landmark, LightingBaseline, LightingMetrics, NormalizedRect, PoseFrame,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use thiserror::Error;
use tracing::{debug, info, warn};

pub mod sha256;
pub mod slot;

pub use sha256::{sha256_file_hex, sha256_hex};
pub use slot::LatestFrameSlot;

/// Errors surfaced by model loading, verification, and inference.
#[derive(Debug, Error)]
pub enum VisionError {
    #[error("model file not found: {0}")]
    ModelNotFound(PathBuf),
    #[error("model SHA-256 checksum mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch { expected: String, actual: String },
    #[error("ONNX runtime unavailable: {0}")]
    RuntimeUnavailable(String),
    #[error("inference failed: {0}")]
    InferenceFailed(String),
    #[error("invalid frame dimensions or buffer length")]
    InvalidFrame,
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Execution provider selection for ONNX Runtime sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExecutionProviderChoice {
    /// CPU-only default (cross-platform, avoids waking discrete laptop GPUs).
    #[default]
    Cpu,
    /// Windows DirectML with automatic fallback to CPU if initialization fails.
    DirectMlWithCpuFallback,
}

/// Configuration for building an ONNX Runtime session.
#[derive(Debug, Clone)]
pub struct OnnxSessionConfig {
    pub model_path: PathBuf,
    pub expected_sha256: Option<String>,
    pub provider: ExecutionProviderChoice,
    /// Keep at `1` during steady-state 0.5–1 Hz monitoring to stay within CPU budget.
    pub intra_op_threads: usize,
}

impl Default for OnnxSessionConfig {
    fn default() -> Self {
        let provider = if cfg!(all(target_os = "windows", feature = "gpu-directml")) {
            ExecutionProviderChoice::DirectMlWithCpuFallback
        } else {
            ExecutionProviderChoice::Cpu
        };
        Self {
            model_path: PathBuf::from("assets/models/movenet_lightning_int8.onnx"),
            expected_sha256: None,
            provider,
            intra_op_threads: 1,
        }
    }
}

/// Verifies an in-memory model buffer against an expected lowercase hex SHA-256 digest.
pub fn verify_bytes_sha256(bytes: &[u8], expected_hex: &str) -> Result<String, VisionError> {
    let actual = sha256_hex(bytes);
    let expected = expected_hex.trim().to_ascii_lowercase();
    if actual != expected {
        return Err(VisionError::ChecksumMismatch { expected, actual });
    }
    Ok(actual)
}

/// Verifies a model file on disk against an expected lowercase hex SHA-256 digest.
pub fn verify_model_sha256(path: &Path, expected_hex: &str) -> Result<String, VisionError> {
    if !path.exists() {
        return Err(VisionError::ModelNotFound(path.to_path_buf()));
    }
    let actual = sha256_file_hex(path)?;
    let expected = expected_hex.trim().to_ascii_lowercase();
    if actual != expected {
        return Err(VisionError::ChecksumMismatch { expected, actual });
    }
    Ok(actual)
}

/// Resolves the effective execution provider for the current platform/features,
/// automatically falling back to CPU when DirectML is unavailable.
pub fn resolve_execution_provider(requested: ExecutionProviderChoice) -> ExecutionProviderChoice {
    match requested {
        ExecutionProviderChoice::Cpu => ExecutionProviderChoice::Cpu,
        ExecutionProviderChoice::DirectMlWithCpuFallback => {
            if cfg!(all(target_os = "windows", feature = "gpu-directml")) {
                info!("DirectML feature enabled; attempting DirectML with CPU fallback");
                ExecutionProviderChoice::DirectMlWithCpuFallback
            } else {
                warn!("DirectML requested but not enabled on this target; falling back to CPU");
                ExecutionProviderChoice::Cpu
            }
        }
    }
}

/// Output produced by one sampled cycle of [`VisionWorker`].
#[derive(Debug, Clone)]
pub struct VisionSample {
    pub pose: Option<PoseFrame>,
    pub lighting: LightingMetrics,
    pub inference_latency_ms: f32,
    pub frame_timestamp_ms: u64,
    pub frame_generation: u64,
}

/// Abstract pose estimation backend.
pub trait PoseEstimator: Send {
    /// Frozen model identifier stored in baseline compatibility fingerprints.
    fn model_id(&self) -> &str;
    /// Frozen model version stored in baseline compatibility fingerprints.
    fn model_version(&self) -> &str;
    /// Run pose inference on `frame` in RAM. Returns `Ok(None)` if no person is detected.
    fn estimate(&mut self, frame: &FrameBuffer) -> Result<Option<PoseFrame>, VisionError>;
}

/// Deterministic stub/heuristic pose estimator used for headless tests, calibration UI
/// previews, and offline builds when the `onnx` feature is not enabled.
#[derive(Debug, Clone)]
pub struct StubPoseEstimator {
    model_id: String,
    model_version: String,
    default_pose: Option<PoseFrame>,
}

impl Default for StubPoseEstimator {
    fn default() -> Self {
        Self::upright()
    }
}

impl StubPoseEstimator {
    /// Returns a clean synthetic upright upper-body pose.
    pub fn upright() -> Self {
        Self {
            model_id: "stub-upright".to_string(),
            model_version: "1.0.0".to_string(),
            default_pose: Some(PoseFrame {
                nose: Landmark::new(0.50, 0.34, 0.96),
                left_eye: Landmark::new(0.46, 0.29, 0.95),
                right_eye: Landmark::new(0.54, 0.29, 0.95),
                left_shoulder: Landmark::new(0.32, 0.62, 0.92),
                right_shoulder: Landmark::new(0.68, 0.62, 0.92),
                aspect_ratio: 4.0 / 3.0,
                timestamp_ms: 0,
            }),
        }
    }

    pub fn with_pose(pose: Option<PoseFrame>) -> Self {
        Self {
            model_id: "stub-custom".to_string(),
            model_version: "1.0.0".to_string(),
            default_pose: pose,
        }
    }
}

impl PoseEstimator for StubPoseEstimator {
    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn model_version(&self) -> &str {
        &self.model_version
    }

    fn estimate(&mut self, frame: &FrameBuffer) -> Result<Option<PoseFrame>, VisionError> {
        if frame.width() == 0 || frame.height() == 0 || frame.is_empty() {
            return Err(VisionError::InvalidFrame);
        }
        Ok(self.default_pose.map(|mut p| {
            p.aspect_ratio = frame.width() as f32 / frame.height() as f32;
            p.timestamp_ms = frame.timestamp_ms();
            p
        }))
    }
}

/// Optional ONNX Runtime session wrapper gated behind `--features onnx`.
#[cfg(feature = "onnx")]
pub struct OnnxPoseEstimator {
    model_id: String,
    model_version: String,
    provider: ExecutionProviderChoice,
    config: OnnxSessionConfig,
}

#[cfg(feature = "onnx")]
impl OnnxPoseEstimator {
    /// Verify model checksum (when configured) and prepare an `ort` session configuration.
    pub fn load(config: OnnxSessionConfig, model_id: &str, model_version: &str) -> Result<Self, VisionError> {
        if let Some(expected) = config.expected_sha256.as_deref() {
            verify_model_sha256(&config.model_path, expected)?;
        } else if !config.model_path.exists() {
            return Err(VisionError::ModelNotFound(config.model_path.clone()));
        }
        let provider = resolve_execution_provider(config.provider);
        info!(
            model_id,
            model_version,
            ?provider,
            threads = config.intra_op_threads,
            "prepared ONNX Runtime session"
        );
        Ok(Self {
            model_id: model_id.to_string(),
            model_version: model_version.to_string(),
            provider,
            config,
        })
    }

    pub fn active_provider(&self) -> ExecutionProviderChoice {
        self.provider
    }

    pub fn config(&self) -> &OnnxSessionConfig {
        &self.config
    }
}

#[cfg(feature = "onnx")]
impl PoseEstimator for OnnxPoseEstimator {
    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn model_version(&self) -> &str {
        &self.model_version
    }

    fn estimate(&mut self, frame: &FrameBuffer) -> Result<Option<PoseFrame>, VisionError> {
        if frame.width() == 0 || frame.height() == 0 || frame.is_empty() {
            return Err(VisionError::InvalidFrame);
        }
        // Full `ort::Session::run()` wiring plugs in here once the frozen ONNX model
        // file and pinned onnxruntime binary are bundled in assets/models/.
        Err(VisionError::RuntimeUnavailable(
            "ort dynamic library not linked yet; run with StubPoseEstimator or bind ort crate"
                .to_string(),
        ))
    }
}

/// Convert a [`FrameBuffer`] into normalized `[0.0, 1.0]` luma values using the
/// correct range conversion (`[16..235]` BT.601 for YUYV/NV12, Rec. 709 for RGB/RGBA).
pub fn frame_to_normalized_luma(frame: &FrameBuffer) -> Vec<f32> {
    let w = frame.width() as usize;
    let h = frame.height() as usize;
    let data = frame.as_slice();
    match frame.format() {
        PixelFormat::Rgb24 => rgb24_to_luma(data, w, h),
        PixelFormat::Rgba32 => {
            let count = w.saturating_mul(h).min(data.len() / 4);
            let mut out = Vec::with_capacity(count);
            for px in data.chunks_exact(4).take(count) {
                out.push(situpright_core::rgb_rec709_luma(px[0], px[1], px[2]));
            }
            out
        }
        PixelFormat::YuyvLimited => yuyv_limited_to_luma(data, w, h),
        PixelFormat::Nv12Limited => nv12_limited_to_luma(data, w, h),
    }
}

fn to_core_exposure(meta: ExposureMeta) -> ExposureMetaCore {
    ExposureMetaCore {
        exposure_abs: meta.exposure_abs,
        gain: meta.gain,
        auto_exposure: meta.auto_exposure,
    }
}

fn estimate_face_roi(pose: Option<&PoseFrame>) -> Option<NormalizedRect> {
    let p = pose?;
    let xs = [p.nose.x, p.left_eye.x, p.right_eye.x, p.left_shoulder.x, p.right_shoulder.x];
    let ys = [p.nose.y, p.left_eye.y, p.right_eye.y, p.left_shoulder.y, p.right_shoulder.y];
    let min_x = xs.into_iter().fold(1.0_f32, f32::min).clamp(0.0, 1.0);
    let max_x = xs.into_iter().fold(0.0_f32, f32::max).clamp(0.0, 1.0);
    let min_y = ys.into_iter().fold(1.0_f32, f32::min).clamp(0.0, 1.0);
    let max_y = ys.into_iter().fold(0.0_f32, f32::max).clamp(0.0, 1.0);
    Some(NormalizedRect {
        x: min_x,
        y: min_y,
        w: (max_x - min_x).max(0.05),
        h: (max_y - min_y).max(0.05),
    })
}

/// Configuration for the background [`VisionWorker`].
#[derive(Debug, Clone)]
pub struct VisionWorkerConfig {
    /// Sampling interval in milliseconds (default `1000` ms = 1 Hz).
    pub sample_interval_ms: u64,
    /// Optional lighting baseline for darkness / occlusion scoring.
    pub lighting_baseline: Option<LightingBaseline>,
}

impl Default for VisionWorkerConfig {
    fn default() -> Self {
        Self {
            sample_interval_ms: 1000,
            lighting_baseline: None,
        }
    }
}

/// Handle to a running low-priority background vision inference worker.
pub struct VisionWorker {
    stop_flag: Arc<AtomicBool>,
    slot: LatestFrameSlot,
    handle: Option<JoinHandle<()>>,
}

impl VisionWorker {
    /// Start the worker thread sampling from `slot` and sending results to the returned receiver.
    pub fn spawn(
        slot: LatestFrameSlot,
        mut estimator: Box<dyn PoseEstimator>,
        config: VisionWorkerConfig,
    ) -> (Self, mpsc::Receiver<VisionSample>) {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let slot_clone = slot.clone();
        let (tx, rx) = mpsc::channel();
        let interval = Duration::from_millis(config.sample_interval_ms.max(50));
        let lighting_baseline = config.lighting_baseline;

        let handle = thread::Builder::new()
            .name("situpright-vision".to_string())
            .spawn(move || {
                debug!(
                    interval_ms = interval.as_millis() as u64,
                    model_id = estimator.model_id(),
                    "vision worker started"
                );
                while !stop_clone.load(Ordering::Relaxed) {
                    let tick_start = Instant::now();

                    let maybe_sample = slot_clone.take_with(|frame, gen| {
                        let t0 = Instant::now();
                        let pose_res = estimator.estimate(frame);
                        let latency_ms = t0.elapsed().as_secs_f32() * 1000.0;
                        let pose = match pose_res {
                            Ok(p) => p,
                            Err(e) => {
                                warn!(error = %e, "pose estimation failed for frame");
                                None
                            }
                        };

                        let luma = frame_to_normalized_luma(frame);
                        let face_roi = estimate_face_roi(pose.as_ref());
                        let exp = to_core_exposure(frame.exposure());
                        let lighting = evaluate_lighting(
                            &luma,
                            frame.width() as usize,
                            frame.height() as usize,
                            face_roi,
                            lighting_baseline.as_ref(),
                            Some(&exp),
                        );

                        VisionSample {
                            pose,
                            lighting,
                            inference_latency_ms: latency_ms,
                            frame_timestamp_ms: frame.timestamp_ms(),
                            frame_generation: gen,
                        }
                    });

                    if let Some(sample) = maybe_sample {
                        if tx.send(sample).is_err() {
                            break;
                        }
                    }

                    let elapsed = tick_start.elapsed();
                    if elapsed < interval {
                        let mut remaining = interval - elapsed;
                        let step = Duration::from_millis(25);
                        while remaining > Duration::ZERO && !stop_clone.load(Ordering::Relaxed) {
                            let nap = remaining.min(step);
                            thread::sleep(nap);
                            remaining = remaining.saturating_sub(nap);
                        }
                    }
                }
                debug!("vision worker stopped");
            })
            .expect("failed to spawn situpright-vision thread");

        (
            Self {
                stop_flag,
                slot,
                handle: Some(handle),
            },
            rx,
        )
    }

    /// Signal the worker thread to stop, join it, and zeroize the frame slot.
    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        self.slot.clear();
    }
}

impl Drop for VisionWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_verification_passes_and_fails_closed() {
        let data = b"abc";
        let good = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(verify_bytes_sha256(data, good).is_ok());

        let bad = "0000000000000000000000000000000000000000000000000000000000000000";
        assert!(matches!(
            verify_bytes_sha256(data, bad),
            Err(VisionError::ChecksumMismatch { .. })
        ));
    }

    #[test]
    fn vision_worker_processes_frame_and_zeroizes_on_stop() {
        let slot = LatestFrameSlot::new();
        let mut frame = FrameBuffer::empty();
        let pixels = vec![140u8; 32 * 24 * 3];
        frame.copy_from(
            32,
            24,
            PixelFormat::Rgb24,
            &pixels,
            ExposureMeta {
                exposure_abs: Some(0.02),
                gain: Some(1.0),
                auto_exposure: Some(true),
            },
            42,
        );
        slot.publish(&frame);

        let estimator = Box::new(StubPoseEstimator::upright());
        let (mut worker, rx) = VisionWorker::spawn(
            slot.clone(),
            estimator,
            VisionWorkerConfig {
                sample_interval_ms: 50,
                lighting_baseline: None,
            },
        );

        let sample = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("expected sample from vision worker");
        assert!(sample.pose.is_some());
        assert_eq!(sample.frame_timestamp_ms, 42);
        assert!(sample.lighting.face_luma > 0.4);

        worker.stop();
        assert!(slot.is_buffer_zeroized());
    }
}
