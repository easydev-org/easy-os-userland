//! Native Wayland protocol implementation for easyos (no libwayland).
//!
//! Layout:
//!   * `wire` — the binary message codec (header, args, strings, arrays, fds),
//!     plus a streaming decoder. Fully unit-tested on the host.
//!   * `objects` — the object model: a server-side registry mapping wire object
//!     ids to typed objects and dispatching requests by opcode.
//!   * `proto` — the `wl_display` / `wl_registry` / `wl_callback` core interface
//!     definitions (opcodes + request/event signatures), transcribed from the
//!     canonical `wayland.xml`.
//!
//! The crate is `no_std` by default (it must run in ring-3 servers on easyos) but
//! also builds on the host for testing.
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

pub mod wire;
pub mod objects;
pub mod proto;
pub mod compositor;
pub mod session;
pub mod client;
pub mod transport;
pub mod desktop;

pub use wire::{Arg, Header, Value, Stream};
