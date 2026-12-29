//! Desktop notification fallback when no native overlay pill surface is
//! available (e.g. stock GNOME Wayland without `zwlr_layer_shell_v1`).

use super::{OverlayError, OverlayMessage, OverlaySurface};

pub struct NotificationFallback;

impl NotificationFallback {
    pub fn new() -> Self {
        Self
    }
}

impl Default for NotificationFallback {
    fn default() -> Self {
        Self::new()
    }
}

impl OverlaySurface for NotificationFallback {
    fn show(&mut self, msg: &OverlayMessage) -> Result<(), OverlayError> {
        #[cfg(target_os = "linux")]
        {
            let mut notif = notify_rust::Notification::new();
            notif.summary(&msg.title);
            if let Some(ref sub) = msg.subtitle {
                notif.body(sub);
            }
            notif.timeout(msg.duration);
            notif
                .show()
                .map_err(|e| OverlayError::Os(format!("notify-rust failed: {e}")))?;
            Ok(())
        }

        #[cfg(not(target_os = "linux"))]
        {
            tracing::info!(
                title = %msg.title,
                subtitle = ?msg.subtitle,
                kind = ?msg.kind,
                "overlay fallback notification"
            );
            Ok(())
        }
    }

    fn hide(&mut self) {
        // Desktop notifications auto-expire via their timeout.
    }

    fn backend_name(&self) -> &'static str {
        "notification-fallback"
    }
}
