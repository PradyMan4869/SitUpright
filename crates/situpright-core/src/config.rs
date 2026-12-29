use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::geometry::PostureThresholds;

/// Current TOML configuration schema version.
pub const CURRENT_SCHEMA_VERSION: u32 = 1;

/// Errors returned while loading, migrating, validating, or saving configuration.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("config schema version {found} is newer than supported version {supported}; refusing to overwrite")]
    NewerSchema { found: u32, supported: u32 },
    #[error("malformed config TOML: {0}")]
    MalformedToml(String),
    #[error("invalid config value: {0}")]
    Validation(String),
    #[error("config I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to serialize config TOML: {0}")]
    Serialize(String),
}

/// Result of parsing/migrating a TOML configuration file.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigLoadResult {
    pub config: ConfigV1,
    /// `Some(old_version)` when the config was migrated forward from an older schema.
    pub migrated_from: Option<u32>,
}

/// Ambient lighting reference baseline recorded during calibration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LightingBaseline {
    pub face_luma: f32,
    pub background_luma: f32,
    #[serde(default = "default_dark_threshold")]
    pub dark_threshold: f32,
    #[serde(default = "default_shutter_variance_threshold")]
    pub shutter_variance_threshold: f32,
    #[serde(default = "default_noise_floor_threshold")]
    pub noise_floor_threshold: f32,
    #[serde(default)]
    pub exposure_abs_ref: Option<f32>,
    #[serde(default)]
    pub gain_ref: Option<f32>,
}

impl Default for LightingBaseline {
    fn default() -> Self {
        Self {
            face_luma: 0.45,
            background_luma: 0.35,
            dark_threshold: default_dark_threshold(),
            shutter_variance_threshold: default_shutter_variance_threshold(),
            noise_floor_threshold: default_noise_floor_threshold(),
            exposure_abs_ref: None,
            gain_ref: None,
        }
    }
}

/// Metadata fingerprint identifying the model, feature math, and camera setup
/// under which a baseline profile was captured.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaselineFingerprint {
    pub model_id: String,
    pub model_version: String,
    pub feature_formula_version: u32,
    pub camera_device_id: String,
    pub aspect_ratio: f32,
}

impl BaselineFingerprint {
    /// Returns `true` when this baseline fingerprint is compatible with `current`.
    pub fn is_compatible_with(&self, current: &BaselineFingerprint) -> bool {
        self.incompatibility_reasons(current).is_empty()
    }

    /// Returns human-readable reasons why this baseline is stale relative to `current`.
    pub fn incompatibility_reasons(&self, current: &BaselineFingerprint) -> Vec<String> {
        let mut reasons = Vec::new();
        if self.model_id != current.model_id {
            reasons.push(format!(
                "model_id mismatch ({} != {})",
                self.model_id, current.model_id
            ));
        }
        if self.model_version != current.model_version {
            reasons.push(format!(
                "model_version mismatch ({} != {})",
                self.model_version, current.model_version
            ));
        }
        if self.feature_formula_version != current.feature_formula_version {
            reasons.push(format!(
                "feature_formula_version mismatch ({} != {})",
                self.feature_formula_version, current.feature_formula_version
            ));
        }
        if self.camera_device_id != current.camera_device_id {
            reasons.push(format!(
                "camera_device_id mismatch ({} != {})",
                self.camera_device_id, current.camera_device_id
            ));
        }
        if (self.aspect_ratio - current.aspect_ratio).abs() > 0.05 {
            reasons.push(format!(
                "aspect_ratio mismatch ({:.3} != {:.3})",
                self.aspect_ratio, current.aspect_ratio
            ));
        }
        reasons
    }
}

/// Mean posture geometry captured during an upright baseline hold.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaselineFeatureMeans {
    pub d_eye: f32,
    pub d_shoulder: Option<f32>,
    pub head_to_shoulder_y: f32,
    pub theta_eye_rad: f32,
    pub theta_shoulder_rad: Option<f32>,
    pub mid_shoulder_y: f32,
}

/// Median Absolute Deviation (MAD) spread values recorded during calibration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaselineFeatureMads {
    pub d_eye: f32,
    pub d_shoulder: Option<f32>,
    pub head_to_shoulder_y: f32,
    pub theta_eye_rad: f32,
    pub theta_shoulder_rad: Option<f32>,
    pub mid_shoulder_y: f32,
}

/// A named posture baseline profile (e.g. "Desk Upright", "Laptop Reclined").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaselineProfile {
    pub name: String,
    pub feature_means: BaselineFeatureMeans,
    pub feature_mads: BaselineFeatureMads,
    pub fingerprint: BaselineFingerprint,
    pub created_at: String,
}

/// Version 1 configuration schema persisted to `config.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigV1 {
    pub schema_version: u32,
    pub debounce_secs: f32,
    pub cooldown_secs: f32,
    pub dark_debounce_secs: f32,
    pub dark_cooldown_secs: f32,
    pub stand_up_minutes: u32,
    pub stand_up_snooze_secs: f32,
    pub away_reset_secs: f32,
    pub sample_interval_ms: u64,
    pub flip_x: bool,
    pub audio_enabled: bool,
    pub lighting_baseline: Option<LightingBaseline>,
    #[serde(default)]
    pub baselines: Vec<BaselineProfile>,
    pub active_baseline: Option<String>,
    #[serde(default)]
    pub thresholds: PostureThresholds,
}

impl Default for ConfigV1 {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            debounce_secs: 10.0,
            cooldown_secs: 120.0,
            dark_debounce_secs: 15.0,
            dark_cooldown_secs: 600.0,
            stand_up_minutes: 25,
            stand_up_snooze_secs: 60.0,
            away_reset_secs: 60.0,
            sample_interval_ms: 1000,
            flip_x: false,
            audio_enabled: true,
            lighting_baseline: None,
            baselines: Vec::new(),
            active_baseline: None,
            thresholds: PostureThresholds::default(),
        }
    }
}

impl ConfigV1 {
    /// Returns the currently active baseline profile, if set and present.
    pub fn current_baseline(&self) -> Option<&BaselineProfile> {
        let active = self.active_baseline.as_deref()?;
        self.baselines.iter().find(|b| b.name == active)
    }

    /// Validates numeric ranges and references.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.schema_version != CURRENT_SCHEMA_VERSION {
            return Err(ConfigError::Validation(format!(
                "expected schema_version {}, got {}",
                CURRENT_SCHEMA_VERSION, self.schema_version
            )));
        }
        if !self.debounce_secs.is_finite() || self.debounce_secs <= 0.0 {
            return Err(ConfigError::Validation(
                "debounce_secs must be positive".into(),
            ));
        }
        if !self.cooldown_secs.is_finite() || self.cooldown_secs < 0.0 {
            return Err(ConfigError::Validation(
                "cooldown_secs must be non-negative".into(),
            ));
        }
        if !self.dark_debounce_secs.is_finite() || self.dark_debounce_secs <= 0.0 {
            return Err(ConfigError::Validation(
                "dark_debounce_secs must be positive".into(),
            ));
        }
        if !self.dark_cooldown_secs.is_finite() || self.dark_cooldown_secs < 0.0 {
            return Err(ConfigError::Validation(
                "dark_cooldown_secs must be non-negative".into(),
            ));
        }
        if self.stand_up_minutes == 0 || self.stand_up_minutes > 240 {
            return Err(ConfigError::Validation(
                "stand_up_minutes must be in 1..=240".into(),
            ));
        }
        if !self.stand_up_snooze_secs.is_finite() || self.stand_up_snooze_secs < 0.0 {
            return Err(ConfigError::Validation(
                "stand_up_snooze_secs must be non-negative".into(),
            ));
        }
        if !self.away_reset_secs.is_finite() || self.away_reset_secs <= 0.0 {
            return Err(ConfigError::Validation(
                "away_reset_secs must be positive".into(),
            ));
        }
        if self.sample_interval_ms < 100 || self.sample_interval_ms > 10_000 {
            return Err(ConfigError::Validation(
                "sample_interval_ms must be in 100..=10000".into(),
            ));
        }
        if let Some(ref lb) = self.lighting_baseline {
            if !(0.0..=1.0).contains(&lb.dark_threshold) {
                return Err(ConfigError::Validation(
                    "lighting_baseline.dark_threshold must be in [0.0, 1.0]".into(),
                ));
            }
            if !lb.shutter_variance_threshold.is_finite() || lb.shutter_variance_threshold < 0.0 {
                return Err(ConfigError::Validation(
                    "lighting_baseline.shutter_variance_threshold must be non-negative".into(),
                ));
            }
        }
        if let Some(ref active) = self.active_baseline {
            if !self.baselines.iter().any(|b| &b.name == active) {
                return Err(ConfigError::Validation(format!(
                    "active_baseline '{active}' does not match any saved baseline"
                )));
            }
        }
        Ok(())
    }
}

/// Returns the default platform config path:
/// - Windows: `%APPDATA%\SitUpright\config.toml`
/// - Linux: `$XDG_CONFIG_HOME/situpright/config.toml` (or `~/.config/situpright/config.toml`)
pub fn default_config_path() -> PathBuf {
    if let Some(dirs) = ProjectDirs::from("com", "SitUpright", "SitUpright") {
        dirs.config_dir().join("config.toml")
    } else {
        PathBuf::from("config.toml")
    }
}

/// Parses raw TOML config text, migrating older schema versions to `ConfigV1`.
///
/// Refuses to parse newer schema versions (`schema_version > CURRENT_SCHEMA_VERSION`)
/// or malformed TOML so callers never overwrite user files they do not understand.
pub fn parse_and_migrate_toml(raw: &str) -> Result<ConfigLoadResult, ConfigError> {
    let value: toml::Value =
        toml::from_str(raw).map_err(|e| ConfigError::MalformedToml(e.to_string()))?;

    let table = value
        .as_table()
        .ok_or_else(|| ConfigError::MalformedToml("root TOML value must be a table".into()))?;

    let version = match table.get("schema_version") {
        None => 0u32,
        Some(v) => {
            let n = v.as_integer().ok_or_else(|| {
                ConfigError::MalformedToml("schema_version must be an integer".into())
            })?;
            if n < 0 {
                return Err(ConfigError::MalformedToml(
                    "schema_version must be non-negative".into(),
                ));
            }
            u32::try_from(n).map_err(|_| {
                ConfigError::MalformedToml("schema_version out of u32 range".into())
            })?
        }
    };

    if version > CURRENT_SCHEMA_VERSION {
        return Err(ConfigError::NewerSchema {
            found: version,
            supported: CURRENT_SCHEMA_VERSION,
        });
    }

    if version == 0 {
        // Legacy v0 migration: map older key names where present onto defaults.
        let mut cfg = ConfigV1::default();
        if let Some(v) = table.get("debounce_seconds").and_then(as_f32) {
            cfg.debounce_secs = v;
        } else if let Some(v) = table.get("debounce_secs").and_then(as_f32) {
            cfg.debounce_secs = v;
        }
        if let Some(v) = table.get("cooldown_seconds").and_then(as_f32) {
            cfg.cooldown_secs = v;
        } else if let Some(v) = table.get("cooldown_secs").and_then(as_f32) {
            cfg.cooldown_secs = v;
        }
        if let Some(v) = table.get("dark_debounce_secs").and_then(as_f32) {
            cfg.dark_debounce_secs = v;
        }
        if let Some(v) = table.get("dark_cooldown_secs").and_then(as_f32) {
            cfg.dark_cooldown_secs = v;
        }
        if let Some(v) = table.get("stand_up_minutes").and_then(|v| v.as_integer()) {
            if let Ok(m) = u32::try_from(v) {
                cfg.stand_up_minutes = m;
            }
        }
        if let Some(v) = table.get("stand_up_snooze_secs").and_then(as_f32) {
            cfg.stand_up_snooze_secs = v;
        }
        if let Some(v) = table.get("away_reset_secs").and_then(as_f32) {
            cfg.away_reset_secs = v;
        }
        if let Some(v) = table.get("sample_interval_ms").and_then(|v| v.as_integer()) {
            if let Ok(ms) = u64::try_from(v) {
                cfg.sample_interval_ms = ms;
            }
        }
        if let Some(v) = table.get("flip_x").and_then(|v| v.as_bool()) {
            cfg.flip_x = v;
        }
        if let Some(v) = table.get("audio_enabled").and_then(|v| v.as_bool()) {
            cfg.audio_enabled = v;
        }
        cfg.schema_version = CURRENT_SCHEMA_VERSION;
        cfg.validate()?;
        return Ok(ConfigLoadResult {
            config: cfg,
            migrated_from: Some(0),
        });
    }

    let cfg: ConfigV1 =
        toml::from_str(raw).map_err(|e| ConfigError::MalformedToml(e.to_string()))?;
    cfg.validate()?;
    Ok(ConfigLoadResult {
        config: cfg,
        migrated_from: None,
    })
}

/// Loads and migrates config from `path`.
///
/// If the file does not exist, returns default `ConfigV1` without creating any file.
pub fn load_config(path: &Path) -> Result<ConfigLoadResult, ConfigError> {
    if !path.exists() {
        return Ok(ConfigLoadResult {
            config: ConfigV1::default(),
            migrated_from: None,
        });
    }
    let raw = fs::read_to_string(path)?;
    parse_and_migrate_toml(&raw)
}

/// Saves `config` atomically by writing to a sibling `.tmp` file, syncing, and renaming.
pub fn save_config_atomic(path: &Path, config: &ConfigV1) -> Result<(), ConfigError> {
    config.validate()?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let encoded =
        toml::to_string_pretty(config).map_err(|e| ConfigError::Serialize(e.to_string()))?;

    let tmp_name = match path.file_name().and_then(|s| s.to_str()) {
        Some(name) => format!("{name}.tmp"),
        None => "config.toml.tmp".to_string(),
    };
    let tmp_path = path.with_file_name(tmp_name);

    let mut file = fs::File::create(&tmp_path)?;
    file.write_all(encoded.as_bytes())?;
    file.flush()?;
    file.sync_all()?;
    drop(file);

    fs::rename(&tmp_path, path)?;
    Ok(())
}

fn default_dark_threshold() -> f32 {
    0.18
}

fn default_shutter_variance_threshold() -> f32 {
    0.0005
}

fn default_noise_floor_threshold() -> f32 {
    0.02
}

fn as_f32(value: &toml::Value) -> Option<f32> {
    value
        .as_float()
        .map(|f| f as f32)
        .or_else(|| value.as_integer().map(|i| i as f32))
}
