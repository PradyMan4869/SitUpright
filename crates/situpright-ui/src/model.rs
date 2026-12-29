//! Headless state model for the ephemeral SitUpright settings & calibration UI.
//!
//! This module contains zero OS, windowing, or camera dependencies so all UI
//! logic (validation, baseline status classification, skeleton canvas projection,
//! lighting indicators, status bar formatting, and IPC command generation) is
//! thoroughly unit-testable without launching a GPU/GL context.

use std::fmt;

use situpright_core::config::ConfigV1;
use situpright_core::geometry::MIN_LANDMARK_CONF;
use situpright_core::ipc::{
    DaemonStateSnapshot, DaemonToUi, LandmarkDto, LightingSnapshotDto, PosePreviewDto, UiToDaemon,
};
use situpright_core::state::{CameraState, PostureState};

/// Preset baseline names surfaced as quick-add buttons in the Baselines tab.
pub const BASELINE_PRESETS: [&str; 3] = ["Desk Upright", "Laptop Reclined", "Leg Up"];

/// Active tab in the ephemeral settings & calibration window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UiTab {
    #[default]
    Settings,
    Baselines,
    Lighting,
}

impl UiTab {
    pub const ALL: [UiTab; 3] = [UiTab::Settings, UiTab::Baselines, UiTab::Lighting];

    pub fn label(self) -> &'static str {
        match self {
            UiTab::Settings => "Settings",
            UiTab::Baselines => "Baselines",
            UiTab::Lighting => "Lighting",
        }
    }
}

/// Editable draft of persisted configuration fields shown in the Settings tab.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsDraft {
    pub debounce_secs: f32,
    pub cooldown_secs: f32,
    pub dark_debounce_secs: f32,
    pub dark_cooldown_secs: f32,
    pub stand_up_minutes: u32,
    pub away_reset_secs: f32,
    pub sample_interval_ms: u64,
    pub flip_x: bool,
    pub audio_enabled: bool,
    pub dirty: bool,
}

impl Default for SettingsDraft {
    fn default() -> Self {
        Self::from_config(&ConfigV1::default())
    }
}

impl SettingsDraft {
    pub fn from_config(cfg: &ConfigV1) -> Self {
        Self {
            debounce_secs: cfg.debounce_secs,
            cooldown_secs: cfg.cooldown_secs,
            dark_debounce_secs: cfg.dark_debounce_secs,
            dark_cooldown_secs: cfg.dark_cooldown_secs,
            stand_up_minutes: cfg.stand_up_minutes,
            away_reset_secs: cfg.away_reset_secs,
            sample_interval_ms: cfg.sample_interval_ms,
            flip_x: cfg.flip_x,
            audio_enabled: cfg.audio_enabled,
            dirty: false,
        }
    }

    /// Applies the draft fields back onto a cloned `ConfigV1`, preserving
    /// baselines, active baseline, lighting baseline, and posture thresholds.
    pub fn apply_to(&self, base: &ConfigV1) -> Result<ConfigV1, String> {
        self.validate()?;
        let mut updated = base.clone();
        updated.debounce_secs = self.debounce_secs;
        updated.cooldown_secs = self.cooldown_secs;
        updated.dark_debounce_secs = self.dark_debounce_secs;
        updated.dark_cooldown_secs = self.dark_cooldown_secs;
        updated.stand_up_minutes = self.stand_up_minutes;
        updated.away_reset_secs = self.away_reset_secs;
        updated.sample_interval_ms = self.sample_interval_ms;
        updated.flip_x = self.flip_x;
        updated.audio_enabled = self.audio_enabled;
        Ok(updated)
    }

    /// Validates draft field bounds before emitting `UiToDaemon::SaveConfig`.
    pub fn validate(&self) -> Result<(), String> {
        if !self.debounce_secs.is_finite() || self.debounce_secs < 1.0 || self.debounce_secs > 120.0
        {
            return Err("debounce_secs must be between 1 and 120 seconds".into());
        }
        if !self.cooldown_secs.is_finite() || self.cooldown_secs < 5.0 || self.cooldown_secs > 3600.0
        {
            return Err("cooldown_secs must be between 5 and 3600 seconds".into());
        }
        if !self.dark_debounce_secs.is_finite()
            || self.dark_debounce_secs < 1.0
            || self.dark_debounce_secs > 300.0
        {
            return Err("dark_debounce_secs must be between 1 and 300 seconds".into());
        }
        if !self.dark_cooldown_secs.is_finite()
            || self.dark_cooldown_secs < 10.0
            || self.dark_cooldown_secs > 7200.0
        {
            return Err("dark_cooldown_secs must be between 10 and 7200 seconds".into());
        }
        if self.stand_up_minutes < 1 || self.stand_up_minutes > 240 {
            return Err("stand_up_minutes must be between 1 and 240".into());
        }
        if !self.away_reset_secs.is_finite()
            || self.away_reset_secs < 5.0
            || self.away_reset_secs > 600.0
        {
            return Err("away_reset_secs must be between 5 and 600 seconds".into());
        }
        if self.sample_interval_ms < 250 || self.sample_interval_ms > 5000 {
            return Err("sample_interval_ms must be between 250 and 5000 ms".into());
        }
        Ok(())
    }

    pub fn set_debounce_secs(&mut self, value: f32) {
        self.debounce_secs = value;
        self.dirty = true;
    }

    pub fn set_cooldown_secs(&mut self, value: f32) {
        self.cooldown_secs = value;
        self.dirty = true;
    }

    pub fn set_dark_debounce_secs(&mut self, value: f32) {
        self.dark_debounce_secs = value;
        self.dirty = true;
    }

    pub fn set_dark_cooldown_secs(&mut self, value: f32) {
        self.dark_cooldown_secs = value;
        self.dirty = true;
    }

    pub fn set_stand_up_minutes(&mut self, value: u32) {
        self.stand_up_minutes = value;
        self.dirty = true;
    }

    pub fn set_away_reset_secs(&mut self, value: f32) {
        self.away_reset_secs = value;
        self.dirty = true;
    }

    pub fn set_sample_interval_ms(&mut self, value: u64) {
        self.sample_interval_ms = value;
        self.dirty = true;
    }

    pub fn set_flip_x(&mut self, value: bool) {
        self.flip_x = value;
        self.dirty = true;
    }

    pub fn set_audio_enabled(&mut self, value: bool) {
        self.audio_enabled = value;
        self.dirty = true;
    }
}

/// Fingerprint validity status for a saved baseline row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaselineValidity {
    Active,
    ActiveStale,
    Valid,
    Stale,
}

impl BaselineValidity {
    pub fn label(self) -> &'static str {
        match self {
            BaselineValidity::Active => "Active",
            BaselineValidity::ActiveStale => "Active (Stale)",
            BaselineValidity::Valid => "Valid",
            BaselineValidity::Stale => "Stale",
        }
    }

    pub fn is_stale(self) -> bool {
        matches!(self, BaselineValidity::Stale | BaselineValidity::ActiveStale)
    }
}

/// Display row in the Baselines tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselineRow {
    pub name: String,
    pub validity: BaselineValidity,
    pub created_at: String,
}

/// In-memory calibration progress state displayed in the Baselines tab.
#[derive(Debug, Clone, PartialEq)]
pub struct CalibrationBanner {
    pub name: String,
    pub collected: usize,
    pub required: usize,
    pub elapsed_secs: f32,
}

impl CalibrationBanner {
    pub fn progress_ratio(&self) -> f32 {
        if self.required == 0 {
            return 0.0;
        }
        (self.collected as f32 / self.required as f32).clamp(0.0, 1.0)
    }
}

/// A 2D canvas point projected from normalized `[0.0..1.0]` landmark coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasPoint {
    pub x: f32,
    pub y: f32,
    pub conf: f32,
    pub visible: bool,
}

/// A line segment connecting two projected skeleton landmarks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasEdge {
    pub from: CanvasPoint,
    pub to: CanvasPoint,
    pub confident: bool,
}

/// In-memory skeleton preview built strictly from `PosePreviewDto` landmark
/// coordinates received over IPC. Zero raw camera frames are ever held or rendered.
#[derive(Debug, Clone, PartialEq)]
pub struct SkeletonCanvas {
    pub nose: CanvasPoint,
    pub left_eye: CanvasPoint,
    pub right_eye: CanvasPoint,
    pub left_shoulder: CanvasPoint,
    pub right_shoulder: CanvasPoint,
    pub edges: Vec<CanvasEdge>,
}

impl SkeletonCanvas {
    /// Projects normalized landmark coordinates into pixel coordinates for a
    /// canvas of size `(width, height)`.
    pub fn from_pose_preview(preview: &PosePreviewDto, width: f32, height: f32, flip_x: bool) -> Self {
        let project = |lm: LandmarkDto| -> CanvasPoint {
            let nx = if flip_x { 1.0 - lm.x } else { lm.x }.clamp(0.0, 1.0);
            let ny = lm.y.clamp(0.0, 1.0);
            CanvasPoint {
                x: nx * width.max(0.0),
                y: ny * height.max(0.0),
                conf: lm.conf,
                visible: lm.conf >= MIN_LANDMARK_CONF,
            }
        };

        let nose = project(preview.nose);
        let left_eye = project(preview.left_eye);
        let right_eye = project(preview.right_eye);
        let left_shoulder = project(preview.left_shoulder);
        let right_shoulder = project(preview.right_shoulder);

        let mid_shoulder = CanvasPoint {
            x: (left_shoulder.x + right_shoulder.x) * 0.5,
            y: (left_shoulder.y + right_shoulder.y) * 0.5,
            conf: left_shoulder.conf.min(right_shoulder.conf),
            visible: left_shoulder.visible && right_shoulder.visible,
        };

        let edge = |from: CanvasPoint, to: CanvasPoint| CanvasEdge {
            from,
            to,
            confident: from.visible && to.visible,
        };

        let edges = vec![
            edge(left_eye, right_eye),
            edge(left_eye, nose),
            edge(right_eye, nose),
            edge(left_shoulder, right_shoulder),
            edge(nose, mid_shoulder),
        ];

        Self {
            nose,
            left_eye,
            right_eye,
            left_shoulder,
            right_shoulder,
            edges,
        }
    }
}

/// Exposure/noise-floor diagnostic mode displayed in the Lighting tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExposureModeLabel {
    HardwareExposure,
    NoiseFloorProxy,
    NoReading,
}

impl ExposureModeLabel {
    pub fn as_str(self) -> &'static str {
        match self {
            ExposureModeLabel::HardwareExposure => "Hardware AE/Gain",
            ExposureModeLabel::NoiseFloorProxy => "Noise-Floor Proxy",
            ExposureModeLabel::NoReading => "No Reading",
        }
    }
}

/// View model for the Lighting tab.
#[derive(Debug, Clone, PartialEq)]
pub struct LightingPanelState {
    pub face_luma: f32,
    pub background_luma: f32,
    pub spatial_variance: f32,
    pub noise_floor_proxy: f32,
    pub is_occluded: bool,
    pub is_dark: bool,
    pub exposure_mode: ExposureModeLabel,
}

impl Default for LightingPanelState {
    fn default() -> Self {
        Self {
            face_luma: 0.0,
            background_luma: 0.0,
            spatial_variance: 0.0,
            noise_floor_proxy: 0.0,
            is_occluded: false,
            is_dark: false,
            exposure_mode: ExposureModeLabel::NoReading,
        }
    }
}

impl LightingPanelState {
    pub fn from_snapshot(snapshot: Option<LightingSnapshotDto>) -> Self {
        let Some(s) = snapshot else {
            return Self::default();
        };
        Self {
            face_luma: s.face_luma.clamp(0.0, 1.0),
            background_luma: s.background_luma.clamp(0.0, 1.0),
            spatial_variance: s.spatial_variance,
            noise_floor_proxy: s.noise_floor_proxy,
            is_occluded: s.is_occluded,
            is_dark: s.is_dark,
            exposure_mode: if s.used_noise_floor_fallback {
                ExposureModeLabel::NoiseFloorProxy
            } else {
                ExposureModeLabel::HardwareExposure
            },
        }
    }

    pub fn contrast_ratio(&self) -> f32 {
        self.face_luma - self.background_luma
    }

    pub fn status_label(&self) -> &'static str {
        if self.is_occluded {
            "Shutter Occluded"
        } else if self.is_dark {
            "Room Too Dark"
        } else {
            "Lighting OK"
        }
    }
}

/// View model for the persistent bottom/top status bar.
#[derive(Debug, Clone, PartialEq)]
pub struct StatusBarState {
    pub camera_state: CameraState,
    pub posture_state: PostureState,
    pub paused: bool,
    pub stand_up_remaining_secs: f32,
    pub slouch_acc_secs: f32,
}

impl Default for StatusBarState {
    fn default() -> Self {
        Self {
            camera_state: CameraState::Uninitialized,
            posture_state: PostureState::NoPerson,
            paused: false,
            stand_up_remaining_secs: 25.0 * 60.0,
            slouch_acc_secs: 0.0,
        }
    }
}

impl StatusBarState {
    pub fn formatted_countdown(&self) -> String {
        let total_secs = self.stand_up_remaining_secs.max(0.0).ceil() as u64;
        let mins = total_secs / 60;
        let secs = total_secs % 60;
        format!("{mins:02}:{secs:02}")
    }

    pub fn pause_button_label(&self) -> &'static str {
        if self.paused {
            "Resume"
        } else {
            "Pause"
        }
    }
}

/// Complete headless UI model for `situpright --ui`.
#[derive(Debug, Clone)]
pub struct UiState {
    pub active_tab: UiTab,
    pub connected: bool,
    pub config: ConfigV1,
    pub settings_draft: SettingsDraft,
    pub baselines: Vec<BaselineRow>,
    pub new_baseline_name: String,
    pub calibration: Option<CalibrationBanner>,
    pub pose_preview: Option<PosePreviewDto>,
    pub lighting: LightingPanelState,
    pub status_bar: StatusBarState,
    pub last_feedback: Option<UiFeedback>,
}

/// Transient feedback banner shown after IPC commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiFeedback {
    Info(String),
    Error(String),
}

impl fmt::Display for UiFeedback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UiFeedback::Info(msg) | UiFeedback::Error(msg) => f.write_str(msg),
        }
    }
}

impl Default for UiState {
    fn default() -> Self {
        let config = ConfigV1::default();
        Self {
            active_tab: UiTab::Settings,
            connected: false,
            settings_draft: SettingsDraft::from_config(&config),
            config,
            baselines: Vec::new(),
            new_baseline_name: BASELINE_PRESETS[0].to_string(),
            calibration: None,
            pose_preview: None,
            lighting: LightingPanelState::default(),
            status_bar: StatusBarState::default(),
            last_feedback: None,
        }
    }
}

impl UiState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies an incoming `DaemonToUi` message received over IPC.
    pub fn apply_daemon_message(&mut self, msg: DaemonToUi) {
        self.connected = true;
        match msg {
            DaemonToUi::StateSnapshot(snap) => self.apply_snapshot(snap),
            DaemonToUi::PosePreview(preview) => {
                self.pose_preview = Some(preview);
            }
            DaemonToUi::CalibrationProgress {
                name,
                collected,
                required,
                elapsed_secs,
            } => {
                self.calibration = Some(CalibrationBanner {
                    name,
                    collected,
                    required,
                    elapsed_secs,
                });
            }
            DaemonToUi::CalibrationComplete { name } => {
                self.calibration = None;
                self.last_feedback = Some(UiFeedback::Info(format!(
                    "Saved baseline \"{name}\""
                )));
            }
            DaemonToUi::CalibrationFailed { reason } => {
                self.calibration = None;
                self.last_feedback = Some(UiFeedback::Error(format!(
                    "Calibration failed: {reason}"
                )));
            }
            DaemonToUi::ConfigSaved => {
                self.settings_draft.dirty = false;
                self.last_feedback = Some(UiFeedback::Info("Settings saved".into()));
            }
            DaemonToUi::Error { message } => {
                self.last_feedback = Some(UiFeedback::Error(message));
            }
            DaemonToUi::Ack => {}
        }
    }

    fn apply_snapshot(&mut self, snap: DaemonStateSnapshot) {
        let active_name = snap.active_baseline.as_deref();
        self.baselines = snap
            .config
            .baselines
            .iter()
            .map(|b| {
                let is_active = active_name == Some(b.name.as_str());
                let is_stale = snap.stale_baselines.iter().any(|s| s == &b.name);
                let validity = match (is_active, is_stale) {
                    (true, false) => BaselineValidity::Active,
                    (true, true) => BaselineValidity::ActiveStale,
                    (false, false) => BaselineValidity::Valid,
                    (false, true) => BaselineValidity::Stale,
                };
                BaselineRow {
                    name: b.name.clone(),
                    validity,
                    created_at: b.created_at.clone(),
                }
            })
            .collect();

        if !self.settings_draft.dirty {
            self.settings_draft = SettingsDraft::from_config(&snap.config);
        }
        self.config = snap.config;
        self.lighting = LightingPanelState::from_snapshot(snap.lighting);
        if snap.pose_preview.is_some() {
            self.pose_preview = snap.pose_preview;
        }
        self.status_bar = StatusBarState {
            camera_state: snap.camera_state,
            posture_state: snap.posture_state,
            paused: snap.paused,
            stand_up_remaining_secs: snap.stand_up_remaining_secs,
            slouch_acc_secs: snap.slouch_acc_secs,
        };
    }

    /// Validates and builds `UiToDaemon::SaveConfig` from the Settings tab draft.
    pub fn build_save_config_command(&mut self) -> Result<UiToDaemon, String> {
        match self.settings_draft.apply_to(&self.config) {
            Ok(updated) => Ok(UiToDaemon::SaveConfig(updated)),
            Err(err) => {
                self.last_feedback = Some(UiFeedback::Error(err.clone()));
                Err(err)
            }
        }
    }

    /// Builds `UiToDaemon::StartCalibration` for the given baseline name.
    pub fn build_start_calibration(&mut self, name: &str) -> Result<UiToDaemon, String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            let err = "Baseline name cannot be empty".to_string();
            self.last_feedback = Some(UiFeedback::Error(err.clone()));
            return Err(err);
        }
        Ok(UiToDaemon::StartCalibration {
            name: trimmed.to_string(),
        })
    }

    pub fn build_switch_baseline(&self, name: &str) -> UiToDaemon {
        UiToDaemon::SwitchBaseline {
            name: name.to_string(),
        }
    }

    pub fn build_delete_baseline(&self, name: &str) -> UiToDaemon {
        UiToDaemon::DeleteBaseline {
            name: name.to_string(),
        }
    }

    pub fn build_abort_calibration(&self) -> UiToDaemon {
        UiToDaemon::AbortCalibration
    }

    pub fn build_calibrate_lighting(&self) -> UiToDaemon {
        UiToDaemon::CalibrateLighting
    }

    pub fn build_pause_toggle(&self) -> UiToDaemon {
        UiToDaemon::PauseToggle
    }

    pub fn build_reset_timer(&self) -> UiToDaemon {
        UiToDaemon::ResetTimer
    }

    pub fn build_snooze(&self) -> UiToDaemon {
        UiToDaemon::Snooze
    }

    /// Projects the latest landmark-only pose preview onto a canvas of `(width, height)`.
    pub fn skeleton_canvas(&self, width: f32, height: f32) -> Option<SkeletonCanvas> {
        self.pose_preview
            .as_ref()
            .map(|p| SkeletonCanvas::from_pose_preview(p, width, height, self.config.flip_x))
    }
}
