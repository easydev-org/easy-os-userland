//! Compositor session: the pure, I/O-free state machine that a Wayland
//! compositor server runs. It owns the client's object table, shm pools,
//! buffers, and surfaces, decodes requests from the wire format, and composites
//! committed surfaces into a framebuffer. The ring-3 server (`servers/
//! wayland_compositor_rs`) is only IPC glue around this; keeping the logic here
//! makes the whole client-request → pixels path host-testable.

use crate::compositor::{
    composite_surface, Buffer, Format, Framebuffer, Rect, ShmPool, Store, Surface,
};
use crate::objects::{decode_request, Interface, Object, ObjectTable};
use crate::proto;
use crate::wire::Value;

/// Events the session asks the server to send back to the client. The server maps
/// these to wire frames on the connection endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutEvent {
    /// A frame was committed and composited; carries a framebuffer hash + counter.
    Frame { counter: u64, hash: u64 },
    /// Bad request (would be wl_display.error in a full impl).
    ProtocolError,
}

/// A desktop window (an xdg_toplevel bound to a wl_surface).
#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub id: u32,
    pub surface: u32, // wl_surface object id
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub title: [u8; 32],
    pub title_len: usize,
    pub app_id: [u8; 32],
    pub app_id_len: usize,
    pub mapped: bool,
    pub maximized: bool,
    pub fullscreen: bool,
}

/// A transient popup (menu/dropdown) attached to a parent surface.
#[derive(Clone, Copy, Debug)]
pub struct Popup {
    pub id: u32,
    pub surface: u32,     // its wl_surface
    pub parent: u32,      // parent wl_surface
    pub x: i32,           // offset within parent client area
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub mapped: bool,
}

impl Popup {
    fn new(id: u32, surface: u32, parent: u32) -> Self {
        Popup { id, surface, parent, x: 0, y: 0, width: 0, height: 0, mapped: false }
    }
}

impl Window {
    fn new(id: u32, surface: u32) -> Self {
        Window { id, surface, x: 0, y: 0, width: 0, height: 0,
                 title: [0; 32], title_len: 0, app_id: [0; 32], app_id_len: 0,
                 mapped: false, maximized: false, fullscreen: false }
    }
    pub fn title_str(&self) -> &str { core::str::from_utf8(&self.title[..self.title_len]).unwrap_or("") }
    pub fn app_id_str(&self) -> &str { core::str::from_utf8(&self.app_id[..self.app_id_len]).unwrap_or("") }
}

/// A compositor instance bound to a fixed scanout framebuffer.
pub struct Session<'fb> {
    pub fb: Framebuffer<'fb>,
    pub objs: ObjectTable,
    pub pools: Store<ShmPool, 8>,
    pub buffers: Store<Buffer, 32>,
    pub surfaces: Store<Surface, 16>,
    pub windows: Store<Window, 16>,
    pub popups: Store<Popup, 16>,
    pub frame: u64,
    /// Input state: pointer position (fixed point 24.8) and last button/key.
    pub pointer_x: i32,
    /// Id of the window that currently has keyboard focus (0 = none). Clicks set it.
    pub focused: u32,
    pub pointer_y: i32,
    pub last_button: u32,
    pub last_key: u32,
    /// Bytes of the last attached buffer's backing store. On easyos this would be
    /// the mapped shm region; for the pure session we keep a zero-filled model.
    zero_store: [u8; 16384],
    /// Optional caller-supplied buffer pixels (the real shm region bytes, or a
    /// test pattern). When set, `present` composites from these instead of zeros.
    ext_store: Option<(&'static [u8], usize)>, // (bytes, buffer object id)
}

impl<'fb> Session<'fb> {
    pub fn new(fb: Framebuffer<'fb>) -> Self {
        let mut s = Session {
            fb,
            objs: ObjectTable::new(),
            pools: Store::new(),
            buffers: Store::new(),
            surfaces: Store::new(),
            windows: Store::new(),
            popups: Store::new(),
            frame: 0,
            pointer_x: 0,
            focused: 0,
            pointer_y: 0,
            last_button: 0,
            last_key: 0,
            zero_store: [0; 16384],
            ext_store: None,
        };
        // object 1 is always wl_display
        s.objs.insert(Object { id: 1, iface: Interface::Display, version: 1, user: 0, alive: true });
        s.fb.fill(0xff00_0000);
        s
    }

    /// Process one complete wire frame (one message). Returns any events to emit.
    pub fn handle(&mut self, frame: &[u8]) -> Option<OutEvent> {
        if frame.len() < 8 {
            return None;
        }
        let obj_id = u32::from_ne_bytes([frame[0], frame[1], frame[2], frame[3]]);
        let iface = self.objs.get(obj_id).map(|o| o.iface).unwrap_or(Interface::Unknown);
        let req = match decode_request(iface, frame) {
            Ok(r) => r,
            Err(_) => return Some(OutEvent::ProtocolError),
        };
        match iface {
            Interface::Display => self.on_display(&req),
            Interface::Registry => self.on_registry(&req),
            Interface::Compositor => self.on_compositor(&req),
            Interface::Shm => self.on_shm(&req),
            Interface::Seat => self.on_seat(&req),
            Interface::XdgWmBase => self.on_xdg_wm_base(&req),
            Interface::XdgSurface => self.on_xdg_surface(obj_id, &req),
            Interface::XdgToplevel => self.on_xdg_toplevel(obj_id, &req),
            Interface::XdgPositioner => None,
            Interface::ShmPool => self.on_shm_pool(obj_id, &req),
            Interface::Surface => self.on_surface(obj_id, &req),
            _ => None,
        }
    }

    fn num<'a>(req: &crate::objects::Request<'a>, i: usize) -> Option<i64> {
        match req.argv.get(i).copied().flatten() {
            Some(Value::Int(v)) => Some(v as i64),
            Some(Value::Uint(v)) => Some(v as i64),
            _ => None,
        }
    }
    fn new_id<'a>(req: &crate::objects::Request<'a>, i: usize) -> Option<u32> {
        match req.argv.get(i).copied().flatten() {
            Some(Value::NewId(v)) => Some(v),
            _ => None,
        }
    }
    fn object<'a>(req: &crate::objects::Request<'a>, i: usize) -> Option<u32> {
        match req.argv.get(i).copied().flatten() {
            Some(Value::Object(v)) => Some(v),
            _ => None,
        }
    }

    fn on_display(&mut self, req: &crate::objects::Request) -> Option<OutEvent> {
        match req.header.opcode {
            proto::display::REQ_GET_REGISTRY => {
                if let Some(id) = Self::new_id(req, 0) {
                    self.objs.insert(Object { id, iface: Interface::Registry, version: 1, user: 0, alive: true });
                }
                None
            }
            proto::display::REQ_SYNC => {
                if let Some(id) = Self::new_id(req, 0) {
                    self.objs.insert(Object { id, iface: Interface::Callback, version: 1, user: 0, alive: true });
                }
                None
            }
            _ => None,
        }
    }

    fn on_registry(&mut self, req: &crate::objects::Request) -> Option<OutEvent> {
        if req.header.opcode != proto::registry::REQ_BIND {
            return None;
        }
        let iface_name = match req.argv.get(1).copied().flatten() {
            Some(Value::Str(s)) => s,
            _ => return None,
        };
        let new_id = Self::new_id(req, 3)?;
        let iface = if str_eq(iface_name, b"wl_compositor") {
            Interface::Compositor
        } else if str_eq(iface_name, b"wl_shm") {
            Interface::Shm
        } else if str_eq(iface_name, b"wl_seat") {
            Interface::Seat
        } else if str_eq(iface_name, b"wl_output") {
            Interface::Output
        } else if str_eq(iface_name, b"xdg_wm_base") {
            Interface::XdgWmBase
        } else {
            Interface::Unknown
        };
        let ver = Self::num(req, 2).unwrap_or(1) as u32;
        self.objs.insert(Object { id: new_id, iface, version: ver, user: 0, alive: true });
        None
    }

    fn on_seat(&mut self, req: &crate::objects::Request) -> Option<OutEvent> {
        match req.header.opcode {
            proto::seat::REQ_GET_POINTER => {
                let id = Self::new_id(req, 0)?;
                self.objs.insert(Object { id, iface: Interface::Pointer, version: 1, user: 0, alive: true });
            }
            proto::seat::REQ_GET_KEYBOARD => {
                let id = Self::new_id(req, 0)?;
                self.objs.insert(Object { id, iface: Interface::Keyboard, version: 1, user: 0, alive: true });
            }
            _ => {}
        }
        None
    }

    fn on_xdg_wm_base(&mut self, req: &crate::objects::Request) -> Option<OutEvent> {
        match req.header.opcode {
            proto::xdg_wm_base::REQ_GET_XDG_SURFACE => {
                let new_id = Self::new_id(req, 0)?;
                let surface = Self::object(req, 1)?;
                self.objs.insert(Object { id: new_id, iface: Interface::XdgSurface, version: 1, user: surface as u64, alive: true });
            }
            proto::xdg_wm_base::REQ_CREATE_POSITIONER => {
                let id = Self::new_id(req, 0)?;
                self.objs.insert(Object { id, iface: Interface::XdgPositioner, version: 1, user: 0, alive: true });
            }
            _ => {} // destroy, pong
        }
        None
    }

    fn on_xdg_surface(&mut self, xdg_obj: u32, req: &crate::objects::Request) -> Option<OutEvent> {
        let surf_id = self.objs.get(xdg_obj).map(|o| o.user as u32)?;
        match req.header.opcode {
            proto::xdg_surface::REQ_GET_TOPLEVEL => {
                let id = Self::new_id(req, 0)?;
                let slot = self.windows.insert(Window::new(id, surf_id))?;
                self.objs.insert(Object { id, iface: Interface::XdgToplevel, version: 1, user: slot as u64, alive: true });
                // An initial configure would be sent to the client; we mark the
                // window pending-map until the surface commits.
            }
            proto::xdg_surface::REQ_GET_POPUP => {
                // get_popup(new_id, parent_xdg_surface, positioner)
                let id = Self::new_id(req, 0)?;
                let parent_xdg = Self::object(req, 1);
                // parent wl_surface id = the parent xdg_surface's bound surface
                let parent_surf = parent_xdg
                    .and_then(|p| self.objs.get(p).map(|o| o.user as u32))
                    .unwrap_or(0);
                let slot = self.popups.insert(Popup::new(id, surf_id, parent_surf))?;
                self.objs.insert(Object { id, iface: Interface::XdgPopup, version: 1, user: slot as u64, alive: true });
            }
            // set_window_geometry / ack_configure / destroy: no-op for the model
            _ => {}
        }
        None
    }

    fn on_xdg_toplevel(&mut self, toplevel_obj: u32, req: &crate::objects::Request) -> Option<OutEvent> {
        let slot = self.objs.get(toplevel_obj).map(|o| o.user as usize)?;
        let w = self.windows.get_mut(slot)?;
        match req.header.opcode {
            proto::xdg_toplevel::REQ_SET_TITLE => {
                if let Some(Value::Str(s)) = req.argv.get(0).copied().flatten() {
                    let s = trim_nul(s);
                    let n = s.len().min(31);
                    w.title[..n].copy_from_slice(&s[..n]);
                    w.title_len = n;
                }
            }
            proto::xdg_toplevel::REQ_SET_APP_ID => {
                if let Some(Value::Str(s)) = req.argv.get(0).copied().flatten() {
                    let s = trim_nul(s);
                    let n = s.len().min(31);
                    w.app_id[..n].copy_from_slice(&s[..n]);
                    w.app_id_len = n;
                }
            }
            proto::xdg_toplevel::REQ_SET_MAXIMIZED => w.maximized = true,
            proto::xdg_toplevel::REQ_UNSET_MAXIMIZED => w.maximized = false,
            proto::xdg_toplevel::REQ_SET_FULLSCREEN => w.fullscreen = true,
            _ => {}
        }
        None
    }

    fn on_compositor(&mut self, req: &crate::objects::Request) -> Option<OutEvent> {
        if req.header.opcode == proto::compositor::REQ_CREATE_SURFACE {
            let id = Self::new_id(req, 0)?;
            let slot = self.surfaces.insert(Surface::new(id))?;
            self.objs.insert(Object { id, iface: Interface::Surface, version: 1, user: slot as u64, alive: true });
        }
        None
    }

    fn on_shm(&mut self, req: &crate::objects::Request) -> Option<OutEvent> {
        let p = proto::shm::REQ_CREATE_POOL;
        if req.header.opcode == p {
            let id = Self::new_id(req, 0)?;
            let fd = match req.argv.get(1).copied().flatten() {
                Some(Value::Fd(f)) => f,
                Some(Value::Int(f)) => f as u32,
                _ => 0,
            };
            let size = Self::num(req, 2).unwrap_or(0) as u32;
            let slot = self.pools.insert(ShmPool { id, size, region_cap: fd as u64 })?;
            self.objs.insert(Object { id, iface: Interface::ShmPool, version: 1, user: slot as u64, alive: true });
        }
        None
    }

    fn on_shm_pool(&mut self, pool_obj: u32, req: &crate::objects::Request) -> Option<OutEvent> {
        if req.header.opcode != proto::shm_pool::REQ_CREATE_BUFFER {
            return None;
        }
        let pool_slot = self.objs.get(pool_obj).map(|o| o.user as usize)?;
        let pool = *self.pools.get(pool_slot)?;
        let id = Self::new_id(req, 0)?;
        let format = match req.argv.get(5).copied().flatten() {
            Some(Value::Uint(f)) if f == proto::shm::FORMAT_XRGB8888 => Format::Xrgb8888,
            Some(Value::Int(f)) if f == proto::shm::FORMAT_XRGB8888 as i32 => Format::Xrgb8888,
            _ => Format::Argb8888,
        };
        let buf = Buffer {
            id,
            pool: pool.id,
            offset: Self::num(req, 1).unwrap_or(0) as u32,
            width: Self::num(req, 2).unwrap_or(0) as i32,
            height: Self::num(req, 3).unwrap_or(0) as i32,
            stride: Self::num(req, 4).unwrap_or(0) as i32,
            format,
        };
        if !buf.fits(&pool) {
            return Some(OutEvent::ProtocolError);
        }
        let slot = self.buffers.insert(buf)?;
        self.objs.insert(Object { id, iface: Interface::Buffer, version: 1, user: slot as u64, alive: true });
        None
    }

    fn on_surface(&mut self, surf_obj: u32, req: &crate::objects::Request) -> Option<OutEvent> {
        let slot = self.objs.get(surf_obj).map(|o| o.user as usize)?;
        match req.header.opcode {
            proto::surface::REQ_ATTACH => {
                let b = Self::object(req, 0);
                self.surfaces.get_mut(slot)?.attach(b);
                None
            }
            proto::surface::REQ_DAMAGE => {
                let r = Rect {
                    x: Self::num(req, 0).unwrap_or(0) as i32,
                    y: Self::num(req, 1).unwrap_or(0) as i32,
                    w: Self::num(req, 2).unwrap_or(0) as i32,
                    h: Self::num(req, 3).unwrap_or(0) as i32,
                };
                self.surfaces.get_mut(slot)?.damage(r);
                None
            }
            proto::surface::REQ_COMMIT => {
                let had = self.surfaces.get_mut(slot)?.commit();
                let s = *self.surfaces.get(slot)?;
                if had {
                    self.place_window_for_surface(surf_obj, &s);
                    self.place_popup_for_surface(surf_obj, &s);
                    Some(self.present(&s))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// If `surf_obj` backs an xdg window, map it and tile it (stacked vertically).
    /// This is where "a window appears on screen" happens for a desktop client.
    fn place_window_for_surface(&mut self, surf_obj: u32, s: &Surface) {
        // window size = the surface's current buffer dimensions (fallback 64x64)
        let (bw, bh) = match s.buffer {
            Some(bid) => match self.objs.get(bid) {
                Some(o) => match self.buffers.get(o.user as usize) {
                    Some(b) if b.width > 0 && b.height > 0 => (b.width, b.height),
                    _ => (64, 64),
                },
                None => (64, 64),
            },
            None => (64, 64),
        };
        // compute vertical stacking offset from already-mapped windows
        let mut y_stack = 0i32;
        for slot in 0..16 {
            if let Some(w) = self.windows.get(slot) {
                if w.mapped && w.surface != surf_obj {
                    y_stack += w.height + 8;
                }
            }
        }
        for slot in 0..16 {
            let matches = matches!(self.windows.get(slot), Some(w) if w.surface == surf_obj);
            if matches {
                if let Some(w) = self.windows.get_mut(slot) {
                    if !w.mapped {
                        w.x = 0;
                        w.y = y_stack;
                        w.width = bw;
                        w.height = bh;
                        w.mapped = true;
                    }
                }
            }
        }
    }

    /// Map a popup whose surface just committed: position it within its parent
    /// window's client rectangle (parent's tile box) at the popup's offset.
    fn place_popup_for_surface(&mut self, surf_obj: u32, s: &Surface) {
        let (bw, bh) = match s.buffer {
            Some(bid) => match self.objs.get(bid).and_then(|o| self.buffers.get(o.user as usize)) {
                Some(b) if b.width > 0 && b.height > 0 => (b.width, b.height),
                _ => (0, 0),
            },
            None => (0, 0),
        };
        for slot in 0..16 {
            let pop = match self.popups.get(slot) { Some(p) if p.surface == surf_obj => *p, _ => continue };
            // find the parent window's tile box to place the popup on screen
            let (px, py, pw, ph) = self.window_screen_rect(pop.parent);
            if let Some(p) = self.popups.get_mut(slot) {
                p.width = bw;
                p.height = bh;
                // popup offset relative to parent client; center a bit if unset
                let ox = if pop.x == 0 { (pw - bw) / 2 } else { pop.x };
                let oy = if pop.y == 0 { 24 } else { pop.y };
                p.x = px + ox;
                p.y = py + oy;
                p.mapped = true;
                let _ = ph;
            }
        }
    }

    /// Screen rectangle (x,y,w,h) of the tiled window whose surface == `surf`.
    fn window_screen_rect(&self, surf: u32) -> (i32, i32, i32, i32) {
        let screen = crate::compositor::Rect { x: 0, y: 0, w: self.fb.width, h: self.fb.height };
        let mut ids: [(u32, u32); 16] = [(0, 0); 16];
        let mut n = 0usize;
        for slot in 0..16 {
            if let Some(w) = self.windows.get(slot) {
                if w.mapped && n < 16 { ids[n] = (w.id, w.surface); n += 1; }
            }
        }
        let boxes = crate::desktop::tile(n, screen);
        for i in 0..n {
            if ids[i].1 == surf {
                if let Some(b) = boxes[i] {
                    return (b.client.x, b.client.y, b.client.w, b.client.h);
                }
            }
        }
        (0, 0, 0, 0)
    }

    /// Fill the internal source store with a deterministic XRGB8888 gradient (a
    /// stand-in for a client's wl_shm buffer contents). Demonstrates the full
    /// pixel path: this content is composited into the scanout framebuffer.
    pub fn paint_test_pattern(&mut self, w: usize, h: usize) {
        let mut y = 0;
        while y < h {
            let mut x = 0;
            while x < w {
                let r = (x * 255 / w.max(1)) as u32;
                let g = (y * 255 / h.max(1)) as u32;
                let px = (r << 16) | (g << 8) | 0x40;
                let o = (y * w + x) * 4;
                if o + 4 <= self.zero_store.len() {
                    self.zero_store[o..o + 4].copy_from_slice(&px.to_le_bytes());
                }
                x += 1;
            }
            y += 1;
        }
    }

    /// Supply the backing pixel bytes for a buffer object (the client's mapped shm
    /// region on easyos, or a test pattern). `present` composites from these.
    pub fn set_buffer_pixels(&mut self, buffer_obj: u32, bytes: &'static [u8]) {
        self.ext_store = Some((bytes, buffer_obj as usize));
    }

    /// Inject a pointer motion (surface-local fixed-point 24.8 coords).
    pub fn pointer_motion(&mut self, x_fixed: i32, y_fixed: i32) {
        self.pointer_x = x_fixed;
        self.pointer_y = y_fixed;
    }
    /// Inject a button event.
    pub fn pointer_button(&mut self, button: u32, pressed: bool) {
        self.last_button = if pressed { button } else { 0 };
    }
    /// Inject a keyboard key event.
    pub fn keyboard_key(&mut self, keycode: u32, pressed: bool) {
        self.last_key = if pressed { keycode } else { 0 };
    }
    /// Render the current desktop state into the framebuffer (no event). Returns
    /// the frame hash. Used by the live input loop after a pointer/key event.
    pub fn render_frame(&mut self) -> u64 {
        let dummy = Surface::new(0);
        let _ = self.present(&dummy);
        fnv1a(self.fb.pixels)
    }

    /// Current pointer position (fixed-point 24.8).
    pub fn pointer_pos(&self) -> (i32, i32) {
        (self.pointer_x, self.pointer_y)
    }

    /// Handle a pointer click at fixed-point (24.8) coords: hit-test topmost popup
    /// then window, focus the window it lands in, and report what was hit.
    /// Returns Some(window-or-popup id) if a window/popup was clicked.
    pub fn pointer_click(&mut self, x_fixed: i32, y_fixed: i32) -> Option<u32> {
        let x = x_fixed >> 8;
        let y = y_fixed >> 8;
        self.pointer_x = x_fixed;
        self.pointer_y = y_fixed;
        // popups first (they're on top)
        for slot in 0..16 {
            let pop = match self.popups.get(slot) { Some(p) if p.mapped => *p, _ => continue };
            if x >= pop.x && y >= pop.y && x < pop.x + pop.width + 4 && y < pop.y + pop.height + 4 {
                return Some(pop.id);
            }
        }
        // windows: hit-test against the tiled layout
        let screen = crate::compositor::Rect { x: 0, y: 0, w: self.fb.width, h: self.fb.height };
        let mut ids: [(u32, u32); 16] = [(0, 0); 16];
        let mut n = 0usize;
        for slot in 0..16 {
            if let Some(w) = self.windows.get(slot) {
                if w.mapped && n < 16 { ids[n] = (w.id, w.surface); n += 1; }
            }
        }
        let boxes = crate::desktop::tile(n, screen);
        for i in 0..n {
            if let Some(b) = boxes[i] {
                if x >= b.frame.x && y >= b.frame.y && x < b.frame.x + b.frame.w && y < b.frame.y + b.frame.h {
                    self.focused = ids[i].0; // click focuses this window
                    return Some(ids[i].0);
                }
            }
        }
        None
    }

    /// Whether a wl_pointer has been created (a client subscribed to pointer input).
    pub fn has_pointer(&self) -> bool { self.objs_has_iface(Interface::Pointer) }
    /// Whether a wl_keyboard has been created.
    pub fn has_keyboard(&self) -> bool { self.objs_has_iface(Interface::Keyboard) }
    fn objs_has_iface(&self, want: Interface) -> bool {
        for id in 1..0x10000u32 {
            if let Some(o) = self.objs.get(id) {
                if o.iface == want { return true; }
            }
        }
        false
    }

    fn present(&mut self, _s: &Surface) -> OutEvent {
        // Full desktop render: background + tiled, decorated windows with each
        // toplevel's client pixels blitted in. This is the compositor's composite
        // pass (labwc-style layout, our own renderer).
        use crate::desktop;
        let screen = crate::compositor::Rect { x: 0, y: 0, w: self.fb.width, h: self.fb.height };
        desktop::draw_background(&mut self.fb);

        // Collect mapped windows (toplevel id -> surface id).
        let mut mapped: [(u32, u32); 16] = [(0, 0); 16];
        let mut n = 0usize;
        for slot in 0..16 {
            if let Some(w) = self.windows.get(slot) {
                if w.mapped && n < 16 {
                    mapped[n] = (w.id, w.surface);
                    n += 1;
                }
            }
        }
        let boxes = desktop::tile(n, screen);
        for i in 0..n {
            let (win_id, surf_id) = mapped[i];
            let wb = match boxes[i] {
                Some(b) => b,
                None => continue,
            };
            // focus = the window the user last clicked (else the topmost one)
            let mut wb = wb;
            let focus_id = if self.focused != 0 { self.focused } else { mapped[n - 1].0 };
            wb.focused = mapped[i].0 == focus_id;
            desktop::draw_decorations(&mut self.fb, &wb);
            // blit this window's client buffer if any
            if let Some(sobj) = self.objs.get(surf_id) {
                let sslot = sobj.user as usize;
                if let Some(surf) = self.surfaces.get(sslot).copied() {
                    if let Some(buf_id) = surf.buffer {
                        if let Some(bobj) = self.objs.get(buf_id) {
                            let bslot = bobj.user as usize;
                            if let Some(buf) = self.buffers.get(bslot).copied() {
                                let need = buf.byte_len();
                                let src: &[u8] = match self.ext_store {
                                    Some((bytes, bid)) if bid == buf.id as usize && bytes.len() >= need => &bytes[..need],
                                    _ => &self.zero_store[..need.min(self.zero_store.len())],
                                };
                                if src.len() >= need {
                                    desktop::blit_client(&mut self.fb, wb.client, src, buf.width, buf.height, buf.stride);
                                }
                            }
                        }
                    }
                }
            }
            let _ = win_id;
        }

        // Draw popups on top of everything (menus/dropdowns/tooltips).
        for slot in 0..16 {
            let pop = match self.popups.get(slot) { Some(p) if p.mapped => *p, _ => continue };
            let frame = crate::compositor::Rect { x: pop.x, y: pop.y, w: pop.width + 4, h: pop.height + 4 };
            // drop-shadow-ish border
            desktop::fill_rect(&mut self.fb, frame, 0xff0a0d12);
            let client = crate::compositor::Rect { x: pop.x + 2, y: pop.y + 2, w: pop.width, h: pop.height };
            if let Some(sobj) = self.objs.get(pop.surface) {
                if let Some(surf) = self.surfaces.get(sobj.user as usize).copied() {
                    if let Some(buf_id) = surf.buffer {
                        if let Some(bobj) = self.objs.get(buf_id) {
                            if let Some(buf) = self.buffers.get(bobj.user as usize).copied() {
                                let need = buf.byte_len();
                                let src: &[u8] = match self.ext_store {
                                    Some((bytes, bid)) if bid == buf.id as usize && bytes.len() >= need => &bytes[..need],
                                    _ => &self.zero_store[..need.min(self.zero_store.len())],
                                };
                                if src.len() >= need {
                                    desktop::blit_client(&mut self.fb, client, src, buf.width, buf.height, buf.stride);
                                }
                            }
                        }
                    }
                }
            }
        }

        self.frame = self.frame.wrapping_add(1);
        OutEvent::Frame { counter: self.frame, hash: fnv1a(self.fb.pixels) }
    }
}

fn trim_nul(s: &[u8]) -> &[u8] {
    match s.iter().position(|&c| c == 0) { Some(i) => &s[..i], None => s }
}

fn str_eq(a: &[u8], b: &[u8]) -> bool {
    let ta = match a.iter().position(|&c| c == 0) { Some(i) => &a[..i], None => a };
    ta == b
}

fn fnv1a(px: &[u32]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &p in px {
        for b in p.to_le_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto;
    use crate::wire::{encode, Arg, Value as V};

    fn fbpx(n: usize) -> Vec<u32> { vec![0u32; n] }

    // Drive the exact client request sequence the C client sends, using the real
    // wire encoder, and verify the compositor composes a frame.
    #[test]
    fn end_to_end_client_sequence_composes() {
        let mut px = fbpx(64 * 64);
        let fb = Framebuffer::new(64, 64, 64, &mut px).unwrap();
        let mut s = Session::new(fb);

        let mut buf = [0u8; 256];
        let send = |s: &mut Session, frame: &[u8]| s.handle(frame);

        // 1) wl_display.get_registry(new_id=2)
        let n = encode(1, proto::display::REQ_GET_REGISTRY, &[Arg::NewId], &[V::NewId(2)], &mut buf).unwrap();
        send(&mut s, &buf[..n]);

        // 2) wl_registry.bind(name=1,"wl_compositor",ver=4,new_id=3)
        let name = b"wl_compositor\0";
        let n = encode(2, proto::registry::REQ_BIND,
            &[Arg::Uint, Arg::Str, Arg::Uint, Arg::NewId],
            &[V::Uint(1), V::Str(name), V::Uint(4), V::NewId(3)], &mut buf).unwrap();
        send(&mut s, &buf[..n]);

        // 3) wl_registry.bind(name=2,"wl_shm",ver=1,new_id=4)
        let shm = b"wl_shm\0";
        let n = encode(2, proto::registry::REQ_BIND,
            &[Arg::Uint, Arg::Str, Arg::Uint, Arg::NewId],
            &[V::Uint(2), V::Str(shm), V::Uint(1), V::NewId(4)], &mut buf).unwrap();
        send(&mut s, &buf[..n]);

        // 4) wl_compositor.create_surface(new_id=5)
        let n = encode(3, proto::compositor::REQ_CREATE_SURFACE, &[Arg::NewId], &[V::NewId(5)], &mut buf).unwrap();
        send(&mut s, &buf[..n]);

        // 5) wl_shm.create_pool(new_id=6, fd=0, size=64*64*4)
        let n = encode(4, proto::shm::REQ_CREATE_POOL, &[Arg::NewId, Arg::Fd, Arg::Int],
            &[V::NewId(6), V::Fd(0), V::Int(64*64*4)], &mut buf).unwrap();
        send(&mut s, &buf[..n]);

        // 6) wl_shm_pool.create_buffer(new_id=7,off=0,w=64,h=64,stride=256,fmt=1)
        let n = encode(6, proto::shm_pool::REQ_CREATE_BUFFER,
            &[Arg::NewId, Arg::Int, Arg::Int, Arg::Int, Arg::Int, Arg::Int],
            &[V::NewId(7), V::Int(0), V::Int(64), V::Int(64), V::Int(256), V::Int(1)], &mut buf).unwrap();
        send(&mut s, &buf[..n]);

        // 7) wl_surface.attach(buffer=7,x=0,y=0)
        let n = encode(5, proto::surface::REQ_ATTACH, &[Arg::Object, Arg::Int, Arg::Int],
            &[V::Object(7), V::Int(0), V::Int(0)], &mut buf).unwrap();
        send(&mut s, &buf[..n]);

        // 8) wl_surface.damage(0,0,64,64)
        let n = encode(5, proto::surface::REQ_DAMAGE, &[Arg::Int, Arg::Int, Arg::Int, Arg::Int],
            &[V::Int(0), V::Int(0), V::Int(64), V::Int(64)], &mut buf).unwrap();
        send(&mut s, &buf[..n]);

        // 9) wl_surface.commit() -> must compose and return a Frame event
        let n = encode(5, proto::surface::REQ_COMMIT, &[], &[], &mut buf).unwrap();
        let ev = s.handle(&buf[..n]).expect("commit should produce a frame event");
        match ev {
            OutEvent::Frame { counter, hash } => {
                assert_eq!(counter, 1);
                assert_ne!(hash, 0);
            }
            _ => panic!("expected Frame, got {:?}", ev),
        }
        assert_eq!(s.frame, 1);
    }

    #[test]
    fn seat_pointer_and_input_injection() {
        let mut px = fbpx(16);
        let fb = Framebuffer::new(4, 4, 4, &mut px).unwrap();
        let mut s = Session::new(fb);
        let mut buf = [0u8; 128];

        // bind wl_seat (name=3), then get_pointer + get_keyboard
        let n = encode(1, proto::display::REQ_GET_REGISTRY, &[Arg::NewId], &[V::NewId(2)], &mut buf).unwrap();
        s.handle(&buf[..n]);
        let seat = b"wl_seat\0";
        let n = encode(2, proto::registry::REQ_BIND, &[Arg::Uint, Arg::Str, Arg::Uint, Arg::NewId],
            &[V::Uint(3), V::Str(seat), V::Uint(7), V::NewId(5)], &mut buf).unwrap();
        s.handle(&buf[..n]);
        assert_eq!(s.objs.get(5).unwrap().iface, Interface::Seat);

        // wl_seat.get_pointer(new_id=6)
        let n = encode(5, proto::seat::REQ_GET_POINTER, &[Arg::NewId], &[V::NewId(6)], &mut buf).unwrap();
        s.handle(&buf[..n]);
        assert!(s.has_pointer());

        // wl_seat.get_keyboard(new_id=7)
        let n = encode(5, proto::seat::REQ_GET_KEYBOARD, &[Arg::NewId], &[V::NewId(7)], &mut buf).unwrap();
        s.handle(&buf[..n]);
        assert!(s.has_keyboard());

        // inject input and observe state
        s.pointer_motion(100 << 8, 50 << 8); // fixed-point 100.0, 50.0
        assert_eq!(s.pointer_x >> 8, 100);
        assert_eq!(s.pointer_y >> 8, 50);
        s.pointer_button(0x110, true); // BTN_LEFT
        assert_eq!(s.last_button, 0x110);
        s.keyboard_key(30, true); // KEY_A
        assert_eq!(s.last_key, 30);
    }

    #[test]
    fn click_changes_focus_and_repaint() {
        // Two windows; clicking the 2nd focuses it, and the rendered frame differs
        // (focus border colour changes) — i.e. input drives a visible update.
        let mut px = fbpx(200 * 120);
        let fb = Framebuffer::new(200, 120, 200, &mut px).unwrap();
        let mut s = Session::new(fb);
        let mut buf = [0u8; 256];
        // helper closures inline: bring up display/registry/compositor/shm/xdg
        let n = encode(1, proto::display::REQ_GET_REGISTRY, &[Arg::NewId], &[V::NewId(2)], &mut buf).unwrap(); s.handle(&buf[..n]);
        let c=b"wl_compositor\0";
        let n=encode(2,proto::registry::REQ_BIND,&[Arg::Uint,Arg::Str,Arg::Uint,Arg::NewId],&[V::Uint(1),V::Str(c),V::Uint(4),V::NewId(3)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let shm=b"wl_shm\0";
        let n=encode(2,proto::registry::REQ_BIND,&[Arg::Uint,Arg::Str,Arg::Uint,Arg::NewId],&[V::Uint(2),V::Str(shm),V::Uint(1),V::NewId(4)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let wm=b"xdg_wm_base\0";
        let n=encode(2,proto::registry::REQ_BIND,&[Arg::Uint,Arg::Str,Arg::Uint,Arg::NewId],&[V::Uint(5),V::Str(wm),V::Uint(5),V::NewId(5)],&mut buf).unwrap(); s.handle(&buf[..n]);
        // two toplevels: surface 6->xdg7->top8(buffer9), surface 20->xdg21->top22(buffer24)
        let n=encode(3,proto::compositor::REQ_CREATE_SURFACE,&[Arg::NewId],&[V::NewId(6)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(5,proto::xdg_wm_base::REQ_GET_XDG_SURFACE,&[Arg::NewId,Arg::Object],&[V::NewId(7),V::Object(6)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(7,proto::xdg_surface::REQ_GET_TOPLEVEL,&[Arg::NewId],&[V::NewId(8)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(4,proto::shm::REQ_CREATE_POOL,&[Arg::NewId,Arg::Fd,Arg::Int],&[V::NewId(30),V::Fd(0),V::Int(64*64*4)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(30,proto::shm_pool::REQ_CREATE_BUFFER,&[Arg::NewId,Arg::Int,Arg::Int,Arg::Int,Arg::Int,Arg::Int],&[V::NewId(9),V::Int(0),V::Int(64),V::Int(64),V::Int(256),V::Int(1)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(6,proto::surface::REQ_ATTACH,&[Arg::Object,Arg::Int,Arg::Int],&[V::Object(9),V::Int(0),V::Int(0)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(6,proto::surface::REQ_COMMIT,&[],&[],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(3,proto::compositor::REQ_CREATE_SURFACE,&[Arg::NewId],&[V::NewId(20)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(5,proto::xdg_wm_base::REQ_GET_XDG_SURFACE,&[Arg::NewId,Arg::Object],&[V::NewId(21),V::Object(20)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(21,proto::xdg_surface::REQ_GET_TOPLEVEL,&[Arg::NewId],&[V::NewId(22)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(30,proto::shm_pool::REQ_CREATE_BUFFER,&[Arg::NewId,Arg::Int,Arg::Int,Arg::Int,Arg::Int,Arg::Int],&[V::NewId(24),V::Int(0),V::Int(64),V::Int(64),V::Int(256),V::Int(1)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(20,proto::surface::REQ_ATTACH,&[Arg::Object,Arg::Int,Arg::Int],&[V::Object(24),V::Int(0),V::Int(0)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(20,proto::surface::REQ_COMMIT,&[],&[],&mut buf).unwrap(); s.handle(&buf[..n]);

        // initial focus = topmost (window 22). Render.
        let h0 = s.render_frame();
        // click the LEFT window (master, window 8) -> focus changes to 22? master is win8
        let mut boxes = crate::desktop::tile(2, crate::compositor::Rect{x:0,y:0,w:200,h:120});
        let master = boxes[0].take().unwrap();
        let hit = s.pointer_click((master.client.x + 5) << 8, (master.client.y + 5) << 8);
        assert_eq!(hit, Some(8), "click hit master window 8");
        assert_eq!(s.focused, 8, "click focused window 8");
        let h1 = s.render_frame();
        // Focusing a different window changes the rendered pixels (border colour).
        assert_ne!(h0, h1, "focus change must repaint differently");
    }

    #[test]
    fn click_then_render_marks_frame() {
        // Full closure minus the device: a click event drives the session and a
        // re-render produces a new frame hash (what the live loop does).
        let mut px = fbpx(128 * 128);
        let fb = Framebuffer::new(128, 128, 128, &mut px).unwrap();
        let mut s = Session::new(fb);
        let mut buf = [0u8; 256];
        let n = encode(1, proto::display::REQ_GET_REGISTRY, &[Arg::NewId], &[V::NewId(2)], &mut buf).unwrap(); s.handle(&buf[..n]);
        let c=b"wl_compositor\0";
        let n=encode(2,proto::registry::REQ_BIND,&[Arg::Uint,Arg::Str,Arg::Uint,Arg::NewId],&[V::Uint(1),V::Str(c),V::Uint(4),V::NewId(3)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let shm=b"wl_shm\0";
        let n=encode(2,proto::registry::REQ_BIND,&[Arg::Uint,Arg::Str,Arg::Uint,Arg::NewId],&[V::Uint(2),V::Str(shm),V::Uint(1),V::NewId(4)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let wm=b"xdg_wm_base\0";
        let n=encode(2,proto::registry::REQ_BIND,&[Arg::Uint,Arg::Str,Arg::Uint,Arg::NewId],&[V::Uint(5),V::Str(wm),V::Uint(5),V::NewId(5)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(3,proto::compositor::REQ_CREATE_SURFACE,&[Arg::NewId],&[V::NewId(6)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(5,proto::xdg_wm_base::REQ_GET_XDG_SURFACE,&[Arg::NewId,Arg::Object],&[V::NewId(7),V::Object(6)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(7,proto::xdg_surface::REQ_GET_TOPLEVEL,&[Arg::NewId],&[V::NewId(8)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(4,proto::shm::REQ_CREATE_POOL,&[Arg::NewId,Arg::Fd,Arg::Int],&[V::NewId(10),V::Fd(0),V::Int(64*64*4)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(10,proto::shm_pool::REQ_CREATE_BUFFER,&[Arg::NewId,Arg::Int,Arg::Int,Arg::Int,Arg::Int,Arg::Int],&[V::NewId(9),V::Int(0),V::Int(64),V::Int(64),V::Int(256),V::Int(1)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(6,proto::surface::REQ_ATTACH,&[Arg::Object,Arg::Int,Arg::Int],&[V::Object(9),V::Int(0),V::Int(0)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(6,proto::surface::REQ_COMMIT,&[],&[],&mut buf).unwrap(); s.handle(&buf[..n]);

        // simulate the live loop: pointer motion -> click -> render_frame
        s.pointer_motion(40 << 8, 40 << 8);
        let hit = s.pointer_click(40 << 8, 40 << 8);
        assert_eq!(hit, Some(8));
        let h = s.render_frame();
        assert_ne!(h, 0);
    }

    #[test]
    fn popup_and_pointer_hittest() {
        let mut px = fbpx(128 * 128);
        let fb = Framebuffer::new(128, 128, 128, &mut px).unwrap();
        let mut s = Session::new(fb);
        let mut buf = [0u8; 256];
        // display.get_registry(2)
        let n = encode(1, proto::display::REQ_GET_REGISTRY, &[Arg::NewId], &[V::NewId(2)], &mut buf).unwrap(); s.handle(&buf[..n]);
        // bind compositor(3), shm(4), xdg_wm_base(5)
        let comp=b"wl_compositor\0";
        let n=encode(2,proto::registry::REQ_BIND,&[Arg::Uint,Arg::Str,Arg::Uint,Arg::NewId],&[V::Uint(1),V::Str(comp),V::Uint(4),V::NewId(3)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let shm=b"wl_shm\0";
        let n=encode(2,proto::registry::REQ_BIND,&[Arg::Uint,Arg::Str,Arg::Uint,Arg::NewId],&[V::Uint(2),V::Str(shm),V::Uint(1),V::NewId(4)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let wm=b"xdg_wm_base\0";
        let n=encode(2,proto::registry::REQ_BIND,&[Arg::Uint,Arg::Str,Arg::Uint,Arg::NewId],&[V::Uint(5),V::Str(wm),V::Uint(5),V::NewId(5)],&mut buf).unwrap(); s.handle(&buf[..n]);
        // surface(6), xdg_surface(7), toplevel(8)
        let n=encode(3,proto::compositor::REQ_CREATE_SURFACE,&[Arg::NewId],&[V::NewId(6)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(5,proto::xdg_wm_base::REQ_GET_XDG_SURFACE,&[Arg::NewId,Arg::Object],&[V::NewId(7),V::Object(6)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(7,proto::xdg_surface::REQ_GET_TOPLEVEL,&[Arg::NewId],&[V::NewId(8)],&mut buf).unwrap(); s.handle(&buf[..n]);
        // pool(10)+buffer(9) 64x64, attach, commit -> window mapped
        let n=encode(4,proto::shm::REQ_CREATE_POOL,&[Arg::NewId,Arg::Fd,Arg::Int],&[V::NewId(10),V::Fd(0),V::Int(64*64*4)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(10,proto::shm_pool::REQ_CREATE_BUFFER,&[Arg::NewId,Arg::Int,Arg::Int,Arg::Int,Arg::Int,Arg::Int],&[V::NewId(9),V::Int(0),V::Int(64),V::Int(64),V::Int(256),V::Int(1)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(6,proto::surface::REQ_ATTACH,&[Arg::Object,Arg::Int,Arg::Int],&[V::Object(9),V::Int(0),V::Int(0)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(6,proto::surface::REQ_COMMIT,&[],&[],&mut buf).unwrap(); assert!(s.handle(&buf[..n]).is_some());

        // click in the middle of the (single, full-screen) window -> hits window 8
        let hit = s.pointer_click(50 << 8, 50 << 8);
        assert_eq!(hit, Some(8), "click inside window should hit the toplevel id");

        // create a popup: surface(11), xdg_surface(12), popup(13) parent xdg_surface(7)
        let n=encode(3,proto::compositor::REQ_CREATE_SURFACE,&[Arg::NewId],&[V::NewId(11)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(5,proto::xdg_wm_base::REQ_GET_XDG_SURFACE,&[Arg::NewId,Arg::Object],&[V::NewId(12),V::Object(11)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(12,proto::xdg_surface::REQ_GET_POPUP,&[Arg::NewId,Arg::Object,Arg::Object],&[V::NewId(13),V::Object(7),V::Object(0)],&mut buf).unwrap(); s.handle(&buf[..n]);
        // buffer(14) 40x20 for the popup, attach, commit
        let n=encode(10,proto::shm_pool::REQ_CREATE_BUFFER,&[Arg::NewId,Arg::Int,Arg::Int,Arg::Int,Arg::Int,Arg::Int],&[V::NewId(14),V::Int(0),V::Int(40),V::Int(20),V::Int(160),V::Int(1)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(11,proto::surface::REQ_ATTACH,&[Arg::Object,Arg::Int,Arg::Int],&[V::Object(14),V::Int(0),V::Int(0)],&mut buf).unwrap(); s.handle(&buf[..n]);
        let n=encode(11,proto::surface::REQ_COMMIT,&[],&[],&mut buf).unwrap(); s.handle(&buf[..n]);
        // popup should be mapped somewhere; clicking it should return the popup id 13
        let pop = (0..16).filter_map(|i| s.popups.get(i).copied()).find(|p| p.id==13).expect("popup exists");
        assert!(pop.mapped, "popup should be mapped after commit");
        let ph = s.pointer_click((pop.x + 5) << 8, (pop.y + 5) << 8);
        assert_eq!(ph, Some(13), "click inside popup hits popup id");
    }

    #[test]
    fn xdg_shell_creates_and_maps_window() {
        let mut px = fbpx(32 * 32);
        let fb = Framebuffer::new(32, 32, 32, &mut px).unwrap();
        let mut s = Session::new(fb);
        let mut buf = [0u8; 256];

        // get_registry
        let n = encode(1, proto::display::REQ_GET_REGISTRY, &[Arg::NewId], &[V::NewId(2)], &mut buf).unwrap();
        s.handle(&buf[..n]);
        // bind wl_compositor(1)->3, wl_shm(2)->4, xdg_wm_base(5)->5
        let comp = b"wl_compositor\0";
        let n = encode(2, proto::registry::REQ_BIND, &[Arg::Uint, Arg::Str, Arg::Uint, Arg::NewId],
            &[V::Uint(1), V::Str(comp), V::Uint(4), V::NewId(3)], &mut buf).unwrap();
        s.handle(&buf[..n]);
        let shm = b"wl_shm\0";
        let n = encode(2, proto::registry::REQ_BIND, &[Arg::Uint, Arg::Str, Arg::Uint, Arg::NewId],
            &[V::Uint(2), V::Str(shm), V::Uint(1), V::NewId(4)], &mut buf).unwrap();
        s.handle(&buf[..n]);
        let wm = b"xdg_wm_base\0";
        let n = encode(2, proto::registry::REQ_BIND, &[Arg::Uint, Arg::Str, Arg::Uint, Arg::NewId],
            &[V::Uint(5), V::Str(wm), V::Uint(5), V::NewId(5)], &mut buf).unwrap();
        s.handle(&buf[..n]);
        assert_eq!(s.objs.get(5).unwrap().iface, Interface::XdgWmBase);

        // create wl_surface(6)
        let n = encode(3, proto::compositor::REQ_CREATE_SURFACE, &[Arg::NewId], &[V::NewId(6)], &mut buf).unwrap();
        s.handle(&buf[..n]);
        // xdg_wm_base.get_xdg_surface(new 7, surface 6)
        let n = encode(5, proto::xdg_wm_base::REQ_GET_XDG_SURFACE, &[Arg::NewId, Arg::Object],
            &[V::NewId(7), V::Object(6)], &mut buf).unwrap();
        s.handle(&buf[..n]);
        assert_eq!(s.objs.get(7).unwrap().iface, Interface::XdgSurface);
        // xdg_surface.get_toplevel(new 8)
        let n = encode(7, proto::xdg_surface::REQ_GET_TOPLEVEL, &[Arg::NewId], &[V::NewId(8)], &mut buf).unwrap();
        s.handle(&buf[..n]);
        assert_eq!(s.objs.get(8).unwrap().iface, Interface::XdgToplevel);
        // set_title + set_app_id
        let t = b"Terminal\0";
        let n = encode(8, proto::xdg_toplevel::REQ_SET_TITLE, &[Arg::Str], &[V::Str(t)], &mut buf).unwrap();
        s.handle(&buf[..n]);
        let a = b"org.easy.term\0";
        let n = encode(8, proto::xdg_toplevel::REQ_SET_APP_ID, &[Arg::Str], &[V::Str(a)], &mut buf).unwrap();
        s.handle(&buf[..n]);
        let wslot = s.objs.get(8).unwrap().user as usize;
        assert_eq!(s.windows.get(wslot).unwrap().title_str(), "Terminal");
        assert_eq!(s.windows.get(wslot).unwrap().app_id_str(), "org.easy.term");

        // create shm pool + buffer(9) 32x32, attach, commit -> window maps
        let n = encode(4, proto::shm::REQ_CREATE_POOL, &[Arg::NewId, Arg::Fd, Arg::Int],
            &[V::NewId(10), V::Fd(0), V::Int(32 * 32 * 4)], &mut buf).unwrap();
        s.handle(&buf[..n]);
        let n = encode(10, proto::shm_pool::REQ_CREATE_BUFFER,
            &[Arg::NewId, Arg::Int, Arg::Int, Arg::Int, Arg::Int, Arg::Int],
            &[V::NewId(9), V::Int(0), V::Int(32), V::Int(32), V::Int(128), V::Int(1)], &mut buf).unwrap();
        s.handle(&buf[..n]);
        let n = encode(6, proto::surface::REQ_ATTACH, &[Arg::Object, Arg::Int, Arg::Int],
            &[V::Object(9), V::Int(0), V::Int(0)], &mut buf).unwrap();
        s.handle(&buf[..n]);
        let n = encode(6, proto::surface::REQ_COMMIT, &[], &[], &mut buf).unwrap();
        let ev = s.handle(&buf[..n]);
        assert!(matches!(ev, Some(OutEvent::Frame { .. })));
        // the window is now mapped with geometry from its buffer
        let w = s.windows.get(wslot).unwrap();
        assert!(w.mapped);
        assert_eq!(w.width, 32);
        assert_eq!(w.height, 32);
    }

    #[test]
    fn display_object_present() {
        let mut px = fbpx(4);
        let fb = Framebuffer::new(2, 2, 2, &mut px).unwrap();
        let s = Session::new(fb);
        assert_eq!(s.objs.get(1).unwrap().iface, Interface::Display);
    }

    #[test]
    fn bad_pool_buffer_rejected() {
        let mut px = fbpx(4);
        let fb = Framebuffer::new(2, 2, 2, &mut px).unwrap();
        let mut s = Session::new(fb);
        let mut buf = [0u8; 128];
        // create a tiny pool, then a buffer that overflows it
        let n = encode(1, proto::display::REQ_GET_REGISTRY, &[Arg::NewId], &[V::NewId(2)], &mut buf).unwrap();
        s.handle(&buf[..n]);
        let shm = b"wl_shm\0";
        let n = encode(2, proto::registry::REQ_BIND, &[Arg::Uint, Arg::Str, Arg::Uint, Arg::NewId],
            &[V::Uint(2), V::Str(shm), V::Uint(1), V::NewId(4)], &mut buf).unwrap();
        s.handle(&buf[..n]);
        let n = encode(4, proto::shm::REQ_CREATE_POOL, &[Arg::NewId, Arg::Fd, Arg::Int],
            &[V::NewId(6), V::Fd(0), V::Int(16)], &mut buf).unwrap();
        s.handle(&buf[..n]);
        // buffer 64x64x4 = 16KB > 16 bytes pool
        let n = encode(6, proto::shm_pool::REQ_CREATE_BUFFER,
            &[Arg::NewId, Arg::Int, Arg::Int, Arg::Int, Arg::Int, Arg::Int],
            &[V::NewId(7), V::Int(0), V::Int(64), V::Int(64), V::Int(256), V::Int(1)], &mut buf).unwrap();
        assert_eq!(s.handle(&buf[..n]), Some(OutEvent::ProtocolError));
    }
}
