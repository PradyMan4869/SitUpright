//! Linux system tray via pure-Rust D-Bus `StatusNotifierItem` (`ksni`).
//!
//! Zero GTK3 / `libappindicator3` runtime dependencies.
//!
//! ## Host Requirement
//! Displays a tray icon only when the desktop session exposes a
//! `org.kde.StatusNotifierWatcher` D-Bus service (e.g. KDE Plasma, Waybar on
//! Hyprland/Sway, or a panel with SNI support). On stock GNOME Wayland without
//! an AppIndicator extension, the app remains functional via overlay/audio/IPC
//! and desktop notifications.

use crate::TrayCommand;
use std::sync::mpsc::Sender;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum TrayError {
    #[error("StatusNotifierItem tray error: {0}")]
    Os(String),
}

/// Snapshot of state shown in the tray menu.
#[derive(Debug, Clone, Default)]
pub struct TrayState {
    pub paused: bool,
    pub baselines: Vec<String>,
    pub active_baseline: Option<String>,
}

struct SitUprightTray {
    state: TrayState,
    cmd_tx: Sender<TrayCommand>,
}

impl ksni::Tray for SitUprightTray {
    fn id(&self) -> String {
        "situpright".into()
    }

    fn title(&self) -> String {
        "SitUpright".into()
    }

    fn icon_name(&self) -> String {
        if self.state.paused {
            "media-playback-pause-symbolic".into()
        } else {
            "camera-web-symbolic".into()
        }
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::*;

        let pause_label = if self.state.paused {
            "Resume"
        } else {
            "Pause"
        };

        let mut items: Vec<ksni::MenuItem<Self>> = vec![
            StandardItem {
                label: pause_label.into(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.cmd_tx.send(TrayCommand::PauseResume);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Snooze".into(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.cmd_tx.send(TrayCommand::Snooze);
                }),
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
        ];

        for name in &self.state.baselines {
            let baseline_name = name.clone();
            let active = self.state.active_baseline.as_deref() == Some(name.as_str());
            items.push(
                CheckmarkItem {
                    label: name.clone(),
                    checked: active,
                    activate: Box::new(move |this: &mut Self| {
                        let _ = this
                            .cmd_tx
                            .send(TrayCommand::SwitchBaseline(baseline_name.clone()));
                    }),
                    ..Default::default()
                }
                .into(),
            );
        }

        items.extend([
            StandardItem {
                label: "Add Baseline...".into(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.cmd_tx.send(TrayCommand::AddBaseline);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Calibrate Lighting".into(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.cmd_tx.send(TrayCommand::CalibrateLighting);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Reset Stand-Up Timer".into(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.cmd_tx.send(TrayCommand::ResetStandUpTimer);
                }),
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            StandardItem {
                label: "Settings...".into(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.cmd_tx.send(TrayCommand::OpenSettings);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Open Config".into(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.cmd_tx.send(TrayCommand::OpenConfig);
                }),
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            StandardItem {
                label: "Quit".into(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.cmd_tx.send(TrayCommand::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]);

        items
    }
}

/// Handle to the running `ksni` StatusNotifierItem service.
pub struct LinuxTray {
    handle: ksni::blocking::Handle<SitUprightTray>,
}

impl LinuxTray {
    pub fn start(initial: TrayState, cmd_tx: Sender<TrayCommand>) -> Result<Self, TrayError> {
        use ksni::blocking::TrayMethods;

        let service = SitUprightTray {
            state: initial,
            cmd_tx,
        };
        let handle = service
            .spawn()
            .map_err(|e| TrayError::Os(format!("ksni spawn failed: {e}")))?;
        Ok(Self { handle })
    }

    pub fn update_state(&self, state: TrayState) {
        self.handle.update(move |tray| {
            tray.state = state;
        });
    }

    pub fn stop(&mut self) {
        self.handle.shutdown();
    }
}

impl Drop for LinuxTray {
    fn drop(&mut self) {
        self.stop();
    }
}
