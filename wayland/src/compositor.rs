//! Software compositor core.
//!
//! This is the display-independent heart of the Wayland compositor: it owns the
//! shm buffer pool model, per-surface state (attached buffer, position, damage),
//! and the actual pixel composition of ARGB8888 surfaces onto a scanout
//! framebuffer. It has no I/O and no `unsafe` — a ring-3 server feeds it decoded
//! Wayland requests (from `wire`/`objects`) and hands it the mapped buffer bytes,
//! and it produces the pixels to blit to the real framebuffer (virtio-gpu / a
//! memory framebuffer). Keeping it pure lets it be exhaustively unit-tested on
//! the host, which is how we verify correctness without a GPU.

/// Pixel format as advertised by `wl_shm.format`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Argb8888,
    Xrgb8888,
}

/// A pool of shm memory (one `wl_shm_pool`). Pixel data lives in a shared region
/// capability on easyos; here we model it as a byte range within a buffer the
/// server maps.
#[derive(Clone, Copy, Debug)]
pub struct ShmPool {
    pub id: u32,
    pub size: u32,      // bytes
    pub region_cap: u64, // easyos: capability slot of the backing region
}

/// A `wl_buffer`: a view into a pool.
#[derive(Clone, Copy, Debug)]
pub struct Buffer {
    pub id: u32,
    pub pool: u32,
    pub offset: u32,
    pub width: i32,
    pub height: i32,
    pub stride: i32, // bytes per row
    pub format: Format,
}

impl Buffer {
    pub fn byte_len(&self) -> usize {
        (self.stride.max(0) as usize) * (self.height.max(0) as usize)
    }
    /// Validate the buffer fits inside its pool.
    pub fn fits(&self, pool: &ShmPool) -> bool {
        self.offset as usize + self.byte_len() <= pool.size as usize
    }
}

/// A rectangle (damage region).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn union(self, o: Rect) -> Rect {
        let x0 = self.x.min(o.x);
        let y0 = self.y.min(o.y);
        let x1 = (self.x + self.w).max(o.x + o.w);
        let y1 = (self.y + self.h).max(o.y + o.h);
        Rect { x: x0, y: y0, w: (x1 - x0).max(0), h: (y1 - y0).max(0) }
    }
    pub fn intersect(self, o: Rect) -> Rect {
        let x0 = self.x.max(o.x);
        let y0 = self.y.max(o.y);
        let x1 = (self.x + self.w).min(o.x + o.w);
        let y1 = (self.y + self.h).min(o.y + o.h);
        Rect { x: x0, y: y0, w: (x1 - x0).max(0), h: (y1 - y0).max(0) }
    }
    pub fn is_empty(&self) -> bool { self.w <= 0 || self.h <= 0 }
}

/// State of one `wl_surface`.
#[derive(Clone, Copy, Debug)]
pub struct Surface {
    pub id: u32,
    pub x: i32,
    pub y: i32,
    /// Currently attached buffer (committed). `None` = nothing to show.
    pub buffer: Option<u32>,
    /// Pending buffer attach (double-buffered; becomes `buffer` on commit).
    pub pending_buffer: Option<u32>,
    pub pending_damage: Option<Rect>,
    /// Accumulated damage for the next composite.
    pub damage: Option<Rect>,
    pub mapped: bool,
    pub opaque: bool,
}

impl Surface {
    pub fn new(id: u32) -> Self {
        Surface {
            id, x: 0, y: 0, buffer: None, pending_buffer: None,
            pending_damage: None, damage: None, mapped: false, opaque: false,
        }
    }
    pub fn attach(&mut self, buf: Option<u32>) { self.pending_buffer = buf; }
    pub fn damage(&mut self, r: Rect) {
        self.pending_damage = Some(match self.pending_damage {
            Some(d) => d.union(r), None => r,
        });
    }
    /// Commit pending state. Returns true if a new buffer became active.
    pub fn commit(&mut self) -> bool {
        let mut new_buf = false;
        if let Some(b) = self.pending_buffer.take() {
            self.buffer = Some(b);
            new_buf = true;
            // full-surface damage when a new buffer is attached
            self.damage = Some(Rect { x: 0, y: 0, w: i32::MAX, h: i32::MAX });
        }
        if let Some(d) = self.pending_damage.take() {
            self.damage = Some(match self.damage {
                Some(cur) => cur.union(d), None => d,
            });
        }
        if self.buffer.is_some() {
            self.mapped = true;
        }
        new_buf
    }
}

/// A tiny fixed-capacity object store with slot reuse, used for pools/buffers/
/// surfaces in the compositor. Returns stable slots.
pub struct Store<T: Copy, const N: usize> {
    slots: [Option<T>; N],
}

impl<T: Copy, const N: usize> Store<T, N> {
    pub const fn new() -> Self { Store { slots: [None; N] } }
    pub fn insert(&mut self, v: T) -> Option<usize> {
        for (i, s) in self.slots.iter_mut().enumerate() {
            if s.is_none() { *s = Some(v); return Some(i); }
        }
        None
    }
    pub fn get(&self, i: usize) -> Option<&T> { self.slots.get(i).and_then(|s| s.as_ref()) }
    pub fn get_mut(&mut self, i: usize) -> Option<&mut T> { self.slots.get_mut(i).and_then(|s| s.as_mut()) }
    pub fn remove(&mut self, i: usize) { if let Some(s) = self.slots.get_mut(i) { *s = None; } }
    pub fn find<F: Fn(&T) -> bool>(&self, f: F) -> Option<(usize, &T)> {
        self.slots.iter().enumerate().find_map(|(i, s)| s.as_ref().filter(|v| f(v)).map(|v| (i, v)))
    }
}

/// A scanout framebuffer of ARGB8888 pixels (little-endian u32: 0xAARRGGBB).
pub struct Framebuffer<'a> {
    pub width: i32,
    pub height: i32,
    pub stride_px: i32,
    pub pixels: &'a mut [u32],
}

impl<'a> Framebuffer<'a> {
    pub fn new(width: i32, height: i32, stride_px: i32, pixels: &'a mut [u32]) -> Option<Self> {
        let need = (stride_px.max(0) as usize) * (height.max(0) as usize);
        if pixels.len() < need { return None; }
        Some(Framebuffer { width, height, stride_px, pixels })
    }
    #[inline]
    pub fn put(&mut self, x: i32, y: i32, argb: u32) {
        if x < 0 || y < 0 || x >= self.width || y >= self.height { return; }
        self.pixels[(y * self.stride_px + x) as usize] = argb;
    }
    pub fn fill(&mut self, argb: u32) {
        for y in 0..self.height {
            for x in 0..self.width {
                self.pixels[(y * self.stride_px + x) as usize] = argb;
            }
        }
    }
}

/// Read one ARGB8888 pixel from a buffer's byte slice.
#[inline]
fn src_pixel(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

/// Alpha-blend `src` over `dst` (both 0xAARRGGBB, straight alpha).
#[inline]
pub fn blend_over(dst: u32, src: u32) -> u32 {
    let sa = (src >> 24) & 0xff;
    if sa == 255 {
        return src | 0xff00_0000; // opaque fast path
    }
    if sa == 0 {
        return dst;
    }
    let da = (dst >> 24) & 0xff;
    // out alpha = sa + da*(1-sa)
    let outa = sa + da * (255 - sa) / 255;
    let blend = |sc: u32, dc: u32| -> u32 {
        (sc * sa + dc * (255 - sa)) / 255
    };
    let r = blend((src >> 16) & 0xff, (dst >> 16) & 0xff);
    let g = blend((src >> 8) & 0xff, (dst >> 8) & 0xff);
    let b = blend(src & 0xff, dst & 0xff);
    (outa << 24) | (r << 16) | (g << 8) | b
}

/// Composite one surface (given its buffer bytes) onto the framebuffer, honoring
/// its position and per-surface damage. `opaque` surfaces overwrite; others are
/// alpha-blended. Returns the rect actually dirtied (mapped to fb coords).
pub fn composite_surface(
    fb: &mut Framebuffer,
    surf: &Surface,
    buf: &Buffer,
    bytes: &[u8],
) -> Rect {
    let mut dirty = Rect { x: 0, y: 0, w: 0, h: 0 };
    if !surf.mapped {
        return dirty;
    }
    if buf.width <= 0 || buf.height <= 0 || buf.stride <= 0 {
        return dirty;
    }
    if bytes.len() < buf.byte_len() {
        return dirty;
    }
    // The damage rect to repaint (surface-local coords).
    let surf_rect = Rect { x: 0, y: 0, w: buf.width, h: buf.height };
    let dmg = match surf.damage {
        Some(d) => d.intersect(surf_rect),
        None => surf_rect,
    };
    if dmg.is_empty() {
        return dirty;
    }
    for sy in dmg.y..(dmg.y + dmg.h) {
        for sx in dmg.x..(dmg.x + dmg.w) {
            if sx < 0 || sy < 0 || sx >= buf.width || sy >= buf.height {
                continue;
            }
            let off = (sy as usize) * (buf.stride as usize) + (sx as usize) * 4;
            if off + 4 > bytes.len() {
                continue;
            }
            let src = src_pixel(bytes, off);
            let dx = surf.x + sx;
            let dy = surf.y + sy;
            if dx < 0 || dy < 0 || dx >= fb.width || dy >= fb.height {
                continue;
            }
            let di = (dy * fb.stride_px + dx) as usize;
            // XRGB8888 has no alpha: treat it as opaque (a=0 would otherwise be
            // read as fully transparent). Only ARGB surfaces honor alpha.
            let opaque = surf.opaque || matches!(buf.format, Format::Xrgb8888);
            let out = if opaque {
                src | 0xff00_0000
            } else {
                blend_over(fb.pixels[di], src)
            };
            fb.pixels[di] = out;
        }
    }
    dirty = Rect { x: surf.x + dmg.x, y: surf.y + dmg.y, w: dmg.w, h: dmg.h };
    dirty
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argb(a: u8, r: u8, g: u8, b: u8) -> u32 {
        ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
    }
    fn bytes_of(px: &[u32]) -> Vec<u8> {
        let mut v = Vec::new();
        for p in px { v.extend_from_slice(&p.to_le_bytes()); }
        v
    }

    #[test]
    fn blend_opaque_is_copy() {
        let dst = argb(255, 0, 0, 0);
        let src = argb(255, 10, 20, 30);
        assert_eq!(blend_over(dst, src) & 0x00ff_ffff, src & 0x00ff_ffff);
    }

    #[test]
    fn blend_transparent_is_dst() {
        let dst = argb(255, 1, 2, 3);
        let src = argb(0, 200, 200, 200);
        assert_eq!(blend_over(dst, src), dst);
    }

    #[test]
    fn blend_half() {
        // 50% white over black -> ~127 grey
        let dst = argb(255, 0, 0, 0);
        let src = argb(128, 255, 255, 255);
        let out = blend_over(dst, src);
        let r = (out >> 16) & 0xff;
        assert!(r >= 126 && r <= 129, "r={}", r);
    }

    #[test]
    fn composite_opaque_surface_copies_pixels() {
        let mut fbpx = vec![argb(255, 0, 0, 0); 4 * 4];
        let mut fb = Framebuffer::new(4, 4, 4, &mut fbpx).unwrap();
        let surf = Surface { x: 1, y: 1, mapped: true, opaque: true, ..Surface::new(1) };
        let buf = Buffer { id: 1, pool: 1, offset: 0, width: 2, height: 2, stride: 8, format: Format::Xrgb8888 };
        let px = [argb(255, 255, 0, 0), argb(255, 0, 255, 0),
                  argb(255, 0, 0, 255), argb(255, 255, 255, 0)];
        let bytes = bytes_of(&px);
        let dirty = composite_surface(&mut fb, &surf, &buf, &bytes);
        assert_eq!(dirty, Rect { x: 1, y: 1, w: 2, h: 2 });
        // fb(1,1) = red, fb(2,1)=green, fb(1,2)=blue, fb(2,2)=yellow, fb(0,0)=black
        assert_eq!(fbpx[1 * 4 + 1] & 0xffffff, 0xff0000);
        assert_eq!(fbpx[1 * 4 + 2] & 0xffffff, 0x00ff00);
        assert_eq!(fbpx[2 * 4 + 1] & 0xffffff, 0x0000ff);
        assert_eq!(fbpx[2 * 4 + 2] & 0xffffff, 0xffff00);
        assert_eq!(fbpx[0], argb(255, 0, 0, 0));
    }

    #[test]
    fn composite_alpha_blends() {
        let mut fbpx = vec![argb(255, 0, 0, 0); 2 * 2];
        let mut fb = Framebuffer::new(2, 2, 2, &mut fbpx).unwrap();
        let surf = Surface { x: 0, y: 0, mapped: true, opaque: false, ..Surface::new(1) };
        let buf = Buffer { id: 1, pool: 1, offset: 0, width: 1, height: 1, stride: 4, format: Format::Argb8888 };
        let bytes = bytes_of(&[argb(128, 255, 255, 255)]);
        composite_surface(&mut fb, &surf, &buf, &bytes);
        let r = (fbpx[0] >> 16) & 0xff;
        assert!(r > 100 && r < 160, "r={}", r);
    }

    #[test]
    fn buffer_fits_pool() {
        let pool = ShmPool { id: 1, size: 16, region_cap: 0 };
        let ok = Buffer { id: 1, pool: 1, offset: 0, width: 2, height: 2, stride: 8, format: Format::Xrgb8888 };
        assert!(ok.fits(&pool));
        let bad = Buffer { id: 2, pool: 1, offset: 8, width: 2, height: 2, stride: 8, format: Format::Xrgb8888 };
        assert!(!bad.fits(&pool));
    }

    #[test]
    fn surface_commit_double_buffers() {
        let mut s = Surface::new(1);
        assert!(!s.mapped);
        s.attach(Some(5));
        assert_eq!(s.buffer, None); // not committed yet
        let newbuf = s.commit();
        assert!(newbuf);
        assert_eq!(s.buffer, Some(5));
        assert!(s.mapped);
        // full-surface damage set on new buffer
        assert!(s.damage.is_some());
    }

    #[test]
    fn surface_boundary_clipping() {
        // surface partly off-screen (negative x)
        let mut fbpx = vec![0u32; 4 * 4];
        let mut fb = Framebuffer::new(4, 4, 4, &mut fbpx).unwrap();
        let surf = Surface { x: -1, y: 0, mapped: true, opaque: true, ..Surface::new(1) };
        let buf = Buffer { id: 1, pool: 1, offset: 0, width: 2, height: 1, stride: 8, format: Format::Xrgb8888 };
        let px = [argb(255, 1, 1, 1), argb(255, 2, 2, 2)];
        let bytes = bytes_of(&px);
        composite_surface(&mut fb, &surf, &buf, &bytes);
        // x=-1 pixel dropped; x=0 gets the second source pixel (value 2)
        assert_eq!(fbpx[0] & 0xffffff, 0x020202);
    }

    #[test]
    fn store_reuses_slots() {
        let mut st: Store<u32, 2> = Store::new();
        let a = st.insert(10).unwrap();
        let b = st.insert(20).unwrap();
        assert!(st.insert(30).is_none());
        st.remove(a);
        let c = st.insert(40).unwrap();
        assert_eq!(c, a);
        assert_eq!(*st.get(b).unwrap(), 20);
    }
}
