# wayland/ — native Wayland protocol stack for easyos

A from-scratch Wayland implementation with **no libwayland** and **no POSIX**.
It is `no_std` and `#![forbid(unsafe_code)]`, and builds on the host for testing.

## Modules

| module | responsibility |
|---|---|
| `wire` | byte-exact message codec: header `(object_id, opcode, size_words)`, argument encoding (int/uint/fixed/string/array/object/new_id/fd), and a streaming decoder. 11 host unit tests. |
| `proto` | core interface definitions transcribed from the canonical `wayland.xml`: `wl_display`, `wl_registry`, `wl_callback`, `wl_compositor`, `wl_shm`, `wl_shm_pool`, `wl_buffer`, `wl_surface` — opcodes + argument schemas. |
| `objects` | server-side object model: per-client object table keyed by wire id, request dispatch by `(interface, opcode)`. |
| `compositor` | software compositor core: ARGB8888 blending, surface double-buffering, damage, clipping, shm pool validation, framebuffer. |
| `session` | the pure compositor state machine (decode requests -> maintain objects/surfaces/pools/buffers -> composite on commit). End-to-end test. |
| `client` | client-side `Connection`: builds standard wire messages, flushes in <=8-u64-word IPC chunks (server reassembles). |

## How it maps onto easyos

The Wayland wire format is preserved exactly (standard compatibility). The
*transport* uses `libeasyrt`: an Endpoint capability is a client connection,
`sendv`/`recvv` carry the word stream, `send_cap` transfers an fd-equivalent
(a capability, e.g. a shared-memory region for `wl_shm`), and `map_shared`
exposes buffer pixels. See `../docs/wayland-design.md`.

## Test

```
cargo test
```

## Status / roadmap

- [x] wire codec (all argument kinds) — tested
- [x] core interface schemas (display/registry/callback/compositor/shm/surface)
- [x] object table + dispatch
- [x] compositor server (`../servers/wayland_compositor_rs`) wiring this to `libeasyrt` IPC
- [x] client-side Connection + a Rust Wayland client (`../servers/wayland_client_rs`)
- [x] verified end-to-end on easyos: client drives the standard wire sequence over
      capability IPC; compositor composites into a scanout page (boot test PASS)
- [ ] xdg-shell, wl_seat, wl_output
- [ ] software scanout (blit ARGB8888 to a framebuffer / virtio-gpu)
