//! Windows system tray implementation using Win32 `Shell_NotifyIconW`.

use crate::TrayCommand;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::mpsc::Sender;
use thiserror::Error;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, PeekMessageW, RegisterClassW, SetForegroundWindow,
    TrackPopupMenu, TranslateMessage, HWND_MESSAGE, MF_SEPARATOR, MF_STRING, MSG, PM_REMOVE,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, WM_APP, WM_LBUTTONDBLCLK, WM_RBUTTONUP, WNDCLASSW,
};

const WM_TRAY_CALLBACK: u32 = WM_APP + 101;
const ID_PAUSE_RESUME: usize = 1001;
const ID_SNOOZE: usize = 1002;
const ID_ADD_BASELINE: usize = 1003;
const ID_CALIBRATE_LIGHTING: usize = 1004;
const ID_RESET_TIMER: usize = 1005;
const ID_OPEN_SETTINGS: usize = 1006;
const ID_OPEN_CONFIG: usize = 1007;
const ID_QUIT: usize = 1008;
const ID_BASELINE_BASE: usize = 2000;

#[derive(Debug, Error)]
pub enum TrayError {
    #[error("Win32 tray error: {0}")]
    Os(String),
}

/// Snapshot of state shown in the tray menu.
#[derive(Debug, Clone, Default)]
pub struct TrayState {
    pub paused: bool,
    pub baselines: Vec<String>,
    pub active_baseline: Option<String>,
}

/// Handle to the running Win32 tray thread.
pub struct WindowsTray {
    stop_tx: Option<Sender<()>>,
    state_tx: Option<Sender<TrayState>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl WindowsTray {
    pub fn start(initial: TrayState, cmd_tx: Sender<TrayCommand>) -> Result<Self, TrayError> {
        let (stop_tx, stop_rx) = std::sync::mpsc::channel();
        let (state_tx, state_rx) = std::sync::mpsc::channel();

        let join = std::thread::Builder::new()
            .name("situpright-tray-win".into())
            .spawn(move || {
                if let Err(err) = run_tray_loop(initial, cmd_tx, state_rx, stop_rx) {
                    tracing::warn!(error = %err, "Windows tray loop exited with error");
                }
            })
            .map_err(|e| TrayError::Os(e.to_string()))?;

        Ok(Self {
            stop_tx: Some(stop_tx),
            state_tx: Some(state_tx),
            join: Some(join),
        })
    }

    pub fn update_state(&self, state: TrayState) {
        if let Some(ref tx) = self.state_tx {
            let _ = tx.send(state);
        }
    }

    pub fn stop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for WindowsTray {
    fn drop(&mut self) {
        self.stop();
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

struct TrayContext {
    state: TrayState,
    cmd_tx: Sender<TrayCommand>,
}

fn run_tray_loop(
    initial: TrayState,
    cmd_tx: Sender<TrayCommand>,
    state_rx: std::sync::mpsc::Receiver<TrayState>,
    stop_rx: std::sync::mpsc::Receiver<()>,
) -> Result<(), TrayError> {
    use std::sync::{Mutex, OnceLock};

    static CTX: OnceLock<Mutex<Option<TrayContext>>> = OnceLock::new();
    let slot = CTX.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(TrayContext {
            state: initial,
            cmd_tx,
        });
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_TRAY_CALLBACK {
            let event = lparam as u32;
            if event == WM_RBUTTONUP || event == WM_LBUTTONDBLCLK {
                show_popup_menu(hwnd, CTX.get());
                return 0;
            }
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    unsafe fn show_popup_menu(
        hwnd: HWND,
        ctx_lock: Option<&Mutex<Option<TrayContext>>>,
    ) {
        let Some(lock) = ctx_lock else { return };
        let (paused, baselines, active_baseline, cmd_tx) = {
            let Ok(guard) = lock.lock() else { return };
            let Some(ref ctx) = *guard else { return };
            (
                ctx.state.paused,
                ctx.state.baselines.clone(),
                ctx.state.active_baseline.clone(),
                ctx.cmd_tx.clone(),
            )
        };

        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }

        let pause_label = if paused { "Resume" } else { "Pause" };
        let w = to_wide(pause_label);
        AppendMenuW(menu, MF_STRING, ID_PAUSE_RESUME, w.as_ptr());
        let w = to_wide("Snooze");
        AppendMenuW(menu, MF_STRING, ID_SNOOZE, w.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());

        for (idx, name) in baselines.iter().enumerate() {
            let prefix = if active_baseline.as_deref() == Some(name.as_str()) {
                "● "
            } else {
                "   "
            };
            let label = to_wide(&format!("{prefix}{name}"));
            AppendMenuW(menu, MF_STRING, ID_BASELINE_BASE + idx, label.as_ptr());
        }
        let w = to_wide("Add Baseline...");
        AppendMenuW(menu, MF_STRING, ID_ADD_BASELINE, w.as_ptr());
        let w = to_wide("Calibrate Lighting");
        AppendMenuW(menu, MF_STRING, ID_CALIBRATE_LIGHTING, w.as_ptr());
        let w = to_wide("Reset Stand-Up Timer");
        AppendMenuW(menu, MF_STRING, ID_RESET_TIMER, w.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        let w = to_wide("Settings...");
        AppendMenuW(menu, MF_STRING, ID_OPEN_SETTINGS, w.as_ptr());
        let w = to_wide("Open Config");
        AppendMenuW(menu, MF_STRING, ID_OPEN_CONFIG, w.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        let w = to_wide("Quit");
        AppendMenuW(menu, MF_STRING, ID_QUIT, w.as_ptr());

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | 0x0100, // TPM_RETURNCMD
            pt.x,
            pt.y,
            0,
            hwnd,
            std::ptr::null(),
        ) as usize;
        DestroyMenu(menu);

        let tray_cmd = match cmd {
            ID_PAUSE_RESUME => Some(TrayCommand::PauseResume),
            ID_SNOOZE => Some(TrayCommand::Snooze),
            ID_ADD_BASELINE => Some(TrayCommand::AddBaseline),
            ID_CALIBRATE_LIGHTING => Some(TrayCommand::CalibrateLighting),
            ID_RESET_TIMER => Some(TrayCommand::ResetStandUpTimer),
            ID_OPEN_SETTINGS => Some(TrayCommand::OpenSettings),
            ID_OPEN_CONFIG => Some(TrayCommand::OpenConfig),
            ID_QUIT => Some(TrayCommand::Quit),
            id if id >= ID_BASELINE_BASE => baselines
                .get(id - ID_BASELINE_BASE)
                .cloned()
                .map(TrayCommand::SwitchBaseline),
            _ => None,
        };
        if let Some(c) = tray_cmd {
            let _ = cmd_tx.send(c);
        }
    }

    let class_name = to_wide("SitUprightTrayWindow");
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
            return Err(TrayError::Os("failed to create tray message window".into()));
        }

        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY_CALLBACK;
        let tip = to_wide("SitUpright");
        let len = tip.len().min(nid.szTip.len());
        nid.szTip[..len].copy_from_slice(&tip[..len]);

        if Shell_NotifyIconW(NIM_ADD, &nid) == 0 {
            tracing::warn!("Shell_NotifyIconW(NIM_ADD) returned FALSE");
        }

        let mut msg: MSG = std::mem::zeroed();
        loop {
            while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            while let Ok(new_state) = state_rx.try_recv() {
                if let Ok(mut guard) = slot.lock() {
                    if let Some(ref mut ctx) = *guard {
                        ctx.state = new_state;
                    }
                }
            }
            match stop_rx.recv_timeout(std::time::Duration::from_millis(100)) {
                Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
        }

        Shell_NotifyIconW(NIM_DELETE, &nid);
        DestroyWindow(hwnd);
    }

    if let Ok(mut guard) = slot.lock() {
        *guard = None;
    }
    Ok(())
}
