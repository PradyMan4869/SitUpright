# SitUpright

Local-only Rust background utility that monitors sitting posture (forward lean, lateral tilt, and confidence-gated rounded shoulders) and ambient room lighting using your laptop webcam—without ever storing images or video on disk.

## Highlights

- **Zero disk persistence of camera data:** Webcam frames live only in a single reused in-memory buffer (`LatestFrameSlot`, drop-oldest) and are zeroized on release, yield, sleep/lock, and exit. Only numeric baseline stats and scalar config settings are stored in `config.toml`.
- **Multi-baseline calibration:** Save and switch named upright baselines for different chairs, desks, laptop lid angles, or postures. Each baseline is fingerprinted against `{model_id, model_version, feature_formula_version, camera_device_id, aspect_ratio}` so upgrades never apply stale thresholds.
- **Lighting & privacy-shutter awareness:** Range-normalized luma (BT.601 limited-range YUV and Rec. 709 RGB), face-vs-background ROI contrast, spatial-variance shutter detection (`Occluded`), and Laplacian noise-floor proxy fallback for auto-exposure.
- **Camera yielding:** Video-call apps take precedence. Windows uses WinRT `MediaCapture` (`ExclusiveControl` with `SharedReadOnly` attach fallback) and self-filtered `ConsentStore\webcam` detection; Linux prefers PipeWire with V4L2 fallback and reactive `EBUSY` exponential backoff.
- **Low resource usage:** CPU-default ONNX Runtime (`ort`) sampling at `0.5–1 Hz` with optional Windows `gpu-directml` feature flag. Targets: `≤ 35 MB` idle RSS, `≤ 3%` of one CPU core.
- **Alerts & stand-up timer:** Bundled Ogg Vorbis audio cues played on demand (`rodio`), top-center click-through overlay pill (`tiny-skia` on Win32 `UpdateLayeredWindow` with `WDA_EXCLUDEFROMCAPTURE` on Win10 2004+, Wayland `zwlr_layer_shell_v1` for KDE Plasma/Hyprland/Sway, X11 ARGB + XFixes `ShapeInput`, desktop notification fallback), and a configurable 20–30 minute stand-up timer with away auto-reset.

## Workspace Layout

| Crate | Purpose |
|---|---|
| `crates/situpright-core` | Pure posture geometry, lighting/shutter math, state machine, calibration, versioned atomic TOML config, IPC DTOs (zero OS/ML/GUI deps) |
| `crates/situpright-capture` | Cross-platform `FrameSource` backends (WinRT, PipeWire, V4L2, `MockFrameSource`) |
| `crates/situpright-vision` | Bounded size-1 `LatestFrameSlot`, pure-Rust SHA-256 model verifier, `VisionWorker`, optional `onnx` / `gpu-directml` features |
| `crates/situpright-platform` | On-demand Ogg Vorbis audio, Win32 & Linux `ksni` trays, `tiny-skia` overlay pill backends, power/lock watcher, single-instance lock, IPC |
| `crates/situpright-ui` | Ephemeral `--ui` settings & calibration subprocess model (live in-memory skeleton preview via IPC, zero raw pixels) |
| `crates/situpright-app` | Resident `situpright` binary (`--minimized`, `--calibrate`, `--ui`, `--check-env`) |

## Build & Test

Keep caches and build artifacts on `D:` if desired:

```powershell
$env:CARGO_HOME = "D:\cargo_cache"
$env:CARGO_TARGET_DIR = "D:\Projects\SitUpright\target"
cargo check --workspace --all-targets
cargo test --workspace
cargo clippy --workspace --all-targets
cargo run -p situpright-app -- --check-env
```

See [docs/platform-setup.md](docs/platform-setup.md) for Windows and Linux (Debian, Arch, Fedora) dependencies, and [assets/models/README.md](assets/models/README.md) for dropping in a quantized `.onnx` pose model and running `examples/model_spike.rs`.

## Status

- **Verified on Windows:** `cargo check`, `cargo test` (`46/46` passing), and `cargo clippy` pass.
- **Next steps:** Replace placeholder Ogg Vorbis clips in `assets/audio/`, add a pretrained quantized `.onnx` model, run `examples/model_spike.rs` on your webcam, and validate Linux backends on live KDE Plasma / Hyprland / Sway / X11 hardware.

## License

MIT OR Apache-2.0
