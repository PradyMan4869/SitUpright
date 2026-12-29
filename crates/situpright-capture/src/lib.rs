//! Cross-platform webcam capture abstraction for SitUpright.
//!
//! Privacy invariant: captured frames live strictly in a single reused in-memory
//! [`FrameBuffer`] that is explicitly zeroized on release, yield, drop, and error.
//! No image or video data is ever written to disk or logged.

use std::fmt;
use thiserror::Error;

pub mod mock;

#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(target_os = "linux")]
pub mod linux_pipewire;

#[cfg(target_os = "linux")]
pub mod linux_v4l2;

pub use mock::MockFrameSource;

/// Pixel layout of raw bytes stored in a [`FrameBuffer`].
///
/// Limited-range formats (`YuyvLimited`, `Nv12Limited`) carry BT.601 studio-range
/// luma `[16..=235]` and must be range-normalized before comparing against full-range
/// Rec. 709 RGB luma `[0.0..=1.0]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    Rgb24,
    Rgba32,
    YuyvLimited,
    Nv12Limited,
}

impl PixelFormat {
    /// Expected byte length for a tightly packed frame of `width x height`.
    pub fn expected_len(self, width: u32, height: u32) -> Option<usize> {
        let pixels = (width as usize).checked_mul(height as usize)?;
        match self {
            Self::Rgb24 => pixels.checked_mul(3),
            Self::Rgba32 => pixels.checked_mul(4),
            Self::YuyvLimited => pixels.checked_mul(2),
            Self::Nv12Limited => pixels.checked_mul(3).map(|v| v / 2),
        }
    }
}

/// Hardware exposure and gain metadata reported alongside a captured frame,
/// when exposed reliably by the OS camera stack.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ExposureMeta {
    pub exposure_abs: Option<f32>,
    pub gain: Option<f32>,
    pub auto_exposure: Option<bool>,
}

/// Stable identifier and human-readable label for a webcam device.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CameraDeviceInfo {
    /// Stable OS device identifier (e.g. WinRT DeviceInformation ID or V4L2/PipeWire node id).
    pub id: String,
    /// Human-friendly display name.
    pub label: String,
}

/// Errors surfaced by a [`FrameSource`] implementation.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CaptureError {
    #[error("camera is busy or claimed by another application")]
    Busy,
    #[error("camera was disconnected")]
    Disconnected,
    #[error("camera permission denied")]
    PermissionDenied,
    #[error("no camera device found")]
    NoCamera,
    #[error("capture error: {0}")]
    Other(String),
}

/// Reused in-memory frame buffer that explicitly zeroizes its backing bytes on
/// [`FrameBuffer::zeroize`] and automatically on [`Drop`].
pub struct FrameBuffer {
    bytes: Vec<u8>,
    width: u32,
    height: u32,
    format: PixelFormat,
    exposure: ExposureMeta,
    timestamp_ms: u64,
}

impl fmt::Debug for FrameBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Deliberately never dump pixel bytes into logs or debug output.
        f.debug_struct("FrameBuffer")
            .field("len", &self.bytes.len())
            .field("width", &self.width)
            .field("height", &self.height)
            .field("format", &self.format)
            .field("exposure", &self.exposure)
            .field("timestamp_ms", &self.timestamp_ms)
            .finish()
    }
}

impl FrameBuffer {
    /// Allocate an empty reusable buffer with the given initial pixel format.
    pub fn new(width: u32, height: u32, format: PixelFormat) -> Self {
        let len = format.expected_len(width, height).unwrap_or(0);
        Self {
            bytes: vec![0u8; len],
            width,
            height,
            format,
            exposure: ExposureMeta::default(),
            timestamp_ms: 0,
        }
    }

    /// Construct an empty buffer with zero allocation.
    pub fn empty() -> Self {
        Self {
            bytes: Vec::new(),
            width: 0,
            height: 0,
            format: PixelFormat::Rgb24,
            exposure: ExposureMeta::default(),
            timestamp_ms: 0,
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn format(&self) -> PixelFormat {
        self.format
    }

    pub fn exposure(&self) -> ExposureMeta {
        self.exposure
    }

    pub fn timestamp_ms(&self) -> u64 {
        self.timestamp_ms
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.bytes
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Returns true if all currently stored bytes are zero.
    pub fn is_all_zero(&self) -> bool {
        self.bytes.iter().all(|&b| b == 0)
    }

    /// Overwrite this buffer in place from raw pixel data without allocating if capacity suffices.
    pub fn copy_from(
        &mut self,
        width: u32,
        height: u32,
        format: PixelFormat,
        data: &[u8],
        exposure: ExposureMeta,
        timestamp_ms: u64,
    ) {
        self.bytes.resize(data.len(), 0);
        self.bytes.copy_from_slice(data);
        self.width = width;
        self.height = height;
        self.format = format;
        self.exposure = exposure;
        self.timestamp_ms = timestamp_ms;
    }

    /// Provide mutable access to resize/fill the backing vector directly from a capture backend.
    pub fn update_in_place<F>(&mut self, f: F)
    where
        F: FnOnce(&mut Vec<u8>) -> (u32, u32, PixelFormat, ExposureMeta, u64),
    {
        let (width, height, format, exposure, timestamp_ms) = f(&mut self.bytes);
        self.width = width;
        self.height = height;
        self.format = format;
        self.exposure = exposure;
        self.timestamp_ms = timestamp_ms;
    }

    /// Explicitly overwrite all backing bytes (including spare capacity up to `len`) with zeros
    /// using volatile writes so the compiler cannot optimize away the wipe.
    pub fn zeroize(&mut self) {
        let ptr = self.bytes.as_mut_ptr();
        let len = self.bytes.len();
        for i in 0..len {
            // SAFETY: `i < len` is within the valid, initialized allocation of `self.bytes`.
            unsafe {
                std::ptr::write_volatile(ptr.add(i), 0u8);
            }
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
        self.width = 0;
        self.height = 0;
        self.exposure = ExposureMeta::default();
        self.timestamp_ms = 0;
    }
}

impl Drop for FrameBuffer {
    fn drop(&mut self) {
        self.zeroize();
    }
}

/// Abstract camera frame source implemented by platform backends and [`MockFrameSource`].
pub trait FrameSource: Send {
    /// List available camera devices with stable OS identifiers.
    fn list_devices(&self) -> Result<Vec<CameraDeviceInfo>, CaptureError>;

    /// Open a specific camera device (or the default device if `device_id` is `None`).
    fn open(&mut self, device_id: Option<&str>) -> Result<CameraDeviceInfo, CaptureError>;

    /// Capture the next frame into `out`, reusing `out`'s allocation in place.
    /// Implementations should return [`CaptureError::Busy`] or [`CaptureError::Disconnected`]
    /// immediately on contention/unplug so the orchestrator can yield and zeroize `out`.
    fn read_frame(&mut self, out: &mut FrameBuffer) -> Result<(), CaptureError>;

    /// Return `true` if another application (excluding SitUpright itself) is actively
    /// claiming the webcam.
    fn is_other_app_using_camera(&self) -> bool {
        false
    }

    /// Release the underlying camera handle immediately.
    fn close(&mut self);

    /// Whether the source is currently open and streaming.
    fn is_open(&self) -> bool;

    /// Backend identifier for diagnostics (e.g. `"winrt-media-capture"`, `"pipewire"`, `"v4l2"`, `"mock"`).
    fn backend_name(&self) -> &'static str;
}

/// Helper used by Windows `ConsentStore\webcam` watcher (and tested cross-platform)
/// to normalize Windows executable paths when filtering out SitUpright's own entry
/// under `HKCU\Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\webcam\NonPackaged`.
///
/// Windows encodes paths under `NonPackaged` by replacing `\` with `#`.
pub fn normalize_consent_store_subkey(subkey_or_path: &str) -> String {
    subkey_or_path
        .replace('#', "\\")
        .trim_matches('"')
        .to_ascii_lowercase()
}

/// Returns `true` if `subkey_name` belongs to SitUpright's own executable path
/// and must be ignored to prevent self-yielding.
pub fn is_self_consent_store_entry(subkey_name: &str, own_exe_path: &str) -> bool {
    if own_exe_path.is_empty() {
        return false;
    }
    normalize_consent_store_subkey(subkey_name) == normalize_consent_store_subkey(own_exe_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_buffer_zeroizes_in_place() {
        let mut buf = FrameBuffer::empty();
        buf.copy_from(
            4,
            2,
            PixelFormat::Rgb24,
            &[42u8; 24],
            ExposureMeta {
                exposure_abs: Some(-5.0),
                gain: Some(1.5),
                auto_exposure: Some(true),
            },
            1234,
        );
        assert!(!buf.is_all_zero());
        buf.zeroize();
        assert!(buf.is_all_zero());
        assert_eq!(buf.width(), 0);
        assert_eq!(buf.height(), 0);
        assert_eq!(buf.timestamp_ms(), 0);
        assert_eq!(buf.exposure(), ExposureMeta::default());
    }

    #[test]
    fn pixel_format_expected_lengths() {
        assert_eq!(PixelFormat::Rgb24.expected_len(10, 10), Some(300));
        assert_eq!(PixelFormat::Rgba32.expected_len(10, 10), Some(400));
        assert_eq!(PixelFormat::YuyvLimited.expected_len(10, 10), Some(200));
        assert_eq!(PixelFormat::Nv12Limited.expected_len(10, 10), Some(150));
    }

    #[test]
    fn consent_store_self_filter_matches_hash_encoded_path() {
        let own = r"C:\Program Files\SitUpright\situpright.exe";
        let subkey = r"C:#Program Files#SitUpright#situpright.exe";
        let other = r"C:#Program Files#Zoom#bin#Zoom.exe";

        assert!(is_self_consent_store_entry(subkey, own));
        assert!(!is_self_consent_store_entry(other, own));
        assert!(!is_self_consent_store_entry(subkey, ""));
    }

    #[test]
    fn frame_buffer_debug_does_not_leak_pixels() {
        let mut buf = FrameBuffer::empty();
        buf.copy_from(2, 2, PixelFormat::Rgb24, &[200u8; 12], ExposureMeta::default(), 7);
        let dbg = format!("{buf:?}");
        assert!(!dbg.contains("200"));
        assert!(dbg.contains("len: 12"));
    }
}
