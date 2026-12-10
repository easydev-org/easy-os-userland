//! Server-side Wayland object model.
//!
//! A compositor tracks, per client, a table of live objects: the wire object id
//! (chosen by the client for `new_id` requests, or by us for server-created
//! objects) maps to a typed `Object`. Incoming requests are decoded with the
//! interface's argument schema and dispatched by `(interface, opcode)`.
//!
//! This mirrors libwayland's `wl_resource` bookkeeping but is `no_std`, fixed
//! capacity, and has no pointers — suitable for a microkernel server.

use crate::wire::{self, Arg, DecodeError, Header, Value};

/// Which protocol interface an object is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Interface {
    Display,
    Registry,
    Callback,
    Compositor,
    Shm,
    ShmPool,
    Buffer,
    Surface,
    Seat,
    Pointer,
    Keyboard,
    Output,
    XdgWmBase,
    XdgPositioner,
    XdgSurface,
    XdgToplevel,
    XdgPopup,
    /// A client-side object we don't yet model (e.g. xdg_*); requests to it are
    /// ignored rather than fatal so a newer client can still connect.
    Unknown,
}

/// A live object owned by a client.
#[derive(Clone, Copy, Debug)]
pub struct Object {
    pub id: u32,
    pub iface: Interface,
    /// Interface-specific version negotiated at bind time.
    pub version: u32,
    /// Opaque per-object payload (e.g. a region/shared-memory capability slot for
    /// a wl_shm_pool or wl_buffer; a surface's buffer ref). 0 = none.
    pub user: u64,
    pub alive: bool,
}

pub const MAX_OBJECTS: usize = 256;

/// Per-client object table.
pub struct ObjectTable {
    objs: [Option<Object>; MAX_OBJECTS],
}

/// A decoded, dispatched request handed to the compositor's handlers.
pub struct Request<'a> {
    pub header: Header,
    pub iface: Interface,
    pub object: u32,
    pub argv: [Option<Value<'a>>; wire::MAX_ARGS],
    pub argc: usize,
}

impl ObjectTable {
    pub const fn new() -> Self {
        ObjectTable { objs: [None; MAX_OBJECTS] }
    }

    pub fn insert(&mut self, o: Object) -> bool {
        // reuse a dead slot if present
        for slot in self.objs.iter_mut() {
            match slot {
                Some(existing) if existing.id == o.id && existing.alive => return false,
                _ => {}
            }
        }
        for slot in self.objs.iter_mut() {
            if slot.map(|e| !e.alive).unwrap_or(true) {
                *slot = Some(o);
                return true;
            }
        }
        false
    }

    pub fn get(&self, id: u32) -> Option<&Object> {
        self.objs.iter().flatten().find(|o| o.id == id && o.alive)
    }

    pub fn remove(&mut self, id: u32) {
        for slot in self.objs.iter_mut() {
            if let Some(o) = slot {
                if o.id == id {
                    *slot = None;
                }
            }
        }
    }

    /// Find a free wire id (server-chosen, for server-created objects).
    pub fn alloc_id(&self) -> Option<u32> {
        for id in 0xff00_0000u32..=0xffff_ffffu32 {
            if self.get(id).is_none() {
                return Some(id);
            }
        }
        None
    }
}

/// The argument schema for a (interface, opcode) request, or None if unknown.
pub fn request_schema(iface: Interface, opcode: u16) -> Option<&'static [Arg]> {
    use crate::proto::*;
    Some(match (iface, opcode) {
        (Interface::Display, display::REQ_SYNC) => display::SYNC_ARGS,
        (Interface::Display, display::REQ_GET_REGISTRY) => display::GET_REGISTRY_ARGS,
        (Interface::Registry, registry::REQ_BIND) => registry::BIND_ARGS,
        (Interface::Compositor, compositor::REQ_CREATE_SURFACE) => compositor::CREATE_SURFACE_ARGS,
        (Interface::Compositor, compositor::REQ_CREATE_REGION) => compositor::CREATE_REGION_ARGS,
        (Interface::Shm, shm::REQ_CREATE_POOL) => shm::CREATE_POOL_ARGS,
        (Interface::ShmPool, shm_pool::REQ_CREATE_BUFFER) => shm_pool::CREATE_BUFFER_ARGS,
        (Interface::ShmPool, shm_pool::REQ_RESIZE) => shm_pool::RESIZE_ARGS,
        (Interface::XdgWmBase, crate::proto::xdg_wm_base::REQ_GET_XDG_SURFACE) => crate::proto::xdg_wm_base::GET_XDG_SURFACE_ARGS,
        (Interface::XdgWmBase, crate::proto::xdg_wm_base::REQ_PONG) => crate::proto::xdg_wm_base::PONG_ARGS,
        (Interface::XdgWmBase, crate::proto::xdg_wm_base::REQ_CREATE_POSITIONER) => &[Arg::NewId],
        (Interface::XdgWmBase, crate::proto::xdg_wm_base::REQ_DESTROY) => &[],
        (Interface::XdgSurface, crate::proto::xdg_surface::REQ_GET_TOPLEVEL) => crate::proto::xdg_surface::GET_TOPLEVEL_ARGS,
        (Interface::XdgSurface, crate::proto::xdg_surface::REQ_GET_POPUP) => crate::proto::xdg_surface::GET_POPUP_ARGS,
        (Interface::XdgSurface, crate::proto::xdg_surface::REQ_SET_WINDOW_GEOMETRY) => crate::proto::xdg_surface::SET_WINDOW_GEOMETRY_ARGS,
        (Interface::XdgSurface, crate::proto::xdg_surface::REQ_ACK_CONFIGURE) => crate::proto::xdg_surface::ACK_CONFIGURE_ARGS,
        (Interface::XdgSurface, crate::proto::xdg_surface::REQ_DESTROY) => &[],
        (Interface::XdgToplevel, crate::proto::xdg_toplevel::REQ_SET_TITLE) => crate::proto::xdg_toplevel::SET_TITLE_ARGS,
        (Interface::XdgToplevel, crate::proto::xdg_toplevel::REQ_SET_APP_ID) => crate::proto::xdg_toplevel::SET_APP_ID_ARGS,
        (Interface::XdgToplevel, crate::proto::xdg_toplevel::REQ_SET_PARENT) => crate::proto::xdg_toplevel::SET_PARENT_ARGS,
        (Interface::XdgToplevel, crate::proto::xdg_toplevel::REQ_SET_MAX_SIZE) => crate::proto::xdg_toplevel::SET_SIZE_ARGS,
        (Interface::XdgToplevel, crate::proto::xdg_toplevel::REQ_SET_MIN_SIZE) => crate::proto::xdg_toplevel::SET_SIZE_ARGS,
        (Interface::XdgToplevel, crate::proto::xdg_toplevel::REQ_DESTROY)
        | (Interface::XdgToplevel, crate::proto::xdg_toplevel::REQ_SET_MAXIMIZED)
        | (Interface::XdgToplevel, crate::proto::xdg_toplevel::REQ_UNSET_MAXIMIZED)
        | (Interface::XdgToplevel, crate::proto::xdg_toplevel::REQ_SET_FULLSCREEN)
        | (Interface::XdgToplevel, crate::proto::xdg_toplevel::REQ_SET_MINIMIZED) => &[],
        (Interface::XdgPositioner, crate::proto::xdg_positioner::REQ_SET_SIZE) => crate::proto::xdg_positioner::SET_SIZE_ARGS,
        (Interface::XdgPositioner, crate::proto::xdg_positioner::REQ_SET_ANCHOR_RECT) => crate::proto::xdg_positioner::SET_ANCHOR_RECT_ARGS,
        (Interface::Seat, crate::proto::seat::REQ_GET_POINTER) => crate::proto::seat::GET_POINTER_ARGS,
        (Interface::Seat, crate::proto::seat::REQ_GET_KEYBOARD) => crate::proto::seat::GET_KEYBOARD_ARGS,
        (Interface::Surface, surface::REQ_ATTACH) => surface::ATTACH_ARGS,
        (Interface::Surface, surface::REQ_DAMAGE) => surface::DAMAGE_ARGS,
        (Interface::Surface, surface::REQ_FRAME) => surface::FRAME_ARGS,
        // zero-arg requests
        (Interface::Surface, surface::REQ_DESTROY)
        | (Interface::Surface, surface::REQ_COMMIT)
        | (Interface::Buffer, buffer::REQ_DESTROY) => &[],
        _ => return None,
    })
}

/// Decode one request frame against its interface schema. The `iface` is looked
/// up from the client's object table by the caller (which knows the object).
pub fn decode_request<'a>(iface: Interface, frame: &'a [u8]) -> Result<Request<'a>, DecodeError> {
    // First decode the header so we can find the opcode, then decode with the
    // opcode's schema.
    if frame.len() < 8 {
        return Err(DecodeError::TooShort);
    }
    let h = Header::parse(
        u32::from_ne_bytes([frame[0], frame[1], frame[2], frame[3]]),
        u32::from_ne_bytes([frame[4], frame[5], frame[6], frame[7]]),
    );
    let schema = request_schema(iface, h.opcode).unwrap_or(&[]);
    let d = wire::decode(frame, schema)?;
    Ok(Request { header: d.header, iface, object: h.object_id, argv: d.argv, argc: d.argc })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_insert_get_remove() {
        let mut t = ObjectTable::new();
        assert!(t.insert(Object { id: 1, iface: Interface::Display, version: 1, user: 0, alive: true }));
        assert!(t.get(1).is_some());
        assert_eq!(t.get(1).unwrap().iface, Interface::Display);
        t.remove(1);
        assert!(t.get(1).is_none());
    }

    #[test]
    fn table_reuse_dead_slot() {
        let mut t = ObjectTable::new();
        for i in 1..=(MAX_OBJECTS as u32) {
            assert!(t.insert(Object { id: i, iface: Interface::Surface, version: 1, user: 0, alive: true }),
                    "insert {} failed", i);
        }
        // table is full now
        assert!(!t.insert(Object { id: 99999, iface: Interface::Buffer, version: 1, user: 0, alive: true }));
        // remove some and insert again -> succeeds via the freed slots
        t.remove(3);
        t.remove(100);
        assert!(t.insert(Object { id: 9999, iface: Interface::Buffer, version: 1, user: 0, alive: true }));
    }

    #[test]
    fn dispatch_sync_request() {
        let mut buf = [0u8; 32];
        // object 1 (display) opcode 0 (sync) with new_id 7
        let n = wire::encode(1, 0, &[Arg::NewId], &[Value::NewId(7)], &mut buf).unwrap();
        let req = decode_request(Interface::Display, &buf[..n]).unwrap();
        assert_eq!(req.iface, Interface::Display);
        assert_eq!(req.header.opcode, 0);
        assert_eq!(req.argv[0], Some(Value::NewId(7)));
    }

    #[test]
    fn dispatch_attach_request() {
        let mut buf = [0u8; 32];
        // surface opcode 1 (attach) buffer=5, x=-2, y=10
        let n = wire::encode(1, 1, &[Arg::Object, Arg::Int, Arg::Int],
                             &[Value::Object(5), Value::Int(-2), Value::Int(10)], &mut buf).unwrap();
        let req = decode_request(Interface::Surface, &buf[..n]).unwrap();
        assert_eq!(req.iface, Interface::Surface);
        assert_eq!(req.argv[0], Some(Value::Object(5)));
        assert_eq!(req.argv[1], Some(Value::Int(-2)));
        assert_eq!(req.argv[2], Some(Value::Int(10)));
    }
}
