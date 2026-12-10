//! Client-side Wayland connection.
//!
//! Builds standard Wayland wire messages (using the same `wire` codec the server
//! decodes) and ships them to the compositor over a byte transport. On easyos the
//! transport is a capability IPC endpoint with an 8-word (`MSG_WORDS`) message
//! limit, so a message larger than that is split across several sends; the server
//! reassembles by buffering bytes (see `servers/wayland_compositor_rs`).
//!
//! This type is I/O-agnostic: the caller supplies a `flush` closure that
//! delivers an 8-word chunk, so the same code works over easyos IPC and over a
//! host test harness (Vec).

use crate::proto::{self, compositor, display, registry, shm, shm_pool, surface};
use crate::wire::{encode, Arg, Value};

/// IPC word limit per message (matches the kernel's `MSG_WORDS`).
pub const CHUNK_WORDS: usize = 8;

/// A framed client connection that accumulates wire bytes and flushes them in
/// `CHUNK_WORDS`-sized pieces.
pub struct Connection {
    buf: [u8; 512],
    len: usize,
    objects: u32, // next client-assigned object id
    // Well-known ids allocated during bring-up (mirrors the C demo):
    pub registry: u32,
    pub compositor: u32,
    pub shm: u32,
    pub surface: u32,
    pub pool: u32,
    pub buffer: u32,
    pub xdg_wm_base: u32,
    pub xdg_surface: u32,
    pub xdg_toplevel: u32,
}

impl Connection {
    pub fn new() -> Self {
        Connection {
            buf: [0; 512],
            len: 0,
            objects: 1,
            registry: 0,
            compositor: 0,
            shm: 0,
            surface: 0,
            pool: 0,
            buffer: 0,
            xdg_wm_base: 0,
            xdg_surface: 0,
            xdg_toplevel: 0,
        }
    }

    fn alloc(&mut self) -> u32 {
        self.objects += 1;
        self.objects
    }

    fn push(&mut self, object: u32, opcode: u16, schema: &[Arg], values: &[Value]) -> bool {
        match encode(object, opcode, schema, values, &mut self.buf[self.len..]) {
            Some(n) => {
                self.len += n;
                true
            }
            None => false,
        }
    }

    /// Flush all buffered bytes as 8-word chunks using `send(chunk_words)`.
    /// `send` receives a slice of up to CHUNK_WORDS u64 words to deliver.
    pub fn flush<F: FnMut(&[u64])>(&mut self, mut send: F) {
        let mut off = 0usize;
        while off < self.len {
            let mut words = [0u64; CHUNK_WORDS];
            let mut nwords = 0usize;
            let mut chunk = 0usize;
            while off + chunk < self.len && nwords < CHUNK_WORDS {
                let mut w = 0u64;
                for k in 0..8 {
                    let idx = off + chunk + k;
                    if idx < self.len {
                        w |= (self.buf[idx] as u64) << (8 * k);
                    }
                }
                words[nwords] = w;
                nwords += 1;
                chunk += 8;
            }
            send(&words[..nwords]);
            off += chunk;
        }
        self.len = 0;
    }

    // ---- high-level bring-up (the standard client sequence) ----

    /// wl_display.get_registry(new_id). Returns the new registry id.
    pub fn get_registry(&mut self) -> u32 {
        let id = self.alloc();
        self.registry = id;
        self.push(1, display::REQ_GET_REGISTRY, display::GET_REGISTRY_ARGS, &[Value::NewId(id)]);
        id
    }

    /// wl_registry.bind(name, interface, version, new_id).
    pub fn bind(&mut self, name: u32, iface: &[u8], version: u32) -> u32 {
        let id = self.alloc();
        if iface_trim(iface) == b"wl_compositor" {
            self.compositor = id;
        } else if iface_trim(iface) == b"wl_shm" {
            self.shm = id;
        } else if iface_trim(iface) == b"xdg_wm_base" {
            self.xdg_wm_base = id;
        }
        let reg = self.registry;
        self.push(
            reg,
            registry::REQ_BIND,
            registry::BIND_ARGS,
            &[Value::Uint(name), Value::Str(iface), Value::Uint(version), Value::NewId(id)],
        );
        id
    }

    /// wl_compositor.create_surface(new_id).
    pub fn create_surface(&mut self) -> u32 {
        let id = self.alloc();
        self.surface = id;
        self.push(self.compositor, compositor::REQ_CREATE_SURFACE, compositor::CREATE_SURFACE_ARGS, &[Value::NewId(id)]);
        id
    }

    /// wl_shm.create_pool(new_id, fd(cap), size).
    pub fn create_pool(&mut self, fd: u32, size: i32) -> u32 {
        let id = self.alloc();
        self.pool = id;
        self.push(self.shm, shm::REQ_CREATE_POOL, shm::CREATE_POOL_ARGS, &[Value::NewId(id), Value::Fd(fd), Value::Int(size)]);
        id
    }

    /// wl_shm_pool.create_buffer(new_id, offset, w, h, stride, format).
    pub fn create_buffer(&mut self, offset: i32, w: i32, h: i32, stride: i32, format: u32) -> u32 {
        let id = self.alloc();
        self.buffer = id;
        self.push(
            self.pool,
            shm_pool::REQ_CREATE_BUFFER,
            shm_pool::CREATE_BUFFER_ARGS,
            &[Value::NewId(id), Value::Int(offset), Value::Int(w), Value::Int(h), Value::Int(stride), Value::Int(format as i32)],
        );
        id
    }

    /// wl_surface.attach(buffer, x, y).
    pub fn attach(&mut self, buffer: u32, x: i32, y: i32) {
        self.push(self.surface, surface::REQ_ATTACH, surface::ATTACH_ARGS, &[Value::Object(buffer), Value::Int(x), Value::Int(y)]);
    }

    /// wl_surface.damage(x, y, w, h).
    pub fn damage(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.push(self.surface, surface::REQ_DAMAGE, surface::DAMAGE_ARGS, &[Value::Int(x), Value::Int(y), Value::Int(w), Value::Int(h)]);
    }

    /// wl_surface.commit().
    pub fn commit(&mut self) {
        self.push(self.surface, surface::REQ_COMMIT, &[], &[]);
    }

    // ---- xdg-shell (desktop windows) ----
    /// xdg_wm_base.get_xdg_surface(new_id, wl_surface) -> xdg_surface id.
    pub fn get_xdg_surface(&mut self, surface: u32) -> u32 {
        let id = self.alloc();
        self.xdg_surface = id;
        self.push(self.xdg_wm_base, proto::xdg_wm_base::REQ_GET_XDG_SURFACE,
            proto::xdg_wm_base::GET_XDG_SURFACE_ARGS, &[Value::NewId(id), Value::Object(surface)]);
        id
    }

    /// xdg_surface.get_toplevel(new_id) -> xdg_toplevel id.
    pub fn get_toplevel(&mut self) -> u32 {
        let id = self.alloc();
        self.xdg_toplevel = id;
        self.push(self.xdg_surface, proto::xdg_surface::REQ_GET_TOPLEVEL,
            proto::xdg_surface::GET_TOPLEVEL_ARGS, &[Value::NewId(id)]);
        id
    }

    /// xdg_toplevel.set_title(title).
    pub fn set_title(&mut self, title: &[u8]) {
        self.push(self.xdg_toplevel, proto::xdg_toplevel::REQ_SET_TITLE,
            proto::xdg_toplevel::SET_TITLE_ARGS, &[Value::Str(title)]);
    }

    /// xdg_toplevel.set_app_id(app_id).
    pub fn set_app_id(&mut self, app_id: &[u8]) {
        self.push(self.xdg_toplevel, proto::xdg_toplevel::REQ_SET_APP_ID,
            proto::xdg_toplevel::SET_APP_ID_ARGS, &[Value::Str(app_id)]);
    }
}

fn iface_trim(s: &[u8]) -> &[u8] {
    match s.iter().position(|&c| c == 0) {
        Some(i) => &s[..i],
        None => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_sequence_frames_correctly() {
        // Build the standard bring-up and flush into a byte buffer, then verify the
        // server-side Stream can split out the expected message count/opcodes.
        let mut c = Connection::new();
        c.get_registry();
        c.bind(1, b"wl_compositor\0", 4);
        c.bind(2, b"wl_shm\0", 1);
        c.create_surface();
        c.create_pool(0, 32 * 32 * 4);
        c.create_buffer(0, 32, 32, 128, 1);
        c.attach(c.buffer, 0, 0);
        c.damage(0, 0, 32, 32);
        c.commit();

        let mut bytes: Vec<u8> = Vec::new();
        c.flush(|words| {
            for w in words {
                bytes.extend_from_slice(&w.to_ne_bytes());
            }
        });

        let mut s = crate::wire::Stream::new(&bytes);
        let mut opcodes = Vec::new();
        let mut objects = Vec::new();
        while let Some(f) = s.next_frame() {
            let oid = u32::from_ne_bytes([f[0], f[1], f[2], f[3]]);
            let h = crate::wire::Header::parse(
                u32::from_ne_bytes([f[0], f[1], f[2], f[3]]),
                u32::from_ne_bytes([f[4], f[5], f[6], f[7]]),
            );
            objects.push(oid);
            opcodes.push(h.opcode);
        }
        // 9 messages: get_registry, bind x2, create_surface, create_pool,
        // create_buffer, attach, damage, commit
        assert_eq!(opcodes.len(), 9);
        assert_eq!(opcodes, vec![1, 0, 0, 0, 0, 0, 1, 2, 6]);
        // all messages parse to complete frames (no leftover bytes)
        assert_eq!(s.remaining(), 0);
    }

    #[test]
    fn large_message_chunks_across_sends() {
        // Force enough bytes to exceed one 8-u64-word (64-byte) IPC chunk. Note:
        // the wire "size" is in u32 words, but the IPC chunking is in u64 words
        // (8 bytes each), so 52 bytes = ceil(52/8) = 7 IPC words (one send).
        let mut c = Connection::new();
        c.get_registry();           // 12 bytes
        c.bind(1, b"wl_compositor\0", 4); // 40 bytes -> total 52 bytes = 7 IPC words
        let mut sends = 0;
        let mut total = 0;
        c.flush(|w| { sends += 1; total += w.len(); assert!(w.len() <= CHUNK_WORDS); });
        assert_eq!(total, (52 + 7) / 8); // ceil(52/8) = 7
        assert_eq!(sends, 1);

        // now a longer sequence to exceed 64 bytes -> must chunk into >=2 sends
        let mut c2 = Connection::new();
        c2.get_registry();
        c2.bind(1, b"wl_compositor\0", 4);
        c2.bind(2, b"wl_shm\0", 1);      // ~ 12 + 40 + 32 = 84 bytes = 11 IPC words
        c2.create_surface();
        let mut sends2 = 0;
        let mut total2 = 0;
        c2.flush(|w| { sends2 += 1; total2 += w.len(); assert!(w.len() <= CHUNK_WORDS); });
        assert!(sends2 >= 2, "expected chunking, got {} sends", sends2);
        assert!(total2 > CHUNK_WORDS);
    }
}
