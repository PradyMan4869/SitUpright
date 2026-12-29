//! Windows layered topmost click-through overlay pill.
//!
//! Uses direct pixel upload via `CreateDIBSection` + `UpdateLayeredWindow` with
//! `AC_SRC_ALPHA` (never `softbuffer`, which cannot drive per-pixel alpha).
//! Applies `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` only when running
//! on Windows 10 build >= 19041. Destroys the HWND and DIB completely on `hide()`.

use super::{OverlayError, OverlayMessage, OverlaySurface, PillRenderer};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

use windows_sys::Win32::Foundation::{COLORREF, HWND, POINT, SIZE};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    DIB_RGB_COLORS,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetSystemMetrics, RegisterClassW,
    SetWindowDisplayAffinity, ShowWindow, UpdateLayeredWindow, SM_CXSCREEN, SW_SHOWNOACTIVATE,
    ULW_ALPHA, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

const WDA_EXCLUDEFROMCAPTURE: u32 = 0x0000_0011;
const MIN_CAPTURE_EXCLUSION_BUILD: u32 = 19041;
const DEFAULT_PILL_WIDTH: u32 = 300;
const DEFAULT_PILL_HEIGHT: u32 = 46;
const TOP_MARGIN_PX: i32 = 14;

/// Check whether the running Windows build supports `WDA_EXCLUDEFROMCAPTURE`
/// (Windows 10 2004, build 19041+).
pub fn supports_capture_exclusion() -> bool {
    windows_build_number().map_or(false, |b| b >= MIN_CAPTURE_EXCLUSION_BUILD)
}

fn windows_build_number() -> Option<u32> {
    #[repr(C)]
    struct RtlOsVersionInfoW {
        dw_os_version_info_size: u32,
        dw_major_version: u32,
        dw_minor_version: u32,
        dw_build_number: u32,
        dw_platform_id: u32,
        sz_csd_version: [u16; 128],
    }

    #[link(name = "ntdll")]
    extern "system" {
        fn RtlGetVersion(lp_version_information: *mut RtlOsVersionInfoW) -> i32;
    }

    unsafe {
        let mut info: RtlOsVersionInfoW = std::mem::zeroed();
        info.dw_os_version_info_size = std::mem::size_of::<RtlOsVersionInfoW>() as u32;
        if RtlGetVersion(&mut info) == 0 {
            Some(info.dw_build_number)
        } else {
            None
        }
    }
}

pub struct Win32Overlay {
    hwnd: HWND,
    renderer: PillRenderer,
    class_registered: bool,
}

unsafe impl Send for Win32Overlay {}

impl Win32Overlay {
    pub fn new() -> Self {
        Self {
            hwnd: std::ptr::null_mut(),
            renderer: PillRenderer::new(),
            class_registered: false,
        }
    }

    fn class_name_wide() -> Vec<u16> {
        OsStr::new("SitUprightOverlayPill")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn ensure_window(&mut self, width: i32, height: i32) -> Result<HWND, OverlayError> {
        if !self.hwnd.is_null() {
            return Ok(self.hwnd);
        }

        let class_name = Self::class_name_wide();
        unsafe {
            let hinstance = GetModuleHandleW(std::ptr::null());
            if !self.class_registered {
                let wc = WNDCLASSW {
                    style: 0,
                    lpfnWndProc: Some(DefWindowProcW),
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
                self.class_registered = true;
            }

            let screen_w = GetSystemMetrics(SM_CXSCREEN);
            let x = (screen_w - width) / 2;
            let y = TOP_MARGIN_PX;

            let ex_style = WS_EX_TOPMOST
                | WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_NOACTIVATE
                | WS_EX_TOOLWINDOW;

            let hwnd = CreateWindowExW(
                ex_style,
                class_name.as_ptr(),
                class_name.as_ptr(),
                WS_POPUP,
                x,
                y,
                width,
                height,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinstance,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                return Err(OverlayError::Os("CreateWindowExW failed for overlay pill".into()));
            }

            if supports_capture_exclusion() {
                if SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) == 0 {
                    tracing::debug!("SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE) returned FALSE");
                }
            }

            self.hwnd = hwnd;
            Ok(hwnd)
        }
    }
}

impl Default for Win32Overlay {
    fn default() -> Self {
        Self::new()
    }
}

impl OverlaySurface for Win32Overlay {
    fn show(&mut self, msg: &OverlayMessage) -> Result<(), OverlayError> {
        let rendered = self
            .renderer
            .render(DEFAULT_PILL_WIDTH, DEFAULT_PILL_HEIGHT, msg.kind);
        if rendered.rgba_premultiplied.is_empty() {
            return Err(OverlayError::Render("pill renderer produced empty buffer".into()));
        }

        let w = rendered.width as i32;
        let h = rendered.height as i32;
        let hwnd = self.ensure_window(w, h)?;

        unsafe {
            let screen_dc = GetDC(std::ptr::null_mut());
            if screen_dc.is_null() {
                return Err(OverlayError::Os("GetDC(NULL) failed".into()));
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_null() {
                ReleaseDC(std::ptr::null_mut(), screen_dc);
                return Err(OverlayError::Os("CreateCompatibleDC failed".into()));
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: (rendered.width * rendered.height * 4),
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [std::mem::zeroed(); 1],
            };

            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let hbm = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            if hbm.is_null() || bits.is_null() {
                if !hbm.is_null() {
                    DeleteObject(hbm);
                }
                DeleteDC(mem_dc);
                ReleaseDC(std::ptr::null_mut(), screen_dc);
                return Err(OverlayError::Os("CreateDIBSection failed".into()));
            }

            // Convert premultiplied RGBA -> premultiplied BGRA for Win32 32bpp DIB.
            let dst = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
            for (src_px, dst_px) in rendered
                .rgba_premultiplied
                .chunks_exact(4)
                .zip(dst.chunks_exact_mut(4))
            {
                dst_px[0] = src_px[2]; // B
                dst_px[1] = src_px[1]; // G
                dst_px[2] = src_px[0]; // R
                dst_px[3] = src_px[3]; // A
            }

            let old_obj = SelectObject(mem_dc, hbm);
            let screen_w = GetSystemMetrics(SM_CXSCREEN);
            let dst_pos = POINT {
                x: (screen_w - w) / 2,
                y: TOP_MARGIN_PX,
            };
            let size = SIZE { cx: w, cy: h };
            let src_pos = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };

            let ok = UpdateLayeredWindow(
                hwnd,
                screen_dc,
                &dst_pos,
                &size,
                mem_dc,
                &src_pos,
                COLORREF::default(),
                &blend,
                ULW_ALPHA,
            );

            SelectObject(mem_dc, old_obj);
            DeleteObject(hbm);
            DeleteDC(mem_dc);
            ReleaseDC(std::ptr::null_mut(), screen_dc);

            if ok == 0 {
                return Err(OverlayError::Os("UpdateLayeredWindow failed".into()));
            }

            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }

        Ok(())
    }

    fn hide(&mut self) {
        if !self.hwnd.is_null() {
            unsafe {
                DestroyWindow(self.hwnd);
            }
            self.hwnd = std::ptr::null_mut();
        }
    }

    fn backend_name(&self) -> &'static str {
        "win32-layered"
    }
}

impl Drop for Win32Overlay {
    fn drop(&mut self) {
        self.hide();
    }
}
