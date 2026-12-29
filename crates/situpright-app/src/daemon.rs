//! Resident daemon orchestrator.
//!
//! Coordinates:
//! - Single-instance lock (`SingleInstanceGuard`)
//! - Atomic TOML config loading & mtime-based hot-reload
//! - Camera capture thread feeding a size-1 drop-oldest `LatestFrameSlot`
//! - Low-priority `VisionWorker` emitting compact landmarks (zero disk writes)
//! - Pure `MonitorStateMachine`, `PostureScorer`, `CalibrationSession`, and lighting evaluation
//! - System tray (`WindowsTray` / `LinuxTray`)
//! - Click-through top-center overlay pill (`create_default_overlay`, destroyed when hidden)
//! - On-demand audio cues (`play_cue_async`)
//! - Power/session lock watcher (`PowerWatcher`)
//! - IPC server (`IpcServer`) serving the ephemeral `situpright --ui` subprocess

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use situpright_capture::{CaptureError, FrameSource};
use situpright_core::calibration::{CalibrationSession, CalibrationStatus, WARMUP_DISCARD_FRAMES};
use situpright_core::config::{
    default_config_path, load_config, save_config_atomic, BaselineFingerprint, ConfigV1,
    LightingBaseline,
};
use situpright_core::geometry::{PoseFrame, PostureScorer, FEATURE_FORMULA_VERSION};
use situpright_core::ipc::{
    DaemonStateSnapshot, DaemonToUi, LightingSnapshotDto, PosePreviewDto, UiToDaemon,
};
use situpright_core::lighting::LightingMetrics;
use situpright_core::state::{
    AlertKind, CameraState, MonitorStateMachine, PostureState, TickInput, YieldBackoff,
};
use situpright_platform::audio::{play_cue_async, AudioCue};
use situpright_platform::ipc::{default_endpoint, IpcServer, IpcStream};
use situpright_platform::overlay::{create_default_overlay, OverlayKind, OverlayMessage, OverlaySurface};
use situpright_platform::power::{PowerEvent, PowerWatcher};
use situpright_platform::single_instance::SingleInstanceGuard;
use situpright_platform::TrayCommand;
use situpright_vision::{
    LatestFrameSlot, StubPoseEstimator, VisionSample, VisionWorker, VisionWorkerConfig,
};
use thiserror::Error;

use crate::cli::CliArgs;

const MAIN_TICK_INTERVAL: Duration = Duration::from_millis(250);
const CONFIG_POLL_INTERVAL: Duration = Duration::from_secs(2);
const DEFAULT_OVERLAY_DURATION: Duration = Duration::from_secs(4);
const MODEL_ID: &str = "movenet-lightning";
const MODEL_VERSION: &str = "1";

#[derive(Debug, Error)]
pub enum DaemonError {
    #[error("another SitUpright instance is already running")]
    AlreadyRunning,
    #[error("single-instance lock error: {0}")]
    SingleInstance(String),
    #[error("IPC server error: {0}")]
    Ipc(String),
    #[error("vision worker error: {0}")]
    Vision(String),
}

enum InternalEvent {
    Tray(TrayCommand),
    Power(PowerEvent),
    Ui {
        cmd: UiToDaemon,
        reply: Sender<DaemonToUi>,
    },
}

#[derive(Clone)]
struct SharedRuntimeSnapshot {
    camera_state: CameraState,
    posture_state: PostureState,
    paused: bool,
    config: ConfigV1,
    active_baseline: Option<String>,
    stale_baselines: Vec<String>,
    stand_up_remaining_secs: f32,
    slouch_acc_secs: f32,
    lighting: Option<LightingSnapshotDto>,
    pose_preview: Option<PosePreviewDto>,
}

/// Runs the resident SitUpright daemon until `Quit` is requested.
pub fn run_daemon(args: &CliArgs) -> Result<(), DaemonError> {
    let _guard = SingleInstanceGuard::acquire_default().map_err(|err| {
        if matches!(
            err,
            situpright_platform::single_instance::SingleInstanceError::AlreadyRunning
        ) {
            DaemonError::AlreadyRunning
        } else {
            DaemonError::SingleInstance(err.to_string())
        }
    })?;

    let config_path = Some(default_config_path());
    let (mut config, mut config_mtime) = load_initial_config(config_path.as_ref());

    let running = Arc::new(AtomicBool::new(true));
    let (event_tx, event_rx) = mpsc::channel::<InternalEvent>();

    // Start system tray
    let tray = start_platform_tray(&config, event_tx.clone());

    // Start power/session lock watcher
    let (power_tx, power_rx) = mpsc::channel::<PowerEvent>();
    let mut power_watcher = PowerWatcher::start(power_tx).ok();
    let power_fwd_tx = event_tx.clone();
    let power_fwd_running = running.clone();
    let power_fwd = thread::Builder::new()
        .name("situpright-power-fwd".into())
        .spawn(move || {
            while power_fwd_running.load(Ordering::Relaxed) {
                match power_rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(ev) => {
                        if power_fwd_tx.send(InternalEvent::Power(ev)).is_err() {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        })
        .ok();

    // Overlay pill (created lazily & destroyed completely when hidden)
    let mut overlay: Box<dyn OverlaySurface> = create_default_overlay();
    let mut overlay_hide_at: Option<Instant> = None;

    // Shared size-1 latest-frame slot (drop-oldest, zeroized on clear/release)
    let slot = LatestFrameSlot::new();

    // Capture thread state
    let camera_state_shared = Arc::new(Mutex::new(CameraState::Uninitialized));
    let camera_paused = Arc::new(AtomicBool::new(false));
    let camera_suspended = Arc::new(AtomicBool::new(false));
    let camera_call_active = Arc::new(AtomicBool::new(false));
    let camera_device_id = Arc::new(Mutex::new("default".to_string()));
    let frame_aspect_ratio = Arc::new(Mutex::new(16.0_f32 / 9.0_f32));

    let capture_thread = spawn_capture_thread(
        slot.clone(),
        running.clone(),
        camera_paused.clone(),
        camera_suspended.clone(),
        camera_call_active.clone(),
        camera_state_shared.clone(),
        camera_device_id.clone(),
        frame_aspect_ratio.clone(),
    );

    // Vision worker (low-priority background thread)
    let estimator = Box::new(StubPoseEstimator::upright());
    let worker_cfg = VisionWorkerConfig {
        sample_interval_ms: config.sample_interval_ms.max(250),
        lighting_baseline: config.lighting_baseline.clone(),
    };
    let (mut vision_worker, vision_rx) = VisionWorker::spawn(slot.clone(), estimator, worker_cfg);

    // IPC server serving ephemeral `situpright --ui` subprocesses
    let ipc_endpoint = default_endpoint();
    let ipc_thread = spawn_ipc_server(&ipc_endpoint, running.clone(), event_tx.clone());

    // Core state machine & trackers
    let mut state_machine = MonitorStateMachine::from_config(&config);
    let mut scorer = PostureScorer::new(config.thresholds.clone());
    let mut calibration: Option<CalibrationSession> = None;
    let mut pending_lighting_calibration = false;

    let mut paused = false;
    let mut suspended_or_locked = false;
    let mut last_pose: Option<PoseFrame> = None;
    let mut last_lighting: Option<LightingMetrics> = None;
    let mut last_tick = Instant::now();
    let mut last_config_poll = Instant::now();

    if args.calibrate {
        let fp = current_fingerprint(&camera_device_id, &frame_aspect_ratio);
        calibration = Some(CalibrationSession::new("Default", fp, config.flip_x));
    }

    tracing::info!(
        minimized = args.minimized,
        calibrate = args.calibrate,
        ipc = %ipc_endpoint,
        overlay = overlay.backend_name(),
        "SitUpright daemon started"
    );

    while running.load(Ordering::Relaxed) {
        // 1. Drain vision worker samples
        drain_vision_samples(
            &vision_rx,
            &mut last_pose,
            &mut last_lighting,
            &mut calibration,
            &mut pending_lighting_calibration,
            &mut config,
            config_path.as_ref(),
            &mut state_machine,
        );

        // 2. Drain tray, power, and IPC events
        let mut should_quit = false;
        while let Ok(ev) = event_rx.try_recv() {
            match ev {
                InternalEvent::Tray(cmd) => {
                    match cmd {
                        TrayCommand::PauseResume => {
                            paused = !paused;
                            camera_paused.store(paused, Ordering::Relaxed);
                            if paused {
                                slot.clear();
                            }
                            update_platform_tray(&tray, &config, paused);
                        }
                        TrayCommand::Snooze => {
                            state_machine.snooze_stand_up();
                        }
                        TrayCommand::SwitchBaseline(name) => {
                            if config.baselines.iter().any(|b| b.name == name) {
                                config.active_baseline = Some(name);
                                scorer.reset();
                                persist_config(config_path.as_ref(), &config, &mut config_mtime);
                                update_platform_tray(&tray, &config, paused);
                            }
                        }
                        TrayCommand::AddBaseline => {
                            let fp = current_fingerprint(&camera_device_id, &frame_aspect_ratio);
                            calibration = Some(CalibrationSession::new(
                                next_baseline_name(&config),
                                fp,
                                config.flip_x,
                            ));
                        }
                        TrayCommand::CalibrateLighting => {
                            pending_lighting_calibration = true;
                        }
                        TrayCommand::ResetStandUpTimer => {
                            state_machine.reset_stand_up_timer();
                        }
                        TrayCommand::OpenSettings => {
                            spawn_ui_subprocess();
                        }
                        TrayCommand::OpenConfig => {
                            if let Some(ref p) = config_path {
                                tracing::info!(path = %p.display(), "open config requested");
                            }
                        }
                        TrayCommand::Quit => {
                            should_quit = true;
                        }
                    }
                }
                InternalEvent::Power(ev) => match ev {
                    PowerEvent::Suspending | PowerEvent::SessionLocked => {
                        suspended_or_locked = true;
                        camera_suspended.store(true, Ordering::Relaxed);
                        slot.clear();
                        overlay.hide();
                        overlay_hide_at = None;
                    }
                    PowerEvent::Resumed | PowerEvent::SessionUnlocked => {
                        suspended_or_locked = false;
                        camera_suspended.store(false, Ordering::Relaxed);
                    }
                },
                InternalEvent::Ui { cmd, reply } => {
                    let cam_state = *camera_state_shared.lock().unwrap_or_else(|e| e.into_inner());
                    let snapshot = SharedRuntimeSnapshot {
                        camera_state: cam_state,
                        posture_state: state_machine.posture_state(),
                        paused,
                        config: config.clone(),
                        active_baseline: config.active_baseline.clone(),
                        stale_baselines: compute_stale_baselines(
                            &config,
                            &camera_device_id,
                            &frame_aspect_ratio,
                        ),
                        stand_up_remaining_secs: state_machine.stand_up_remaining_secs(),
                        slouch_acc_secs: state_machine.slouch_acc_secs(),
                        lighting: last_lighting.map(Into::into),
                        pose_preview: last_pose.as_ref().map(Into::into),
                    };
                    let resp = handle_ui_command(
                        cmd,
                        &mut config,
                        config_path.as_ref(),
                        &mut config_mtime,
                        &mut paused,
                        &camera_paused,
                        &slot,
                        &mut state_machine,
                        &mut scorer,
                        &mut calibration,
                        &camera_device_id,
                        &frame_aspect_ratio,
                        &mut pending_lighting_calibration,
                        &tray,
                        &mut should_quit,
                        &snapshot,
                    );
                    let _ = reply.send(resp);
                }
            }
        }

        if should_quit {
            running.store(false, Ordering::Relaxed);
            break;
        }

        // 3. Config hot-reload check
        if last_config_poll.elapsed() >= CONFIG_POLL_INTERVAL {
            last_config_poll = Instant::now();
            if let Some(ref path) = config_path {
                if let Ok(meta) = std::fs::metadata(path) {
                    let mtime = meta.modified().ok();
                    if mtime.is_some() && mtime != config_mtime {
                        if let Ok(loaded) = load_config(path) {
                            config = loaded.config;
                            config_mtime = mtime;
                            scorer = PostureScorer::new(config.thresholds.clone());
                            state_machine.apply_config(&config);
                            update_platform_tray(&tray, &config, paused);
                            tracing::info!(path = %path.display(), "reloaded config.toml");
                        }
                    }
                }
            }
        }

        // 4. Advance posture/lighting/timer state machine
        let now = Instant::now();
        let dt_secs = now.duration_since(last_tick).as_secs_f32().min(2.0);
        last_tick = now;

        let camera_state = if paused {
            CameraState::DisabledByUser
        } else {
            *camera_state_shared.lock().unwrap_or_else(|e| e.into_inner())
        };

        let is_occluded = last_lighting.map_or(false, |l| l.is_occluded);
        let effective_camera_state = if is_occluded && camera_state.is_active() {
            CameraState::Occluded
        } else {
            camera_state
        };

        let is_slouching = match (&last_pose, config.current_baseline()) {
            (Some(pose), Some(baseline)) => {
                let fp = current_fingerprint(&camera_device_id, &frame_aspect_ratio);
                if baseline.fingerprint.is_compatible_with(&fp) {
                    let assessment = scorer.evaluate(pose, &baseline.feature_means, config.flip_x);
                    assessment.is_slouching
                } else {
                    false
                }
            }
            _ => false,
        };

        let tick_out = state_machine.tick(TickInput {
            dt_secs,
            camera_state: effective_camera_state,
            person_present: last_pose.is_some() && effective_camera_state.is_active(),
            is_slouching,
            is_dark: last_lighting.map_or(false, |l| l.is_dark),
            is_call_active: camera_call_active.load(Ordering::Relaxed),
            is_suspended_or_locked: suspended_or_locked,
        });

        // 5. Emit alert (overlay pill + optional on-demand audio cue)
        if let Some(alert) = tick_out.alert {
            let (title, kind, cue) = match alert.kind {
                AlertKind::StandUp => ("Time to stand up", OverlayKind::StandUp, AudioCue::StandUp),
                AlertKind::PostureSlouch => (
                    "Sit upright",
                    OverlayKind::Posture,
                    AudioCue::SitStraight,
                ),
                AlertKind::DarkRoom => ("Room is dark", OverlayKind::DarkRoom, AudioCue::RoomDark),
            };
            let msg = OverlayMessage::new(title, kind, DEFAULT_OVERLAY_DURATION)
                .with_subtitle(alert.reason);
            if let Err(err) = overlay.show(&msg) {
                tracing::debug!(error = %err, "overlay show failed");
            } else {
                overlay_hide_at = Some(Instant::now() + DEFAULT_OVERLAY_DURATION);
            }
            if config.audio_enabled && !alert.silent {
                play_cue_async(cue);
            }
        }

        // 6. Auto-hide overlay pill to destroy surface & reclaim RAM
        if let Some(deadline) = overlay_hide_at {
            if Instant::now() >= deadline {
                overlay.hide();
                overlay_hide_at = None;
            }
        }

        thread::sleep(MAIN_TICK_INTERVAL);
    }

    // Clean shutdown: destroy overlay, stop workers, release camera & zeroize buffers
    overlay.hide();
    running.store(false, Ordering::Relaxed);
    vision_worker.stop();
    slot.clear();
    if let Some(mut pw) = power_watcher.take() {
        pw.stop();
    }
    if let Some(handle) = power_fwd {
        let _ = handle.join();
    }
    if let Some(handle) = capture_thread {
        let _ = handle.join();
    }
    if let Some(handle) = ipc_thread {
        let _ = handle.join();
    }
    stop_platform_tray(tray);

    tracing::info!("SitUpright daemon shut down cleanly");
    Ok(())
}

fn load_initial_config(path: Option<&PathBuf>) -> (ConfigV1, Option<SystemTime>) {
    let Some(path) = path else {
        return (ConfigV1::default(), None);
    };
    if !path.exists() {
        return (ConfigV1::default(), None);
    }
    match load_config(path) {
        Ok(loaded) => {
            let mtime = std::fs::metadata(path).ok().and_then(|m| m.modified().ok());
            if let Some(old_ver) = loaded.migrated_from {
                tracing::info!(from = old_ver, path = %path.display(), "migrated config schema");
            }
            (loaded.config, mtime)
        }
        Err(err) => {
            tracing::warn!(error = %err, path = %path.display(), "using default config without overwriting user file");
            (ConfigV1::default(), None)
        }
    }
}

fn persist_config(path: Option<&PathBuf>, config: &ConfigV1, mtime: &mut Option<SystemTime>) {
    if let Some(path) = path {
        match save_config_atomic(path, config) {
            Ok(()) => {
                *mtime = std::fs::metadata(path).ok().and_then(|m| m.modified().ok());
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to persist config.toml");
            }
        }
    }
}

fn current_fingerprint(device_id: &Mutex<String>, aspect: &Mutex<f32>) -> BaselineFingerprint {
    let cam_id = device_id
        .lock()
        .map(|g| g.clone())
        .unwrap_or_else(|_| "default".into());
    let ar = aspect.lock().map(|g| *g).unwrap_or(16.0 / 9.0);
    BaselineFingerprint {
        model_id: MODEL_ID.into(),
        model_version: MODEL_VERSION.into(),
        feature_formula_version: FEATURE_FORMULA_VERSION,
        camera_device_id: cam_id,
        aspect_ratio: ar,
    }
}

fn compute_stale_baselines(
    config: &ConfigV1,
    device_id: &Mutex<String>,
    aspect: &Mutex<f32>,
) -> Vec<String> {
    let fp = current_fingerprint(device_id, aspect);
    config
        .baselines
        .iter()
        .filter(|b| !b.fingerprint.is_compatible_with(&fp))
        .map(|b| b.name.clone())
        .collect()
}

fn next_baseline_name(config: &ConfigV1) -> String {
    let idx = config.baselines.len() + 1;
    format!("Baseline {idx}")
}

fn drain_vision_samples(
    vision_rx: &Receiver<VisionSample>,
    last_pose: &mut Option<PoseFrame>,
    last_lighting: &mut Option<LightingMetrics>,
    calibration: &mut Option<CalibrationSession>,
    pending_lighting_cal: &mut bool,
    config: &mut ConfigV1,
    config_path: Option<&PathBuf>,
    state_machine: &mut MonitorStateMachine,
) {
    loop {
        match vision_rx.try_recv() {
            Ok(sample) => {
                let metrics = sample.lighting;
                *last_lighting = Some(metrics);

                if *pending_lighting_cal {
                    *pending_lighting_cal = false;
                    let lighting_ref = config.lighting_baseline.clone().unwrap_or_default();
                    config.lighting_baseline = Some(LightingBaseline {
                        face_luma: metrics.face_luma,
                        background_luma: metrics.background_luma,
                        dark_threshold: (metrics.background_luma * 0.45).clamp(0.05, 0.35),
                        ..lighting_ref
                    });
                    let mut mtime = None;
                    persist_config(config_path, config, &mut mtime);
                }

                if let Some(ref pose) = sample.pose {
                    if let Some(mut session) = calibration.take() {
                        let dt = (config.sample_interval_ms as f32 / 1000.0).max(0.25);
                        match session.push_frame(pose, dt) {
                            CalibrationStatus::Ready(profile) => {
                                let profile_name = profile.name.clone();
                                config.baselines.retain(|b| b.name != profile_name);
                                config.baselines.push(profile);
                                config.active_baseline = Some(profile_name);
                                state_machine.apply_config(config);
                                let mut mtime = None;
                                persist_config(config_path, config, &mut mtime);
                            }
                            CalibrationStatus::RejectedTooMuchMovement { max_mad_ratio, limit } => {
                                tracing::warn!(max_mad_ratio, limit, "baseline calibration rejected: too much movement");
                            }
                            CalibrationStatus::RejectedInsufficientFrames { collected, required } => {
                                tracing::warn!(collected, required, "baseline calibration rejected: insufficient frames");
                            }
                            CalibrationStatus::Collecting { .. } => {
                                *calibration = Some(session);
                            }
                        }
                    }
                }

                *last_pose = sample.pose;
            }
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => break,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_ui_command(
    cmd: UiToDaemon,
    config: &mut ConfigV1,
    config_path: Option<&PathBuf>,
    config_mtime: &mut Option<SystemTime>,
    paused: &mut bool,
    camera_paused: &AtomicBool,
    slot: &LatestFrameSlot,
    state_machine: &mut MonitorStateMachine,
    scorer: &mut PostureScorer,
    calibration: &mut Option<CalibrationSession>,
    camera_device_id: &Mutex<String>,
    frame_aspect_ratio: &Mutex<f32>,
    pending_lighting_cal: &mut bool,
    tray: &Option<PlatformTray>,
    should_quit: &mut bool,
    snapshot: &SharedRuntimeSnapshot,
) -> DaemonToUi {
    match cmd {
        UiToDaemon::RequestState => DaemonToUi::StateSnapshot(DaemonStateSnapshot {
            camera_state: snapshot.camera_state,
            posture_state: snapshot.posture_state,
            paused: snapshot.paused,
            active_baseline: snapshot.active_baseline.clone(),
            stale_baselines: snapshot.stale_baselines.clone(),
            stand_up_remaining_secs: snapshot.stand_up_remaining_secs,
            slouch_acc_secs: snapshot.slouch_acc_secs,
            config: snapshot.config.clone(),
            lighting: snapshot.lighting,
            pose_preview: snapshot.pose_preview,
        }),
        UiToDaemon::SaveConfig(new_cfg) => {
            *config = new_cfg;
            *scorer = PostureScorer::new(config.thresholds.clone());
            state_machine.apply_config(config);
            persist_config(config_path, config, config_mtime);
            update_platform_tray(tray, config, *paused);
            DaemonToUi::ConfigSaved
        }
        UiToDaemon::StartCalibration { name } => {
            let fp = current_fingerprint(camera_device_id, frame_aspect_ratio);
            *calibration = Some(CalibrationSession::new(name, fp, config.flip_x));
            DaemonToUi::Ack
        }
        UiToDaemon::AbortCalibration => {
            *calibration = None;
            DaemonToUi::Ack
        }
        UiToDaemon::SwitchBaseline { name } => {
            if config.baselines.iter().any(|b| b.name == name) {
                config.active_baseline = Some(name);
                scorer.reset();
                persist_config(config_path, config, config_mtime);
                update_platform_tray(tray, config, *paused);
                DaemonToUi::Ack
            } else {
                DaemonToUi::Error {
                    message: format!("unknown baseline: {name}"),
                }
            }
        }
        UiToDaemon::DeleteBaseline { name } => {
            config.baselines.retain(|b| b.name != name);
            if config.active_baseline.as_deref() == Some(name.as_str()) {
                config.active_baseline = config.baselines.first().map(|b| b.name.clone());
            }
            persist_config(config_path, config, config_mtime);
            update_platform_tray(tray, config, *paused);
            DaemonToUi::Ack
        }
        UiToDaemon::CalibrateLighting => {
            *pending_lighting_cal = true;
            DaemonToUi::Ack
        }
        UiToDaemon::ResetTimer => {
            state_machine.reset_stand_up_timer();
            DaemonToUi::Ack
        }
        UiToDaemon::Snooze => {
            state_machine.snooze_stand_up();
            DaemonToUi::Ack
        }
        UiToDaemon::PauseToggle => {
            *paused = !*paused;
            camera_paused.store(*paused, Ordering::Relaxed);
            if *paused {
                slot.clear();
            }
            update_platform_tray(tray, config, *paused);
            DaemonToUi::Ack
        }
        UiToDaemon::QuitDaemon => {
            *should_quit = true;
            DaemonToUi::Ack
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_capture_thread(
    slot: LatestFrameSlot,
    running: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    suspended: Arc<AtomicBool>,
    call_active: Arc<AtomicBool>,
    camera_state: Arc<Mutex<CameraState>>,
    device_id_out: Arc<Mutex<String>>,
    aspect_out: Arc<Mutex<f32>>,
) -> Option<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("situpright-capture".into())
        .spawn(move || {
            let mut source = create_platform_camera();
            let mut buffer = situpright_capture::FrameBuffer::empty();
            let mut backoff = YieldBackoff::new();
            let mut warmup_left: u32 = 0;

            while running.load(Ordering::Relaxed) {
                if paused.load(Ordering::Relaxed) || suspended.load(Ordering::Relaxed) {
                    if source.is_open() {
                        source.close();
                        buffer.zeroize();
                        slot.clear();
                    }
                    set_cam_state(&camera_state, CameraState::DisabledByUser);
                    thread::sleep(Duration::from_millis(200));
                    continue;
                }

                let other_app = source.is_other_app_using_camera();
                call_active.store(other_app, Ordering::Relaxed);

                if !source.is_open() {
                    set_cam_state(&camera_state, CameraState::Opening);
                    let dev_id = source
                        .list_devices()
                        .ok()
                        .and_then(|d| d.into_iter().next().map(|x| x.id));
                    match source.open(dev_id.as_deref()) {
                        Ok(dev) => {
                            if let Ok(mut g) = device_id_out.lock() {
                                *g = dev.id;
                            }
                            backoff.reset();
                            warmup_left = WARMUP_DISCARD_FRAMES as u32;
                            set_cam_state(&camera_state, CameraState::WarmingUp);
                        }
                        Err(CaptureError::Busy) => {
                            buffer.zeroize();
                            slot.clear();
                            set_cam_state(&camera_state, CameraState::Yielded);
                            let delay = backoff.next_delay_secs();
                            thread::sleep(Duration::from_secs(delay));
                        }
                        Err(CaptureError::NoCamera | CaptureError::Disconnected) => {
                            buffer.zeroize();
                            slot.clear();
                            set_cam_state(&camera_state, CameraState::Disconnected);
                            thread::sleep(Duration::from_secs(backoff.next_delay_secs()));
                        }
                        Err(_) => {
                            buffer.zeroize();
                            slot.clear();
                            set_cam_state(&camera_state, CameraState::Error);
                            thread::sleep(Duration::from_secs(backoff.next_delay_secs()));
                        }
                    }
                    continue;
                }

                match source.read_frame(&mut buffer) {
                    Ok(()) => {
                        if buffer.height() > 0 {
                            if let Ok(mut g) = aspect_out.lock() {
                                *g = buffer.width() as f32 / buffer.height() as f32;
                            }
                        }
                        if warmup_left > 0 {
                            warmup_left -= 1;
                            set_cam_state(&camera_state, CameraState::WarmingUp);
                        } else {
                            set_cam_state(&camera_state, CameraState::Active);
                            slot.try_publish(&buffer);
                        }
                        thread::sleep(Duration::from_millis(120));
                    }
                    Err(CaptureError::Busy) => {
                        source.close();
                        buffer.zeroize();
                        slot.clear();
                        set_cam_state(&camera_state, CameraState::Yielded);
                        thread::sleep(Duration::from_secs(backoff.next_delay_secs()));
                    }
                    Err(CaptureError::Disconnected) => {
                        source.close();
                        buffer.zeroize();
                        slot.clear();
                        set_cam_state(&camera_state, CameraState::Disconnected);
                        thread::sleep(Duration::from_secs(backoff.next_delay_secs()));
                    }
                    Err(_) => {
                        set_cam_state(&camera_state, CameraState::Error);
                        thread::sleep(Duration::from_millis(500));
                    }
                }
            }

            // Ensure hardware handle and frame buffer are released & zeroized on exit.
            source.close();
            buffer.zeroize();
            slot.clear();
        })
        .ok()
}

fn set_cam_state(slot: &Mutex<CameraState>, state: CameraState) {
    if let Ok(mut g) = slot.lock() {
        *g = state;
    }
}

fn create_platform_camera() -> Box<dyn FrameSource> {
    #[cfg(target_os = "windows")]
    {
        Box::new(situpright_capture::windows::WindowsFrameSource::new(
            situpright_capture::windows::WindowsCaptureConfig::default(),
        ))
    }
    #[cfg(target_os = "linux")]
    {
        let pw = situpright_capture::linux_pipewire::PipeWireFrameSource::new(
            situpright_capture::linux_pipewire::PipeWireConfig::default(),
        );
        if pw.list_devices().map_or(false, |d| !d.is_empty()) {
            Box::new(pw)
        } else {
            Box::new(situpright_capture::linux_v4l2::V4l2FrameSource::new(
                situpright_capture::linux_v4l2::V4l2Config::default(),
            ))
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        Box::new(situpright_capture::MockFrameSource::default())
    }
}

fn spawn_ipc_server(
    endpoint: &str,
    running: Arc<AtomicBool>,
    event_tx: Sender<InternalEvent>,
) -> Option<thread::JoinHandle<()>> {
    let endpoint = endpoint.to_string();
    thread::Builder::new()
        .name("situpright-ipc".into())
        .spawn(move || {
            let server = match IpcServer::bind(&endpoint) {
                Ok(s) => s,
                Err(err) => {
                    tracing::warn!(error = %err, endpoint = %endpoint, "IPC server bind failed");
                    return;
                }
            };
            while running.load(Ordering::Relaxed) {
                match server.accept() {
                    Ok(stream) => {
                        handle_ipc_client(stream, &running, &event_tx);
                    }
                    Err(err) => {
                        tracing::debug!(error = %err, "IPC accept error");
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        })
        .ok()
}

fn handle_ipc_client(
    mut stream: IpcStream,
    running: &AtomicBool,
    event_tx: &Sender<InternalEvent>,
) {
    while running.load(Ordering::Relaxed) {
        let Ok(cmd) = stream.recv_ui_msg() else {
            break;
        };
        let (reply_tx, reply_rx) = mpsc::channel();
        if event_tx
            .send(InternalEvent::Ui {
                cmd,
                reply: reply_tx,
            })
            .is_err()
        {
            break;
        }
        let Ok(reply) = reply_rx.recv_timeout(Duration::from_secs(2)) else {
            break;
        };
        if stream.send_daemon_msg(&reply).is_err() {
            break;
        }
    }
}

fn spawn_ui_subprocess() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).arg("--ui").spawn();
    }
}

#[cfg(target_os = "windows")]
type PlatformTray = situpright_platform::tray_win::WindowsTray;
#[cfg(target_os = "linux")]
type PlatformTray = situpright_platform::tray_linux::LinuxTray;
#[cfg(not(any(target_os = "windows", target_os = "linux")))]
type PlatformTray = ();

fn start_platform_tray(config: &ConfigV1, event_tx: Sender<InternalEvent>) -> Option<PlatformTray> {
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    {
        let (tx, rx) = mpsc::channel::<TrayCommand>();
        thread::Builder::new()
            .name("situpright-tray-fwd".into())
            .spawn(move || {
                while let Ok(cmd) = rx.recv() {
                    if event_tx.send(InternalEvent::Tray(cmd)).is_err() {
                        break;
                    }
                }
            })
            .ok();

        #[cfg(target_os = "windows")]
        {
            let state = situpright_platform::tray_win::TrayState {
                paused: false,
                baselines: config.baselines.iter().map(|b| b.name.clone()).collect(),
                active_baseline: config.active_baseline.clone(),
            };
            situpright_platform::tray_win::WindowsTray::start(state, tx).ok()
        }
        #[cfg(target_os = "linux")]
        {
            let state = situpright_platform::tray_linux::TrayState {
                paused: false,
                baselines: config.baselines.iter().map(|b| b.name.clone()).collect(),
                active_baseline: config.active_baseline.clone(),
            };
            situpright_platform::tray_linux::LinuxTray::start(state, tx).ok()
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = (config, event_tx);
        None
    }
}

fn update_platform_tray(tray: &Option<PlatformTray>, config: &ConfigV1, paused: bool) {
    #[cfg(target_os = "windows")]
    if let Some(ref t) = tray {
        t.update_state(situpright_platform::tray_win::TrayState {
            paused,
            baselines: config.baselines.iter().map(|b| b.name.clone()).collect(),
            active_baseline: config.active_baseline.clone(),
        });
    }
    #[cfg(target_os = "linux")]
    if let Some(ref t) = tray {
        t.update_state(situpright_platform::tray_linux::TrayState {
            paused,
            baselines: config.baselines.iter().map(|b| b.name.clone()).collect(),
            active_baseline: config.active_baseline.clone(),
        });
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    let _ = (tray, config, paused);
}

fn stop_platform_tray(mut tray: Option<PlatformTray>) {
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    if let Some(ref mut t) = tray {
        t.stop();
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    let _ = &mut tray;
}
