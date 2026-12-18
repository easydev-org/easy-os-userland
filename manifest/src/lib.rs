//! Declarative system manifest — the "configuration.nix" of easyos.
//!
//! A manifest declares the desired services of the system declaratively: for each
//! service, its *name*, the *exact typed capability interfaces it needs*, and
//! whether it is **persistent** (a long-running service init keeps alive and does
//! NOT join) or a *task* (run to completion, reaped).
//!
//! The init (`init_rs`) reads this, spawns each service in declaration order, and
//! grants it EXACTLY the interfaces it declared — no more. The kernel stays
//! policy-free: it only hands init the manifest bytes + the capability slots init
//! may distribute.
//!
//! There is deliberately NO "service role" integer. Following seL4's capDL model
//! (an explicit list of the caps each thread gets) and Genode's named/typed
//! sessions, a service states the interfaces it needs directly. `preset::*`
//! provides named bundles (e.g. `preset::NET`) as a convenience for callers/tools,
//! but the manifest itself always carries the explicit interface list.
//!
//! Wire format (interface v0.1): all little-endian u64 words, then raw ELF bytes):
//!   [0] magic  = 0x4541_5359_4d46_5354 ("EASYMFST")
//!   [1] version = 3
//!   [2] n_services
//!   then n_services x service record:
//!     [name_len][name bytes padded to 8]
//!     [path_len][path bytes padded to 8]   (path == where the image lives)
//!     [need_mask]              (simple bit-flag needs, see CapNeed; usually 0)
//!     [flags]                  (bit0 = persist)
//!     [n_ifaces]
//!     n_ifaces x [ [name_len][name pad8][arg u64] ]   (NAMED typed interfaces)
//!
//! Interfaces are declared by STABLE NAME (e.g. `fs-open-send`, `disk-region`),
//! not by an internal integer tag: a producer and consumer built at different
//! times (any third party writing a server + a manifest) agree on the string, and
//! an unknown name is a hard parse error instead of a silent misroute. The integer
//! tags still exist as a Rust-side convenience, but never cross the wire.
//!     [elf_len]                (PATH_MARKER => load from `path`)
//!     [elf bytes padded to 8]  (absent for path services)
//!
//! The parser never allocates: it returns borrowed views over the manifest buffer,
//! so it runs in init's no_std world and is host-testable.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

/// Magic identifying a manifest buffer.
pub const MAGIC: u64 = 0x4541_5359_4d46_5354;
/// Human-facing interface version. The manifest wire format carries `VERSION` (a
/// u64) in its header; this string is the label for THAT contract. Bump both
/// together when the wire changes.
pub const VERSION_STR: &str = "0.1";
/// Supported manifest wire version. v2 adds the per-service `zone` name; v3 adds
/// an optional top-level `zones` section: each zone record names the zone, the
/// VFS path of its own manifest fragment (its manager's private config region) and
/// the manager service that owns it. Zone = capability isolation + independent
/// address space + own supervisor subtree (policy, NOT a kernel object — see
/// easy-os-userland#3). v1/v2 manifests are still accepted (zone "" = root).
pub const VERSION: u64 = 3;
/// Max services a manifest may declare.
pub const MAX_SERVICES: usize = 16;
/// Max name length.
pub const MAX_NAME: usize = 31;
/// Max zone name length.
pub const MAX_ZONE: usize = 31;
/// Max interfaces one service may declare.
pub const MAX_IFACES: usize = 32;

/// Capability kinds a service may declare via simple bit flags (a shorthand for
/// non-interface needs like the clock page; most services declare their
/// needs as explicit `iface`s instead.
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
    pub const PAGE: u32 = 1 << 7;
    pub fn has(self, bit: u32) -> bool {
        self.0 & bit != 0
    }
}

/// One declared interface request: a type plus an integer arg (count / size hint).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Iface {
    pub ty: u16,
    pub arg: u32,
}

/// Typed capability interfaces. Each is a *named* capability a component can
/// request; init's `wire_iface` implements each type. Direction is part of the
/// interface (client vs server side of a session), exactly like a Genode session
/// has a client and a server capability.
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
    // Filesystem channel (control page + req/rep endpoints)
    pub const FS_CTL_PAGE_RW: u16 = 19;     // fs control page (RW; fs session control page)
    pub const FS_OPEN_SEND: u16 = 20;       // fs client: OPEN-session endpoint (SEND)
    pub const BLK_DATA_RW: u16 = 21;        // shared block-DMA page (blk<->fs), RW
    // Hypervisor
    pub const GUEST_RAM_REGION: u16 = 22;   // guest RAM region (RW)
    pub const DISK_REGION: u16 = 23;        // disk region (RW)
    // Zone manager (easy-os-userland#3): a per-zone manager receives its own
    // manifest fragment as a SharedRegion cap (READ|WRITE) and manages the zone's
    // service subtree (reconcile + spawn/declare). Zone = cap isolation + own
    // address space + own supervisor subtree; not a kernel object.
    pub const ZONE_CFG_REGION: u16 = 24;    // zone manifest fragment region (RW)
    pub const ZONE_ADMIN: u16 = 25;         // authority to CREATE_ZONE/DESTROY_ZONE (SEND to init-ctl)
    // Zone manager authority: a service inside a zone that declares this iface is
    // granted the manager's admin endpoint (reconcile + subzone creation). Services
    // without it get only the plain zone-ctl endpoint (status/spawn/kill).
    pub const SUBZONE_ADMIN: u16 = 26;      // authority to RECONCILE / create subzones
    // Per-zone network sessions (netstack multi-session ACL model): the zone
    // manager holds NET_OPEN_SEND / NET_POLICY_SEND caps from init, forwards a
    // BADGED copy of the session OPEN cap to a service declaring NET_SESSION
    // (arg = allowed remote port, 0 = deny all), and registers that zone's ACL
    // with netstack via NET_POLICY_SEND. Services never get the raw net-device.
    pub const NET_SESSION_OPEN_RECV: u16 = 27; // netstack: RECV on TCP session OPEN endpoint
    pub const NET_SESSION_OPEN_SEND: u16 = 28; // zone manager: SEND on TCP session OPEN endpoint
    pub const NET_SESSION: u16 = 29;           // zone service: badged per-zone TCP session cap; arg = allowed port
    pub const NET_POLICY_RECV: u16 = 30;       // netstack: RECV on ACL policy endpoint
    pub const NET_POLICY_SEND: u16 = 31;       // zone manager: SEND on ACL policy endpoint
    // Two-layer zone network model (loopback + one published external port):
    // a zone service declares NET_LOCAL (arg = internal port); the manager
    // grants it a badged net-open cap and registers (zone_label, port) as a
    // LOOPBACK-only allowance, so the service listens/connects on 127.0.0.1:<port>
    // and never learns an external port. The zone fragment separately declares
    // NET_PUBLISH (arg = (ext_port << 16) | local_port): the manager registers
    // the single external->internal mapping with netstack; netstack accepts on
    // the external interface at ext_port and bridges to 127.0.0.1:local_port.
    pub const NET_LOCAL: u16 = 32;             // zone service: badged LOOPBACK session; arg = internal port
    pub const NET_PUBLISH: u16 = 33;           // zone fragment: publish ext_port -> local_port (manager-only policy)
}

const fn i(ty: u16) -> Iface { Iface { ty, arg: 0 } }
const fn ic(ty: u16, arg: u32) -> Iface { Iface { ty, arg } }

/// Stable wire NAMES for the numeric interface tags. This is the CROSS-VERSION
/// contract: the manifest on the wire carries these names, never the `u16` tags.
/// A name must never change meaning; retired names stay reserved. `iface_name` /
/// `iface_from_name` are the single source of truth both the parser and tools use,
/// so a producer and consumer built at different times agree on a string, not on a
/// fragile integer.
pub const IFACE_NAMES: &[(&str, u16)] = &[
    ("gpu-device",         iface::GPU_DEVICE),
    ("framebuffer-rw",     iface::FRAMEBUFFER_RW),
    ("display-notif-recv", iface::DISPLAY_NOTIF_RECV),
    ("display-notif-send", iface::DISPLAY_NOTIF_SEND),
    ("input-device",       iface::INPUT_DEVICE),
    ("scratch-page-rw",    iface::SCRATCH_PAGE_RW),
    ("input-cfg-page",     iface::INPUT_CFG_PAGE),
    ("input-ring-rw",      iface::INPUT_RING_RW),
    ("irq-notif-recv",     iface::IRQ_NOTIF_RECV),
    ("input-notif-send",   iface::INPUT_NOTIF_SEND),
    ("input-notif-recv",   iface::INPUT_NOTIF_RECV),
    ("client-ep-send",     iface::CLIENT_EP_SEND),
    ("client-ep-recv",     iface::CLIENT_EP_RECV),
    ("net-device",         iface::NET_DEVICE),
    ("tcp-req-send",       iface::TCP_REQ_SEND),
    ("tcp-rep-recv",       iface::TCP_REP_RECV),
    ("tcp-req-recv",       iface::TCP_REQ_RECV),
    ("tcp-rep-send",       iface::TCP_REP_SEND),
    ("fs-ctl-page-rw",     iface::FS_CTL_PAGE_RW),
    ("fs-open-send",       iface::FS_OPEN_SEND),
    ("blk-data-rw",        iface::BLK_DATA_RW),
    ("guest-ram-region",   iface::GUEST_RAM_REGION),
    ("disk-region",        iface::DISK_REGION),
    ("zone-cfg-region",    iface::ZONE_CFG_REGION),
    ("zone-admin",         iface::ZONE_ADMIN),
    ("subzone-admin",      iface::SUBZONE_ADMIN),
    ("net-open-recv",      iface::NET_SESSION_OPEN_RECV),
    ("net-open-send",      iface::NET_SESSION_OPEN_SEND),
    ("net-session",        iface::NET_SESSION),
    ("net-policy-recv",    iface::NET_POLICY_RECV),
    ("net-policy-send",    iface::NET_POLICY_SEND),
    ("net-local",          iface::NET_LOCAL),
    ("net-publish",        iface::NET_PUBLISH),
];

/// The stable wire name for a numeric interface tag (or "?" if unknown).
pub const fn iface_name(ty: u16) -> &'static str {
    let mut k = 0usize;
    while k < IFACE_NAMES.len() {
        if IFACE_NAMES[k].1 == ty { return IFACE_NAMES[k].0; }
        k += 1;
    }
    "?"
}

/// Resolve a wire interface name to its numeric tag. `None` = unknown name, which
/// `parse` treats as a hard error (a manifest declaring a capability init does not
/// implement must fail loudly, not silently misroute).
pub fn iface_from_name(name: &[u8]) -> Option<u16> {
    let mut k = 0usize;
    while k < IFACE_NAMES.len() {
        let n = IFACE_NAMES[k].0.as_bytes();
        if n.len() == name.len() && n == name { return Some(IFACE_NAMES[k].1); }
        k += 1;
    }
    None
}

/// Named interface bundles — the seL4-capDL/Genode-style "what this component is
/// wired to", expressed as an explicit interface list (NOT an integer role).
/// Callers and the manifest tool expand a preset NAME into these explicit lists,
/// so the manifest on the wire never carries an opaque role number.
pub mod preset {
    use super::{Iface, iface as I};
    use super::{i, ic};

    pub const GPU: &[Iface] = &[i(I::GPU_DEVICE), i(I::SCRATCH_PAGE_RW), i(I::FRAMEBUFFER_RW), i(I::DISPLAY_NOTIF_RECV)];
    pub const INPUT: &[Iface] = &[
        i(I::INPUT_DEVICE), ic(I::SCRATCH_PAGE_RW, 2), i(I::INPUT_CFG_PAGE),
        i(I::INPUT_RING_RW), i(I::IRQ_NOTIF_RECV), i(I::INPUT_NOTIF_SEND),
    ];
    pub const COMPOSITOR: &[Iface] = &[
        i(I::FRAMEBUFFER_RW), i(I::INPUT_RING_RW), i(I::INPUT_NOTIF_RECV),
        i(I::DISPLAY_NOTIF_SEND), i(I::CLIENT_EP_RECV),
    ];
    pub const CLIENT: &[Iface] = &[i(I::CLIENT_EP_SEND)];
    pub const NETCLIENT: &[Iface] = &[i(I::TCP_REQ_SEND), i(I::TCP_REP_RECV)];
    pub const FETCH: &[Iface] = &[
        i(I::TCP_REQ_SEND), i(I::TCP_REP_RECV),
        i(I::FS_CTL_PAGE_RW), i(I::FS_OPEN_SEND),
    ];
    pub const VMM: &[Iface] = &[
        i(I::GUEST_RAM_REGION), i(I::DISK_REGION),
        i(I::FS_CTL_PAGE_RW), i(I::FS_OPEN_SEND),
    ];
    pub const NET: &[Iface] = &[
        i(I::NET_DEVICE), ic(I::SCRATCH_PAGE_RW, 4), i(I::TCP_REQ_RECV), i(I::TCP_REP_SEND),
        i(I::NET_SESSION_OPEN_RECV), i(I::NET_POLICY_RECV),
    ];
}

/// True iff interface type `ty` is delivered as an **Endpoint capability** (SEND
/// or RECV side of an IPC session). Only these participate in `find_endpoint_nth`
/// ordinal numbering — regions, pages, devices and notifications do NOT.
///
/// This is the SINGLE source of truth for "what counts as an endpoint". init's
/// `wire_iface` creates exactly one Endpoint cap per endpoint-kind iface, in list
/// order, so a service's nth-of-Endpoint == the ordinal of that iface among the
/// endpoint-kind entries of the SAME list. Both sides derive from this, so they
/// can never disagree.
pub const fn is_endpoint_iface(ty: u16) -> bool {
    matches!(ty,
        iface::CLIENT_EP_SEND | iface::CLIENT_EP_RECV
        | iface::TCP_REQ_SEND | iface::TCP_REP_RECV
        | iface::TCP_REQ_RECV | iface::TCP_REP_SEND
        | iface::FS_OPEN_SEND)
}

/// Named endpoint-ordinal contracts for services that are NOT wired from a manifest
/// preset: the boot chain (bootinit grants these directly) and simple pairwise
/// sessions. Consumers reference these NAMES instead of literal 0/1/2/3, so the
/// grant order and the read order come from one place. bootinit asserts it grants
/// in exactly this order (loud failure instead of a silent misroute).
pub mod endpoint {
    // Capabilities are resolved BY NAME, not by ordinal. These are the stable NAME
    // constants bootinit/init tag grants with; a service looks its endpoint up with
    // `e::endpoint_named(REQ)`. Names are matched within one process's cap table, so
    // the same name on different sides of a session (different processes) is fine.

    /// Pairwise request/reply session (client<->server or driver<->server).
    pub const REQ: &[u8] = b"req";
    pub const REP: &[u8] = b"rep";

    /// virtio-blk driver request/reply (granted by bootinit).
    pub const BLK_REQ: &[u8] = b"blk-req";
    pub const BLK_REP: &[u8] = b"blk-rep";

    /// fs server: its OPEN/session endpoint (serves clients) + block-driver pair.
    pub const FS_REQ: &[u8] = b"fs-open";
    pub const FS_BLK_REQ: &[u8] = b"blk-req";
    pub const FS_BLK_REP: &[u8] = b"blk-rep";

    /// init: fs OPEN endpoint (SEND) + control endpoint (RECV).
    pub const INIT_FS_REQ: &[u8] = b"fs-open";
    pub const INIT_CTL: &[u8] = b"init-ctl";

    /// switchctl CLI: control endpoint.
    pub const CTL: &[u8] = b"init-ctl";
}

/// The wire NAME (a `&'static str`) of interface `ty` — what a service passes to
/// `e::endpoint_named(...)` to resolve that endpoint. Because capability lookup is by
/// NAME, the grant ORDER does not matter: adding/removing/reordering interfaces never
/// renames another. If `ty` is not an endpoint-kind iface, this panics at const-eval
/// (a COMPILE ERROR), so a service cannot ask for an endpoint its preset does not grant.
pub const fn ep_name(ty: u16) -> &'static str {
    if !is_endpoint_iface(ty) {
        panic!("ep_name: interface is not an endpoint-kind entry");
    }
    iface_name(ty)
}

/// A borrowed, allocation-free view over a service's declared interfaces on the
/// wire (interface v0.1): each interface entry is `[name_len u64][name bytes pad8][arg u64]`.
/// Decoded lazily from bytes (no alignment requirement on the manifest buffer).
#[derive(Clone, Copy, Debug)]
pub struct Ifaces<'a> {
    raw: &'a [u8],
    n: usize,
}

impl<'a> Ifaces<'a> {
    pub fn len(&self) -> usize { self.n }
    pub fn is_empty(&self) -> bool { self.n == 0 }
    /// Decode the i-th interface entry by walking the name records. Returns the
    /// resolved `Iface` (tag + arg) or None if out of range / malformed. An unknown
    /// name yields None here; `parse` pre-validates names so callers only ever see
    /// resolved entries.
    pub fn get(&self, i: usize) -> Option<Iface> {
        if i >= self.n { return None; }
        let mut off = 0usize;
        let mut k = 0usize;
        while k < self.n {
            let nl = u64::from_le_bytes(self.raw.get(off..off + 8)?.try_into().ok()?) as usize;
            off += 8;
            let nend = off + nl;
            let name = self.raw.get(off..nend)?;
            off += align8(nl);
            let arg = u64::from_le_bytes(self.raw.get(off..off + 8)?.try_into().ok()?) as u32;
            off += 8;
            if k == i {
                let ty = iface_from_name(name)?;
                return Some(Iface { ty, arg });
            }
            k += 1;
        }
        None
    }
    /// The raw name bytes of the i-th entry (for diagnostics / round-tripping).
    pub fn name_at(&self, i: usize) -> Option<&'a [u8]> {
        if i >= self.n { return None; }
        let mut off = 0usize;
        let mut k = 0usize;
        while k < self.n {
            let nl = u64::from_le_bytes(self.raw.get(off..off + 8)?.try_into().ok()?) as usize;
            off += 8;
            let nend = off + nl;
            let name = self.raw.get(off..nend)?;
            off += align8(nl);
            off += 8; // arg
            if k == i { return Some(name); }
            k += 1;
        }
        None
    }
}

/// Iterator over `Ifaces`.
pub struct IfacesIter<'a> {
    ifs: Ifaces<'a>,
    i: usize,
}
impl<'a> Iterator for IfacesIter<'a> {
    type Item = Iface;
    fn next(&mut self) -> Option<Iface> {
        let v = self.ifs.get(self.i);
        if v.is_some() { self.i += 1; }
        v
    }
}
impl<'a> IntoIterator for Ifaces<'a> {
    type Item = Iface;
    type IntoIter = IfacesIter<'a>;
    fn into_iter(self) -> IfacesIter<'a> { IfacesIter { ifs: self, i: 0 } }
}

/// One declared service.
#[derive(Clone, Copy, Debug)]
pub struct Service<'a> {
    pub name: &'a [u8],
    /// Zone this service belongs to (v2 wire field; empty = root zone). init keeps
    /// the (zone, name) identity for reconcile and routes named sessions only
    /// within a zone unless a `zone::name` cross-zone edge is declared.
    pub zone: &'a [u8],
    pub need: CapNeed,
    /// Long-running service: init keeps it alive and never joins it (desktop).
    pub persist: bool,
    pub elf: &'a [u8],
    /// If true, the image is loaded from the VFS at `path` (relative to init's
    /// rootfs capability) before spawning; `elf` is empty.
    pub is_path: bool,
    /// The filesystem location to load from when `is_path` (empty otherwise).
    pub path: &'a [u8],
    /// The EXACT typed interfaces this service declared (replaces the old integer
    /// "role"). init wires precisely these, in order.
    pub ifaces: Ifaces<'a>,
    /// Service NAMES this component PROVIDES as a session (B-class). init
    /// mints a session endpoint pair for each and registers it under the name, so
    /// any consumer can be wired to it BY NAME — init never interprets the protocol.
    pub provides: Names<'a>,
    /// Service NAMES this component WANTS to connect to (B-class). init grants
    /// it the provider's session endpoint, by name. Producers and consumers need
    /// not be built together; the name is the only shared contract.
    pub wants: Names<'a>,
}

/// A lazily-decoded list of NAME entries on the wire: `[count u64]` then per
/// entry `[len u64][bytes pad8]`. Used for `provides` / `wants` (service-session
/// routing by name).
#[derive(Clone, Copy, Debug)]
pub struct Names<'a> {
    raw: &'a [u8],
    n: usize,
}
impl<'a> Names<'a> {
    pub fn len(&self) -> usize { self.n }
    pub fn is_empty(&self) -> bool { self.n == 0 }
    pub fn get(&self, i: usize) -> Option<&'a [u8]> {
        if i >= self.n { return None; }
        let mut off = 0usize;
        let mut k = 0usize;
        while k < self.n {
            let l = u64::from_le_bytes(self.raw.get(off..off + 8)?.try_into().ok()?) as usize;
            off += 8;
            let name = self.raw.get(off..off + l)?;
            off += align8(l);
            if k == i { return Some(name); }
            k += 1;
        }
        None
    }
    pub fn iter(&self) -> NamesIter<'a> { NamesIter { names: *self, i: 0 } }
}
pub struct NamesIter<'a> { names: Names<'a>, i: usize }
impl<'a> Iterator for NamesIter<'a> {
    type Item = &'a [u8];
    fn next(&mut self) -> Option<&'a [u8]> {
        let v = self.names.get(self.i);
        if v.is_some() { self.i += 1; }
        v
    }
}

/// Flags word bits.
const FLAG_PERSIST: u64 = 1 << 0;

/// Sentinel `elf_len` meaning "this service is a path, not an inline ELF".
pub const PATH_MARKER: u64 = u64::MAX;

#[derive(Debug, PartialEq, Eq)]
pub enum ParseError {
    TooShort,
    BadMagic,
    BadVersion,
    TooManyServices,
    BadLength,
    /// A interface entry named a capability this build does not implement.
    UnknownIface,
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
    let ver = rd_u64(buf, 8).ok_or(ParseError::TooShort)?;
    if ver < 1 || ver > VERSION {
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

        // v2: [zone_len][zone pad8] right after name.
        let zone: &[u8] = if ver >= 2 {
            let zl = rd_u64(buf, off).ok_or(ParseError::TooShort)? as usize;
            off += 8;
            if zl > MAX_ZONE || off + align8(zl) > buf.len() {
                return Err(ParseError::BadLength);
            }
            let z = &buf[off..off + zl];
            off += align8(zl);
            z
        } else { &[] };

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

        // Explicit interface list (NAMED entries).
        let n_if = rd_u64(buf, off).ok_or(ParseError::TooShort)? as usize;
        off += 8;
        if n_if > MAX_IFACES {
            return Err(ParseError::BadLength);
        }
        // Walk the entries to find the byte span and validate every name.
        let if_start = off;
        let mut k = 0usize;
        while k < n_if {
            let nl = rd_u64(buf, off).ok_or(ParseError::TooShort)? as usize;
            off += 8;
            if nl > MAX_NAME || off + align8(nl) > buf.len() {
                return Err(ParseError::BadLength);
            }
            let name = &buf[off..off + nl];
            if iface_from_name(name).is_none() {
                // A name init does not implement: fail loudly (never silently drop
                // or misroute a third-party component's capability request).
                return Err(ParseError::UnknownIface);
            }
            off += align8(nl);
            off += 8; // arg word
            if off > buf.len() {
                return Err(ParseError::BadLength);
            }
            k += 1;
        }
        let ifaces = Ifaces { raw: &buf[if_start..off], n: n_if };

        // provides / wants name lists (B-class session routing).
        let (provides, off2) = read_names(buf, off)?;
        let (wants, off3) = read_names(buf, off2)?;
        off = off3;

        let elf_raw = rd_u64(buf, off).ok_or(ParseError::TooShort)?;
        off += 8;
        if elf_raw == PATH_MARKER {
            f(Service { name, zone, need: CapNeed(need), persist: flags & FLAG_PERSIST != 0, elf: &[], is_path: true, path, ifaces, provides, wants });
            continue;
        }
        let elf_len = elf_raw as usize;
        if off + align8(elf_len) > buf.len() {
            return Err(ParseError::BadLength);
        }
        let elf = &buf[off..off + elf_len];
        off += align8(elf_len);

        f(Service { name, zone, need: CapNeed(need), persist: flags & FLAG_PERSIST != 0, elf, is_path: false, path: &[], ifaces, provides, wants });
    }
    Ok(n)
}

/// One zone record (v3 `zones` section): the zone name, the VFS path of its own
/// manifest fragment (copied by init into a SharedRegion cap only the zone's
/// manager holds), and the logical name of the manager service that owns it.
#[derive(Clone, Copy, Debug)]
pub struct Zone<'a> {
    pub name: &'a [u8],
    pub cfg_path: &'a [u8],
    pub manager: &'a [u8],
}

/// Offset just past the services section (start of the v3 zones section).
fn after_services(buf: &[u8], ver: u64) -> Result<usize, ParseError> {
    if buf.len() < 24 { return Err(ParseError::TooShort); }
    if rd_u64(buf, 0) != Some(MAGIC) { return Err(ParseError::BadMagic); }
    let n = rd_u64(buf, 16).ok_or(ParseError::TooShort)? as usize;
    if n > MAX_SERVICES { return Err(ParseError::TooManyServices); }
    let mut off = 24usize;
    for _ in 0..n {
        let nl = rd_u64(buf, off).ok_or(ParseError::TooShort)? as usize; off += 8;
        if nl > MAX_NAME || off + align8(nl) > buf.len() { return Err(ParseError::BadLength); }
        off += align8(nl);
        if ver >= 2 {
            let zl = rd_u64(buf, off).ok_or(ParseError::TooShort)? as usize; off += 8;
            if zl > MAX_ZONE || off + align8(zl) > buf.len() { return Err(ParseError::BadLength); }
            off += align8(zl);
        }
        let pl = rd_u64(buf, off).ok_or(ParseError::TooShort)? as usize; off += 8;
        if pl > MAX_NAME || off + align8(pl) > buf.len() { return Err(ParseError::BadLength); }
        off += align8(pl);
        off += 16; // need + flags
        let nif = rd_u64(buf, off).ok_or(ParseError::TooShort)? as usize; off += 8;
        if nif > MAX_IFACES { return Err(ParseError::BadLength); }
        for _ in 0..nif {
            let il = rd_u64(buf, off).ok_or(ParseError::TooShort)? as usize; off += 8;
            if il > MAX_NAME || off + align8(il) > buf.len() { return Err(ParseError::BadLength); }
            off += align8(il) + 8;
            if off > buf.len() { return Err(ParseError::BadLength); }
        }
        for _ in 0..2 {
            let k = rd_u64(buf, off).ok_or(ParseError::TooShort)? as usize; off += 8;
            if k > MAX_IFACES { return Err(ParseError::BadLength); }
            for _ in 0..k {
                let l = rd_u64(buf, off).ok_or(ParseError::TooShort)? as usize; off += 8;
                if l > MAX_NAME || off + align8(l) > buf.len() { return Err(ParseError::BadLength); }
                off += align8(l);
            }
        }
        let el = rd_u64(buf, off).ok_or(ParseError::TooShort)?; off += 8;
        if el != PATH_MARKER {
            let l = el as usize;
            if off + align8(l) > buf.len() { return Err(ParseError::BadLength); }
            off += align8(l);
        }
    }
    Ok(off)
}

/// Parse the v3 `zones` section (empty for v1/v2 manifests). Each entry is
/// `[name_len][name pad8][cfg_len][cfg pad8][mgr_len][mgr pad8]`.
pub fn parse_zones<F: FnMut(Zone)>(buf: &[u8], mut f: F) -> Result<usize, ParseError> {
    if buf.len() < 24 { return Err(ParseError::TooShort); }
    if rd_u64(buf, 0) != Some(MAGIC) { return Err(ParseError::BadMagic); }
    let ver = rd_u64(buf, 8).ok_or(ParseError::TooShort)?;
    if ver < 1 || ver > VERSION { return Err(ParseError::BadVersion); }
    let mut off = after_services(buf, ver)?;
    if ver < 3 { return Ok(0); }
    if off + 8 > buf.len() { return Ok(0); } // v3 without zones section
    let n = rd_u64(buf, off).ok_or(ParseError::TooShort)? as usize; off += 8;
    if n > MAX_SERVICES { return Err(ParseError::TooManyServices); }
    for _ in 0..n {
        let nl = rd_u64(buf, off).ok_or(ParseError::TooShort)? as usize; off += 8;
        if nl > MAX_ZONE || off + align8(nl) > buf.len() { return Err(ParseError::BadLength); }
        let name = &buf[off..off + nl]; off += align8(nl);
        let cl = rd_u64(buf, off).ok_or(ParseError::TooShort)? as usize; off += 8;
        if cl > MAX_NAME || off + align8(cl) > buf.len() { return Err(ParseError::BadLength); }
        let cfg = &buf[off..off + cl]; off += align8(cl);
        let ml = rd_u64(buf, off).ok_or(ParseError::TooShort)? as usize; off += 8;
        if ml > MAX_NAME || off + align8(ml) > buf.len() { return Err(ParseError::BadLength); }
        let mgr = &buf[off..off + ml]; off += align8(ml);
        f(Zone { name, cfg_path: cfg, manager: mgr });
    }
    Ok(n)
}

/// Read a Names list at `off`: `[count u64]` then per entry `[len][bytes pad8]`.
/// Returns the decoded view and the offset just past it.
fn read_names(buf: &[u8], mut off: usize) -> Result<(Names<'_>, usize), ParseError> {
    let n = rd_u64(buf, off).ok_or(ParseError::TooShort)? as usize;
    off += 8;
    if n > MAX_IFACES {
        return Err(ParseError::BadLength);
    }
    let start = off;
    let mut k = 0usize;
    while k < n {
        let l = rd_u64(buf, off).ok_or(ParseError::TooShort)? as usize;
        off += 8;
        if l > MAX_NAME || off + align8(l) > buf.len() {
            return Err(ParseError::BadLength);
        }
        off += align8(l);
        k += 1;
    }
    Ok((Names { raw: &buf[start..off], n }, off))
}

/// Builder for producing a manifest buffer (used by tools/tests).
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
    /// Bytes an interface list occupies on the wire: 8 (count) + per entry
    /// (8 name_len + align8(name) + 8 arg).
    fn ifaces_wire_len(ifaces: &[Iface]) -> usize {
        let mut n = 8usize;
        for it in ifaces {
            let l = iface_name(it.ty).len();
            n += 8 + align8(l) + 8;
        }
        n
    }
    fn write_ifaces(&mut self, ifaces: &[Iface]) -> Option<()> {
        if ifaces.len() > MAX_IFACES { return None; }
        self.write_u64(self.off, ifaces.len() as u64)?;
        self.off += 8;
        for it in ifaces {
            let name = iface_name(it.ty).as_bytes();
            self.write_u64(self.off, name.len() as u64)?;
            self.off += 8;
            let npad = align8(name.len());
            if self.off + npad > self.buf.len() { return None; }
            self.buf[self.off..self.off + name.len()].copy_from_slice(name);
            self.off += npad;
            self.write_u64(self.off, it.arg as u64)?;
            self.off += 8;
        }
        Some(())
    }
    fn names_wire_len(names: &[&[u8]]) -> usize {
        let mut n = 8usize;
        for nm in names { n += 8 + align8(nm.len()); }
        n
    }
    fn write_names(&mut self, names: &[&[u8]]) -> Option<()> {
        if names.len() > MAX_IFACES { return None; }
        self.write_u64(self.off, names.len() as u64)?;
        self.off += 8;
        for nm in names {
            self.write_u64(self.off, nm.len() as u64)?;
            self.off += 8;
            let npad = align8(nm.len());
            if self.off + npad > self.buf.len() { return None; }
            self.buf[self.off..self.off + nm.len()].copy_from_slice(nm);
            self.off += npad;
        }
        Some(())
    }

    /// Append an inline-ELF service with an explicit interface list.
    pub fn add_ifaces(&mut self, name: &[u8], need: CapNeed, persist: bool, elf: &[u8], ifaces: &[Iface]) -> Option<()> {
        self.add_ifaces_full(name, need, persist, elf, ifaces, &[], &[])
    }

    /// Inline-ELF service with interfaces AND named provides/wants.
    pub fn add_ifaces_full(&mut self, name: &[u8], need: CapNeed, persist: bool, elf: &[u8], ifaces: &[Iface], provides: &[&[u8]], wants: &[&[u8]]) -> Option<()> {
        self.add_zone_ifaces_full(&[], name, need, persist, elf, ifaces, provides, wants)
    }

    /// Inline-ELF service in an explicit `zone` (v2 wire).
    pub fn add_zone_ifaces_full(&mut self, zone: &[u8], name: &[u8], need: CapNeed, persist: bool, elf: &[u8], ifaces: &[Iface], provides: &[&[u8]], wants: &[&[u8]]) -> Option<()> {
        if name.len() > MAX_NAME || zone.len() > MAX_ZONE { return None; }
        let npad = align8(name.len());
        let zpad = align8(zone.len());
        let epad = align8(elf.len());
        self.ensure(8 + npad + 8 + zpad + 8 + 8 + 8 + Self::ifaces_wire_len(ifaces)
                    + Self::names_wire_len(provides) + Self::names_wire_len(wants) + 8 + epad)?;
        self.write_u64(self.off, name.len() as u64)?;
        self.off += 8;
        self.buf[self.off..self.off + name.len()].copy_from_slice(name);
        self.off += npad;
        self.write_u64(self.off, zone.len() as u64)?;
        self.off += 8;
        if !zone.is_empty() {
            self.buf[self.off..self.off + zone.len()].copy_from_slice(zone);
        }
        self.off += zpad;
        self.write_u64(self.off, 0u64)?; // path_len = 0 (inline)
        self.off += 8;
        self.write_u64(self.off, need.0 as u64)?;
        self.off += 8;
        self.write_u64(self.off, if persist { FLAG_PERSIST } else { 0 })?;
        self.off += 8;
        self.write_ifaces(ifaces)?;
        self.write_names(provides)?;
        self.write_names(wants)?;
        self.write_u64(self.off, elf.len() as u64)?;
        self.off += 8;
        self.buf[self.off..self.off + elf.len()].copy_from_slice(elf);
        self.off += epad;
        self.count += 1;
        Some(())
    }

    /// Append an inline-ELF service with no interfaces (convenience).
    pub fn add(&mut self, name: &[u8], need: CapNeed, persist: bool, elf: &[u8]) -> Option<()> {
        self.add_ifaces(name, need, persist, elf, &[])
    }

    /// Append the v3 zones section: `[count][name][cfg_path][manager]` per entry.
    /// Call once after all services; `parse_zones` reads it.
    pub fn add_zones(&mut self, zones: &[(&[u8], &[u8], &[u8])]) -> Option<()> {
        if zones.len() > MAX_SERVICES { return None; }
        self.write_u64(self.off, zones.len() as u64)?; self.off += 8;
        for &(name, cfg, mgr) in zones {
            if name.len() > MAX_ZONE || cfg.len() > MAX_NAME || mgr.len() > MAX_NAME { return None; }
            for (bytes, max) in [(name, MAX_ZONE), (cfg, MAX_NAME), (mgr, MAX_NAME)] {
                let _ = max;
                let pad = align8(bytes.len());
                self.ensure(8 + pad)?;
                self.write_u64(self.off, bytes.len() as u64)?; self.off += 8;
                self.buf[self.off..self.off + bytes.len()].copy_from_slice(bytes);
                self.off += pad;
            }
        }
        Some(())
    }

    /// Total bytes used.
    pub fn len(&self) -> usize {
        self.off
    }
    pub fn is_empty(&self) -> bool {
        self.off == 0
    }

    /// Add a service whose image is a FILESYSTEM PATH (loaded by init via the VFS
    /// at boot) with an explicit interface list. `name` is the logical identity.
    pub fn add_named_ifaces(&mut self, name: &[u8], path: &[u8], need: CapNeed, persist: bool, ifaces: &[Iface]) -> Option<()> {
        self.add_named_ifaces_full(name, path, need, persist, ifaces, &[], &[])
    }

    /// Path service with interfaces AND named provides/wants.
    pub fn add_named_ifaces_full(&mut self, name: &[u8], path: &[u8], need: CapNeed, persist: bool, ifaces: &[Iface], provides: &[&[u8]], wants: &[&[u8]]) -> Option<()> {
        self.add_zone_named_ifaces_full(&[], name, path, need, persist, ifaces, provides, wants)
    }

    /// Path service in an explicit `zone` (v2 wire).
    pub fn add_zone_named_ifaces_full(&mut self, zone: &[u8], name: &[u8], path: &[u8], need: CapNeed, persist: bool, ifaces: &[Iface], provides: &[&[u8]], wants: &[&[u8]]) -> Option<()> {
        if name.len() > MAX_NAME || path.len() > MAX_NAME || zone.len() > MAX_ZONE { return None; }
        let npad = align8(name.len());
        let zpad = align8(zone.len());
        let ppad = align8(path.len());
        self.ensure(8 + npad + 8 + zpad + 8 + ppad + 8 + 8 + Self::ifaces_wire_len(ifaces)
                    + Self::names_wire_len(provides) + Self::names_wire_len(wants) + 8)?;
        self.write_u64(self.off, name.len() as u64)?;
        self.off += 8;
        self.buf[self.off..self.off + name.len()].copy_from_slice(name);
        self.off += npad;
        self.write_u64(self.off, zone.len() as u64)?;
        self.off += 8;
        if !zone.is_empty() {
            self.buf[self.off..self.off + zone.len()].copy_from_slice(zone);
        }
        self.off += zpad;
        self.write_u64(self.off, path.len() as u64)?;
        self.off += 8;
        self.buf[self.off..self.off + path.len()].copy_from_slice(path);
        self.off += ppad;
        self.write_u64(self.off, need.0 as u64)?;
        self.off += 8;
        self.write_u64(self.off, if persist { FLAG_PERSIST } else { 0 })?;
        self.off += 8;
        self.write_ifaces(ifaces)?;
        self.write_names(provides)?;
        self.write_names(wants)?;
        self.write_u64(self.off, PATH_MARKER)?;
        self.off += 8;
        self.count += 1;
        Some(())
    }

    /// Path service with no interfaces (convenience; logical name == path).
    pub fn add_path(&mut self, path: &[u8], need: CapNeed, persist: bool) -> Option<()> {
        self.add_named_ifaces(path, path, need, persist, &[])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_buf(n: usize) -> Vec<u8> {
        vec![0u8; n]
    }

    #[test]
    fn ep_name_is_stable_regardless_of_order() {
        use crate::iface as I;
        assert_eq!(ep_name(I::TCP_REQ_SEND), "tcp-req-send");
        assert_eq!(ep_name(I::TCP_REP_RECV), "tcp-rep-recv");
        assert_eq!(ep_name(I::FS_OPEN_SEND), "fs-open-send");
        assert_eq!(ep_name(I::TCP_REQ_RECV), "tcp-req-recv");
        assert_eq!(ep_name(I::TCP_REP_SEND), "tcp-rep-send");
    }

    #[test]
    fn build_then_parse_roundtrip() {
        let mut buf = sample_buf(4096);
        {
            let mut b = Builder::new(&mut buf, 3).unwrap();
            b.add_ifaces(b"gpu", CapNeed(CapNeed::DEVICE_GPU), true, &[0x7f, b'E', b'L', b'F', 1, 2, 3], preset::GPU).unwrap();
            b.add_ifaces(b"compositor", CapNeed(CapNeed::FRAMEBUFFER), true, &[9u8; 100], preset::COMPOSITOR).unwrap();
            b.add(b"client", CapNeed(CapNeed::NONE), false, &[5u8; 40]).unwrap();
            assert!(b.len() > 24);
        }
        let mut names: Vec<Vec<u8>> = Vec::new();
        let mut persists: Vec<bool> = Vec::new();
        let mut n_if: Vec<usize> = Vec::new();
        let n = parse(&buf, |s| {
            names.push(s.name.to_vec());
            persists.push(s.persist);
            n_if.push(s.ifaces.len());
        }).unwrap();
        assert_eq!(n, 3);
        assert_eq!(names, vec![b"gpu".to_vec(), b"compositor".to_vec(), b"client".to_vec()]);
        assert_eq!(persists, vec![true, true, false]);
        assert_eq!(n_if, vec![preset::GPU.len(), preset::COMPOSITOR.len(), 0]);
    }

    #[test]
    fn ifaces_decode_in_order() {
        let mut buf = sample_buf(2048);
        {
            let mut b = Builder::new(&mut buf, 1).unwrap();
            b.add_named_ifaces(b"net", b"/bin/netstack", CapNeed(0), true, preset::NET).unwrap();
        }
        parse(&buf, |s| {
            let got: Vec<Iface> = s.ifaces.into_iter().collect();
            assert_eq!(got, preset::NET);
            // The 4-page scratch arg survives.
            assert_eq!(got[1], Iface { ty: iface::SCRATCH_PAGE_RW, arg: 4 });
        }).unwrap();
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
        Builder::new(&mut buf, 0).unwrap();
        buf[16..24].copy_from_slice(&(MAX_SERVICES as u64 + 1).to_le_bytes());
        assert_eq!(parse(&buf, |_| {}), Err(ParseError::TooManyServices));
    }

    #[test]
    fn path_service_roundtrip() {
        let mut buf = sample_buf(2048);
        {
            let mut b = Builder::new(&mut buf, 2).unwrap();
            b.add(b"inline", CapNeed(CapNeed::CLOCK), false, &[1u8, 2, 3, 4]).unwrap();
            b.add_named_ifaces(b"hello", b"/bin/hello", CapNeed(CapNeed::PAGE), true, preset::CLIENT).unwrap();
        }
        let mut seen: Vec<(Vec<u8>, bool, bool, usize)> = Vec::new();
        let n = parse(&buf, |s| seen.push((s.name.to_vec(), s.is_path, s.persist, s.ifaces.len()))).unwrap();
        assert_eq!(n, 2);
        assert_eq!(seen[0], (b"inline".to_vec(), false, false, 0));
        assert_eq!(seen[1], (b"hello".to_vec(), true, true, preset::CLIENT.len()));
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

    #[test]
    fn unknown_iface_name_rejected() {
        // Build a manifest, then corrupt the first interface NAME to a name no
        // build implements. parse() must fail loudly (UnknownIface), not silently
        // drop or misroute it — the third-party cross-version safety guarantee.
        let mut buf = sample_buf(4096);
        {
            let mut b = Builder::new(&mut buf, 1).unwrap();
            b.add_named_ifaces(b"v", b"/bin/v", CapNeed(0), true, preset::VMM).unwrap();
        }
        // Locate the first iface name: after header(24) + name(8+pad)+path(8+pad)
        // + need(8)+flags(8)+n_ifaces(8)+name_len(8). Walk like parse does.
        let name_len = u64::from_le_bytes(buf[24..32].try_into().unwrap()) as usize;
        let mut off = 32 + align8(name_len);
        let zlen = u64::from_le_bytes(buf[off..off + 8].try_into().unwrap()) as usize;
        off += 8 + align8(zlen); // v2 zone field
        let plen = u64::from_le_bytes(buf[off..off + 8].try_into().unwrap()) as usize;
        off += 8 + align8(plen) + 8 + 8; // path, need, flags
        off += 8; // n_ifaces
        let ilen = u64::from_le_bytes(buf[off..off + 8].try_into().unwrap()) as usize;
        off += 8; // name_len
        // Overwrite the first name byte with something that breaks the match.
        buf[off] = b'Z';
        assert_eq!(parse(&buf, |_| {}), Err(ParseError::UnknownIface));
        let _ = ilen;
    }

    #[test]
    fn iface_name_roundtrips_all() {
        // Every tag has a name and resolves back to itself.
        for &(nm, ty) in IFACE_NAMES {
            assert_eq!(iface_from_name(nm.as_bytes()), Some(ty));
            assert_eq!(iface_name(ty), nm);
        }
    }

    #[test]
    fn provides_wants_roundtrip() {
        // provides/wants named service-session routing survives build+parse, in order.
        let mut buf = sample_buf(4096);
        {
            let mut b = Builder::new(&mut buf, 2).unwrap();
            b.add_named_ifaces_full(b"db", b"/bin/db", CapNeed(0), true, &[],
                &[b"sql", b"blob"], &[]).unwrap();
            b.add_named_ifaces_full(b"app", b"/bin/app", CapNeed(0), true, &[],
                &[], &[b"sql"]).unwrap();
        }
        let mut seen: Vec<(Vec<u8>, Vec<Vec<u8>>, Vec<Vec<u8>>)> = Vec::new();
        parse(&buf, |s| {
            let p: Vec<Vec<u8>> = s.provides.iter().map(|n| n.to_vec()).collect();
            let w: Vec<Vec<u8>> = s.wants.iter().map(|n| n.to_vec()).collect();
            seen.push((s.name.to_vec(), p, w));
        }).unwrap();
        assert_eq!(seen[0].0, b"db".to_vec());
        assert_eq!(seen[0].1, vec![b"sql".to_vec(), b"blob".to_vec()]);
        assert_eq!(seen[0].2, Vec::<Vec<u8>>::new());
        assert_eq!(seen[1].0, b"app".to_vec());
        assert_eq!(seen[1].1, Vec::<Vec<u8>>::new());
        assert_eq!(seen[1].2, vec![b"sql".to_vec()]);
    }
}
