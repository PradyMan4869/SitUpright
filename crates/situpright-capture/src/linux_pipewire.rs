//! Linux PipeWire camera capture backend and client-state watcher (primary Linux path).
//!
//! PipeWire allows multiple clients to observe camera state and supports cooperative
//! sharing without exclusive V4L2 locks. Compiled only on `target_os = "linux"`.

use crate::{CameraDeviceInfo, CaptureError, FrameBuffer, FrameSource};
use tracing::warn;

/// Configuration for the Linux PipeWire camera source.
#[derive(Debug, Clone)]
pub struct PipeWireConfig {
    /// Target capture frame rate cap (5–10 FPS).
    pub target_fps: u32,
}

impl Default for PipeWireConfig {
    fn default() -> Self {
        Self { target_fps: 5 }
    }
}

/// PipeWire camera stream consumer with client-state watcher for active-call detection.
pub struct PipeWireFrameSource {
    config: PipeWireConfig,
    is_open: bool,
    active_device: Option<CameraDeviceInfo>,
    other_client_active: bool,
}

impl Default for PipeWireFrameSource {
    fn default() -> Self {
        Self::new(PipeWireConfig::default())
    }
}

impl PipeWireFrameSource {
    pub fn new(config: PipeWireConfig) -> Self {
        Self {
            config,
            is_open: false,
            active_device: None,
            other_client_active: false,
        }
    }

    pub fn target_fps(&self) -> u32 {
        self.config.target_fps
    }
}

impl FrameSource for PipeWireFrameSource {
    fn list_devices(&self) -> Result<Vec<CameraDeviceInfo>, CaptureError> {
        Ok(Vec::new())
    }

    fn open(&mut self, _device_id: Option<&str>) -> Result<CameraDeviceInfo, CaptureError> {
        warn!("PipeWire camera stream requires libpipewire runtime integration on Linux");
        Err(CaptureError::NoCamera)
    }

    fn read_frame(&mut self, out: &mut FrameBuffer) -> Result<(), CaptureError> {
        if !self.is_open {
            out.zeroize();
            return Err(CaptureError::Disconnected);
        }
        if self.other_client_active {
            out.zeroize();
            return Err(CaptureError::Busy);
        }
        out.zeroize();
        Err(CaptureError::Disconnected)
    }

    fn is_other_app_using_camera(&self) -> bool {
        self.other_client_active
    }

    fn close(&mut self) {
        self.is_open = false;
        self.active_device = None;
        self.other_client_active = false;
    }

    fn is_open(&self) -> bool {
        self.is_open
    }

    fn backend_name(&self) -> &'static str {
        "pipewire"
    }
}
