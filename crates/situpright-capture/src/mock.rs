//! Cross-platform deterministic mock camera source for headless unit/integration tests.

use crate::{CameraDeviceInfo, CaptureError, ExposureMeta, FrameBuffer, FrameSource, PixelFormat};

/// Configurable mock [`FrameSource`] returning synthetic frames or simulated OS errors.
pub struct MockFrameSource {
    device: CameraDeviceInfo,
    width: u32,
    height: u32,
    format: PixelFormat,
    luma_value: u8,
    exposure: ExposureMeta,
    is_open: bool,
    frame_counter: u64,
    other_app_active: bool,
    pending_error: Option<CaptureError>,
}

impl Default for MockFrameSource {
    fn default() -> Self {
        Self::new(64, 48, PixelFormat::Rgb24, 128)
    }
}

impl MockFrameSource {
    pub fn new(width: u32, height: u32, format: PixelFormat, luma_value: u8) -> Self {
        Self {
            device: CameraDeviceInfo {
                id: "mock:camera:0".to_string(),
                label: "Mock Camera".to_string(),
            },
            width,
            height,
            format,
            luma_value,
            exposure: ExposureMeta {
                exposure_abs: Some(0.02),
                gain: Some(1.0),
                auto_exposure: Some(true),
            },
            is_open: false,
            frame_counter: 0,
            other_app_active: false,
            pending_error: None,
        }
    }

    pub fn set_luma_value(&mut self, value: u8) {
        self.luma_value = value;
    }

    pub fn set_other_app_active(&mut self, active: bool) {
        self.other_app_active = active;
    }

    pub fn inject_error(&mut self, err: CaptureError) {
        self.pending_error = Some(err);
    }

    pub fn frames_produced(&self) -> u64 {
        self.frame_counter
    }
}

impl FrameSource for MockFrameSource {
    fn list_devices(&self) -> Result<Vec<CameraDeviceInfo>, CaptureError> {
        Ok(vec![self.device.clone()])
    }

    fn open(&mut self, device_id: Option<&str>) -> Result<CameraDeviceInfo, CaptureError> {
        if let Some(err) = self.pending_error.take() {
            return Err(err);
        }
        if let Some(id) = device_id {
            if id != self.device.id {
                return Err(CaptureError::NoCamera);
            }
        }
        self.is_open = true;
        Ok(self.device.clone())
    }

    fn read_frame(&mut self, out: &mut FrameBuffer) -> Result<(), CaptureError> {
        if let Some(err) = self.pending_error.take() {
            out.zeroize();
            return Err(err);
        }
        if !self.is_open {
            out.zeroize();
            return Err(CaptureError::Disconnected);
        }
        if self.other_app_active {
            out.zeroize();
            return Err(CaptureError::Busy);
        }

        let len = self
            .format
            .expected_len(self.width, self.height)
            .ok_or_else(|| CaptureError::Other("frame size overflow".to_string()))?;
        let base = self.luma_value;
        let ts = self.frame_counter * 100;
        self.frame_counter += 1;

        let width = self.width;
        let height = self.height;
        let format = self.format;
        let exposure = self.exposure;

        out.update_in_place(|buf| {
            buf.resize(len, 0);
            for (idx, byte) in buf.iter_mut().enumerate() {
                // Slight deterministic variation so synthetic frames aren't confused
                // with a completely flat closed privacy shutter unless luma_value == 0.
                *byte = if base == 0 {
                    0
                } else {
                    base.wrapping_add((idx % 7) as u8)
                };
            }
            (width, height, format, exposure, ts)
        });

        Ok(())
    }

    fn is_other_app_using_camera(&self) -> bool {
        self.other_app_active
    }

    fn close(&mut self) {
        self.is_open = false;
    }

    fn is_open(&self) -> bool {
        self.is_open
    }

    fn backend_name(&self) -> &'static str {
        "mock"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_source_reads_and_yields_on_busy() {
        let mut src = MockFrameSource::default();
        let mut buf = FrameBuffer::empty();

        src.open(None).expect("open mock");
        src.read_frame(&mut buf).expect("read frame");
        assert!(!buf.is_all_zero());
        assert_eq!(src.frames_produced(), 1);

        src.set_other_app_active(true);
        assert!(src.is_other_app_using_camera());
        let err = src.read_frame(&mut buf).unwrap_err();
        assert_eq!(err, CaptureError::Busy);
        assert!(buf.is_all_zero());

        src.close();
        assert!(!src.is_open());
    }
}
