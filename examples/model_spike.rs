//! Temporary pose model comparison spike scaffold.
//!
//! Benchmarks candidate upper-body pose estimators (MoveNet Lightning, BlazePose Lite,
//! RTMPose-t) strictly in RAM using synthetic or live frames. **No frames are ever saved
//! to disk.**
//!
//! Run with:
//! `cargo run --example model_spike`

use situpright_capture::{FrameBuffer, FrameSource, MockFrameSource, PixelFormat};
use situpright_vision::{PoseEstimator, StubPoseEstimator};
use std::time::Instant;

struct CandidateSpec {
    name: &'static str,
    model_file: &'static str,
    keypoints: u32,
    size_budget_mb: f32,
    license: &'static str,
}

const CANDIDATES: &[CandidateSpec] = &[
    CandidateSpec {
        name: "MoveNet Lightning (INT8/FP16)",
        model_file: "assets/models/movenet_lightning_int8.onnx",
        keypoints: 17,
        size_budget_mb: 12.0,
        license: "Apache-2.0",
    },
    CandidateSpec {
        name: "BlazePose Lite",
        model_file: "assets/models/blazepose_lite.onnx",
        keypoints: 33,
        size_budget_mb: 12.0,
        license: "Apache-2.0",
    },
    CandidateSpec {
        name: "RTMPose-t",
        model_file: "assets/models/rtmpose_tiny.onnx",
        keypoints: 17,
        size_budget_mb: 12.0,
        license: "Apache-2.0",
    },
];

fn main() {
    println!("SitUpright Pose Model Spike (in-RAM only, zero frames written to disk)");
    println!("---------------------------------------------------------------------");

    let mut source = MockFrameSource::new(256, 192, PixelFormat::Rgb24, 132);
    source.open(None).expect("open mock frame source");
    let mut frame = FrameBuffer::empty();

    let iterations = 10u32;

    for spec in CANDIDATES {
        let mut estimator = StubPoseEstimator::upright();
        let mut total_ms = 0.0_f64;
        let mut max_ms = 0.0_f64;

        for _ in 0..iterations {
            source.read_frame(&mut frame).expect("read mock frame");
            let t0 = Instant::now();
            let _ = estimator.estimate(&frame).expect("estimate pose");
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            total_ms += dt;
            max_ms = max_ms.max(dt);
        }

        let avg_ms = total_ms / iterations as f64;
        let model_exists = std::path::Path::new(spec.model_file).exists();
        println!(
            "{} | kpts={} | budget<={:.0}MB | license={} | weights_present={} | stub_avg={:.3}ms max={:.3}ms",
            spec.name, spec.keypoints, spec.size_budget_mb, spec.license, model_exists, avg_ms, max_ms
        );
    }

    frame.zeroize();
    source.close();
    println!("Done. Frame buffer zeroized.");
}
