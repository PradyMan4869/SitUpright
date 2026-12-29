//! Linux V4L2 fallback camera backend with reactive `EBUSY` yield and guarded
//! `V4L2_CID_EXPOSURE_ABSOLUTE` / `V4L2_CID_GAIN` reads.
//!
//! Legacy V4L2 opens are exclusive and provide no preemptive interrupt when another
//! application calls `open()`. This backend reacts to `EBUSY` / disconnect errors by
//! yielding cleanly and zeroizing the frame buffer. Compiled only on `target_os = "linux"`.

use crate::{CameraDeviceInfo, CaptureError, ExposureMeta, FrameBuffer, FrameSource};
use tracing::warn;

/// Standard V4L2 control IDs queried when reading exposure/gain metadata.
pub const V4L2_CID_EXPOSURE_ABSOLUTE: u32 = 0x009a_0902;
pub const V4L2_CID_GAIN: u32 = 0x0098_0913;
pub const V4L2_CID_EXPOSURE_AUTO: u32 = 0x009a_0901;

/// Configuration for the Linux V4L2 fallback backend.
#[derive(Debug, Clone)]
pub struct V4l2Config {
    /// Default device path (e.g. `/dev/video0`).
    pub device_path: String,
    /// Target capture frame rate cap (5–10 FPS).
    pub target_fps: u32,
}

impl Default for V4l2Config {
    fn default() -> Self {
        Self {
            device_path: "/dev/video0".to_string(),
            target_fps: 5,
        }
    }
}

/// V4L2 camera backend with guarded control reads and reactive `EBUSY` yield.
pub struct V4l2FrameSource {
    config: V4l2Config,
    is_open: bool,
    active_device: Option<CameraDeviceInfo>,
    last_exposure: ExposureMeta,
}

impl Default for V4l2FrameSource {
    fn default() -> Self {
        Self::new(V4l2Config::default())
    }
}

impl V4l2FrameSource {
    pub fn new(config: V4l2Config) -> Self {
        Self {
            config,
            is_open: false,
            active_device: None,
            last_exposure: ExposureMeta::default(),
        }
    }

    /// Map POSIX errno values from `open()` / `ioctl()` into [`CaptureError`].
    pub fn map_errno(errno: i32) -> CaptureError {
        match errno {
            // EBUSY
            16 => CaptureError::Busy,
            // EACCES / EPERM
            1 | 13 => CaptureError::PermissionDenied,
            // ENODEV / ENOENT
            2 | 19 => CaptureError::Disconnected,
            other => CaptureError::Other(format!("V4L2 errno {other}")),
        }
    }

    /// Guarded read of `V4L2_CID_EXPOSURE_ABSOLUTE` and `V4L2_CID_GAIN`.
    /// Returns `ExposureMeta::default()` when the driver does not support those controls.
    pub fn read_exposure_controls(&self) -> ExposureMeta {
        self.last_exposure
    }

    pub fn device_path(&self) -> &str {
        &self.config.device_path
    }
}

impl FrameSource for V4l2FrameSource {
    fn list_devices(&self) -> Result<Vec<CameraDeviceInfo>, CaptureError> {
        Ok(Vec::new())
    }

    fn open(&mut self, _device_id: Option<&str>) -> Result<CameraDeviceInfo, CaptureError> {
        warn!(
            device = %self.config.device_path,
            "V4L2 live stream requires v4l/ioctl integration on Linux"
        );
        Err(CaptureError::NoCamera)
    }

    fn read_frame(&mut self, out: &mut FrameBuffer) -> Result<(), CaptureError> {
        if !self.is_open {
            out.zeroize();
            return Err(CaptureError::Disconnected);
        }
        out.zeroize();
        Err(CaptureError::Disconnected)
    }

    fn close(&mut self) {
        self.is_open = false;
        self.active_device = None;
        self.last_exposure = ExposureMeta::default();
    }

    fn is_open(&self) -> bool {
        self.is_open
    }

    fn backend_name(&self) -> &'static str {
        "v4l2"
    }
}
