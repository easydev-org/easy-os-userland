//! Wayland wire-protocol codec — a dependency-free, `no_std`-compatible
//! implementation of the Wayland binary message format.
//!
//! The Wayland wire format (from the official `wayland` protocol docs):
//!   * Messages are a stream of 32-bit words in host byte order.
//!   * Each message is: `[object_id:u32] [opcode:u16 | size_in_words<<16 :u32]
//!     [arguments...]`.
//!   * `size` counts ALL words of the message including the two header words,
//!     so the smallest message is size=2 (8 bytes).
//!   * Argument encodings used by the core protocol:
//!       - `int`/`uint`/`fixed`: one word (`fixed` is 24.8 signed fixed point).
//!       - `string`: `len:u32` (including NUL padding), bytes `len` rounded up
//!         to a multiple of 4, NUL-terminated. `len==0` is a null string.
//!       - `array`: `len:u32` bytes, padded to a multiple of 4.
//!       - `object`/`new_id`: one `u32` object id.
//!       - `fd`: a single `u32` *index* into the ancillary data of the message;
//!         the actual fd is carried out-of-band. In easyos an "fd" is modelled
//!         as a capability index, so we carry it the same way.
//!
//! This module implements encode/decode of a single message given an argument
//! schema, plus a streaming `Decoder` that pulls whole messages out of a byte
//! buffer. It is deliberately alloc-free on the decode side (writes into a
//! caller buffer) so it can run in the microkernel's servers.

/// Argument kinds in a Wayland message signature.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Arg {
    Int,
    Uint,
    Fixed,
    Str,
    Array,
    Object,
    NewId,
    Fd,
}

/// Header of a Wayland message: which object, which opcode, total size in words.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Header {
    pub object_id: u32,
    pub opcode: u16,
    pub size_words: u16,
}

impl Header {
    /// Parse a header from two words. Returns the header.
    pub fn parse(w0: u32, w1: u32) -> Header {
        Header {
            object_id: w0,
            opcode: (w1 & 0xffff) as u16,
            size_words: (w1 >> 16) as u16,
        }
    }
    pub fn to_words(&self) -> (u32, u32) {
        (self.object_id, ((self.size_words as u32) << 16) | self.opcode as u32)
    }
}

/// A decoded argument viewed as borrowed data (arrays/strings borrow the frame).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Value<'a> {
    Int(i32),
    Uint(u32),
    Fixed(i32),
    Str(&'a [u8]), // includes the trailing NUL if present
    Array(&'a [u8]),
    Object(u32),
    NewId(u32),
    Fd(u32),
}

#[derive(Debug, PartialEq, Eq)]
pub enum DecodeError {
    TooShort,
    BadSize,        // size_words < 2 or beyond buffer
    BadString,      // string length exceeds frame / not NUL-terminated
    BadArray,
    SchemaMismatch, // frame's opcode signature != expected signature size
}

#[inline]
fn align4(n: usize) -> usize { (n + 3) & !3 }

/// Compute the on-wire word count of a single argument value's payload (does not
/// include the 2 header words).
fn arg_words(a: Arg, v: &Value) -> usize {
    match a {
        Arg::Int | Arg::Uint | Arg::Fixed | Arg::Object | Arg::NewId | Arg::Fd => 1,
        Arg::Str => match v {
            Value::Str(s) => 1 + align4(s.len()) / 4,
            _ => 1,
        },
        Arg::Array => match v {
            Value::Array(s) => 1 + align4(s.len()) / 4,
            _ => 1,
        },
    }
}

/// Encode one message into `out` (which must be large enough). Returns the number
/// of bytes written, or None if it does not fit. `schema` lists the argument
/// kinds in order; `values` must match one-to-one.
pub fn encode(object_id: u32, opcode: u16, schema: &[Arg], values: &[Value], out: &mut [u8]) -> Option<usize> {
    if schema.len() != values.len() {
        return None;
    }
    let mut words: usize = 2; // header
    for (a, v) in schema.iter().zip(values.iter()) {
        words += arg_words(*a, v);
    }
    let bytes = words * 4;
    if out.len() < bytes || words > u16::MAX as usize {
        return None;
    }
    // header
    let (w0, w1) = Header { object_id, opcode, size_words: words as u16 }.to_words();
    put_u32(out, 0, w0);
    put_u32(out, 4, w1);
    let mut off = 8usize;
    for (a, v) in schema.iter().zip(values.iter()) {
        off = put_value(out, off, *a, v);
    }
    Some(bytes)
}

fn put_u32(b: &mut [u8], off: usize, v: u32) {
    // host byte order (Wayland uses native endianness)
    b[off..off + 4].copy_from_slice(&v.to_ne_bytes());
}

fn put_value(b: &mut [u8], off: usize, a: Arg, v: &Value) -> usize {
    match (a, v) {
        (Arg::Int, Value::Int(x)) | (Arg::Fixed, Value::Fixed(x)) => {
            put_u32(b, off, *x as u32); off + 4
        }
        (Arg::Int, Value::Uint(x)) => { put_u32(b, off, *x); off + 4 }
        (Arg::Uint, Value::Int(x)) => { put_u32(b, off, *x as u32); off + 4 }
        (Arg::Uint, Value::Uint(x))
        | (Arg::Object, Value::Object(x))
        | (Arg::NewId, Value::NewId(x))
        | (Arg::Fd, Value::Fd(x)) => {
            put_u32(b, off, *x); off + 4
        }
        (Arg::Str, Value::Str(s)) => {
            put_u32(b, off, s.len() as u32);
            let mut o = off + 4;
            b[o..o + s.len()].copy_from_slice(s);
            o += s.len();
            // pad with NUL to 4-byte boundary
            while o % 4 != 0 {
                b[o] = 0;
                o += 1;
            }
            o
        }
        (Arg::Array, Value::Array(s)) => {
            put_u32(b, off, s.len() as u32);
            let mut o = off + 4;
            b[o..o + s.len()].copy_from_slice(s);
            o += s.len();
            while o % 4 != 0 {
                b[o] = 0;
                o += 1;
            }
            o
        }
        _ => off, // mismatched schema/value: caller checked lengths; treat as noop
    }
}

/// Decode one message from the FRONT of `frame` (which must start at a message
/// boundary). Returns the header, the number of bytes the message occupies, and
/// up to `max_args` decoded values written into `args_out`. Values that borrow
/// (Str/Array) point into `frame`, so the result borrows `frame`.
#[derive(Debug)]
pub struct Decoded<'a> {
    pub header: Header,
    pub bytes: usize,
    pub argv: [Option<Value<'a>>; MAX_ARGS],
    pub argc: usize,
}

pub const MAX_ARGS: usize = 16;

pub fn decode<'a>(frame: &'a [u8], schema: &[Arg]) -> Result<Decoded<'a>, DecodeError> {
    if frame.len() < 8 {
        return Err(DecodeError::TooShort);
    }
    let w0 = get_u32(frame, 0);
    let w1 = get_u32(frame, 4);
    let h = Header::parse(w0, w1);
    if h.size_words < 2 {
        return Err(DecodeError::BadSize);
    }
    let bytes = h.size_words as usize * 4;
    if frame.len() < bytes {
        return Err(DecodeError::BadSize);
    }
    let mut argv: [Option<Value>; MAX_ARGS] = [None; MAX_ARGS];
    let mut off = 8usize;
    let mut i = 0usize;
    while off < bytes && i < MAX_ARGS {
        let a = if i < schema.len() { schema[i] } else { Arg::Uint };
        let (v, next) = take_value(frame, off, bytes, a)?;
        argv[i] = Some(v);
        off = next;
        i += 1;
    }
    Ok(Decoded { header: h, bytes, argv, argc: i })
}

fn get_u32(b: &[u8], off: usize) -> u32 {
    u32::from_ne_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn take_value<'a>(b: &'a [u8], off: usize, end: usize, a: Arg) -> Result<(Value<'a>, usize), DecodeError> {
    match a {
        Arg::Int => { if off + 4 > end { return Err(DecodeError::TooShort); } Ok((Value::Int(get_u32(b, off) as i32), off + 4)) }
        Arg::Fixed => { if off + 4 > end { return Err(DecodeError::TooShort); } Ok((Value::Fixed(get_u32(b, off) as i32), off + 4)) }
        Arg::Uint => { if off + 4 > end { return Err(DecodeError::TooShort); } Ok((Value::Uint(get_u32(b, off)), off + 4)) }
        Arg::Object => { if off + 4 > end { return Err(DecodeError::TooShort); } Ok((Value::Object(get_u32(b, off)), off + 4)) }
        Arg::NewId => { if off + 4 > end { return Err(DecodeError::TooShort); } Ok((Value::NewId(get_u32(b, off)), off + 4)) }
        Arg::Fd => { if off + 4 > end { return Err(DecodeError::TooShort); } Ok((Value::Fd(get_u32(b, off)), off + 4)) }
        Arg::Str => {
            if off + 4 > end { return Err(DecodeError::TooShort); }
            let len = get_u32(b, off) as usize;
            let start = off + 4;
            let padded = if len == 0 { 0 } else { align4(len) };
            if start + padded > end { return Err(DecodeError::BadString); }
            if len != 0 && b[start + len - 1] != 0 { return Err(DecodeError::BadString); }
            Ok((Value::Str(&b[start..start + len]), start + padded))
        }
        Arg::Array => {
            if off + 4 > end { return Err(DecodeError::TooShort); }
            let len = get_u32(b, off) as usize;
            let start = off + 4;
            let padded = align4(len);
            if start + padded > end { return Err(DecodeError::BadArray); }
            Ok((Value::Array(&b[start..start + len]), start + padded))
        }
    }
}

/// Streaming decoder over a byte buffer holding one or more concatenated
/// messages. Works like a Wayland connection's inbound buffer.
pub struct Stream<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Stream<'a> {
    pub fn new(buf: &'a [u8]) -> Self { Stream { buf, pos: 0 } }
    /// Peek the next message's header without consuming, if a full message is
    /// present. Returns None if the buffer doesn't yet hold a complete message.
    pub fn peek_header(&self) -> Option<Header> {
        if self.pos + 8 > self.buf.len() { return None; }
        let h = Header::parse(get_u32(self.buf, self.pos), get_u32(self.buf, self.pos + 4));
        if h.size_words < 2 { return Some(h); } // let caller see the malformed header
        let bytes = h.size_words as usize * 4;
        if self.pos + bytes > self.buf.len() { return None; }
        Some(h)
    }
    /// Take the next whole message (header + body) as a byte slice. Returns None
    /// if no complete message is buffered yet.
    pub fn next_frame(&mut self) -> Option<&'a [u8]> {
        let h = self.peek_header()?;
        let bytes = (h.size_words as usize).saturating_mul(4).max(8);
        if self.pos + bytes > self.buf.len() { return None; }
        let f = &self.buf[self.pos..self.pos + bytes];
        self.pos += bytes;
        Some(f)
    }
    pub fn remaining(&self) -> usize { self.buf.len().saturating_sub(self.pos) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_roundtrip() {
        let h = Header { object_id: 0x1234, opcode: 5, size_words: 3 };
        let (w0, w1) = h.to_words();
        assert_eq!(Header::parse(w0, w1), h);
        assert_eq!(w1 & 0xffff, 5);
        assert_eq!(w1 >> 16, 3);
    }

    #[test]
    fn encode_int_message() {
        // wl_display.sync(new_id): opcode 0, args = [new_id]
        let mut out = [0u8; 32];
        let n = encode(1, 0, &[Arg::NewId], &[Value::NewId(42)], &mut out).unwrap();
        assert_eq!(n, 12); // 2 header + 1 arg words
        let h = Header::parse(get_u32(&out, 0), get_u32(&out, 4));
        assert_eq!(h, Header { object_id: 1, opcode: 0, size_words: 3 });
        let d = decode(&out[..n], &[Arg::NewId]).unwrap();
        assert_eq!(d.header, h);
        assert_eq!(d.argc, 1);
        assert_eq!(d.argv[0], Some(Value::NewId(42)));
    }

    #[test]
    fn encode_decode_string() {
        // a message carrying a string "hi\0" -> len 3, padded to 4
        let s = b"hi\0";
        let mut out = [0u8; 64];
        let n = encode(7, 3, &[Arg::Str], &[Value::Str(s)], &mut out).unwrap();
        // header(2) + len(1) + 3 bytes padded to 4 bytes (1 word) = 4 words = 16 bytes
        assert_eq!(n, 16);
        let d = decode(&out[..n], &[Arg::Str]).unwrap();
        match d.argv[0] {
            Some(Value::Str(got)) => assert_eq!(got, s),
            _ => panic!("expected string"),
        }
    }

    #[test]
    fn encode_decode_multi() {
        // wl_surface.attach(buffer object, int x, int y): [object,int,int]
        let mut out = [0u8; 64];
        let n = encode(9, 1, &[Arg::Object, Arg::Int, Arg::Int],
                       &[Value::Object(100), Value::Int(-1), Value::Int(3)], &mut out).unwrap();
        assert_eq!(n, 20); // 2 + 3 words
        let d = decode(&out[..n], &[Arg::Object, Arg::Int, Arg::Int]).unwrap();
        assert_eq!(d.argv[0], Some(Value::Object(100)));
        assert_eq!(d.argv[1], Some(Value::Int(-1)));
        assert_eq!(d.argv[2], Some(Value::Int(3)));
    }

    #[test]
    fn decode_rejects_truncated() {
        let mut out = [0u8; 32];
        let n = encode(1, 0, &[Arg::NewId], &[Value::NewId(42)], &mut out).unwrap();
        // claim it's longer than we pass
        assert_eq!(decode(&out[..n - 4], &[Arg::NewId]).unwrap_err(), DecodeError::BadSize);
    }

    #[test]
    fn stream_splits_messages() {
        let mut buf = [0u8; 64];
        let n1 = encode(1, 0, &[Arg::NewId], &[Value::NewId(2)], &mut buf).unwrap();
        let n2 = encode(1, 1, &[Arg::Object], &[Value::Object(2)], &mut buf[n1..]).unwrap();
        let mut s = Stream::new(&buf[..n1 + n2]);
        let f1 = s.next_frame().unwrap();
        assert_eq!(Header::parse(get_u32(f1, 0), get_u32(f1, 4)).opcode, 0);
        let f2 = s.next_frame().unwrap();
        assert_eq!(Header::parse(get_u32(f2, 0), get_u32(f2, 4)).opcode, 1);
        assert_eq!(s.next_frame(), None);
    }

    #[test]
    fn stream_partial_returns_none() {
        let mut buf = [0u8; 32];
        let n = encode(1, 0, &[Arg::NewId], &[Value::NewId(2)], &mut buf).unwrap();
        let mut s = Stream::new(&buf[..n - 2]); // 2 bytes short
        assert_eq!(s.next_frame(), None);
    }
}
