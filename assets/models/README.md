# SitUpright Pose Models

This directory holds the bundled quantized ONNX pose estimation model used by `situpright-vision`.

> **Privacy note:** Inference runs strictly locally in RAM. Camera frames are never saved to disk, cached, or uploaded.

## Model Selection Candidates (Spike)

The pre-implementation spike (`examples/model_spike.rs`) compares three upper-body-capable pose models on cropped laptop webcam frames:

| Candidate | Keypoints | Format / Target Size | License Check Required | Notes |
|---|---|---|---|---|
| **MoveNet Lightning** (`movenet_lightning_int8.onnx` / `fp16`) | 17 (nose `0`, eyes `1,2`, ears `3,4`, shoulders `5,6`) | Quantized ONNX, `≤ 12 MB` | Apache-2.0 (verify redistribution notice for converted weights) | Fast CPU baseline; check upper-body stability without hips |
| **BlazePose Lite** (`blazepose_lite.onnx`) | 33 (includes pseudo-3D `z`) | Quantized ONNX, `≤ 12 MB` | Apache-2.0 (verify source conversion) | Pseudo-3D `z` may help forward lean / rounded shoulders |
| **RTMPose-t** (`rtmpose_tiny.onnx`) | 17 (COCO) | Quantized ONNX, `≤ 12 MB` | Apache-2.0 (OpenMMLab; verify exported weights) | Strong keypoint stability; check CPU latency on baseline laptop core |

### Acceptance Criteria

1. Keypoint stability on upper-body crops without hips (neutral, forward lean, rounded shoulders, lateral tilt, hoodie, dim room, shifted lid angle).
2. CPU inference latency `< 50 ms` on a baseline x86_64 laptop core (hard ceiling `500 ms`, target `10–40 ms` at `0.5–1 Hz`).
3. Model file size `≤ 12 MB` (total release bundle target `≤ 50 MB` including pinned ONNX Runtime library).
4. Permissive license allowing local bundling.

Once selected, freeze `model_id`, `model_version`, and `feature_formula_version` in `situpright-core` and update baseline compatibility fingerprints.

## Expected Placement & Packaging

Place the verified quantized ONNX file in this directory with its expected filename, for example:

```text
assets/models/
├── README.md
└── movenet_lightning_int8.onnx   # (not committed until selected & verified)
```

For release builds:
- Bundle the selected `.onnx` model and pinned `onnxruntime.dll` (Windows) / `libonnxruntime.so` (Linux, with `$ORIGIN` RPATH targeting the Debian stable glibc baseline) alongside the executable.
- Verify the model file's SHA-256 checksum at load/build time using `situpright_vision::verify_model_sha256` before creating an `ort` session.

## SHA-256 Verification

Compute the digest locally before recording it in release metadata:

- **Windows (PowerShell):**
  ```powershell
  Get-FileHash -Algorithm SHA256 .\assets\models\movenet_lightning_int8.onnx
  ```
- **Linux:**
  ```bash
  sha256sum assets/models/movenet_lightning_int8.onnx
  ```

At runtime, pass the lowercase hex digest into `situpright_vision::verify_model_sha256(path, expected_hex)` (or `verify_bytes_sha256(bytes, expected_hex)`). Mismatches fail closed with `VisionError::ChecksumMismatch`.

## Running the Model Spike

Run the comparison scaffold against local synthetic/webcam frames (no frames are written to disk):

```bash
cargo run --example model_spike
```

To enable real ONNX Runtime execution when the `ort` binaries and model files are present locally:

```bash
cargo run --example model_spike --features onnx
```
