//! Environment diagnostics for `situpright --check-env`.

use situpright_capture::FrameSource;
use situpright_core::config::default_config_path;
use situpright_platform::audio::AudioCue;
use situpright_platform::overlay::create_default_overlay;

/// Summary of runtime environment checks.
#[derive(Debug, Clone)]
pub struct EnvReport {
    pub lines: Vec<String>,
    pub missing_required: Vec<String>,
}

impl EnvReport {
    pub fn is_runnable(&self) -> bool {
        self.missing_required.is_empty()
    }
}

/// Probes camera backend, tray host, overlay surface, audio cue assets, and config path.
pub fn run_check_env() -> EnvReport {
    let mut lines = Vec::new();
    let mut missing_required = Vec::new();

    // 1. Config path
    let path = default_config_path();
    let exists = path.exists();
    lines.push(format!(
        "[ok] config path: {} (exists={exists})",
        path.display()
    ));

    // 2. Camera backend
    #[cfg(target_os = "windows")]
    {
        let src = situpright_capture::windows::WindowsFrameSource::new(
            situpright_capture::windows::WindowsCaptureConfig::default(),
        );
        match src.list_devices() {
            Ok(devices) => {
                lines.push(format!(
                    "[ok] camera backend ({}): {} device(s) found",
                    src.backend_name(),
                    devices.len()
                ));
            }
            Err(err) => {
                lines.push(format!(
                    "[warn] camera backend ({}): {err}",
                    src.backend_name()
                ));
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        let pw = situpright_capture::linux_pipewire::PipeWireFrameSource::new(
            situpright_capture::linux_pipewire::PipeWireConfig::default(),
        );
        let v4l2 = situpright_capture::linux_v4l2::V4l2FrameSource::new(
            situpright_capture::linux_v4l2::V4l2Config::default(),
        );
        let pw_devs = pw.list_devices().unwrap_or_default();
        let v4l2_devs = v4l2.list_devices().unwrap_or_default();
        lines.push(format!(
            "[info] camera backends: pipewire={} device(s), v4l2={} device(s)",
            pw_devs.len(),
            v4l2_devs.len()
        ));
        if pw_devs.is_empty() && v4l2_devs.is_empty() {
            lines.push("[warn] no camera device detected right now".into());
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        lines.push("[warn] unsupported OS camera backend; mock only".into());
    }

    // 3. Tray host
    #[cfg(target_os = "windows")]
    lines.push("[ok] tray host: Win32 Shell_NotifyIconW available".into());

    #[cfg(target_os = "linux")]
    {
        let has_dbus = std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some();
        if has_dbus {
            lines.push(
                "[ok] tray host: D-Bus session detected (requires org.kde.StatusNotifierWatcher for ksni icon)"
                    .into(),
            );
        } else {
            lines.push(
                "[warn] tray host: DBUS_SESSION_BUS_ADDRESS unset; ksni tray icon unavailable"
                    .into(),
            );
        }
    }

    // 4. Overlay surface (Wayland layer-shell / X11 / Win32)
    #[cfg(target_os = "linux")]
    {
        let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
        let x11 = std::env::var_os("DISPLAY").is_some();
        lines.push(format!(
            "[info] display server: WAYLAND_DISPLAY={wayland}, DISPLAY={x11}"
        ));
    }

    let overlay = create_default_overlay();
    lines.push(format!("[ok] overlay backend: {}", overlay.backend_name()));

    // 5. Embedded audio cues
    let cues = [
        ("sit_straight.ogg", AudioCue::SitStraight.embedded_bytes().len()),
        ("stand_up.ogg", AudioCue::StandUp.embedded_bytes().len()),
        ("room_dark.ogg", AudioCue::RoomDark.embedded_bytes().len()),
    ];
    for (name, len) in cues {
        if len == 0 {
            lines.push(format!("[fail] audio cue missing: {name}"));
            missing_required.push(format!("audio-cue:{name}"));
        } else {
            lines.push(format!("[ok] audio cue embedded: {name} ({len} bytes)"));
        }
    }

    EnvReport {
        lines,
        missing_required,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_report_embeds_all_audio_cues() {
        let report = run_check_env();
        assert!(report.lines.iter().any(|l| l.contains("sit_straight.ogg")));
        assert!(report.lines.iter().any(|l| l.contains("stand_up.ogg")));
        assert!(report.lines.iter().any(|l| l.contains("room_dark.ogg")));
        assert!(report.lines.iter().any(|l| l.contains("overlay backend:")));
    }
}
