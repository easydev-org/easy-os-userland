//! Core Wayland interface definitions (from the canonical `wayland.xml`).
//!
//! Each `Request`/`Event` is an opcode with an argument schema. The schema is the
//! sequence of `Arg` kinds used to encode/decode that message on the wire.
//!
//! Only the bootstrap interfaces needed to bring a client up are here:
//!   wl_display -> wl_registry -> wl_callback, plus the request/event opcodes for
//!   wl_compositor / wl_surface / wl_shm / wl_shm_pool / wl_buffer, which is the
//!   minimum to put pixels on screen. More globals are added incrementally.

use crate::wire::Arg;

// ---------- wl_display ----------
pub mod display {
    use super::Arg;
    // requests
    pub const REQ_SYNC: u16 = 0;
    pub const REQ_GET_REGISTRY: u16 = 1;
    // events
    pub const EVT_ERROR: u16 = 0;
    pub const EVT_DELETE_ID: u16 = 1;

    pub const SYNC_ARGS: &[Arg] = &[Arg::NewId];
    pub const GET_REGISTRY_ARGS: &[Arg] = &[Arg::NewId];
    pub const EVT_ERROR_ARGS: &[Arg] = &[Arg::Object, Arg::Uint, Arg::Str];
    pub const EVT_DELETE_ID_ARGS: &[Arg] = &[Arg::Uint];
}

// ---------- wl_registry ----------
pub mod registry {
    use super::Arg;
    pub const REQ_BIND: u16 = 0;
    // event
    pub const EVT_GLOBAL: u16 = 0;
    pub const EVT_GLOBAL_REMOVE: u16 = 1;

    pub const BIND_ARGS: &[Arg] = &[Arg::Uint, Arg::Str, Arg::Uint, Arg::NewId];
    pub const EVT_GLOBAL_ARGS: &[Arg] = &[Arg::Uint, Arg::Str, Arg::Uint];
    pub const EVT_GLOBAL_REMOVE_ARGS: &[Arg] = &[Arg::Uint];
}

// ---------- wl_callback ----------
pub mod callback {
    use super::Arg;
    pub const EVT_DONE: u16 = 0;
    pub const EVT_DONE_ARGS: &[Arg] = &[Arg::Uint];
}

// ---------- wl_compositor ----------
pub mod compositor {
    use super::Arg;
    pub const REQ_CREATE_SURFACE: u16 = 0;
    pub const REQ_CREATE_REGION: u16 = 1;
    pub const CREATE_SURFACE_ARGS: &[Arg] = &[Arg::NewId];
    pub const CREATE_REGION_ARGS: &[Arg] = &[Arg::NewId];
}

// ---------- wl_shm ----------
pub mod shm {
    use super::Arg;
    pub const REQ_CREATE_POOL: u16 = 0;
    pub const CREATE_POOL_ARGS: &[Arg] = &[Arg::NewId, Arg::Fd, Arg::Int];
    // wl_shm error codes (events)
    pub const EVT_FORMAT: u16 = 0;
    pub const EVT_FORMAT_ARGS: &[Arg] = &[Arg::Uint];
    // wl_shm.format enum values
    pub const FORMAT_ARGB8888: u32 = 0;
    pub const FORMAT_XRGB8888: u32 = 1;
}

// ---------- wl_shm_pool ----------
pub mod shm_pool {
    use super::Arg;
    pub const REQ_CREATE_BUFFER: u16 = 0;
    pub const REQ_RESIZE: u16 = 1;
    pub const CREATE_BUFFER_ARGS: &[Arg] = &[
        Arg::NewId, Arg::Int, Arg::Int, Arg::Int, Arg::Int, Arg::Int,
    ];
    pub const RESIZE_ARGS: &[Arg] = &[Arg::Int];
}

// ---------- wl_buffer ----------
pub mod buffer {
    use super::Arg;
    pub const REQ_DESTROY: u16 = 0;
    pub const EVT_RELEASE: u16 = 0;
}

// ---------- wl_surface ----------
pub mod surface {
    use super::Arg;
    pub const REQ_DESTROY: u16 = 0;
    pub const REQ_ATTACH: u16 = 1;
    pub const REQ_DAMAGE: u16 = 2;
    pub const REQ_FRAME: u16 = 3;
    pub const REQ_COMMIT: u16 = 6;

    pub const ATTACH_ARGS: &[Arg] = &[Arg::Object, Arg::Int, Arg::Int];
    pub const DAMAGE_ARGS: &[Arg] = &[Arg::Int, Arg::Int, Arg::Int, Arg::Int];
    pub const FRAME_ARGS: &[Arg] = &[Arg::NewId];
}

// ---------- wl_seat ----------
pub mod seat {
    use super::Arg;
    pub const REQ_GET_POINTER: u16 = 0;
    pub const REQ_GET_KEYBOARD: u16 = 1;
    // events
    pub const EVT_CAPABILITIES: u16 = 0;
    pub const EVT_NAME: u16 = 1;
    pub const GET_POINTER_ARGS: &[Arg] = &[Arg::NewId];
    pub const GET_KEYBOARD_ARGS: &[Arg] = &[Arg::NewId];
    pub const EVT_CAPABILITIES_ARGS: &[Arg] = &[Arg::Uint];
    // wl_seat.capability enum
    pub const CAP_POINTER: u32 = 1;
    pub const CAP_KEYBOARD: u32 = 2;
}

// ---------- wl_pointer ----------
pub mod pointer {
    use super::Arg;
    // events (server -> client)
    pub const EVT_ENTER: u16 = 0;
    pub const EVT_LEAVE: u16 = 1;
    pub const EVT_MOTION: u16 = 2;
    pub const EVT_BUTTON: u16 = 3;
    pub const EVT_AXIS: u16 = 4;
    pub const EVT_ENTER_ARGS: &[Arg] = &[Arg::Uint, Arg::Object, Arg::Fixed, Arg::Fixed];
    pub const EVT_MOTION_ARGS: &[Arg] = &[Arg::Uint, Arg::Fixed, Arg::Fixed];
    pub const EVT_BUTTON_ARGS: &[Arg] = &[Arg::Uint, Arg::Uint, Arg::Uint, Arg::Uint];
    // button state
    pub const BTN_PRESSED: u32 = 1;
    pub const BTN_RELEASED: u32 = 0;
}

// ---------- wl_keyboard ----------
pub mod keyboard {
    use super::Arg;
    pub const EVT_KEYMAP: u16 = 0;
    pub const EVT_ENTER: u16 = 1;
    pub const EVT_LEAVE: u16 = 2;
    pub const EVT_KEY: u16 = 3;
    pub const EVT_KEY_ARGS: &[Arg] = &[Arg::Uint, Arg::Uint, Arg::Uint, Arg::Uint];
    pub const KEY_PRESSED: u32 = 1;
    pub const KEY_RELEASED: u32 = 0;
}

// ---------- wl_output ----------
pub mod output {
    use super::Arg;
    pub const EVT_GEOMETRY: u16 = 0;
    pub const EVT_MODE: u16 = 1;
    pub const EVT_SCALE: u16 = 3;
    pub const EVT_GEOMETRY_ARGS: &[Arg] =
        &[Arg::Int, Arg::Int, Arg::Int, Arg::Int, Arg::Int, Arg::Str, Arg::Str, Arg::Int];
    pub const EVT_MODE_ARGS: &[Arg] = &[Arg::Uint, Arg::Int, Arg::Int, Arg::Int];
}

// ---------- xdg_wm_base ----------
pub mod xdg_wm_base {
    use super::Arg;
    pub const REQ_DESTROY: u16 = 0;
    pub const REQ_CREATE_POSITIONER: u16 = 1;
    pub const REQ_GET_XDG_SURFACE: u16 = 2;
    pub const REQ_PONG: u16 = 3;
    // event
    pub const EVT_PING: u16 = 0;
    pub const GET_XDG_SURFACE_ARGS: &[Arg] = &[Arg::NewId, Arg::Object];
    pub const PONG_ARGS: &[Arg] = &[Arg::Uint];
    pub const EVT_PING_ARGS: &[Arg] = &[Arg::Uint];
    // error enum (representative)
    pub const ERR_ROLE: u32 = 2;
}

// ---------- xdg_positioner ----------
pub mod xdg_positioner {
    use super::Arg;
    pub const REQ_DESTROY: u16 = 0;
    pub const REQ_SET_SIZE: u16 = 1;
    pub const REQ_SET_ANCHOR_RECT: u16 = 2;
    pub const REQ_SET_ANCHOR: u16 = 3;
    pub const REQ_SET_GRAVITY: u16 = 4;
    pub const SET_SIZE_ARGS: &[Arg] = &[Arg::Int, Arg::Int];
    pub const SET_ANCHOR_RECT_ARGS: &[Arg] = &[Arg::Int, Arg::Int, Arg::Int, Arg::Int];
    pub const U32_ARGS: &[Arg] = &[Arg::Uint];
}

// ---------- xdg_surface ----------
pub mod xdg_surface {
    use super::Arg;
    pub const REQ_DESTROY: u16 = 0;
    pub const REQ_GET_TOPLEVEL: u16 = 1;
    pub const REQ_GET_POPUP: u16 = 2;
    pub const REQ_SET_WINDOW_GEOMETRY: u16 = 3;
    pub const REQ_ACK_CONFIGURE: u16 = 4;
    // events
    pub const EVT_CONFIGURE: u16 = 0;
    pub const EVT_CLOSE: u16 = 1;
    pub const GET_TOPLEVEL_ARGS: &[Arg] = &[Arg::NewId];
    pub const GET_POPUP_ARGS: &[Arg] = &[Arg::NewId, Arg::Object, Arg::Object];
    pub const SET_WINDOW_GEOMETRY_ARGS: &[Arg] = &[Arg::Int, Arg::Int, Arg::Int, Arg::Int];
    pub const ACK_CONFIGURE_ARGS: &[Arg] = &[Arg::Uint];
    pub const EVT_CONFIGURE_ARGS: &[Arg] = &[Arg::Uint];
}

// ---------- xdg_toplevel ----------
pub mod xdg_toplevel {
    use super::Arg;
    pub const REQ_DESTROY: u16 = 0;
    pub const REQ_SET_PARENT: u16 = 1;
    pub const REQ_SET_TITLE: u16 = 2;
    pub const REQ_SET_APP_ID: u16 = 3;
    pub const REQ_SET_MAX_SIZE: u16 = 6;
    pub const REQ_SET_MIN_SIZE: u16 = 7;
    pub const REQ_SET_MAXIMIZED: u16 = 9;
    pub const REQ_UNSET_MAXIMIZED: u16 = 10;
    pub const REQ_SET_FULLSCREEN: u16 = 11;
    pub const REQ_SET_MINIMIZED: u16 = 13;
    // events
    pub const EVT_CONFIGURE: u16 = 0;
    pub const EVT_CLOSE: u16 = 1;
    pub const EVT_CONFIGURE_BOUNDS: u16 = 2;
    pub const SET_PARENT_ARGS: &[Arg] = &[Arg::Object];
    pub const SET_TITLE_ARGS: &[Arg] = &[Arg::Str];
    pub const SET_APP_ID_ARGS: &[Arg] = &[Arg::Str];
    pub const SET_SIZE_ARGS: &[Arg] = &[Arg::Int, Arg::Int];
    pub const NO_ARGS: &[Arg] = &[];
}

// ---------- xdg_popup ----------
pub mod xdg_popup {
    use super::Arg;
    pub const REQ_DESTROY: u16 = 0;
    pub const REQ_GRAB: u16 = 1;
    pub const REQ_REPOSITION: u16 = 3;
    // events
    pub const EVT_CONFIGURE: u16 = 0;
    pub const EVT_POPUP_DONE: u16 = 1;
    pub const EVT_REPOSITIONED: u16 = 2;
    pub const GRAB_ARGS: &[Arg] = &[Arg::Object, Arg::Uint];
}

/// The global interface names a compositor advertises, with their version.
pub const GLOBALS: &[(&str, u32, u32)] = &[
    // (interface, version, name-id we assign)
    ("wl_compositor", 4, 1),
    ("wl_shm", 1, 2),
    ("wl_seat", 7, 3),
    ("wl_output", 4, 4),
    ("xdg_wm_base", 5, 5),
];
