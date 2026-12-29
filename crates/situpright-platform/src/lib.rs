//! OS integration layer for SitUpright.
//!
//! Includes:
//! - On-demand Ogg Vorbis audio playback (`audio`)
//! - System tray (`tray_win` on Windows, `tray_linux` via `ksni` on Linux)
//! - Expandable click-through overlay pill (`overlay`)
//! - Sleep/wake and session lock/unlock watcher (`power`)
//! - Single-instance lock (`single_instance`)
//! - Length-prefixed JSON-line IPC over named pipe / Unix domain socket (`ipc`)

pub mod audio;
pub mod ipc;
pub mod overlay;
pub mod power;
pub mod single_instance;
#[cfg(target_os = "linux")]
pub mod tray_linux;
#[cfg(target_os = "windows")]
pub mod tray_win;

/// Commands emitted by the system tray menu on both Windows and Linux.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayCommand {
    PauseResume,
    Snooze,
    SwitchBaseline(String),
    AddBaseline,
    CalibrateLighting,
    ResetStandUpTimer,
    OpenSettings,
    OpenConfig,
    Quit,
}

pub use audio::{play_cue, play_cue_async, play_ogg_bytes, AudioCue, AudioError};
pub use ipc::{default_endpoint, IpcClient, IpcError, IpcServer, IpcStream};
pub use overlay::{
    create_default_overlay, OverlayError, OverlayKind, OverlayMessage, OverlaySurface,
    PillRenderer, RenderedPill,
};
pub use power::{PowerError, PowerEvent, PowerWatcher};
pub use single_instance::{SingleInstanceError, SingleInstanceGuard};
#[cfg(target_os = "linux")]
pub use tray_linux::{LinuxTray, TrayError, TrayState};
#[cfg(target_os = "windows")]
pub use tray_win::{TrayError, TrayState, WindowsTray};
