# Platform Setup & Dependencies

This document lists build-time and runtime dependencies for **SitUpright** across Windows and Linux.

## Windows 10 (build 19041+) / Windows 11

- **Minimum OS:** Windows 10 version 2004 (build `19041`) is required for `WDA_EXCLUDEFROMCAPTURE` (hiding the overlay pill from screen-sharing tools).
- **Toolchain:** Rust `1.78+` (MSVC toolchain recommended) with Visual Studio Build Tools (`Desktop development with C++`).
- **Camera contention:** SitUpright opens the webcam via WinRT `MediaCapture` (`ExclusiveControl` or `SharedReadOnly` attach when another Frame Server client is active) and watches `ConsentStore\webcam\NonPackaged` while filtering out its own executable path.
- **Audio:** Uses `rodio` over WASAPI; streams are opened on demand per cue and dropped immediately afterward so Bluetooth headsets remain in A2DP/idle mode.
- **Optional GPU acceleration:** Build with `--features situpright-vision/gpu-directml` to enable DirectML execution with automatic fallback to CPU.

---

## Linux Build & Runtime Dependencies

### Debian / Ubuntu (stable baseline)

```sh
sudo apt-get update
sudo apt-get install -y \
    build-essential \
    pkg-config \
    libasound2-dev \
    libpipewire-0.3-dev \
    libwayland-dev \
    libx11-dev \
    libxfixes-dev \
    libxcb1-dev
```

- **glibc compatibility:** Release binaries bundle a pinned `libonnxruntime.so` next to the executable with `$ORIGIN` RPATH, built against the Debian stable glibc baseline so the same bundle runs on Debian, Arch, and Fedora. Distro package overrides can be placed earlier in `LD_LIBRARY_PATH`.

### Arch Linux

```sh
sudo pacman -S --needed \
    base-devel \
    pkgconf \
    alsa-lib \
    pipewire \
    wayland \
    libx11 \
    libxfixes \
    libxcb
```

### Fedora

```sh
sudo dnf install -y \
    @development-tools \
    pkgconf-pkg-config \
    alsa-lib-devel \
    pipewire-devel \
    wayland-devel \
    libX11-devel \
    libXfixes-devel \
    libxcb-devel
```

---

## Display Server & Compositor Notes

### KDE Plasma (Wayland)
- Full support for the top-center click-through overlay pill via `zwlr_layer_shell_v1` (empty `wl_region` input mask, `keyboard_interactivity = None`).
- System tray uses pure-Rust D-Bus `StatusNotifierItem` (`ksni`), which integrates natively with Plasma's `org.kde.StatusNotifierWatcher` host (no GTK3 / `libappindicator3` required).

### Hyprland / Sway (Wayland)
- Both compositors implement `zwlr_layer_shell_v1` and share the same Wayland backend as KDE Plasma.
- Ensure a bar providing `org.kde.StatusNotifierWatcher` (e.g., `waybar`, `ags`) is running if you want the system tray icon visible.

### X11 (Debian / Arch / Fedora)
- Uses an override-redirect window with a 32-bit ARGB visual, `XPutImage` upload of the `tiny-skia` premultiplied RGBA buffer, and XFixes `ShapeInput` for click-through.

### GNOME Wayland
- GNOME Mutter does not implement `zwlr_layer_shell_v1`. SitUpright automatically falls back to desktop notifications (`notify-rust`), audio cues, and tray status.

---

## Diagnostics

Run:

```sh
situpright --check-env
```

to verify camera access, tray-host availability, Wayland `zwlr_layer_shell_v1` / X11 support, audio device status, and config path permissions.
