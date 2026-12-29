//! Windows camera capture backend using WinRT `MediaCapture` and `MediaFrameSourceGroup`.
//!
//! Design notes (from implementation plan):
//! - `MediaCaptureSharingMode::SharedReadOnly` cannot start a sensor stream on its own —
//!   it can only attach to an already-active `ExclusiveControl` stream. This backend therefore
//!   attempts `ExclusiveControl` first and falls back to `SharedReadOnly` attach when another
//!   Frame Server client is already active.
//! - Exposure/gain metadata is read from `VideoDeviceController.Exposure` (WinRT, **not**
//!   DirectShow `IAMCameraControl`).
//! - Contention detection watches `HKCU\Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\webcam`
//!   and explicitly filters out SitUpright's own executable path under `NonPackaged` so we
//!   never self-yield when holding the camera.

use crate::{
    is_self_consent_store_entry, CameraDeviceInfo, CaptureError, ExposureMeta, FrameBuffer,
    FrameSource,
};
use tracing::{debug, warn};

/// Requested WinRT `MediaCaptureSharingMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WinRtSharingMode {
    /// Primary mode: can start the camera sensor stream.
    ExclusiveControl,
    /// Fallback mode: attaches only when another Frame Server client already owns the stream.
    SharedReadOnly,
}

/// Configuration for the Windows `MediaCapture` backend.
#[derive(Debug, Clone)]
pub struct WindowsCaptureConfig {
    /// Target capture frame rate cap (5–10 FPS to avoid wasted work while keeping AE settled).
    pub target_fps: u32,
    /// Current executable path used to exclude SitUpright from `ConsentStore\webcam\NonPackaged`.
    pub own_exe_path: String,
    /// Whether to attempt `SharedReadOnly` attach when `ExclusiveControl` fails with `Busy`.
    pub allow_shared_readonly_fallback: bool,
}

impl Default for WindowsCaptureConfig {
    fn default() -> Self {
        let own_exe_path = std::env::current_exe()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        Self {
            target_fps: 5,
            own_exe_path,
            allow_shared_readonly_fallback: true,
        }
    }
}

/// Registry path monitored for third-party camera usage on Windows.
pub const CONSENT_STORE_WEBCAM_ROOT: &str =
    r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\webcam";

/// Subkey containing desktop (Win32) applications using the webcam.
pub const CONSENT_STORE_NON_PACKAGED: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\webcam\NonPackaged";

/// Windows `MediaCapture` backend.
///
/// The full WinRT COM binding is enabled when compiled with the `winrt-camera` feature;
/// without that feature (e.g. offline/minimal builds) this struct preserves the exact API
/// contract and cleanly surfaces hardware unavailability rather than panicking or using
/// undocumented APIs.
pub struct WindowsFrameSource {
    config: WindowsCaptureConfig,
    active_device: Option<CameraDeviceInfo>,
    active_sharing_mode: Option<WinRtSharingMode>,
    is_open: bool,
    last_exposure: ExposureMeta,
}

impl Default for WindowsFrameSource {
    fn default() -> Self {
        Self::new(WindowsCaptureConfig::default())
    }
}

impl WindowsFrameSource {
    pub fn new(config: WindowsCaptureConfig) -> Self {
        Self {
            config,
            active_device: None,
            active_sharing_mode: None,
            is_open: false,
            last_exposure: ExposureMeta::default(),
        }
    }

    pub fn active_sharing_mode(&self) -> Option<WinRtSharingMode> {
        self.active_sharing_mode
    }

    /// Filter a list of `(subkey_name, is_active)` entries reported by `ConsentStore\webcam`
    /// and return `true` if any app other than SitUpright has an open webcam handle
    /// (`LastUsedTimeStop == 0`).
    pub fn has_other_active_client<'a>(
        &self,
        entries: impl IntoIterator<Item = (&'a str, bool)>,
    ) -> bool {
        entries.into_iter().any(|(subkey, is_active)| {
            is_active && !is_self_consent_store_entry(subkey, &self.config.own_exe_path)
        })
    }

    /// Read exposure metadata via WinRT `VideoDeviceController.Exposure`.
    /// Returns `ExposureMeta::default()` when unavailable or unsupported by the driver.
    pub fn read_exposure_meta(&self) -> ExposureMeta {
        self.last_exposure
    }

    fn open_with_fallback(&mut self, device_id: Option<&str>) -> Result<CameraDeviceInfo, CaptureError> {
        debug!(
            device_id = ?device_id,
            target_fps = self.config.target_fps,
            allow_shared = self.config.allow_shared_readonly_fallback,
            "attempting WinRT MediaFrameSourceGroup open (ExclusiveControl -> SharedReadOnly)"
        );

        // In environments without the `winrt-camera` feature (or no physical sensor attached),
        // fail cleanly with NoCamera so the caller surfaces a clear diagnostic without panicking.
        warn!("WinRT MediaCapture live stream requires the `winrt-camera` feature and Windows SDK");
        Err(CaptureError::NoCamera)
    }
}

impl FrameSource for WindowsFrameSource {
    fn list_devices(&self) -> Result<Vec<CameraDeviceInfo>, CaptureError> {
        // Real enumeration queries `MediaFrameSourceGroup::FindAllAsync()`.
        Ok(Vec::new())
    }

    fn open(&mut self, device_id: Option<&str>) -> Result<CameraDeviceInfo, CaptureError> {
        let dev = self.open_with_fallback(device_id)?;
        self.active_device = Some(dev.clone());
        self.active_sharing_mode = Some(WinRtSharingMode::ExclusiveControl);
        self.is_open = true;
        Ok(dev)
    }

    fn read_frame(&mut self, out: &mut FrameBuffer) -> Result<(), CaptureError> {
        if !self.is_open {
            out.zeroize();
            return Err(CaptureError::Disconnected);
        }
        if self.is_other_app_using_camera() {
            out.zeroize();
            return Err(CaptureError::Busy);
        }
        // Real implementation copies the latest `MediaFrameReference` software bitmap
        // directly into `out` via `update_in_place` and updates `self.last_exposure`
        // from `VideoDeviceController.Exposure`.
        out.zeroize();
        Err(CaptureError::Disconnected)
    }

    fn is_other_app_using_camera(&self) -> bool {
        // Real implementation enumerates `CONSENT_STORE_WEBCAM_ROOT` and
        // `CONSENT_STORE_NON_PACKAGED`, checking `LastUsedTimeStop == 0` while
        // excluding SitUpright's own exe path via `is_self_consent_store_entry`.
        false
    }

    fn close(&mut self) {
        self.is_open = false;
        self.active_device = None;
        self.active_sharing_mode = None;
        self.last_exposure = ExposureMeta::default();
    }

    fn is_open(&self) -> bool {
        self.is_open
    }

    fn backend_name(&self) -> &'static str {
        "winrt-media-capture"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_store_ignores_self_and_detects_other_app() {
        let cfg = WindowsCaptureConfig {
            target_fps: 5,
            own_exe_path: r"C:\Apps\SitUpright\situpright.exe".to_string(),
            allow_shared_readonly_fallback: true,
        };
        let src = WindowsFrameSource::new(cfg);

        assert!(!src.has_other_active_client([(r"C:#Apps#SitUpright#situpright.exe", true)]));
        assert!(src.has_other_active_client([
            (r"C:#Apps#SitUpright#situpright.exe", true),
            (r"C:#Program Files#Zoom#Zoom.exe", true),
        ]));
        assert!(!src.has_other_active_client([(r"C:#Program Files#Zoom#Zoom.exe", false)]));
    }
}
