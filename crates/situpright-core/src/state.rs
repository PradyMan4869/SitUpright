use serde::{Deserialize, Serialize};

use crate::config::ConfigV1;

/// Lifecycle state of the webcam capture backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CameraState {
    Uninitialized,
    Opening,
    WarmingUp,
    Active,
    Yielded,
    Occluded,
    Disconnected,
    DisabledByUser,
    Error,
}

impl CameraState {
    pub fn is_active(&self) -> bool {
        matches!(self, CameraState::Active)
    }

    /// Returns true when posture accumulation and away-reset timers must pause.
    pub fn pauses_tracking(&self) -> bool {
        matches!(
            self,
            CameraState::Yielded
                | CameraState::Occluded
                | CameraState::Disconnected
                | CameraState::DisabledByUser
                | CameraState::Error
        )
    }
}

/// Posture monitoring state machine states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PostureState {
    NoPerson,
    Good,
    SlouchDebouncing,
    Alerting,
    Cooldown,
}

/// Alert types ordered by arbitration priority: `StandUp > PostureSlouch > DarkRoom`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AlertKind {
    StandUp,
    PostureSlouch,
    DarkRoom,
}

impl AlertKind {
    pub fn priority(&self) -> u8 {
        match self {
            AlertKind::StandUp => 3,
            AlertKind::PostureSlouch => 2,
            AlertKind::DarkRoom => 1,
        }
    }
}

/// Emitted alert event after priority arbitration and active-call policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlertEvent {
    pub kind: AlertKind,
    /// When true, show the overlay pill silently without playing an audio cue.
    pub silent: bool,
    pub reason: String,
}

/// Per-tick input fed to `MonitorStateMachine`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TickInput {
    pub dt_secs: f32,
    pub camera_state: CameraState,
    pub person_present: bool,
    pub is_slouching: bool,
    pub is_dark: bool,
    pub is_call_active: bool,
    pub is_suspended_or_locked: bool,
}

/// Result produced by advancing `MonitorStateMachine` by one tick.
#[derive(Debug, Clone, PartialEq)]
pub struct TickOutput {
    pub posture_state: PostureState,
    pub alert: Option<AlertEvent>,
    /// Lower-priority alerts dropped in this cycle because a higher-priority alert fired.
    pub dropped_alerts: Vec<AlertKind>,
    pub stand_up_reset_by_away: bool,
    pub slouch_acc_secs: f32,
    pub dark_acc_secs: f32,
    pub stand_up_remaining_secs: f32,
    pub away_elapsed_secs: f32,
}

/// Exponential backoff schedule (`2s -> 5s -> 15s -> 30s`) used after camera yield.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct YieldBackoff {
    step: usize,
}

impl YieldBackoff {
    pub const STEPS_SECS: [u64; 4] = [2, 5, 15, 30];

    pub const fn new() -> Self {
        Self { step: 0 }
    }

    pub fn next_delay_secs(&mut self) -> u64 {
        let idx = self.step.min(Self::STEPS_SECS.len() - 1);
        let delay = Self::STEPS_SECS[idx];
        if self.step < Self::STEPS_SECS.len() - 1 {
            self.step += 1;
        }
        delay
    }

    pub fn reset(&mut self) {
        self.step = 0;
    }
}

impl Default for YieldBackoff {
    fn default() -> Self {
        Self::new()
    }
}

/// Pure monitoring state machine managing debounce, cooldowns, away-reset, and alert arbitration.
#[derive(Debug, Clone)]
pub struct MonitorStateMachine {
    debounce_secs: f32,
    cooldown_secs: f32,
    dark_debounce_secs: f32,
    dark_cooldown_secs: f32,
    stand_up_interval_secs: f32,
    stand_up_snooze_secs: f32,
    away_reset_secs: f32,

    posture_state: PostureState,
    slouch_acc_secs: f32,
    posture_cooldown_secs: f32,
    dark_acc_secs: f32,
    dark_cooldown_secs_remaining: f32,
    stand_up_remaining_secs: f32,
    away_elapsed_secs: f32,
}

impl MonitorStateMachine {
    pub fn from_config(config: &ConfigV1) -> Self {
        let stand_up_interval_secs = (config.stand_up_minutes as f32) * 60.0;
        Self {
            debounce_secs: config.debounce_secs,
            cooldown_secs: config.cooldown_secs,
            dark_debounce_secs: config.dark_debounce_secs,
            dark_cooldown_secs: config.dark_cooldown_secs,
            stand_up_interval_secs,
            stand_up_snooze_secs: config.stand_up_snooze_secs,
            away_reset_secs: config.away_reset_secs,

            posture_state: PostureState::NoPerson,
            slouch_acc_secs: 0.0,
            posture_cooldown_secs: 0.0,
            dark_acc_secs: 0.0,
            dark_cooldown_secs_remaining: 0.0,
            stand_up_remaining_secs: stand_up_interval_secs,
            away_elapsed_secs: 0.0,
        }
    }

    pub fn apply_config(&mut self, config: &ConfigV1) {
        self.debounce_secs = config.debounce_secs;
        self.cooldown_secs = config.cooldown_secs;
        self.dark_debounce_secs = config.dark_debounce_secs;
        self.dark_cooldown_secs = config.dark_cooldown_secs;
        self.stand_up_interval_secs = (config.stand_up_minutes as f32) * 60.0;
        self.stand_up_snooze_secs = config.stand_up_snooze_secs;
        self.away_reset_secs = config.away_reset_secs;

        self.slouch_acc_secs = self.slouch_acc_secs.clamp(0.0, self.debounce_secs);
        self.dark_acc_secs = self.dark_acc_secs.clamp(0.0, self.dark_debounce_secs);
        self.stand_up_remaining_secs = self
            .stand_up_remaining_secs
            .min(self.stand_up_interval_secs);
    }

    pub fn posture_state(&self) -> PostureState {
        self.posture_state
    }

    pub fn slouch_acc_secs(&self) -> f32 {
        self.slouch_acc_secs
    }

    pub fn stand_up_remaining_secs(&self) -> f32 {
        self.stand_up_remaining_secs
    }

    pub fn away_elapsed_secs(&self) -> f32 {
        self.away_elapsed_secs
    }

    pub fn reset_stand_up_timer(&mut self) {
        self.stand_up_remaining_secs = self.stand_up_interval_secs;
        self.away_elapsed_secs = 0.0;
    }

    pub fn snooze_stand_up(&mut self) {
        self.stand_up_remaining_secs = self.stand_up_snooze_secs.max(1.0);
    }

    pub fn snooze_posture(&mut self) {
        self.posture_cooldown_secs = self.cooldown_secs;
        self.slouch_acc_secs = 0.0;
        self.posture_state = PostureState::Cooldown;
    }

    pub fn tick(&mut self, input: TickInput) -> TickOutput {
        let dt = input.dt_secs.max(0.0);
        let mut stand_up_reset_by_away = false;

        // Suspend / session lock pauses all timers and accumulators.
        if input.is_suspended_or_locked {
            return TickOutput {
                posture_state: self.posture_state,
                alert: None,
                dropped_alerts: Vec::new(),
                stand_up_reset_by_away: false,
                slouch_acc_secs: self.slouch_acc_secs,
                dark_acc_secs: self.dark_acc_secs,
                stand_up_remaining_secs: self.stand_up_remaining_secs,
                away_elapsed_secs: self.away_elapsed_secs,
            };
        }

        // Camera unavailable / occluded / yielded / disabled: freeze away-reset
        // and pause slouch accumulation so a 60s+ video call never resets stand-up.
        if input.camera_state.pauses_tracking() || !input.camera_state.is_active() {
            return TickOutput {
                posture_state: self.posture_state,
                alert: None,
                dropped_alerts: Vec::new(),
                stand_up_reset_by_away: false,
                slouch_acc_secs: self.slouch_acc_secs,
                dark_acc_secs: self.dark_acc_secs,
                stand_up_remaining_secs: self.stand_up_remaining_secs,
                away_elapsed_secs: self.away_elapsed_secs,
            };
        }

        // Tick independent cooldowns while active.
        if self.posture_cooldown_secs > 0.0 {
            self.posture_cooldown_secs = (self.posture_cooldown_secs - dt).max(0.0);
        }
        if self.dark_cooldown_secs_remaining > 0.0 {
            self.dark_cooldown_secs_remaining = (self.dark_cooldown_secs_remaining - dt).max(0.0);
        }

        let mut candidate_stand_up = false;
        let mut candidate_posture = false;
        let mut candidate_dark = false;

        // Stand-up timer and away auto-reset (active camera only).
        if input.person_present {
            self.away_elapsed_secs = 0.0;
            self.stand_up_remaining_secs = (self.stand_up_remaining_secs - dt).max(0.0);
            if self.stand_up_remaining_secs <= 0.0 {
                candidate_stand_up = true;
            }
        } else {
            self.away_elapsed_secs += dt;
            if self.away_elapsed_secs >= self.away_reset_secs {
                self.stand_up_remaining_secs = self.stand_up_interval_secs;
                self.away_elapsed_secs = 0.0;
                stand_up_reset_by_away = true;
            }
            // Decay slouch accumulator at 2x when person is absent.
            self.slouch_acc_secs = (self.slouch_acc_secs - 2.0 * dt).max(0.0);
            if self.posture_cooldown_secs > 0.0 {
                self.posture_state = PostureState::Cooldown;
            } else {
                self.posture_state = PostureState::NoPerson;
            }
        }

        // Posture leaky debounce accumulator: +dt on slouch, -2*dt on upright.
        if input.person_present {
            if self.posture_cooldown_secs > 0.0 {
                self.posture_state = PostureState::Cooldown;
            } else if input.is_slouching {
                self.slouch_acc_secs = (self.slouch_acc_secs + dt).clamp(0.0, self.debounce_secs);
                if self.slouch_acc_secs >= self.debounce_secs {
                    candidate_posture = true;
                    self.posture_state = PostureState::Alerting;
                } else {
                    self.posture_state = PostureState::SlouchDebouncing;
                }
            } else {
                self.slouch_acc_secs =
                    (self.slouch_acc_secs - 2.0 * dt).clamp(0.0, self.debounce_secs);
                if self.slouch_acc_secs > 0.0 {
                    self.posture_state = PostureState::SlouchDebouncing;
                } else {
                    self.posture_state = PostureState::Good;
                }
            }
        }

        // Dark-room debounce (camera is confirmed Active and not Occluded here).
        if self.dark_cooldown_secs_remaining <= 0.0 {
            if input.is_dark {
                self.dark_acc_secs = (self.dark_acc_secs + dt).clamp(0.0, self.dark_debounce_secs);
                if self.dark_acc_secs >= self.dark_debounce_secs {
                    candidate_dark = true;
                }
            } else {
                self.dark_acc_secs =
                    (self.dark_acc_secs - 2.0 * dt).clamp(0.0, self.dark_debounce_secs);
            }
        }

        // Alert priority arbitration: StandUp > PostureSlouch > DarkRoom.
        let mut fired: Vec<AlertKind> = Vec::new();
        if candidate_stand_up {
            fired.push(AlertKind::StandUp);
        }
        if candidate_posture {
            fired.push(AlertKind::PostureSlouch);
        }
        if candidate_dark {
            fired.push(AlertKind::DarkRoom);
        }
        fired.sort_by_key(|k| std::cmp::Reverse(k.priority()));

        let mut alert = None;
        let mut dropped_alerts = Vec::new();

        if let Some(winner) = fired.first().copied() {
            dropped_alerts.extend_from_slice(&fired[1..]);
            let silent = input.is_call_active;
            let reason = match winner {
                AlertKind::StandUp => {
                    self.stand_up_remaining_secs = self.stand_up_interval_secs;
                    "Time to stand up and stretch".to_string()
                }
                AlertKind::PostureSlouch => {
                    self.slouch_acc_secs = 0.0;
                    self.posture_cooldown_secs = self.cooldown_secs;
                    self.posture_state = PostureState::Cooldown;
                    "Sit upright — sustained slouch detected".to_string()
                }
                AlertKind::DarkRoom => {
                    self.dark_acc_secs = 0.0;
                    self.dark_cooldown_secs_remaining = self.dark_cooldown_secs;
                    "Ambient lighting is low".to_string()
                }
            };
            alert = Some(AlertEvent {
                kind: winner,
                silent,
                reason,
            });
        }

        TickOutput {
            posture_state: self.posture_state,
            alert,
            dropped_alerts,
            stand_up_reset_by_away,
            slouch_acc_secs: self.slouch_acc_secs,
            dark_acc_secs: self.dark_acc_secs,
            stand_up_remaining_secs: self.stand_up_remaining_secs,
            away_elapsed_secs: self.away_elapsed_secs,
        }
    }
}
