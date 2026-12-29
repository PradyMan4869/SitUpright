//! Bounded size-1 latest-frame slot (drop-oldest overwrite in place).
//!
//! Guarantees:
//! - Capture thread never blocks waiting for slow ML inference (`try_publish`).
//! - At most one frame resides in RAM at any instant; older unread frames are overwritten
//!   in place without allocating queues.
//! - Calling [`LatestFrameSlot::clear`] explicitly zeroizes the stored buffer.

use situpright_capture::FrameBuffer;
use std::sync::{Arc, Mutex};

struct SlotInner {
    buffer: FrameBuffer,
    has_frame: bool,
    generation: u64,
    dropped_count: u64,
}

/// Thread-safe bounded size-1 frame handoff slot between capture and vision worker.
#[derive(Clone)]
pub struct LatestFrameSlot {
    inner: Arc<Mutex<SlotInner>>,
}

impl Default for LatestFrameSlot {
    fn default() -> Self {
        Self::new()
    }
}

impl LatestFrameSlot {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(SlotInner {
                buffer: FrameBuffer::empty(),
                has_frame: false,
                generation: 0,
                dropped_count: 0,
            })),
        }
    }

    /// Non-blocking publish from the capture thread.
    /// If the slot is currently locked by the vision worker, the frame is dropped and
    /// `false` is returned immediately so capture never stalls.
    /// If an unread frame is already waiting, it is overwritten in place (drop-oldest).
    pub fn try_publish(&self, src: &FrameBuffer) -> bool {
        let Ok(mut inner) = self.inner.try_lock() else {
            return false;
        };
        if inner.has_frame {
            inner.dropped_count += 1;
        }
        inner.buffer.copy_from(
            src.width(),
            src.height(),
            src.format(),
            src.as_slice(),
            src.exposure(),
            src.timestamp_ms(),
        );
        inner.has_frame = true;
        inner.generation += 1;
        true
    }

    /// Blocking publish used primarily in deterministic tests.
    pub fn publish(&self, src: &FrameBuffer) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.has_frame {
            inner.dropped_count += 1;
        }
        inner.buffer.copy_from(
            src.width(),
            src.height(),
            src.format(),
            src.as_slice(),
            src.exposure(),
            src.timestamp_ms(),
        );
        inner.has_frame = true;
        inner.generation += 1;
    }

    /// Inspect the latest frame in place using `f` without cloning pixel bytes.
    /// Marks the frame as consumed (`has_frame = false`). Returns `None` if empty.
    pub fn take_with<R>(&self, f: impl FnOnce(&FrameBuffer, u64) -> R) -> Option<R> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !inner.has_frame {
            return None;
        }
        let gen = inner.generation;
        let result = f(&inner.buffer, gen);
        inner.has_frame = false;
        Some(result)
    }

    /// Immediately zeroize the internal buffer and mark the slot empty.
    /// Called on camera yield, release, sleep/lock, and shutdown.
    pub fn clear(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.buffer.zeroize();
        inner.has_frame = false;
    }

    /// Returns `true` if there is currently an unread frame waiting.
    pub fn has_frame(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .has_frame
    }

    /// Total number of unread frames overwritten (drop-oldest).
    pub fn dropped_count(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .dropped_count
    }

    /// Returns `true` if the backing buffer bytes are currently all zero.
    pub fn is_buffer_zeroized(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .buffer
            .is_all_zero()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use situpright_capture::{ExposureMeta, PixelFormat};

    #[test]
    fn latest_frame_slot_drops_oldest_and_zeroizes_on_clear() {
        let slot = LatestFrameSlot::new();
        let mut f1 = FrameBuffer::empty();
        f1.copy_from(2, 2, PixelFormat::Rgb24, &[10u8; 12], ExposureMeta::default(), 100);
        let mut f2 = FrameBuffer::empty();
        f2.copy_from(2, 2, PixelFormat::Rgb24, &[20u8; 12], ExposureMeta::default(), 200);

        slot.publish(&f1);
        slot.publish(&f2);
        assert_eq!(slot.dropped_count(), 1);
        assert!(slot.has_frame());

        let (ts, first_byte, gen) = slot
            .take_with(|buf, g| (buf.timestamp_ms(), buf.as_slice()[0], g))
            .expect("frame present");
        assert_eq!(ts, 200);
        assert_eq!(first_byte, 20);
        assert_eq!(gen, 2);
        assert!(!slot.has_frame());

        slot.clear();
        assert!(slot.is_buffer_zeroized());
    }
}
