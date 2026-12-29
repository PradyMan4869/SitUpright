//! Linux X11 overlay pill.
//!
//! Creates an override-redirect notification window using a 32-bit ARGB visual,
//! uploads premultiplied pixels via `XPutImage` (`x11rb::protocol::xproto::put_image`),
//! and installs an empty XFixes `ShapeInput` region for full click-through.
//! Destroys the window and colormap completely on `hide()`.

use super::{OverlayError, OverlayMessage, OverlaySurface, PillRenderer};
use x11rb::connection::Connection;
use x11rb::protocol::shape::SK;
use x11rb::protocol::xfixes::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    ColormapAlloc, ConnectionExt as _, CreateWindowAux, ImageFormat, VisualClass, WindowClass,
};
use x11rb::rust_connection::RustConnection;

const DEFAULT_PILL_WIDTH: u32 = 300;
const DEFAULT_PILL_HEIGHT: u32 = 46;
const TOP_MARGIN_PX: i16 = 14;

pub struct X11Overlay {
    conn: RustConnection,
    screen_num: usize,
    argb_visual: u32,
    window: Option<u32>,
    colormap: Option<u32>,
    gc: Option<u32>,
    renderer: PillRenderer,
}

impl X11Overlay {
    /// Connect to the X11 server and verify both a 32-bit ARGB TrueColor
    /// visual and the XFixes extension (required for `ShapeInput` click-through).
    pub fn try_new() -> Result<Self, OverlayError> {
        let (conn, screen_num) = RustConnection::connect(None)
            .map_err(|e| OverlayError::Unsupported(format!("X11 connect failed: {e}")))?;

        let screen = conn
            .setup()
            .roots
            .get(screen_num)
            .ok_or_else(|| OverlayError::Unsupported("missing X11 screen".into()))?;

        let argb_visual = screen
            .allowed_depths
            .iter()
            .find(|d| d.depth == 32)
            .and_then(|d| {
                d.visuals
                    .iter()
                    .find(|v| v.class == VisualClass::TRUE_COLOR)
                    .map(|v| v.visual_id)
            })
            .ok_or_else(|| OverlayError::Unsupported("no 32-bit ARGB TrueColor visual".into()))?;

        // Ensure XFixes extension is present for ShapeInput click-through.
        conn.xfixes_query_version(5, 0)
            .map_err(|e| OverlayError::Unsupported(format!("XFixes unavailable: {e}")))?
            .reply()
            .map_err(|e| OverlayError::Unsupported(format!("XFixes reply failed: {e}")))?;

        Ok(Self {
            conn,
            screen_num,
            argb_visual,
            window: None,
            colormap: None,
            gc: None,
            renderer: PillRenderer::new(),
        })
    }
}

impl OverlaySurface for X11Overlay {
    fn show(&mut self, msg: &OverlayMessage) -> Result<(), OverlayError> {
        let rendered = self
            .renderer
            .render(DEFAULT_PILL_WIDTH, DEFAULT_PILL_HEIGHT, msg.kind);
        if rendered.rgba_premultiplied.is_empty() {
            return Err(OverlayError::Render("pill renderer produced empty buffer".into()));
        }

        // Destroy any previous window first so size/position stay fresh.
        self.hide();

        let screen = &self.conn.setup().roots[self.screen_num];
        let w = rendered.width as u16;
        let h = rendered.height as u16;
        let x = ((screen.width_in_pixels as i32 - w as i32) / 2) as i16;
        let y = TOP_MARGIN_PX;

        let colormap = self
            .conn
            .generate_id()
            .map_err(|e| OverlayError::Os(e.to_string()))?;
        let window = self
            .conn
            .generate_id()
            .map_err(|e| OverlayError::Os(e.to_string()))?;
        let gc = self
            .conn
            .generate_id()
            .map_err(|e| OverlayError::Os(e.to_string()))?;
        let region = self
            .conn
            .generate_id()
            .map_err(|e| OverlayError::Os(e.to_string()))?;

        self.conn
            .create_colormap(ColormapAlloc::NONE, colormap, screen.root, self.argb_visual)
            .map_err(|e| OverlayError::Os(e.to_string()))?;

        let aux = CreateWindowAux::new()
            .background_pixel(0)
            .border_pixel(0)
            .colormap(colormap)
            .override_redirect(1);

        self.conn
            .create_window(
                32,
                window,
                screen.root,
                x,
                y,
                w,
                h,
                0,
                WindowClass::INPUT_OUTPUT,
                self.argb_visual,
                &aux,
            )
            .map_err(|e| OverlayError::Os(e.to_string()))?;

        // Set empty XFixes ShapeInput region for click-through.
        xfixes::create_region(&self.conn, region, &[])
            .map_err(|e| OverlayError::Os(e.to_string()))?;
        xfixes::set_window_shape_region(&self.conn, window, SK::INPUT, 0, 0, region)
            .map_err(|e| OverlayError::Os(e.to_string()))?;
        let _ = xfixes::destroy_region(&self.conn, region);

        self.conn
            .create_gc(gc, window, &Default::default())
            .map_err(|e| OverlayError::Os(e.to_string()))?;

        self.conn
            .map_window(window)
            .map_err(|e| OverlayError::Os(e.to_string()))?;

        // Convert premultiplied RGBA -> BGRA bytes for X11 32-bit ZPixmap upload.
        let mut bgra = Vec::with_capacity(rendered.rgba_premultiplied.len());
        for px in rendered.rgba_premultiplied.chunks_exact(4) {
            bgra.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }

        self.conn
            .put_image(ImageFormat::Z_PIXMAP, window, gc, w, h, 0, 0, 0, 32, &bgra)
            .map_err(|e| OverlayError::Os(e.to_string()))?;
        self.conn
            .flush()
            .map_err(|e| OverlayError::Os(e.to_string()))?;

        self.colormap = Some(colormap);
        self.window = Some(window);
        self.gc = Some(gc);
        Ok(())
    }

    fn hide(&mut self) {
        if let Some(gc) = self.gc.take() {
            let _ = self.conn.free_gc(gc);
        }
        if let Some(win) = self.window.take() {
            let _ = self.conn.destroy_window(win);
        }
        if let Some(cmap) = self.colormap.take() {
            let _ = self.conn.free_colormap(cmap);
        }
        let _ = self.conn.flush();
    }

    fn backend_name(&self) -> &'static str {
        "x11-argb"
    }
}

impl Drop for X11Overlay {
    fn drop(&mut self) {
        self.hide();
    }
}
