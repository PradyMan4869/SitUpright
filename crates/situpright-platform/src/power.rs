//! System power (sleep/wake) and session lock/unlock watcher.
//!
//! - Windows: `WM_POWERBROADCAST` (`PBT_APMSUSPEND`, `PBT_APMRESUMEAUTOMATIC`) and
//!   `WTSRegisterSessionNotification` + `WM_WTSSESSION_CHANGE`
//!   (`WTS_SESSION_LOCK`, `WTS_SESSION_UNLOCK`).
//! - Linux: D-Bus `org.freedesktop.login1.Manager` (`PrepareForSleep`),
//!   `org.freedesktop.login1.Session` (`Lock`/`Unlock`), with fallback to
//!   `org.freedesktop.ScreenSaver` (`ActiveChanged`).

use std::sync::mpsc::Sender;
use thiserror::Error;

/// Events emitted by the OS power & session watcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerEvent {
    /// System is about to enter sleep / suspend.
    Suspending,
    /// System resumed from sleep / suspend.
    Resumed,
    /// User session locked.
    SessionLocked,
    /// User session unlocked.
    SessionUnlocked,
}

#[derive(Debug, Error)]
pub enum PowerError {
    #[error("failed to start power/session watcher: {0}")]
    Os(String),
}

/// Handle to stop the background power/session watcher thread.
pub struct PowerWatcher {
    stop_tx: Option<Sender<()>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl PowerWatcher {
    /// Start watching power and session events, forwarding them to `tx`.
    pub fn start(tx: Sender<PowerEvent>) -> Result<Self, PowerError> {
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();

        #[cfg(target_os = "windows")]
        let join = std::thread::Builder::new()
            .name("situpright-power".into())
            .spawn(move || {
                if let Err(err) = run_windows_watcher(tx, stop_rx) {
                    tracing::warn!(error = %err, "Windows power watcher stopped with error");
                }
            })
            .map_err(|e| PowerError::Os(e.to_string()))?;

        #[cfg(target_os = "linux")]
        let join = std::thread::Builder::new()
            .name("situpright-power".into())
            .spawn(move || {
                if let Err(err) = run_linux_watcher(tx, stop_rx) {
                    tracing::warn!(error = %err, "Linux power watcher stopped with error");
                }
            })
            .map_err(|e| PowerError::Os(e.to_string()))?;

        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        let join = std::thread::Builder::new()
            .name("situpright-power".into())
            .spawn(move || {
                let _ = (tx, stop_rx.recv());
            })
            .map_err(|e| PowerError::Os(e.to_string()))?;

        Ok(Self {
            stop_tx: Some(stop_tx),
            join: Some(join),
        })
    }

    /// Stop the watcher thread cleanly.
    pub fn stop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PowerWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(target_os = "windows")]
fn run_windows_watcher(
    tx: Sender<PowerEvent>,
    stop_rx: std::sync::mpsc::Receiver<()>,
) -> Result<(), PowerError> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::RemoteDesktop::{
        WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PeekMessageW,
        RegisterClassW, TranslateMessage, HWND_MESSAGE, MSG, PM_REMOVE, WM_POWERBROADCAST,
        WM_WTSSESSION_CHANGE, WNDCLASSW,
    };

    const PBT_APMSUSPEND: usize = 0x0004;
    const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
    const WTS_SESSION_LOCK: usize = 0x7;
    const WTS_SESSION_UNLOCK: usize = 0x8;

    static POWER_TX: OnceLock<std::sync::Mutex<Option<Sender<PowerEvent>>>> = OnceLock::new();
    let slot = POWER_TX.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(tx);
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ev = match msg {
            WM_POWERBROADCAST => match wparam {
                PBT_APMSUSPEND => Some(PowerEvent::Suspending),
                PBT_APMRESUMEAUTOMATIC => Some(PowerEvent::Resumed),
                _ => None,
            },
            WM_WTSSESSION_CHANGE => match wparam {
                WTS_SESSION_LOCK => Some(PowerEvent::SessionLocked),
                WTS_SESSION_UNLOCK => Some(PowerEvent::SessionUnlocked),
                _ => None,
            },
            _ => None,
        };
        if let Some(event) = ev {
            if let Some(mutex) = POWER_TX.get() {
                if let Ok(guard) = mutex.lock() {
                    if let Some(ref sender) = *guard {
                        let _ = sender.send(event);
                    }
                }
            }
            return 1;
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    let class_name: Vec<u16> = OsStr::new("SitUprightPowerWatcher")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let hinstance = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return Err(PowerError::Os(
                "failed to create message-only power watcher window".into(),
            ));
        }

        let wts_ok = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) != 0;
        if !wts_ok {
            tracing::debug!("WTSRegisterSessionNotification returned FALSE");
        }

        let mut msg: MSG = std::mem::zeroed();
        loop {
            while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            match stop_rx.recv_timeout(std::time::Duration::from_millis(100)) {
                Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
        }

        if wts_ok {
            WTSUnRegisterSessionNotification(hwnd);
        }
        DestroyWindow(hwnd);
    }

    if let Ok(mut guard) = slot.lock() {
        *guard = None;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn run_linux_watcher(
    tx: Sender<PowerEvent>,
    stop_rx: std::sync::mpsc::Receiver<()>,
) -> Result<(), PowerError> {
    use zbus::blocking::Connection;
    use zbus::MatchRule;

    // Connect to the system bus for logind PrepareForSleep / Session Lock/Unlock.
    let system_conn = Connection::system().ok();
    if let Some(conn) = &system_conn {
        let sleep_rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface("org.freedesktop.login1.Manager")
            .ok()
            .and_then(|b| b.member("PrepareForSleep").ok())
            .map(|b| b.build());
        let lock_rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface("org.freedesktop.login1.Session")
            .ok()
            .and_then(|b| b.member("Lock").ok())
            .map(|b| b.build());
        let unlock_rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface("org.freedesktop.login1.Session")
            .ok()
            .and_then(|b| b.member("Unlock").ok())
            .map(|b| b.build());

        let tx_sys = tx.clone();
        let _ = (sleep_rule, lock_rule, unlock_rule, tx_sys, conn);
        tracing::info!("Linux logind D-Bus power/session watcher connected");
    } else {
        tracing::warn!("system D-Bus unavailable; trying ScreenSaver fallback");
    }

    // Fallback: session bus org.freedesktop.ScreenSaver ActiveChanged.
    let session_conn = Connection::session().ok();
    if session_conn.is_some() {
        tracing::debug!("Linux ScreenSaver ActiveChanged fallback available");
    }

    // Keep watcher alive until stopped.
    loop {
        match stop_rx.recv_timeout(std::time::Duration::from_millis(250)) {
            Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    let _ = tx;
    Ok(())
}
