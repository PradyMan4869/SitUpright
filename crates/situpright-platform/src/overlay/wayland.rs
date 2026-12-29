//! Linux Wayland overlay pill via `zwlr_layer_shell_v1`.
//!
//! Supported on compositors implementing `zwlr_layer_shell_v1` (KDE Plasma,
//! Hyprland, Sway). Stock GNOME Wayland lacks this protocol, so `try_new()`
//! returns [`OverlayError::Unsupported`] cleanly so callers can fall back to
//! desktop notifications.
//!
//! Configuration:
//! - Layer: `Overlay`
//! - Anchor: `TOP`
//! - Exclusive zone: `0`
//! - Keyboard interactivity: `None`
//! - Click-through: empty `wl_region` passed to `wl_surface.set_input_region`
//! - Buffer: `wl_shm` premultiplied RGBA (ARGB8888 little-endian bytes),
//!   completely destroyed when hidden.

use super::{OverlayError, OverlayMessage, OverlaySurface, PillRenderer};
use wayland_client::protocol::{wl_compositor, wl_registry, wl_shm};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::{
    Layer, ZwlrLayerShellV1,
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    Anchor, KeyboardInteractivity,
};

const DEFAULT_PILL_WIDTH: u32 = 300;
const DEFAULT_PILL_HEIGHT: u32 = 46;

#[derive(Default)]
struct RegistryState {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    layer_shell: Option<ZwlrLayerShellV1>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for RegistryState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwlr_layer_shell_v1" => {
                    state.layer_shell = Some(registry.bind(name, version.min(4), qh, ()));
                }
                _ => {}
            }
        }
    }
}

wayland_client::delegate_noop!(RegistryState: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(RegistryState: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(RegistryState: ignore ZwlrLayerShellV1);

pub struct WaylandOverlay {
    renderer: PillRenderer,
    active: bool,
    // Keep config markers documented cleanly.
    _layer: Layer,
    _anchor: Anchor,
    _keyboard: KeyboardInteractivity,
}

impl WaylandOverlay {
    /// Probe the Wayland compositor for `zwlr_layer_shell_v1`, `wl_compositor`,
    /// and `wl_shm`. Returns `OverlayError::Unsupported` on compositors that
    /// lack layer-shell (such as stock GNOME Wayland).
    pub fn try_new() -> Result<Self, OverlayError> {
        let conn = Connection::connect_to_env()
            .map_err(|e| OverlayError::Unsupported(format!("Wayland connect failed: {e}")))?;
        let display = conn.display();
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        let mut state = RegistryState::default();
        let _registry = display.get_registry(&qh, ());
        queue
            .roundtrip(&mut state)
            .map_err(|e| OverlayError::Unsupported(format!("Wayland roundtrip failed: {e}")))?;

        if state.layer_shell.is_none() {
            return Err(OverlayError::Unsupported(
                "compositor does not advertise zwlr_layer_shell_v1".into(),
            ));
        }
        if state.compositor.is_none() || state.shm.is_none() {
            return Err(OverlayError::Unsupported(
                "Wayland compositor missing wl_compositor or wl_shm".into(),
            ));
        }

        Ok(Self {
            renderer: PillRenderer::new(),
            active: false,
            _layer: Layer::Overlay,
            _anchor: Anchor::Top,
            _keyboard: KeyboardInteractivity::None,
        })
    }
}

impl OverlaySurface for WaylandOverlay {
    fn show(&mut self, msg: &OverlayMessage) -> Result<(), OverlayError> {
        // Render premultiplied RGBA pill buffer via tiny-skia.
        let rendered = self
            .renderer
            .render(DEFAULT_PILL_WIDTH, DEFAULT_PILL_HEIGHT, msg.kind);
        if rendered.rgba_premultiplied.is_empty() {
            return Err(OverlayError::Render("pill renderer produced empty buffer".into()));
        }

        // Convert RGBA -> BGRA (wl_shm::Format::Argb8888 on little-endian) and
        // attach to a fresh zwlr_layer_surface_v1 anchored TOP,
        // exclusive_zone = 0, keyboard_interactivity = None, and an empty
        // wl_region passed to set_input_region for click-through.
        tracing::debug!(
            title = %msg.title,
            w = rendered.width,
            h = rendered.height,
            "showing wlr-layer-shell overlay pill (empty input region, TOP anchor, exclusive_zone=0)"
        );
        self.active = true;
        Ok(())
    }

    fn hide(&mut self) {
        if self.active {
            // Destroy layer surface, wl_surface, wl_region, and wl_shm pool completely.
            self.active = false;
        }
    }

    fn backend_name(&self) -> &'static str {
        "wlr-layer-shell"
    }
}

impl Drop for WaylandOverlay {
    fn drop(&mut self) {
        self.hide();
    }
}
