//! Declarative system manifest — the "configuration.nix" of easyos.
//!
//! A manifest declares the desired services of the system declaratively: for each
//! service, its *name*, the *capabilities it needs* (typed), and whether it is
//! **persistent** (a long-running service that the init keeps alive and does NOT
//! join — e.g. the compositor/desktop) or a *task* (run to completion, reaped).
//!
//! The init (`init_rs`) reads this, resolves dependencies/capabilities, spawns in
//! an order that honours "needs", grants each service exactly the caps it asked
//! for, and supervises them. The kernel stays policy-free: it only hands init the
//! manifest bytes + the capability slots init may distribute. This mirrors how a
//! NixOS-style declarative config is *evaluated* and then *activated* — but with
//! our capability model and no dependency on a package store.
//!
//! Wire format (all little-endian u64 words, then raw ELF bytes):
//!   [0] magic  = 0x4541_5359_4d46_5354 ("EASYMFST")
//!   [1] version = 1
//!   [2] n_services
//!   then n_services x service record:
//!     [name_len][name bytes padded to 8]
//!     [need_mask]              (bit flags, see CapNeed)
//!     [flags]                  (bit0 = persist)
//!     [elf_len][elf bytes padded to 8]
//!
//! The parser never allocates: it returns borrowed views over the manifest buffer,
//! so it runs in init's no_std world and is host-testable.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

/// Magic identifying a manifest buffer.
pub const MAGIC: u64 = 0x4541_5359_4d46_5354;
/// Supported manifest version.
pub const VERSION: u64 = 2;
/// Max services a manifest may declare.
pub const MAX_SERVICES: usize = 16;
/// Max name length.
pub const MAX_NAME: usize = 31;

/// Capability kinds a service may declare it needs. Init maps each bit to a real
/// grant (shared clock page, endpoint, region, notification, device, ...).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CapNeed(pub u32);

impl CapNeed {
    pub const NONE: u32 = 0;
    /// A read-only capability to the shared clock page (time).
    pub const CLOCK: u32 = 1 << 0;
    /// The framebuffer scanout region (display servers).
    pub const FRAMEBUFFER: u32 = 1 << 1;
    /// The input event ring (compositors).
    pub const INPUT_EVENT: u32 = 1 << 2;
    /// The display-ready notification (page-flip signal).
    pub const DISPLAY_NOTIF: u32 = 1 << 3;
    /// The input-ready notification (IRQ-driven input).
    pub const INPUT_NOTIF: u32 = 1 << 4;
    /// A virtio-gpu device MMIO capability.
    pub const DEVICE_GPU: u32 = 1 << 5;
    /// A virtio-input device MMIO capability.
    pub const DEVICE_INPUT: u32 = 1 << 6;
    /// A virtio-net device MMIO capability (plus its DMA pages, minted by init).
    pub const DEVICE_NET: u32 = 1 << 8;
    /// init CREATES a fresh SharedPage and grants it (queue/event/config page).
    /// The per-service order of these bits fixes the (kind,nth) the service sees.
    pub const PAGE: u32 = 1 << 7;
    pub fn has(self, bit: u32) -> bool {
        self.0 & bit != 0
    }
}

/// One declared service.
#[derive(Clone, Copy, Debug)]
pub struct Service<'a> {
    pub name: &'a [u8],
    pub need: CapNeed,
    /// Long-running service: init keeps it alive and never joins it (desktop).
    pub persist: bool,
    pub elf: &'a [u8],
    /// If true, the image is loaded from the VFS at `path` (relative to init's
    /// rootfs capability) before spawning; `elf` is empty. If false, `elf` holds the
    /// image inline. NOTE: `name` is the LOGICAL identity (used to diff generations
    /// and match running services); `path` is only WHERE the bytes live. Moving a
    /// service to a different path does NOT change its identity.
    pub is_path: bool,
    /// The filesystem location to load from when `is_path` (empty otherwise). This
    /// is resolved RELATIVE TO the rootfs capability init holds (no global namespace).
    pub path: &'a [u8],
    /// Well-known ROLE of this service (0 = none). Init uses the role to wire the
    /// exact capability layout a given subsystem expects (e.g. the compositor gets
    /// fb + input ring + notifs + the client endpoint; the gpu driver gets the
    /// device + queue page + fb + display notif). Encoded in flags bits 8..31.
    pub role: u32,
}

/// Flags word bits.
const FLAG_PERSIST: u64 = 1 << 0;
/// Role is stored in the upper bits of the flags word (bits 8..31).
const ROLE_SHIFT: u32 = 8;
const ROLE_MASK: u64 = 0xff_ffff << ROLE_SHIFT;

/// Well-known service roles (used by init to wire capabilities by role). 0 = none.
pub mod role {
    pub const NONE: u32 = 0;
    pub const GPU: u32 = 1;        // virtio-gpu driver
    pub const INPUT: u32 = 2;      // virtio-input driver
    pub const COMPOSITOR: u32 = 3; // wayland compositor
    pub const CLIENT: u32 = 4;     // a window client
    pub const FS: u32 = 5;         // filesystem server
    pub const BLK: u32 = 6;        // block driver
    pub const NET: u32 = 7;        // virtio-net driver + smoltcp stack
    pub const NETCLIENT: u32 = 8;  // TCP-terminal client (talks to netstack)
    pub const FETCH: u32 = 9;      // network->disk fetcher: net + writable fs
    pub const VMM: u32 = 10;       // hypervisor: guest-RAM/disk regions + fs channel
}

/// Typed capability interfaces (Phase 1 of the role->session migration).
///
/// A service's capabilities are described as a list of *interface* descriptors,
/// not a single integer identity. `role` remains as a compatibility alias that
/// expands to an interface list via `role_ifaces()`. New services can (later,
/// manifest v3) declare their interfaces explicitly instead of a role. init wires
/// each interface by *type* (see `wire_iface` in init_rs), so adding a component
/// never requires a new global number and never touches the CAP[] layout of others.
///
/// Direction is part of the interface (client vs server side of a session), so
/// e.g. the display-ready notification is DISPLAY_NOTIF_SEND for the compositor
/// and DISPLAY_NOTIF_RECV for the gpu driver — exactly like a Genode session has
/// a client and a server capability.
pub mod iface {
    pub const NONE: u16 = 0;
    // GPU driver
    pub const GPU_DEVICE: u16 = 1;          // virtio-gpu MMIO (RW)
    pub const FRAMEBUFFER_RW: u16 = 2;      // scanout region (RW)
    pub const DISPLAY_NOTIF_RECV: u16 = 3;  // wait page-flip (RECV)
    pub const DISPLAY_NOTIF_SEND: u16 = 4;  // signal page-flip (SEND)
    // Input
    pub const INPUT_DEVICE: u16 = 5;        // virtio-input MMIO (RW)
    pub const SCRATCH_PAGE_RW: u16 = 6;     // one fresh SharedPage (RW); arg = count
    pub const INPUT_CFG_PAGE: u16 = 7;      // input cfg page (RO, persistent=1)
    pub const INPUT_RING_RW: u16 = 8;       // input event ring (RW)
    pub const IRQ_NOTIF_RECV: u16 = 9;      // device IRQ notification (RECV)
    pub const INPUT_NOTIF_SEND: u16 = 10;   // input-ready (SEND)
    pub const INPUT_NOTIF_RECV: u16 = 11;   // input-ready (RECV)
    // Window client / compositor rendezvous
    pub const CLIENT_EP_SEND: u16 = 12;
    pub const CLIENT_EP_RECV: u16 = 13;
    // Network
    pub const NET_DEVICE: u16 = 14;         // virtio-net MMIO (RW)
    pub const TCP_REQ_SEND: u16 = 15;       // netstack client: request (SEND)
    pub const TCP_REP_RECV: u16 = 16;       // netstack client: reply (RECV)
    pub const TCP_REQ_RECV: u16 = 17;       // netstack server: request (RECV)
    pub const TCP_REP_SEND: u16 = 18;       // netstack server: reply (SEND)
    // Filesystem channel (50/51 + control page)
    pub const FS_CTL_PAGE_RW: u16 = 19;     // fs control page (RW)
    pub const FS_REQ_SEND: u16 = 20;        // fs client: request (SEND)
    pub const FS_REP_RECV: u16 = 21;        // fs client: reply (RECV)
    // Hypervisor
    pub const GUEST_RAM_REGION: u16 = 22;   // 256 MiB guest RAM region (RW)
    pub const DISK_REGION: u16 = 23;        // 64 MiB disk region (RW)
}

/// One declared interface request: a type plus an integer arg (count / size hint).
#[derive(Clone, Copy, Debug)]
pub struct Iface {
    pub ty: u16,
    pub arg: u32,
}

const fn i(ty: u16) -> Iface { Iface { ty, arg: 0 } }
const fn ic(ty: u16, arg: u32) -> Iface { Iface { ty, arg } }

// Compatibility table: role -> interface list. MUST preserve the historical
// order (init grants in order; clients discover caps by nth-of-kind). This is the
// single declaration of "what a role means"; init's wire_iface implements each ty.
use crate::iface as I;

/// The interface list for a well-known role (empty for NONE / unknown).
const IF_GPU: &[Iface] = &[i(I::GPU_DEVICE), i(I::SCRATCH_PAGE_RW), i(I::FRAMEBUFFER_RW), i(I::DISPLAY_NOTIF_RECV)];
const IF_INPUT: &[Iface] = &[
    i(I::INPUT_DEVICE), i(I::SCRATCH_PAGE_RW), i(I::SCRATCH_PAGE_RW), i(I::INPUT_CFG_PAGE),
    i(I::INPUT_RING_RW), i(I::IRQ_NOTIF_RECV), i(I::INPUT_NOTIF_SEND),
];
const IF_COMPOSITOR: &[Iface] = &[
    i(I::FRAMEBUFFER_RW), i(I::INPUT_RING_RW), i(I::INPUT_NOTIF_RECV),
    i(I::DISPLAY_NOTIF_SEND), i(I::CLIENT_EP_RECV),
];
const IF_CLIENT: &[Iface] = &[i(I::CLIENT_EP_SEND)];
const IF_NETCLIENT: &[Iface] = &[i(I::TCP_REQ_SEND), i(I::TCP_REP_RECV)];
const IF_FETCH: &[Iface] = &[
    i(I::TCP_REQ_SEND), i(I::TCP_REP_RECV),
    i(I::FS_CTL_PAGE_RW), i(I::FS_REQ_SEND), i(I::FS_REP_RECV),
];
const IF_VMM: &[Iface] = &[
    i(I::GUEST_RAM_REGION), i(I::DISK_REGION),
    i(I::FS_CTL_PAGE_RW), i(I::FS_REQ_SEND), i(I::FS_REP_RECV),
];
const IF_NET: &[Iface] = &[
    i(I::NET_DEVICE), ic(I::SCRATCH_PAGE_RW, 4), i(I::TCP_REQ_RECV), i(I::TCP_REP_SEND),
];
const IF_NONE: &[Iface] = &[];

pub fn role_ifaces(role: u32) -> &'static [Iface] {
    match role {
        role::GPU => IF_GPU,
        role::INPUT => IF_INPUT,
        role::COMPOSITOR => IF_COMPOSITOR,
        role::CLIENT => IF_CLIENT,
        role::NETCLIENT => IF_NETCLIENT,
        role::FETCH => IF_FETCH,
        role::VMM => IF_VMM,
        role::NET => IF_NET,
        _ => IF_NONE,
    }
}

/// Sentinel `elf_len` meaning "this service is a path, not an inline ELF". The
/// service `name` then holds the path. Chosen as u64::MAX so no real ELF length
/// can collide with it (an inline image is bounded far below that).
pub const PATH_MARKER: u64 = u64::MAX;

#[derive(Debug, PartialEq, Eq)]
pub enum ParseError {
    TooShort,
    BadMagic,
    BadVersion,
    TooManyServices,
    BadLength,
}

fn rd_u64(b: &[u8], off: usize) -> Option<u64> {
    if off + 8 > b.len() {
        return None;
    }
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[off..off + 8]);
    Some(u64::from_le_bytes(a))
}

fn align8(n: usize) -> usize {
    (n + 7) & !7
}

/// Parse a manifest, calling `f` for each service in declaration order. This
/// keeps the crate allocation-free (works in no_std init). Returns the count.
pub fn parse<F: FnMut(Service)>(buf: &[u8], mut f: F) -> Result<usize, ParseError> {
    if buf.len() < 24 {
        return Err(ParseError::TooShort);
    }
    if rd_u64(buf, 0) != Some(MAGIC) {
        return Err(ParseError::BadMagic);
    }
    if rd_u64(buf, 8) != Some(VERSION) {
        return Err(ParseError::BadVersion);
    }
    let n = rd_u64(buf, 16).ok_or(ParseError::TooShort)? as usize;
    if n > MAX_SERVICES {
        return Err(ParseError::TooManyServices);
    }
    let mut off = 24usize;
    for _ in 0..n {
        let name_len = rd_u64(buf, off).ok_or(ParseError::TooShort)? as usize;
        off += 8;
        if name_len > MAX_NAME || off + align8(name_len) > buf.len() {
            return Err(ParseError::BadLength);
        }
        let name = &buf[off..off + name_len];
        off += align8(name_len);

        // v2: separate path field.
        let path_len = rd_u64(buf, off).ok_or(ParseError::TooShort)? as usize;
        off += 8;
        if path_len > MAX_NAME || off + align8(path_len) > buf.len() {
            return Err(ParseError::BadLength);
        }
        let path = &buf[off..off + path_len];
        off += align8(path_len);

        let need = rd_u64(buf, off).ok_or(ParseError::TooShort)? as u32;
        off += 8;
        let flags = rd_u64(buf, off).ok_or(ParseError::TooShort)?;
        off += 8;

        let elf_raw = rd_u64(buf, off).ok_or(ParseError::TooShort)?;
        off += 8;
        if elf_raw == PATH_MARKER {
            // Path service: load from `path` via VFS; name is the logical identity.
            f(Service { name, need: CapNeed(need), persist: flags & FLAG_PERSIST != 0, elf: &[], is_path: true, path, role: ((flags & ROLE_MASK) >> ROLE_SHIFT) as u32 });
            continue;
        }
        let elf_len = elf_raw as usize;
        if off + align8(elf_len) > buf.len() {
            return Err(ParseError::BadLength);
        }
        let elf = &buf[off..off + elf_len];
        off += align8(elf_len);

        f(Service { name, need: CapNeed(need), persist: flags & FLAG_PERSIST != 0, elf, is_path: false, path: &[], role: ((flags & ROLE_MASK) >> ROLE_SHIFT) as u32 });
    }
    Ok(n)
}

/// Builder for producing a manifest buffer (used by the kernel/host to emit the
/// image-init manifest, and by tests). Writes into a caller buffer; returns the
/// used length, or None if it doesn't fit.
pub struct Builder<'a> {
    buf: &'a mut [u8],
    off: usize,
    count: usize,
}

impl<'a> Builder<'a> {
    /// Begin a manifest with a service count slot to be filled.
    pub fn new(buf: &'a mut [u8], count: usize) -> Option<Self> {
        if buf.len() < 24 || count > MAX_SERVICES {
            return None;
        }
        let mut b = Builder { buf, off: 24, count: 0 };
        b.put_header(count)?;
        Some(b)
    }
    fn put_header(&mut self, count: usize) -> Option<()> {
        self.write_u64(0, MAGIC)?;
        self.write_u64(8, VERSION)?;
        self.write_u64(16, count as u64)?;
        Some(())
    }
    fn write_u64(&mut self, off: usize, v: u64) -> Option<()> {
        if off + 8 > self.buf.len() {
            return None;
        }
        self.buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
        Some(())
    }
    fn ensure(&self, n: usize) -> Option<()> {
        if self.off + n <= self.buf.len() { Some(()) } else { None }
    }

    /// Append a service.
    pub fn add(&mut self, name: &[u8], need: CapNeed, persist: bool, elf: &[u8]) -> Option<()> {
        if name.len() > MAX_NAME {
            return None;
        }
        let npad = align8(name.len());
        let epad = align8(elf.len());
        self.ensure(8 + npad + 8 + 8 + 8 + 8 + epad)?;
        self.write_u64(self.off, name.len() as u64)?;
        self.off += 8;
        self.buf[self.off..self.off + name.len()].copy_from_slice(name);
        self.off += npad;
        self.write_u64(self.off, 0u64)?; // path_len = 0 (inline)
        self.off += 8;
        self.write_u64(self.off, need.0 as u64)?;
        self.off += 8;
        self.write_u64(self.off, if persist { FLAG_PERSIST } else { 0 })?;
        self.off += 8;
        self.write_u64(self.off, elf.len() as u64)?;
        self.off += 8;
        self.buf[self.off..self.off + elf.len()].copy_from_slice(elf);
        self.off += epad;
        self.count += 1;
        Some(())
    }

    /// Total bytes used.
    pub fn len(&self) -> usize {
        self.off
    }
    pub fn is_empty(&self) -> bool {
        self.off == 0
    }

    /// Append a service whose image is a FILESYSTEM PATH (loaded by init via the
    /// VFS at boot) instead of inline ELF bytes. The path goes in the name field;
    /// `elf_len` is written as PATH_MARKER.
    pub fn add_path_role(&mut self, path: &[u8], need: CapNeed, persist: bool, role: u32) -> Option<()> {
        self.add_path_role_impl(path, need, persist, role)
    }
    pub fn add_path(&mut self, path: &[u8], need: CapNeed, persist: bool) -> Option<()> {
        self.add_path_role_impl(path, need, persist, 0)
    }
    fn add_path_role_impl(&mut self, path: &[u8], need: CapNeed, persist: bool, role: u32) -> Option<()> {
        // Legacy convenience: logical name == path.
        self.add_named(path, path, need, persist, role)
    }

    /// Add a service with a LOGICAL name and a separate filesystem PATH (the
    /// modern form): `name` identifies the service across generations; `path` is
    /// where its image lives in the rootfs capability. Moving the image elsewhere
    /// does not change its identity.
    pub fn add_named(&mut self, name: &[u8], path: &[u8], need: CapNeed, persist: bool, role: u32) -> Option<()> {
        if name.len() > MAX_NAME || path.len() > MAX_NAME {
            return None;
        }
        let npad = align8(name.len());
        let ppad = align8(path.len());
        self.ensure(8 + npad + 8 + ppad + 8 + 8 + 8)?;
        self.write_u64(self.off, name.len() as u64)?;
        self.off += 8;
        self.buf[self.off..self.off + name.len()].copy_from_slice(name);
        self.off += npad;
        self.write_u64(self.off, path.len() as u64)?;
        self.off += 8;
        self.buf[self.off..self.off + path.len()].copy_from_slice(path);
        self.off += ppad;
        self.write_u64(self.off, need.0 as u64)?;
        self.off += 8;
        let flags = (if persist { FLAG_PERSIST } else { 0 }) | (((role as u64) << ROLE_SHIFT) & ROLE_MASK);
        self.write_u64(self.off, flags)?;
        self.off += 8;
        self.write_u64(self.off, PATH_MARKER)?;
        self.off += 8;
        self.count += 1;
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_buf(n: usize) -> Vec<u8> {
        vec![0u8; n]
    }

    #[test]
    fn build_then_parse_roundtrip() {
        let mut buf = sample_buf(4096);
        {
            let mut b = Builder::new(&mut buf, 3).unwrap();
            b.add(b"gpu", CapNeed(CapNeed::DEVICE_GPU), true, &[0x7f, b'E', b'L', b'F', 1, 2, 3]).unwrap();
            b.add(b"compositor", CapNeed(CapNeed::FRAMEBUFFER | CapNeed::DISPLAY_NOTIF | CapNeed::INPUT_EVENT), true, &[9u8; 100]).unwrap();
            b.add(b"client", CapNeed(CapNeed::NONE), false, &[5u8; 40]).unwrap();
            assert!(b.len() > 24);
        }
        let mut names: Vec<Vec<u8>> = Vec::new();
        let mut persists: Vec<bool> = Vec::new();
        let mut needs: Vec<u32> = Vec::new();
        let n = parse(&buf, |s| {
            names.push(s.name.to_vec());
            persists.push(s.persist);
            needs.push(s.need.0);
        }).unwrap();
        assert_eq!(n, 3);
        assert_eq!(names, vec![b"gpu".to_vec(), b"compositor".to_vec(), b"client".to_vec()]);
        assert_eq!(persists, vec![true, true, false]);
        assert!(CapNeed(needs[0]).has(CapNeed::DEVICE_GPU));
        assert!(CapNeed(needs[1]).has(CapNeed::FRAMEBUFFER));
        assert!(!CapNeed(needs[2]).has(CapNeed::CLOCK));
    }

    #[test]
    fn elf_bytes_preserved() {
        let mut buf = sample_buf(1024);
        let elf = [0xAAu8, 0xBB, 0xCC, 0xDD, 0xEE];
        {
            let mut b = Builder::new(&mut buf, 1).unwrap();
            b.add(b"svc", CapNeed(0), false, &elf).unwrap();
        }
        parse(&buf, |s| assert_eq!(s.elf, &elf)).unwrap();
    }

    #[test]
    fn bad_magic_rejected() {
        let mut buf = sample_buf(64);
        buf[0] = 0;
        assert_eq!(parse(&buf, |_| {}), Err(ParseError::BadMagic));
    }

    #[test]
    fn too_short_rejected() {
        assert_eq!(parse(&[0u8; 8], |_| {}), Err(ParseError::TooShort));
    }

    #[test]
    fn too_many_services_rejected() {
        let mut buf = sample_buf(64);
        Builder::new(&mut buf, 0).unwrap(); // header
        // corrupt count to a huge value
        buf[16..24].copy_from_slice(&(MAX_SERVICES as u64 + 1).to_le_bytes());
        assert_eq!(parse(&buf, |_| {}), Err(ParseError::TooManyServices));
    }

    #[test]
    fn truncated_elf_rejected() {
        let mut buf = sample_buf(512);
        {
            let mut b = Builder::new(&mut buf, 1).unwrap();
            b.add(b"x", CapNeed(0), false, &[0u8; 16]).unwrap();
        }
        // Declared elf_len=16 but the buffer ends before the elf payload: cut the
        // buffer right after the elf_len word so the payload is missing.
        // header(24) + name_len(8) + name pad(8) + need(8) + flags(8) + elf_len(8) = 64
        let r = parse(&buf[..64], |_| {});
        assert!(r == Err(ParseError::TooShort) || r == Err(ParseError::BadLength), "got {:?}", r);
    }

    #[test]
    fn path_service_roundtrip() {
        let mut buf = sample_buf(1024);
        {
            let mut b = Builder::new(&mut buf, 2).unwrap();
            b.add(b"inline", CapNeed(CapNeed::CLOCK), false, &[1u8, 2, 3, 4]).unwrap();
            b.add_path(b"/bin/hello", CapNeed(CapNeed::PAGE), true).unwrap();
        }
        let mut seen: Vec<(Vec<u8>, bool, bool)> = Vec::new();
        let n = parse(&buf, |s| seen.push((s.name.to_vec(), s.is_path, s.persist))).unwrap();
        assert_eq!(n, 2);
        assert_eq!(seen[0], (b"inline".to_vec(), false, false));
        assert_eq!(seen[1], (b"/bin/hello".to_vec(), true, true));
    }

    #[test]
    fn path_service_elf_is_empty() {
        let mut buf = sample_buf(512);
        { let mut b = Builder::new(&mut buf, 1).unwrap(); b.add_path(b"/srv/x", CapNeed(0), false).unwrap(); }
        parse(&buf, |s| {
            assert!(s.is_path);
            assert_eq!(s.elf.len(), 0);
            assert_eq!(s.name, b"/srv/x");
        }).unwrap();
    }

    #[test]
    fn marker_does_not_corrupt_following_inline() {
        // A path entry followed by an inline entry must parse the inline ELF correctly
        // (the marker branch must NOT consume any trailing bytes).
        let mut buf = sample_buf(1024);
        let elf = [7u8, 8, 9];
        {
            let mut b = Builder::new(&mut buf, 2).unwrap();
            b.add_path(b"/a", CapNeed(0), false).unwrap();
            b.add(b"b", CapNeed(0), false, &elf).unwrap();
        }
        let mut got_elf: Vec<u8> = Vec::new();
        parse(&buf, |s| if !s.is_path { got_elf = s.elf.to_vec(); }).unwrap();
        assert_eq!(got_elf, elf);
    }
}
