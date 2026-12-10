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

/// The global interface names a compositor advertises, with their version.
pub const GLOBALS: &[(&str, u32, u32)] = &[
    // (interface, version, name-id we assign)
    ("wl_compositor", 4, 1),
    ("wl_shm", 1, 2),
];
