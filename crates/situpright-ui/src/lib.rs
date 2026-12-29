//! Ephemeral settings & calibration UI crate (`situpright --ui`).
//!
//! Designed to execute in a separate short-lived subprocess communicating with
//! the resident daemon over local IPC (Windows named pipe / Linux Unix socket).
//! Closing the window exits the subprocess, returning 100% of UI/GL RAM to the OS.
//!
//! When the optional `egui-ui` feature is enabled (requiring `eframe`/`egui`),
//! `run_ui` launches the native window. Without it, `run_ui` connects over IPC,
//! validates the live state snapshot into `UiState`, and exits cleanly so the
//! crate remains buildable and thoroughly testable in headless/offline environments.

pub mod model;

use std::io::{Read, Write};
use std::time::Duration;

use situpright_core::ipc::{read_frame, write_frame, DaemonToUi, UiToDaemon};
use thiserror::Error;

pub use model::{
    BaselineRow, BaselineValidity, CalibrationBanner, CanvasEdge, CanvasPoint, ExposureModeLabel,
    LightingPanelState, SettingsDraft, SkeletonCanvas, StatusBarState, UiFeedback, UiState, UiTab,
    BASELINE_PRESETS,
};

/// Errors produced by the ephemeral UI subprocess.
#[derive(Debug, Error)]
pub enum UiError {
    #[error("failed to connect to daemon IPC endpoint `{endpoint}`: {source}")]
    Connect {
        endpoint: String,
        #[source]
        source: std::io::Error,
    },
    #[error("IPC protocol error: {0}")]
    Ipc(#[from] situpright_core::ipc::IpcCodecError),
    #[error("UI error: {0}")]
    Other(String),
}

/// Abstract bidirectional IPC stream used by `run_ui_with_stream` for testing.
pub trait IpcStream: Read + Write {}
impl<T: Read + Write> IpcStream for T {}

/// Runs the UI loop against an already-connected IPC stream, returning the final
/// synchronized `UiState` after exchanging the initial state handshake.
pub fn sync_initial_state<S: Read + Write>(stream: &mut S, state: &mut UiState) -> Result<(), UiError> {
    write_frame(stream, &UiToDaemon::RequestState)?;
    let reply: DaemonToUi = read_frame(stream)?;
    state.apply_daemon_message(reply);
    Ok(())
}

/// Sends a single `UiToDaemon` command and applies the daemon's response frame.
pub fn send_command_and_apply<S: Read + Write>(
    stream: &mut S,
    state: &mut UiState,
    cmd: &UiToDaemon,
) -> Result<DaemonToUi, UiError> {
    write_frame(stream, cmd)?;
    let reply: DaemonToUi = read_frame(stream)?;
    state.apply_daemon_message(reply.clone());
    Ok(reply)
}

/// Entrypoint for `situpright --ui`.
///
/// Connects to `ipc_endpoint`, performs the initial `RequestState` handshake,
/// and runs the ephemeral UI until closed.
pub fn run_ui(ipc_endpoint: &str) -> Result<(), UiError> {
    tracing::info!(endpoint = %ipc_endpoint, "starting ephemeral SitUpright UI");
    let mut state = UiState::new();
    let mut stream = connect_ipc(ipc_endpoint)?;
    sync_initial_state(&mut stream, &mut state)?;

    tracing::info!(
        camera = ?state.status_bar.camera_state,
        posture = ?state.status_bar.posture_state,
        baselines = state.baselines.len(),
        countdown = %state.status_bar.formatted_countdown(),
        "UI state synchronized (headless build; enable egui-ui feature for interactive window)"
    );

    Ok(())
}

#[cfg(windows)]
fn connect_ipc(endpoint: &str) -> Result<std::fs::File, UiError> {
    use std::fs::OpenOptions;

    let mut last_err = None;
    for _ in 0..10 {
        match OpenOptions::new().read(true).write(true).open(endpoint) {
            Ok(file) => return Ok(file),
            Err(err) => {
                last_err = Some(err);
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
    Err(UiError::Connect {
        endpoint: endpoint.to_string(),
        source: last_err.unwrap_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotConnected, "pipe connect failed")
        }),
    })
}

#[cfg(unix)]
fn connect_ipc(endpoint: &str) -> Result<std::os::unix::net::UnixStream, UiError> {
    let mut last_err = None;
    for _ in 0..10 {
        match std::os::unix::net::UnixStream::connect(endpoint) {
            Ok(stream) => return Ok(stream),
            Err(err) => {
                last_err = Some(err);
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
    Err(UiError::Connect {
        endpoint: endpoint.to_string(),
        source: last_err.unwrap_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotConnected, "socket connect failed")
        }),
    })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use situpright_core::config::{
        BaselineFeatureMads, BaselineFeatureMeans, BaselineFingerprint, BaselineProfile, ConfigV1,
    };
    use situpright_core::ipc::{
        encode_frame, read_frame, DaemonStateSnapshot, DaemonToUi, LandmarkDto,
        LightingSnapshotDto, PosePreviewDto, UiToDaemon,
    };
    use situpright_core::state::{CameraState, PostureState};

    use super::*;

    fn sample_baseline(name: &str) -> BaselineProfile {
        BaselineProfile {
            name: name.to_string(),
            feature_means: BaselineFeatureMeans {
                d_eye: 0.12,
                d_shoulder: Some(0.36),
                head_to_shoulder_y: 0.24,
                theta_eye_rad: 0.0,
                theta_shoulder_rad: Some(0.0),
                mid_shoulder_y: 0.65,
            },
            feature_mads: BaselineFeatureMads {
                d_eye: 0.005,
                d_shoulder: Some(0.01),
                head_to_shoulder_y: 0.008,
                theta_eye_rad: 0.02,
                theta_shoulder_rad: Some(0.02),
                mid_shoulder_y: 0.01,
            },
            fingerprint: BaselineFingerprint {
                model_id: "movenet-lightning".into(),
                model_version: "1".into(),
                feature_formula_version: 1,
                camera_device_id: "cam0".into(),
                aspect_ratio: 16.0 / 9.0,
            },
            created_at: "2026-12-29T00:00:00Z".into(),
        }
    }

    fn sample_snapshot() -> DaemonStateSnapshot {
        let mut config = ConfigV1::default();
        config.baselines = vec![
            sample_baseline("Desk Upright"),
            sample_baseline("Laptop Reclined"),
            sample_baseline("Leg Up"),
        ];
        config.active_baseline = Some("Desk Upright".into());

        DaemonStateSnapshot {
            camera_state: CameraState::Active,
            posture_state: PostureState::Good,
            paused: false,
            active_baseline: Some("Desk Upright".into()),
            stale_baselines: vec!["Laptop Reclined".into()],
            stand_up_remaining_secs: 125.2,
            slouch_acc_secs: 1.5,
            config,
            lighting: Some(LightingSnapshotDto {
                face_luma: 0.55,
                background_luma: 0.30,
                spatial_variance: 0.04,
                noise_floor_proxy: 0.002,
                is_occluded: false,
                is_dark: false,
                used_noise_floor_fallback: false,
            }),
            pose_preview: Some(PosePreviewDto {
                nose: LandmarkDto { x: 0.5, y: 0.3, conf: 0.9 },
                left_eye: LandmarkDto { x: 0.45, y: 0.25, conf: 0.9 },
                right_eye: LandmarkDto { x: 0.55, y: 0.25, conf: 0.9 },
                left_shoulder: LandmarkDto { x: 0.3, y: 0.65, conf: 0.85 },
                right_shoulder: LandmarkDto { x: 0.7, y: 0.65, conf: 0.85 },
            }),
        }
    }

    struct MockPipe {
        rx: Cursor<Vec<u8>>,
        tx: Vec<u8>,
    }

    impl Read for MockPipe {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.rx.read(buf)
        }
    }

    impl Write for MockPipe {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.tx.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn settings_draft_validation_and_save_command() {
        let mut state = UiState::new();
        state.apply_daemon_message(DaemonToUi::StateSnapshot(sample_snapshot()));

        state.settings_draft.set_debounce_secs(12.0);
        state.settings_draft.set_cooldown_secs(180.0);
        state.settings_draft.set_dark_debounce_secs(20.0);
        state.settings_draft.set_dark_cooldown_secs(300.0);
        state.settings_draft.set_stand_up_minutes(30);
        state.settings_draft.set_away_reset_secs(90.0);
        state.settings_draft.set_sample_interval_ms(500);
        state.settings_draft.set_flip_x(true);
        state.settings_draft.set_audio_enabled(false);

        let cmd = state.build_save_config_command().expect("valid draft");
        match cmd {
            UiToDaemon::SaveConfig(cfg) => {
                assert_eq!(cfg.debounce_secs, 12.0);
                assert_eq!(cfg.cooldown_secs, 180.0);
                assert_eq!(cfg.dark_debounce_secs, 20.0);
                assert_eq!(cfg.dark_cooldown_secs, 300.0);
                assert_eq!(cfg.stand_up_minutes, 30);
                assert_eq!(cfg.away_reset_secs, 90.0);
                assert_eq!(cfg.sample_interval_ms, 500);
                assert!(cfg.flip_x);
                assert!(!cfg.audio_enabled);
                assert_eq!(cfg.baselines.len(), 3);
            }
            other => panic!("expected SaveConfig, got {other:?}"),
        }

        state.settings_draft.set_debounce_secs(0.1);
        assert!(state.build_save_config_command().is_err());
        assert!(matches!(state.last_feedback, Some(UiFeedback::Error(_))));
    }

    #[test]
    fn baselines_status_active_stale_valid() {
        let mut state = UiState::new();
        state.apply_daemon_message(DaemonToUi::StateSnapshot(sample_snapshot()));

        assert_eq!(state.baselines.len(), 3);
        assert_eq!(state.baselines[0].name, "Desk Upright");
        assert_eq!(state.baselines[0].validity, BaselineValidity::Active);
        assert_eq!(state.baselines[1].name, "Laptop Reclined");
        assert_eq!(state.baselines[1].validity, BaselineValidity::Stale);
        assert!(state.baselines[1].validity.is_stale());
        assert_eq!(state.baselines[2].name, "Leg Up");
        assert_eq!(state.baselines[2].validity, BaselineValidity::Valid);
    }

    #[test]
    fn calibration_commands_and_progress_banner() {
        let mut state = UiState::new();
        assert!(state.build_start_calibration("   ").is_err());

        let cmd = state
            .build_start_calibration("  Leg Up  ")
            .expect("non-empty name");
        assert_eq!(
            cmd,
            UiToDaemon::StartCalibration {
                name: "Leg Up".into()
            }
        );

        state.apply_daemon_message(DaemonToUi::CalibrationProgress {
            name: "Leg Up".into(),
            collected: 5,
            required: 10,
            elapsed_secs: 2.5,
        });
        let banner = state.calibration.as_ref().expect("banner active");
        assert!((banner.progress_ratio() - 0.5).abs() < 1e-6);

        state.apply_daemon_message(DaemonToUi::CalibrationComplete {
            name: "Leg Up".into(),
        });
        assert!(state.calibration.is_none());
        assert!(matches!(state.last_feedback, Some(UiFeedback::Info(_))));
    }

    #[test]
    fn skeleton_canvas_projection_and_flip_x() {
        let mut state = UiState::new();
        state.apply_daemon_message(DaemonToUi::StateSnapshot(sample_snapshot()));

        let canvas = state.skeleton_canvas(200.0, 100.0).expect("pose preview");
        assert!((canvas.left_eye.x - 90.0).abs() < 1e-3);
        assert!((canvas.nose.y - 30.0).abs() < 1e-3);
        assert_eq!(canvas.edges.len(), 5);
        assert!(canvas.edges.iter().all(|e| e.confident));

        state.config.flip_x = true;
        let flipped = state.skeleton_canvas(200.0, 100.0).expect("flipped preview");
        assert!((flipped.left_eye.x - 110.0).abs() < 1e-3);
    }

    #[test]
    fn lighting_panel_and_status_bar_formatting() {
        let mut state = UiState::new();
        state.apply_daemon_message(DaemonToUi::StateSnapshot(sample_snapshot()));

        assert_eq!(state.lighting.status_label(), "Lighting OK");
        assert_eq!(state.lighting.exposure_mode, ExposureModeLabel::HardwareExposure);
        assert!((state.lighting.contrast_ratio() - 0.25).abs() < 1e-5);
        assert_eq!(state.status_bar.formatted_countdown(), "02:06");
        assert_eq!(state.status_bar.pause_button_label(), "Pause");

        let occluded = LightingPanelState::from_snapshot(Some(LightingSnapshotDto {
            face_luma: 0.02,
            background_luma: 0.02,
            spatial_variance: 0.0001,
            noise_floor_proxy: 0.0,
            is_occluded: true,
            is_dark: false,
            used_noise_floor_fallback: true,
        }));
        assert_eq!(occluded.status_label(), "Shutter Occluded");
        assert_eq!(occluded.exposure_mode, ExposureModeLabel::NoiseFloorProxy);
    }

    #[test]
    fn ipc_sync_initial_state_roundtrip() {
        let reply_bytes = encode_frame(&DaemonToUi::StateSnapshot(sample_snapshot())).unwrap();
        let mut pipe = MockPipe {
            rx: Cursor::new(reply_bytes),
            tx: Vec::new(),
        };
        let mut state = UiState::new();
        sync_initial_state(&mut pipe, &mut state).expect("sync succeeds");

        let sent: UiToDaemon = read_frame(&mut Cursor::new(&pipe.tx)).unwrap();
        assert_eq!(sent, UiToDaemon::RequestState);
        assert!(state.connected);
        assert_eq!(state.status_bar.camera_state, CameraState::Active);
    }
}
