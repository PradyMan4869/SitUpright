use situpright_core::calibration::{CalibrationSession, CalibrationStatus, median_absolute_deviation};
use situpright_core::config::{
    BaselineFeatureMeans, BaselineFingerprint, CURRENT_SCHEMA_VERSION, ConfigError, ConfigV1,
    LightingBaseline, load_config, parse_and_migrate_toml, save_config_atomic,
};
use situpright_core::geometry::{
    FEATURE_FORMULA_VERSION, Landmark, PoseFrame, PostureScorer, PostureThresholds, compute_deltas,
};
use situpright_core::ipc::{
    DaemonToUi, LandmarkDto, PosePreviewDto, UiToDaemon, read_frame, write_frame,
};
use situpright_core::lighting::{
    ExposureMetaCore, NormalizedRect, evaluate_lighting, normalize_video_range_y,
    nv12_limited_to_luma, rgb_rec709_luma, rgb24_to_luma, yuyv_limited_to_luma,
};
use situpright_core::state::{
    AlertKind, CameraState, MonitorStateMachine, PostureState, TickInput, YieldBackoff,
};

fn upright_frame(ts: u64) -> PoseFrame {
    PoseFrame {
        nose: Landmark::new(0.50, 0.35, 0.95),
        left_eye: Landmark::new(0.45, 0.30, 0.95),
        right_eye: Landmark::new(0.55, 0.30, 0.95),
        left_shoulder: Landmark::new(0.30, 0.65, 0.95),
        right_shoulder: Landmark::new(0.70, 0.65, 0.95),
        aspect_ratio: 16.0 / 9.0,
        timestamp_ms: ts,
    }
}

fn upright_baseline() -> BaselineFeatureMeans {
    let f = upright_frame(0).extract_features(0.50, 0.02);
    BaselineFeatureMeans {
        d_eye: f.d_eye.unwrap(),
        d_shoulder: f.d_shoulder,
        head_to_shoulder_y: f.head_to_shoulder_y.unwrap(),
        theta_eye_rad: f.theta_eye_rad.unwrap(),
        theta_shoulder_rad: f.theta_shoulder_rad,
        mid_shoulder_y: f.mid_shoulder_y.unwrap(),
    }
}

fn sample_fingerprint() -> BaselineFingerprint {
    BaselineFingerprint {
        model_id: "movenet-lightning".into(),
        model_version: "1.0.0".into(),
        feature_formula_version: FEATURE_FORMULA_VERSION,
        camera_device_id: "cam-0".into(),
        aspect_ratio: 16.0 / 9.0,
    }
}

// --- Geometry & Posture Tests ---

#[test]
fn mirror_normalization_preserves_roll_angle_sign() {
    let mut tilted = upright_frame(1);
    // Right eye slightly lower than left eye -> positive roll angle.
    tilted.left_eye = Landmark::new(0.45, 0.28, 0.95);
    tilted.right_eye = Landmark::new(0.55, 0.32, 0.95);

    let orig_feat = tilted.extract_features(0.50, 0.02);
    let mirrored = tilted.normalize_mirror(true);
    let mir_feat = mirrored.extract_features(0.50, 0.02);

    assert!(orig_feat.theta_eye_rad.unwrap() > 0.0);
    // After flipping x AND swapping L/R, roll angle must have same magnitude and
    // must NOT jump by ±pi.
    assert!(mir_feat.theta_eye_rad.unwrap().abs() < 1.0);
    assert!((orig_feat.d_eye.unwrap() - mir_feat.d_eye.unwrap()).abs() < 1e-5);
}

#[test]
fn forward_lean_detected_from_eye_scale_and_head_drop() {
    let base = upright_baseline();
    let mut scorer = PostureScorer::new(PostureThresholds {
        ema_alpha: 1.0,
        ..PostureThresholds::default()
    });

    // Lean closer: eye distance grows by 30%, nose drops toward shoulders.
    let mut leaning = upright_frame(1);
    leaning.left_eye = Landmark::new(0.435, 0.32, 0.95);
    leaning.right_eye = Landmark::new(0.565, 0.32, 0.95);
    leaning.nose = Landmark::new(0.50, 0.45, 0.95);

    let res = scorer.evaluate(&leaning, &base, false);
    assert!(res.person_present);
    assert!(res.forward_lean);
    assert!(res.is_slouching);
}

#[test]
fn lateral_tilt_detected_left_and_right() {
    let base = upright_baseline();
    let thresholds = PostureThresholds {
        ema_alpha: 1.0,
        lateral_tilt_deg: 12.0,
        ..PostureThresholds::default()
    };

    let mut tilt_right = upright_frame(1);
    tilt_right.left_eye = Landmark::new(0.45, 0.28, 0.95);
    tilt_right.right_eye = Landmark::new(0.55, 0.33, 0.95);
    let mut scorer = PostureScorer::new(thresholds.clone());
    assert!(scorer.evaluate(&tilt_right, &base, false).lateral_tilt);

    let mut tilt_left = upright_frame(2);
    tilt_left.left_eye = Landmark::new(0.45, 0.33, 0.95);
    tilt_left.right_eye = Landmark::new(0.55, 0.28, 0.95);
    let mut scorer2 = PostureScorer::new(thresholds);
    assert!(scorer2.evaluate(&tilt_left, &base, false).lateral_tilt);
}

#[test]
fn rounded_shoulders_suppressed_when_low_conf_or_clipped() {
    let base = upright_baseline();
    let mut scorer = PostureScorer::new(PostureThresholds {
        ema_alpha: 1.0,
        ..PostureThresholds::default()
    });

    // Low confidence left shoulder
    let mut low_conf = upright_frame(1);
    low_conf.left_shoulder.conf = 0.40;
    let r1 = scorer.evaluate(&low_conf, &base, false);
    assert!(r1.shoulders_suppressed);
    assert!(r1.raw.rounded_shoulder_delta.is_none());

    // Clipped within 2% edge
    let mut clipped = upright_frame(2);
    clipped.left_shoulder.x = 0.01;
    let r2 = scorer.evaluate(&clipped, &base, false);
    assert!(r2.shoulders_suppressed);
    assert!(r2.raw.rounded_shoulder_delta.is_none());
}

#[test]
fn occluded_eyes_do_not_substitute_head_to_shoulder_y() {
    let base = upright_baseline();
    let mut no_eyes = upright_frame(1);
    no_eyes.left_eye.conf = 0.20;
    no_eyes.right_eye.conf = 0.20;

    let feat = no_eyes.extract_features(0.50, 0.02);
    assert!(feat.d_eye.is_none());
    let deltas = compute_deltas(&feat, &base);
    assert!(deltas.eye_scale_delta.is_none());
    assert!(deltas.rounded_shoulder_delta.is_none());
    assert!(deltas.head_drop_delta.is_some());
}

#[test]
fn rounded_shoulders_isolated_from_distance_scaling() {
    let base = upright_baseline();
    // Moving closer scales both eye distance and shoulder width by 1.2x uniformly.
    let mut closer = upright_frame(1);
    closer.left_eye = Landmark::new(0.44, 0.30, 0.95);
    closer.right_eye = Landmark::new(0.56, 0.30, 0.95);
    closer.left_shoulder = Landmark::new(0.26, 0.65, 0.95);
    closer.right_shoulder = Landmark::new(0.74, 0.65, 0.95);

    let feat = closer.extract_features(0.50, 0.02);
    let deltas = compute_deltas(&feat, &base);
    assert!(deltas.rounded_shoulder_delta.unwrap().abs() < 1e-4);

    // Contracted shoulders at constant eye scale triggers rounded shoulder delta.
    let mut rounded = upright_frame(2);
    rounded.left_shoulder = Landmark::new(0.35, 0.65, 0.95);
    rounded.right_shoulder = Landmark::new(0.65, 0.65, 0.95);
    let feat2 = rounded.extract_features(0.50, 0.02);
    let deltas2 = compute_deltas(&feat2, &base);
    assert!(deltas2.rounded_shoulder_delta.unwrap() < -0.20);
}

// --- Lighting & Privacy Shutter Tests ---

#[test]
fn luma_range_normalization_matches_expected_bounds() {
    assert!((normalize_video_range_y(16) - 0.0).abs() < 1e-6);
    assert!((normalize_video_range_y(235) - 1.0).abs() < 1e-6);
    assert!((rgb_rec709_luma(0, 0, 0) - 0.0).abs() < 1e-6);
    assert!((rgb_rec709_luma(255, 255, 255) - 1.0).abs() < 1e-6);

    let yuyv = [16u8, 128, 235, 128];
    let l1 = yuyv_limited_to_luma(&yuyv, 2, 1);
    assert_eq!(l1.len(), 2);
    assert!((l1[0] - 0.0).abs() < 1e-5);
    assert!((l1[1] - 1.0).abs() < 1e-5);

    let nv12 = [16u8, 235, 128, 128];
    let l2 = nv12_limited_to_luma(&nv12, 2, 1);
    assert_eq!(l2.len(), 2);
    assert!((l2[0] - 0.0).abs() < 1e-5);
    assert!((l2[1] - 1.0).abs() < 1e-5);

    let rgb = [255u8, 255, 255, 0, 0, 0];
    let l3 = rgb24_to_luma(&rgb, 2, 1);
    assert_eq!(l3.len(), 2);
    assert!((l3[0] - 1.0).abs() < 1e-5);
    assert!((l3[1] - 0.0).abs() < 1e-5);
}

#[test]
fn privacy_shutter_detected_and_suppresses_dark_alert() {
    // Completely flat dark frame mimics a closed webcam privacy shutter.
    let luma = vec![0.02f32; 16 * 16];
    let m = evaluate_lighting(&luma, 16, 16, None, None, None);
    assert!(m.is_occluded);
    assert!(!m.is_dark);
}

#[test]
fn backlit_monitor_does_not_hide_dark_room() {
    let w = 16;
    let h = 16;
    // Dark textured background with a bright face ROI in the center.
    let mut luma = vec![0.0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            luma[y * w + x] = if (x + y) % 2 == 0 { 0.06 } else { 0.14 };
        }
    }
    for y in 5..11 {
        for x in 5..11 {
            luma[y * w + x] = 0.85;
        }
    }
    let roi = NormalizedRect {
        x: 5.0 / 16.0,
        y: 5.0 / 16.0,
        w: 6.0 / 16.0,
        h: 6.0 / 16.0,
    };
    let m = evaluate_lighting(&luma, w, h, Some(roi), None, None);
    assert!(!m.is_occluded);
    assert!(m.face_luma > 0.7);
    assert!(m.background_luma < 0.18);
    assert!(m.is_dark);
}

#[test]
fn exposure_gain_and_noise_floor_fallback() {
    let w = 16;
    let h = 16;
    // Checkerboard high-frequency noise around a dim-but-above-threshold average.
    let mut luma = vec![0.0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            luma[y * w + x] = if (x + y) % 2 == 0 { 0.12 } else { 0.30 };
        }
    }
    let baseline = LightingBaseline {
        face_luma: 0.4,
        background_luma: 0.35,
        dark_threshold: 0.18,
        shutter_variance_threshold: 0.0005,
        noise_floor_threshold: 0.01,
        exposure_abs_ref: Some(100.0),
        gain_ref: Some(10.0),
    };

    // High gain reported by camera -> dark even if AE lifted mean brightness.
    let high_gain = ExposureMetaCore {
        exposure_abs: Some(100.0),
        gain: Some(30.0),
        auto_exposure: Some(true),
    };
    let m_gain = evaluate_lighting(&luma, w, h, None, Some(&baseline), Some(&high_gain));
    assert!(m_gain.is_dark);
    assert!(!m_gain.used_noise_floor_fallback);

    // No AE metadata -> falls back to Laplacian noise-floor proxy.
    let m_fallback = evaluate_lighting(&luma, w, h, None, Some(&baseline), None);
    assert!(m_fallback.used_noise_floor_fallback);
    assert!(m_fallback.is_dark);
}

// --- State Machine Matrix Tests ---

#[test]
fn leaky_debounce_and_two_x_decay() {
    let mut cfg = ConfigV1::default();
    cfg.debounce_secs = 10.0;
    cfg.cooldown_secs = 120.0;
    let mut sm = MonitorStateMachine::from_config(&cfg);

    let slouch = TickInput {
        dt_secs: 4.0,
        camera_state: CameraState::Active,
        person_present: true,
        is_slouching: true,
        is_dark: false,
        is_call_active: false,
        is_suspended_or_locked: false,
    };
    let out1 = sm.tick(slouch);
    assert_eq!(out1.posture_state, PostureState::SlouchDebouncing);
    assert!((out1.slouch_acc_secs - 4.0).abs() < 1e-4);

    // 1 s upright decays at 2x -> 2.0 s remaining.
    let upright = TickInput {
        dt_secs: 1.0,
        is_slouching: false,
        ..slouch
    };
    let out2 = sm.tick(upright);
    assert!((out2.slouch_acc_secs - 2.0).abs() < 1e-4);

    // 8 s more slouch hits 10 s -> fires alert and enters Cooldown.
    let out3 = sm.tick(TickInput {
        dt_secs: 8.0,
        ..slouch
    });
    assert_eq!(out3.posture_state, PostureState::Cooldown);
    assert_eq!(out3.alert.unwrap().kind, AlertKind::PostureSlouch);
}

#[test]
fn yielded_camera_freezes_away_reset_and_suspend_pauses_all() {
    let mut cfg = ConfigV1::default();
    cfg.away_reset_secs = 60.0;
    cfg.stand_up_minutes = 25;
    let mut sm = MonitorStateMachine::from_config(&cfg);

    // 120 s yielded call with person absent must NOT reset stand-up timer.
    let out = sm.tick(TickInput {
        dt_secs: 120.0,
        camera_state: CameraState::Yielded,
        person_present: false,
        is_slouching: false,
        is_dark: false,
        is_call_active: true,
        is_suspended_or_locked: false,
    });
    assert!(!out.stand_up_reset_by_away);
    assert!((out.away_elapsed_secs - 0.0).abs() < 1e-4);

    // Active camera with person absent for 60 s resets stand-up timer.
    let out2 = sm.tick(TickInput {
        dt_secs: 60.0,
        camera_state: CameraState::Active,
        person_present: false,
        is_slouching: false,
        is_dark: false,
        is_call_active: false,
        is_suspended_or_locked: false,
    });
    assert!(out2.stand_up_reset_by_away);
    assert!((out2.stand_up_remaining_secs - 25.0 * 60.0).abs() < 1e-4);

    // Suspended freezes everything.
    let out3 = sm.tick(TickInput {
        dt_secs: 300.0,
        camera_state: CameraState::Active,
        person_present: true,
        is_slouching: true,
        is_dark: true,
        is_call_active: false,
        is_suspended_or_locked: true,
    });
    assert!(out3.alert.is_none());
    assert!((out3.stand_up_remaining_secs - 25.0 * 60.0).abs() < 1e-4);
}

#[test]
fn alert_priority_arbitration_drops_lower_priority_alerts() {
    let mut cfg = ConfigV1::default();
    cfg.debounce_secs = 5.0;
    cfg.dark_debounce_secs = 5.0;
    cfg.stand_up_minutes = 1; // 60 s
    let mut sm = MonitorStateMachine::from_config(&cfg);

    let out = sm.tick(TickInput {
        dt_secs: 60.0,
        camera_state: CameraState::Active,
        person_present: true,
        is_slouching: true,
        is_dark: true,
        is_call_active: true,
        is_suspended_or_locked: false,
    });
    let alert = out.alert.expect("StandUp alert should fire");
    assert_eq!(alert.kind, AlertKind::StandUp);
    assert!(alert.silent, "active call should downgrade to silent pill");
    assert!(out.dropped_alerts.contains(&AlertKind::PostureSlouch));
    assert!(out.dropped_alerts.contains(&AlertKind::DarkRoom));
}

#[test]
fn yield_backoff_progression() {
    let mut b = YieldBackoff::new();
    assert_eq!(b.next_delay_secs(), 2);
    assert_eq!(b.next_delay_secs(), 5);
    assert_eq!(b.next_delay_secs(), 15);
    assert_eq!(b.next_delay_secs(), 30);
    assert_eq!(b.next_delay_secs(), 30);
    b.reset();
    assert_eq!(b.next_delay_secs(), 2);
}

// --- Calibration & Fingerprint Tests ---

#[test]
fn calibration_accepts_stable_hold_and_rejects_movement() {
    let fp = sample_fingerprint();
    let mut session = CalibrationSession::new("Desk Upright", fp.clone(), false);
    for i in 0..10 {
        let _ = session.push_frame(&upright_frame(i * 500), 0.5);
    }
    match session.finalize("2026-12-29T00:00:00Z") {
        CalibrationStatus::Ready(profile) => {
            assert_eq!(profile.name, "Desk Upright");
            assert!(profile.fingerprint.is_compatible_with(&fp));
        }
        other => panic!("expected Ready, got {other:?}"),
    }

    let mut moved = CalibrationSession::new("Shaky", fp, false);
    for i in 0..10 {
        let mut f = upright_frame(i * 500);
        if i % 2 == 0 {
            f.left_eye.x = 0.40;
            f.right_eye.x = 0.60;
        }
        let _ = moved.push_frame(&f, 0.5);
    }
    assert!(matches!(
        moved.finalize("2026-12-29T00:00:00Z"),
        CalibrationStatus::RejectedTooMuchMovement { .. }
    ));

    assert!(median_absolute_deviation(&[1.0, 1.0, 1.0]) < 1e-6);
}

#[test]
fn fingerprint_detects_stale_baseline() {
    let base = sample_fingerprint();
    let mut changed = base.clone();
    changed.model_version = "2.0.0".into();
    assert!(!base.is_compatible_with(&changed));
    assert_eq!(base.incompatibility_reasons(&changed).len(), 1);
}

// --- Config Migration & Atomic Save Tests ---

#[test]
fn config_migration_and_newer_schema_guard() {
    let legacy = r#"
debounce_seconds = 12.0
cooldown_seconds = 90.0
stand_up_minutes = 30
flip_x = true
"#;
    let res = parse_and_migrate_toml(legacy).unwrap();
    assert_eq!(res.migrated_from, Some(0));
    assert_eq!(res.config.schema_version, CURRENT_SCHEMA_VERSION);
    assert!((res.config.debounce_secs - 12.0).abs() < 1e-5);
    assert!((res.config.cooldown_secs - 90.0).abs() < 1e-5);
    assert_eq!(res.config.stand_up_minutes, 30);
    assert!(res.config.flip_x);

    let newer = "schema_version = 99\n";
    assert!(matches!(
        parse_and_migrate_toml(newer),
        Err(ConfigError::NewerSchema {
            found: 99,
            supported: 1
        })
    ));

    let malformed = "schema_version = [not-an-int";
    assert!(matches!(
        parse_and_migrate_toml(malformed),
        Err(ConfigError::MalformedToml(_))
    ));
}

#[test]
fn config_atomic_save_and_round_trip() {
    let dir = std::env::temp_dir().join(format!("situpright_core_test_{}", std::process::id()));
    let path = dir.join("config.toml");

    let mut cfg = ConfigV1::default();
    cfg.debounce_secs = 14.0;
    cfg.audio_enabled = false;

    save_config_atomic(&path, &cfg).unwrap();
    assert!(path.exists());
    assert!(!dir.join("config.toml.tmp").exists());

    let loaded = load_config(&path).unwrap();
    assert_eq!(loaded.config, cfg);
    let _ = std::fs::remove_dir_all(&dir);
}

// --- IPC Codec Round-Trip Test ---

#[test]
fn ipc_frame_round_trip() {
    let mut buf = Vec::new();
    let msg = DaemonToUi::PosePreview(PosePreviewDto {
        nose: LandmarkDto {
            x: 0.5,
            y: 0.35,
            conf: 0.9,
        },
        left_eye: LandmarkDto {
            x: 0.45,
            y: 0.30,
            conf: 0.9,
        },
        right_eye: LandmarkDto {
            x: 0.55,
            y: 0.30,
            conf: 0.9,
        },
        left_shoulder: LandmarkDto {
            x: 0.30,
            y: 0.65,
            conf: 0.9,
        },
        right_shoulder: LandmarkDto {
            x: 0.70,
            y: 0.65,
            conf: 0.9,
        },
    });
    write_frame(&mut buf, &msg).unwrap();
    let decoded: DaemonToUi = read_frame(&mut buf.as_slice()).unwrap();
    assert_eq!(decoded, msg);

    let mut buf2 = Vec::new();
    let cmd = UiToDaemon::StartCalibration {
        name: "Desk Upright".into(),
    };
    write_frame(&mut buf2, &cmd).unwrap();
    let decoded_cmd: UiToDaemon = read_frame(&mut buf2.as_slice()).unwrap();
    assert_eq!(decoded_cmd, cmd);
}
