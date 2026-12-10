//! Transport abstraction: the one place a compositor server touches I/O.
//!
//! The Wayland *protocol* and the compositor core (`wire`, `objects`, `session`,
//! `compositor`) are pure and transport-agnostic — they speak bytes and pixels.
//! This module defines the `Transport` trait that carries those bytes between a
//! client and the compositor, plus a generic `serve` loop that drives a `Session`
//! from any transport. Two implementations exist:
//!
//!   * `EasyTransport` (ring-3, easyos): an Endpoint capability + optional shared
//!     region for buffer pixels — see `servers/wayland_compositor_rs`.
//!   * `UnixTransport` (host, Linux): a `std::os::unix::net::UnixStream` — see
//!     `examples/linux_compositor.rs` / a future real compositor binary.
//!
//! Because `serve` is generic over `Transport`, the *same* request-decode →
//! compose → event path runs on both platforms; only the byte pipe differs.

use crate::session::{OutEvent, Session};

/// Where a compositor reads client requests from and (optionally) writes events to.
pub trait Transport {
    /// Read the next chunk of client bytes into `buf`; return the number of bytes
    /// read, or `0` when the connection is closed.
    fn read(&mut self, buf: &mut [u8]) -> usize;

    /// Optional: send event bytes back to the client (e.g. wl_callback.done,
    /// xdg configure). The pure bring-up path does not need this, so the default
    /// drops them.
    fn write(&mut self, _bytes: &[u8]) {}
}

/// Result of driving one read from a transport.
#[derive(Debug, PartialEq, Eq)]
pub enum ServeStep {
    /// No complete message yet; read more.
    NeedMore,
    /// Handled some frames (count).
    Handled(usize),
    /// Connection closed.
    Closed,
}

/// Generic server loop step: read one chunk from `t`, accumulate bytes in `acc`
/// (returning the new length), and feed every complete wire frame to `sess`.
/// `on_event` receives each `OutEvent` the session emits (for logging / reply).
///
/// This is the shared, platform-independent heart of the compositor server: both
/// the easyos ring-3 server and a Linux host compositor call it with their own
/// `Transport` and an `on_event` sink.
pub fn serve_step<T: Transport, F: FnMut(&OutEvent)>(
    t: &mut T,
    acc: &mut [u8],
    acc_len: &mut usize,
    sess: &mut Session,
    on_event: &mut F,
) -> ServeStep {
    // read one chunk
    let mut chunk = [0u8; 64];
    let n = t.read(&mut chunk);
    if n == 0 {
        return ServeStep::Closed;
    }
    for &b in &chunk[..n] {
        if *acc_len < acc.len() {
            acc[*acc_len] = b;
            *acc_len += 1;
        }
    }
    process_bytes(acc, acc_len, sess, on_event)
}

/// Feed any complete wire frames already accumulated in `acc` to `sess` (without
/// reading from a transport). Lets a server that multiplexes several event sources
/// (e.g. client IPC + device input) share the exact same framing/decoding logic.
pub fn process_bytes<F: FnMut(&OutEvent)>(
    acc: &mut [u8],
    acc_len: &mut usize,
    sess: &mut Session,
    on_event: &mut F,
) -> ServeStep {
    let mut handled = 0usize;
    loop {
        let mut s = crate::wire::Stream::new(&acc[..*acc_len]);
        let frame_len = match s.next_frame() {
            Some(f) => {
                let len = f.len();
                if let Some(ev) = sess.handle(f) {
                    // copy out (f borrows acc, which we mutate next)
                    on_event(&ev);
                }
                len
            }
            None => break,
        };
        let mut i = frame_len;
        while i < *acc_len {
            acc[i - frame_len] = acc[i];
            i += 1;
        }
        *acc_len -= frame_len;
        handled += 1;
    }
    if handled == 0 {
        ServeStep::NeedMore
    } else {
        ServeStep::Handled(handled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::Connection;
    use crate::compositor::Framebuffer;

    struct VecTransport { data: Vec<u8>, pos: usize }
    impl Transport for VecTransport {
        fn read(&mut self, buf: &mut [u8]) -> usize {
            if self.pos >= self.data.len() { return 0; }
            let n = (self.data.len() - self.pos).min(buf.len());
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            n
        }
    }

    #[test]
    fn serve_composes_over_generic_transport() {
        // build a client request stream
        let mut c = Connection::new();
        c.get_registry();
        c.bind(1, b"wl_compositor\0", 4);
        c.bind(2, b"wl_shm\0", 1);
        let surf = c.create_surface();
        c.create_pool(0, 8 * 8 * 4);
        let buf = c.create_buffer(0, 8, 8, 32, 1);
        c.attach(buf, 0, 0);
        c.damage(0, 0, 8, 8);
        c.commit();
        let mut wire = Vec::new();
        c.flush(|w| for x in w { wire.extend_from_slice(&x.to_ne_bytes()); });

        let mut px = vec![0u32; 8 * 8];
        let fb = Framebuffer::new(8, 8, 8, &mut px).unwrap();
        let mut sess = Session::new(fb);
        let mut t = VecTransport { data: wire, pos: 0 };
        let mut acc = [0u8; 256];
        let mut acc_len = 0usize;
        let mut frames = 0;
        let mut on_event = |ev: &OutEvent| {
            if let OutEvent::Frame { .. } = ev { frames += 1; }
        };
        loop {
            match serve_step(&mut t, &mut acc, &mut acc_len, &mut sess, &mut on_event) {
                ServeStep::Closed => break,
                _ => {}
            }
        }
        assert_eq!(frames, 1, "expected one composed frame over the generic transport");
        let _ = surf;
    }
}
