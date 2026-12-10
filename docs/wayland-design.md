# Wayland on easyos — design

## The core decision: three layers, two protocols

easyos has its own **IDL** (`userland/idl/*.idl` → `pack_*/unpack_*`, a compact
custom RPC used over `libeasyrt` IPC). Wayland has its **own wire protocol** (a
32-bit word stream with fd passing, spoken by every Wayland client/toolkit).

These are **different protocols for different jobs** and must not be conflated:

| Layer | Purpose | Mechanism |
|---|---|---|
| Wayland wire | client ↔ compositor (must stay standard) | `wayland/src/wire.rs` — byte-exact codec |
| libeasyrt transport | move those bytes + caps between tasks | `sendv`/`recvv`, `send_cap`, `map_shared` |
| easyos IDL | compositor ↔ *our own* internal servers (input, render, ...) | `idlgen.py` RPC |

**Why not express Wayland in our IDL?** That would throw away Wayland
compatibility — a stock client/toolkit speaks the standard wire format, not our
IDL. So the Wayland *protocol* is implemented natively (`wire.rs`), and libeasyrt
is used only as the *transport* underneath it. Our IDL is used **inside** the
system, between our own servers, where compatibility does not matter.

## Mapping Wayland primitives onto easyos capabilities

Wayland is built on three primitives; easyos provides each as a first-class
kernel object, which is why the fit is natural:

| Wayland | POSIX implementation | easyos implementation |
|---|---|---|
| connection transport | unix socket | an Endpoint capability |
| `fd` passing (shm, dmabuf) | `SCM_RIGHTS` | **capability transfer** over IPC (`send_cap`) |
| `wl_shm` buffer memory | `mmap`/`shm_open` | a **Region / SharedPage** capability, mapped with `map_shared` |

"Pass a `wl_buffer`" becomes "transfer a shared-memory capability" — which the
kernel already does natively and more safely than an fd (the recipient gets a
revocable, rights-scoped capability, not an ambient fd number).

## Message transport over `libeasyrt`

`libeasyrt` IPC carries up to `MSG_WORDS` (8) u64 words per message, with at most
one capability transferred alongside. A Wayland message is a small word stream:

* The common case (≤ 8 words) is one `sendv(ep, words)` — no fragmentation.
* A message carrying an fd (`wl_shm.create_pool`, `wl_shm_pool.create_buffer`)
  uses `send_cap(ep, first_word, cap_slot)`; the remaining words go in a
  following `sendv`, or (cleaner) an 8-word+cap framing.
* Large transfers are never inline — pixel data lives in a shared **region**
  capability, so the wire message only carries the buffer id + offset/size.

## Coverage / roadmap

Phase 1 (this repo, in progress):
- [x] `wire.rs` — byte-exact message codec, unit-tested on host
- [x] `proto.rs` — wl_display / wl_registry / wl_callback / wl_compositor /
      wl_shm / wl_shm_pool / wl_buffer / wl_surface opcode+arg schema
- [x] `objects.rs` — server object registry + dispatch
- [ ] `compositor/` — a ring-3 compositor server wiring the above to `libeasyrt`
      IPC (endpoint = client connection, region cap = wl_shm pool)
- [ ] software scanout: blit ARGB8888 buffers to a framebuffer / virtio-gpu

Phase 2:
- [ ] xdg-shell (toplevels) so desktop toolkits can map real windows
- [ ] wl_seat (input), wl_output (modes)
- [ ] a minimal toolkit-free demo client drawn with our own rectangles

Phase 3:
- [ ] xdg-decoration, wl_data_device (clipboard), subsurfaces

We do **not** plan to port libwayland or a full existing desktop (Mutter/KWin/
Sway): they require POSIX + Mesa + libdrm + huge dependency trees. Instead we
implement the protocol and write our own small compositor, which is the only
pragmatic path on a no-POSIX capability kernel.
