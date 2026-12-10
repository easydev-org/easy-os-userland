//! Desktop shell: a labwc-inspired layout + decoration renderer.
//!
//! This turns raw toplevels into something that reads as a desktop: a tiled
//! layout (master column + stack), a title bar per window, a border, focus
//! highlight, and a full-screen background. It is pure geometry + pixel writes,
//! so it is host-testable and transport-agnostic. The interactive policy
//! (labwc's real behaviour: float/maximise/snap/alt-tab) is layered on top by the
//! compositor server; this module owns the *rendering* of that state.

use crate::compositor::{blend_over, Framebuffer, Rect};

/// Window decoration metrics (a small tiling WM look, not adaptive theming yet).
pub const TITLEBAR_H: i32 = 22;
pub const BORDER: i32 = 2;
pub const GAP: i32 = 6;

/// The desktop background colour (ARGB). A deep slate blue like common WMs.
pub const BG: u32 = 0xff1e2430;
/// Title bar (focused / unfocused) and border colours.
pub const TITLE_FOCUS: u32 = 0xff3a6ea5;
pub const TITLE_UNFOCUS: u32 = 0xff2a2f3a;
pub const BORDER_FOCUS: u32 = 0xff6aa0d8;
pub const BORDER_UNFOCUS: u32 = 0xff3a4150;

/// A laid-out window: the toplevel's client area plus its decoration frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowBox {
    /// Outer frame rectangle (incl. title bar + border).
    pub frame: Rect,
    /// Inner client rectangle where the app's surface is placed.
    pub client: Rect,
    pub focused: bool,
}

/// Tile `n` windows into a master/stack layout within `screen`. Window 0 is the
/// master (left column, ~62% width); the rest stack vertically on the right.
/// Returns the boxes in the same order as `sizes` (which gives each window's
/// desired client size; the layout may shrink/expand to fit the tile).
pub fn tile(n: usize, screen: Rect) -> [Option<WindowBox>; 16] {
    let mut out = [None; 16];
    if n == 0 {
        return out;
    }
    let side_pad = GAP;
    let usable_x = screen.x + side_pad;
    let usable_y = screen.y + side_pad;
    let usable_w = (screen.w - side_pad * 2).max(1);
    let usable_h = (screen.h - side_pad * 2).max(1);
    if n == 1 {
        out[0] = Some(frame_for(Rect { x: usable_x, y: usable_y, w: usable_w, h: usable_h }, true));
        return out;
    }
    // Master gets 62% width; stack gets the rest.
    let master_w = usable_w * 62 / 100;
    let stack_w = usable_w - master_w - GAP;
    out[0] = Some(frame_for(Rect { x: usable_x, y: usable_y, w: master_w, h: usable_h }, true));
    let m = n - 1;
    let each_h = (usable_h - GAP * (m as i32 - 1)) / m as i32;
    for i in 0..m {
        let y = usable_y + i as i32 * (each_h + GAP);
        let h = if i == m - 1 { usable_y + usable_h - y } else { each_h };
        let r = Rect { x: usable_x + master_w + GAP, y, w: stack_w, h };
        out[i + 1] = Some(frame_for(r, false));
    }
    out
}

/// Build a WindowBox from an outer frame rect (title bar on top, border around).
fn frame_for(outer: Rect, focused: bool) -> WindowBox {
    let client = Rect {
        x: outer.x + BORDER,
        y: outer.y + TITLEBAR_H,
        w: (outer.w - BORDER * 2).max(1),
        h: (outer.h - TITLEBAR_H - BORDER).max(1),
    };
    WindowBox { frame: outer, client, focused }
}

/// Draw the desktop background (a subtle vertical gradient) into `fb`.
pub fn draw_background(fb: &mut Framebuffer) {
    let (w, h) = (fb.width.max(1), fb.height.max(1));
    for y in 0..h {
        // gradient from BG at top to a slightly darker tone at bottom
        let t = (y * 40 / h) as u32;
        let base = BG & 0x00ff_ffff;
        let r = ((base >> 16) & 0xff).saturating_sub(t);
        let g = ((base >> 8) & 0xff).saturating_sub(t);
        let b = (base & 0xff).saturating_sub(t / 2);
        let c = 0xff00_0000 | (r << 16) | (g << 8) | b;
        for x in 0..w {
            fb.put(x, y, c);
        }
    }
}

/// Fill a rectangle with a solid ARGB colour (clipped to the framebuffer).
pub fn fill_rect(fb: &mut Framebuffer, r: Rect, argb: u32) {
    let x0 = r.x.max(0);
    let y0 = r.y.max(0);
    let x1 = (r.x + r.w).min(fb.width);
    let y1 = (r.y + r.h).min(fb.height);
    let mut y = y0;
    while y < y1 {
        let mut x = x0;
        while x < x1 {
            fb.put(x, y, argb);
            x += 1;
        }
        y += 1;
    }
}

/// Draw a window's decorations: border, title bar, and a small close button.
/// (labwc draws server-side decorations; this is the tiling equivalent.)
pub fn draw_decorations(fb: &mut Framebuffer, wb: &WindowBox) {
    let (border, title) = if wb.focused {
        (BORDER_FOCUS, TITLE_FOCUS)
    } else {
        (BORDER_UNFOCUS, TITLE_UNFOCUS)
    };
    // border (outer frame)
    fill_rect(fb, wb.frame, border);
    // title bar
    let tb = Rect { x: wb.frame.x, y: wb.frame.y, w: wb.frame.w, h: TITLEBAR_H };
    fill_rect(fb, tb, title);
    // close button (a small square at the right of the title bar)
    let bs = 10;
    let cb = Rect {
        x: wb.frame.x + wb.frame.w - bs - 6,
        y: wb.frame.y + (TITLEBAR_H - bs) / 2,
        w: bs,
        h: bs,
    };
    fill_rect(fb, cb, 0xffcc5555);
}

/// Composite an app surface's ARGB pixels into a client rect, scaled 1:1 and
/// clipped. `src` is `sw x sh` ARGB8888 with `stride` bytes per row. Returns the
/// dirty rect in framebuffer coordinates.
pub fn blit_client(
    fb: &mut Framebuffer,
    client: Rect,
    src: &[u8],
    sw: i32,
    sh: i32,
    stride: i32,
) -> Rect {
    let mut dirty = Rect { x: client.x, y: client.y, w: 0, h: 0 };
    if sw <= 0 || sh <= 0 || stride < sw * 4 {
        return dirty;
    }
    let cw = client.w.min(sw);
    let ch = client.h.min(sh);
    for yy in 0..ch {
        for xx in 0..cw {
            let si = (yy * stride + xx * 4) as usize;
            if si + 4 > src.len() {
                continue;
            }
            let s = u32::from_le_bytes([src[si], src[si + 1], src[si + 2], src[si + 3]]);
            let dx = client.x + xx;
            let dy = client.y + yy;
            if dx < 0 || dy < 0 || dx >= fb.width || dy >= fb.height {
                continue;
            }
            let di = (dy as i64 * fb.stride_px as i64 + dx as i64) as usize;
            // App shm buffers are XRGB8888 (no alpha): treat as opaque unless the
            // pixel actually carries alpha.
            let out = if (s >> 24) == 0 { s | 0xff00_0000 } else { blend_over(fb.pixels[di], s) };
            fb.pixels[di] = out;
        }
    }
    dirty = Rect { x: client.x, y: client.y, w: cw, h: ch };
    dirty
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fb<'a>(px: &'a mut [u32], w: i32, h: i32) -> Framebuffer<'a> {
        Framebuffer::new(w, h, w, px).unwrap()
    }

    #[test]
    fn tile_single_fills_screen() {
        let screen = Rect { x: 0, y: 0, w: 800, h: 600 };
        let t = tile(1, screen);
        let b = t[0].unwrap();
        assert_eq!(b.frame, Rect { x: GAP, y: GAP, w: 800 - GAP * 2, h: 600 - GAP * 2 });
        assert!(b.focused);
        // client is inside the frame, below the title bar
        assert_eq!(b.client.x, b.frame.x + BORDER);
        assert_eq!(b.client.y, b.frame.y + TITLEBAR_H);
    }

    #[test]
    fn tile_master_stack() {
        let screen = Rect { x: 0, y: 0, w: 1000, h: 700 };
        let t = tile(3, screen);
        let master = t[0].unwrap();
        let s1 = t[1].unwrap();
        let s2 = t[2].unwrap();
        // master on the left, stack windows to its right
        assert!(master.frame.x < s1.frame.x);
        assert!(s1.frame.x == s2.frame.x);
        // no overlap between the vertical stacked windows
        assert!(s1.frame.y + s1.frame.h <= s2.frame.y);
        // all inside the screen
        for b in [master, s1, s2] {
            assert!(b.frame.x >= 0 && b.frame.y >= 0);
            assert!(b.frame.x + b.frame.w <= 1000);
            assert!(b.frame.y + b.frame.h <= 700);
        }
    }

    #[test]
    fn background_is_not_black() {
        let mut px = vec![0u32; 32 * 32];
        let mut f = fb(&mut px, 32, 32);
        draw_background(&mut f);
        assert_ne!(px[0] & 0x00ff_ffff, 0);
        assert_ne!(px[32 * 31 + 31] & 0x00ff_ffff, 0);
    }

    #[test]
    fn decorations_draw_border_and_titlebar() {
        let mut px = vec![0u32; 100 * 100];
        let mut f = fb(&mut px, 100, 100);
        let wb = frame_for(Rect { x: 10, y: 10, w: 60, h: 50 }, true);
        draw_decorations(&mut f, &wb);
        // title bar pixel (top row of the frame is the title bar)
        assert_eq!(px[(10) * 100 + 30], TITLE_FOCUS);
        // border pixel: bottom edge of the frame
        let by = (10 + 50 - 1) as usize;
        assert_eq!(px[by * 100 + 30], BORDER_FOCUS);
        // client area is inside the frame (decorations drew border underneath; the
        // app surface is blitted there later by the compositor).
        assert!(wb.client.x > wb.frame.x && wb.client.y > wb.frame.y);
        assert!(wb.client.x + wb.client.w <= wb.frame.x + wb.frame.w);
    }

    #[test]
    fn blit_client_copies_pixels() {
        let mut px = vec![0u32; 20 * 20];
        let mut f = fb(&mut px, 20, 20);
        // 2x2 red source
        let red = 0xff0000u32;
        let mut src = Vec::new();
        for _ in 0..4 {
            src.extend_from_slice(&red.to_le_bytes());
        }
        let client = Rect { x: 5, y: 5, w: 2, h: 2 };
        blit_client(&mut f, client, &src, 2, 2, 8);
        assert_eq!(px[5 * 20 + 5] & 0x00ff_ffff, 0xff0000);
        assert_eq!(px[6 * 20 + 6] & 0x00ff_ffff, 0xff0000);
    }
}
