//! Linux host demo: runs the SAME `wayland::session::Session` compositor core on
//! a normal Linux machine, driving it with REAL Wayland wire messages (encoded by
//! `wayland::client::Connection`), compositing a colorful window, and writing the
//! result to a PPM image. This proves the protocol + compositor logic is
//! portable to Linux; only the thin transport glue in the ring-3 server is
//! easyos-specific.
//!
//! Run:  cargo run --example linux_compositor -- /tmp/out.ppm
//!
//! It performs the standard client bring-up (get_registry, bind compositor/shm/
//! xdg_wm_base, create_surface, xdg_surface+toplevel, set_title, shm pool +
//! buffer, attach, damage, commit) and asserts the compositor produced a frame
//! with non-trivial pixels.

use wayland::client::Connection;
use wayland::compositor::Framebuffer;
use wayland::session::{OutEvent, Session};
use wayland::wire::Stream;

const W: i32 = 64;
const H: i32 = 64;

fn main() {
    let path = std::env::args().nth(1).unwrap_or_else(|| "out.ppm".to_string());

    // Framebuffer the compositor draws into.
    let mut fbpx = vec![0u32; (W * H) as usize];
    let fb = Framebuffer::new(W, H, W, &mut fbpx).expect("framebuffer");
    let mut sess = Session::new(fb);

    // A colorful source buffer: an XRGB8888 gradient with a red border, to make
    // the composited result visually obvious.
    let mut src = vec![0u8; (W * H * 4) as usize];
    for y in 0..H {
        for x in 0..W {
            let px: u32 = if x == 0 || y == 0 || x == W - 1 || y == H - 1 {
                0x00FF0000 // red border
            } else {
                let r = (x * 255 / W) as u32;
                let g = (y * 255 / H) as u32;
                let b = 0x40;
                (r << 16) | (g << 8) | b
            };
            let o = ((y * W + x) * 4) as usize;
            src[o..o + 4].copy_from_slice(&px.to_le_bytes());
        }
    }
    // Leak the source so it has a 'static lifetime for the session's ext store
    // (a real compositor holds the mapped shm region for the client's lifetime).
    let src_static: &'static [u8] = Box::leak(src.into_boxed_slice());

    // --- build the real client request stream ---
    let mut c = Connection::new();
    c.get_registry();
    c.bind(1, b"wl_compositor\0", 4);
    c.bind(2, b"wl_shm\0", 1);
    c.bind(5, b"xdg_wm_base\0", 5);
    let surf = c.create_surface();
    c.get_xdg_surface(surf);
    c.get_toplevel();
    c.set_title(b"Linux demo\0");
    c.set_app_id(b"org.easy.demo\0");
    c.create_pool(0, W * H * 4);
    let buf = c.create_buffer(0, W, H, W * 4, 1 /* XRGB8888 */);
    // Tell the session what pixel bytes back this buffer object.
    sess.set_buffer_pixels(buf, src_static);
    c.attach(c.buffer, 0, 0);
    c.damage(0, 0, W, H);
    c.commit();

    // Flush to bytes, then feed each whole frame into the session (exactly what
    // the ring-3 server does over capability IPC).
    let mut bytes: Vec<u8> = Vec::new();
    c.flush(|words| {
        for w in words {
            bytes.extend_from_slice(&w.to_ne_bytes());
        }
    });
    let mut stream = Stream::new(&bytes);
    let mut last = None;
    while let Some(frame) = stream.next_frame() {
        if let Some(ev) = sess.handle(frame) {
            last = Some(ev);
        }
    }
    match last {
        Some(OutEvent::Frame { counter, hash }) => {
            println!("composited frame {} (hash={:#x})", counter, hash);
        }
        other => panic!("expected a Frame event, got {:?}", other),
    }

    let fbpx: &[u32] = sess.fb.pixels;
    // Write a PPM (P6) of the framebuffer to show real pixels were produced.
    let mut out = Vec::new();
    out.extend_from_slice(format!("P6\n{} {}\n255\n", W, H).as_bytes());
    for &p in fbpx {
        out.push(((p >> 16) & 0xff) as u8); // R
        out.push(((p >> 8) & 0xff) as u8); // G
        out.push((p & 0xff) as u8); // B
    }
    std::fs::write(&path, &out).expect("write ppm");

    // Sanity: the interior is not all-black (pixels were actually composited).
    let non_black = fbpx.iter().filter(|&&p| (p & 0x00ff_ffff) != 0).count();
    println!("wrote {} ({} bytes), non-black pixels = {}/{}", path, out.len(), non_black, fbpx.len());
    assert!(non_black > (W * H) as usize / 2, "expected most pixels composited");
}
