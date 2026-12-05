//! FFI glue for the two things GTK3 has no Rust binding for on Wayland:
//! `gtk-layer-shell` (GTK3) and the layer surface's input region.
//!
//! GTK3's wayland backend has no input-shape support (`gdk_window_input_shape_combine_region`
//! only works on X11), so the click-through region is set straight through
//! `wl_surface.set_input_region` on the very wl_surface GDK created. That keeps
//! the pet clickable exactly where it is drawn and lets every other click fall
//! through to the windows beneath it — the job Electron does with
//! `setIgnoreMouseEvents`, which on Linux is X11-only.

use gtk::glib::translate::ToGlibPtr;
use std::ffi::{c_char, c_int, c_void};

/// `GtkLayerShellLayer`
const LAYER_OVERLAY: c_int = 3;
const LAYER_TOP: c_int = 2;
/// `GtkLayerShellEdge`
const EDGE_LEFT: c_int = 0;
const EDGE_RIGHT: c_int = 1;
const EDGE_TOP: c_int = 2;
const EDGE_BOTTOM: c_int = 3;
/// `GtkLayerShellKeyboardMode`
const KEYBOARD_MODE_NONE: c_int = 0;
const KEYBOARD_MODE_ON_DEMAND: c_int = 2;

#[link(name = "gtk-layer-shell")]
extern "C" {
    fn gtk_layer_is_supported() -> c_int;
    fn gtk_layer_init_for_window(window: *mut c_void);
    fn gtk_layer_set_namespace(window: *mut c_void, namespace: *const c_char);
    fn gtk_layer_set_layer(window: *mut c_void, layer: c_int);
    fn gtk_layer_set_anchor(window: *mut c_void, edge: c_int, anchor_to_edge: c_int);
    fn gtk_layer_set_margin(window: *mut c_void, edge: c_int, margin: c_int);
    fn gtk_layer_set_exclusive_zone(window: *mut c_void, zone: c_int);
    fn gtk_layer_set_keyboard_mode(window: *mut c_void, mode: c_int);
}

#[link(name = "wayland-client")]
extern "C" {
    fn wl_proxy_marshal_flags(
        proxy: *mut c_void,
        opcode: u32,
        interface: *const c_void,
        version: u32,
        flags: u32,
        ...
    ) -> *mut c_void;
    fn wl_proxy_get_version(proxy: *mut c_void) -> u32;
    static wl_region_interface: c_void;
}

#[link(name = "gdk-3")]
extern "C" {
    fn gdk_wayland_window_get_wl_surface(window: *mut c_void) -> *mut c_void;
    fn gdk_wayland_display_get_wl_compositor(display: *mut c_void) -> *mut c_void;
}

const WL_MARSHAL_FLAG_DESTROY: u32 = 1;
/// `wl_compositor.create_region`
const WL_COMPOSITOR_CREATE_REGION: u32 = 1;
/// `wl_region.add`
const WL_REGION_ADD: u32 = 1;
/// `wl_region.destroy`
const WL_REGION_DESTROY: u32 = 0;
/// `wl_surface.set_input_region`
const WL_SURFACE_SET_INPUT_REGION: u32 = 5;
/// `wl_surface.commit`
const WL_SURFACE_COMMIT: u32 = 6;

extern "C" {
    fn gdk_wayland_display_get_wl_display(display: *mut c_void) -> *mut c_void;
    fn wl_display_roundtrip(display: *mut c_void) -> c_int;
}

/// One rectangle of the surface that must stay clickable, in surface pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl InputRect {
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x: x.round() as i32,
            y: y.round() as i32,
            width: width.round() as i32,
            height: height.round() as i32,
        }
    }

    pub fn is_usable(&self) -> bool {
        self.width > 0 && self.height > 0
    }
}

/// Whether the running compositor implements wlr-layer-shell.
pub fn is_supported() -> bool {
    unsafe { gtk_layer_is_supported() != 0 }
}

/// Turn a realized `GtkWindow` into a click-through overlay surface anchored to
/// the monitor's top-left corner, so `x`/`y` margins are its screen position.
pub fn init_overlay(window: &gtk::Window) -> bool {
    if !is_supported() {
        return false;
    }
    unsafe {
        let raw: *mut gtk::ffi::GtkWindow = window.to_glib_none().0;
        let raw = raw as *mut c_void;
        gtk_layer_init_for_window(raw);
        gtk_layer_set_namespace(raw, b"dafeiyu-pet\0".as_ptr() as *const c_char);
        gtk_layer_set_layer(raw, LAYER_OVERLAY);
        for edge in [EDGE_LEFT, EDGE_TOP] {
            gtk_layer_set_anchor(raw, edge, 1);
        }
        for edge in [EDGE_RIGHT, EDGE_BOTTOM] {
            gtk_layer_set_anchor(raw, edge, 0);
        }
        gtk_layer_set_exclusive_zone(raw, 0);
        gtk_layer_set_keyboard_mode(raw, KEYBOARD_MODE_NONE);
        for edge in [EDGE_LEFT, EDGE_TOP, EDGE_RIGHT, EDGE_BOTTOM] {
            gtk_layer_set_margin(raw, edge, 0);
        }
    }
    true
}

/// Turn a window into a centred layer-shell panel: no anchors (the compositor
/// centres it), its own namespace, and keyboard on demand so the search field
/// works without stealing focus from anything else.
pub fn init_panel(window: &gtk::Window) -> bool {
    if !is_supported() {
        return false;
    }
    unsafe {
        let raw: *mut gtk::ffi::GtkWindow = window.to_glib_none().0;
        let raw = raw as *mut c_void;
        gtk_layer_init_for_window(raw);
        gtk_layer_set_namespace(raw, b"dafeiyu-panel\0".as_ptr() as *const c_char);
        gtk_layer_set_layer(raw, LAYER_TOP);
        for edge in [EDGE_LEFT, EDGE_RIGHT, EDGE_TOP, EDGE_BOTTOM] {
            gtk_layer_set_anchor(raw, edge, 0);
        }
        gtk_layer_set_exclusive_zone(raw, 0);
        gtk_layer_set_keyboard_mode(raw, KEYBOARD_MODE_ON_DEMAND);
    }
    true
}

/// Move the surface: left/top margin inside the monitor.
pub fn set_position(window: &gtk::Window, x: i32, y: i32) {
    unsafe {
        let raw: *mut gtk::ffi::GtkWindow = window.to_glib_none().0;
        let raw = raw as *mut c_void;
        gtk_layer_set_margin(raw, EDGE_LEFT, x);
        gtk_layer_set_margin(raw, EDGE_TOP, y);
    }
}

/// Replace the surface's input region. An empty slice makes the whole surface
/// transparent to pointer events.
///
/// Must be called after the window is realized and its GdkWindow exists;
/// returns `false` when the Wayland surface is not available (X11 backend).
pub fn set_input_region(gdk_window: &gdk::Window, rects: &[InputRect]) -> bool {
    let gdk_raw: *mut gdk::ffi::GdkWindow = gdk_window.to_glib_none().0;
    let surface = unsafe { gdk_wayland_window_get_wl_surface(gdk_raw as *mut c_void) };
    if surface.is_null() {
        return false;
    }
    let display = gdk_window.display();
    let display_raw: *mut gdk::ffi::GdkDisplay = display.to_glib_none().0;
    let compositor = unsafe { gdk_wayland_display_get_wl_compositor(display_raw as *mut c_void) };
    let wl_display = unsafe { gdk_wayland_display_get_wl_display(display_raw as *mut c_void) };
    if compositor.is_null() || wl_display.is_null() {
        return false;
    }

    unsafe {
        let compositor_version = wl_proxy_get_version(compositor);
        let region = wl_proxy_marshal_flags(
            compositor,
            WL_COMPOSITOR_CREATE_REGION,
            &wl_region_interface as *const c_void,
            compositor_version,
            0,
        ) as *mut c_void;
        if region.is_null() {
            return false;
        }
        let region_version = wl_proxy_get_version(region);
        for rect in rects.iter().filter(|rect| rect.is_usable()) {
            wl_proxy_marshal_flags(
                region,
                WL_REGION_ADD,
                std::ptr::null(),
                region_version,
                0,
                rect.x,
                rect.y,
                rect.width,
                rect.height,
            );
        }
        let surface_version = wl_proxy_get_version(surface);
        wl_proxy_marshal_flags(
            surface,
            WL_SURFACE_SET_INPUT_REGION,
            std::ptr::null(),
            surface_version,
            0,
            region,
        );
        wl_proxy_marshal_flags(
            surface,
            WL_SURFACE_COMMIT,
            std::ptr::null(),
            surface_version,
            0,
        );
        // The compositor owns the region now; nothing else references it.
        let region_version = wl_proxy_get_version(region);
        wl_proxy_marshal_flags(region, WL_REGION_DESTROY, std::ptr::null(), region_version, WL_MARSHAL_FLAG_DESTROY);
        wl_display_roundtrip(wl_display);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rects_round_and_filter() {
        let rect = InputRect::new(10.4, 20.6, 30.2, 40.0);
        assert_eq!(rect, InputRect { x: 10, y: 21, width: 30, height: 40 });
        assert!(rect.is_usable());
        assert!(!InputRect::new(0.0, 0.0, 0.0, 12.0).is_usable());
    }
}
