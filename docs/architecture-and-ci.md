# Architecture & CI (current state)

This page summarises how the system is wired today and how it is validated. It is
the "current state" companion to `writing-a-server.md` (day-1 guide) and the
kernel's `docs/KERNEL-ABI.md` (frozen syscall ABI).

## Repository split

| repo | role |
|---|---|
| `easy-os-kernel` | the microkernel: mechanisms only, no policy, no drivers. Self-contained product build (`./build.sh` → `build/kernel.elf`). |
| `easy-os-easyrt` | `easyrt`: the no_std userland runtime — typed syscalls, IPC, capabilities, `Server` trait, sessions, name resolution. |
| `easy-os-userland` | glue: `manifest` crate, `idl/` generator, `wayland/`, `tools/`, `docs/`, and `build.sh` (builds servers as `.elf`). |
| `easy-os-servers` | the servers/drivers/programs (one crate each) + the `tests/` QEMU suite. |

Cross-repo crate deps (`easyrt`, `manifest`, `stdcompat`, `wayland`, `smoltcp`,
`miniz`) are **git dependencies** in the workspace `Cargo.toml` — `cargo build`
fetches them; nothing is vendored and nothing is hand-cloned.

## The boot chain

```
bootloader/qemu ──PVH module (-initrd)──▶ kernel.elf (ring 0)
   kernel boots, sets up memory/IDT/paging, loads `init` from the PVH module
   init (ring 3) reads /etc/manifest, spawns services from the rootfs,
     wires their capabilities BY NAME, and supervises them (auto-restart on fault).
```

The product kernel embeds **no** user programs and **no** guest images — userland
arrives as a separate module. (The old in-kernel self-test cascade was removed.)

## Interfaces: named, order-independent

- **Manifest** (`manifest` crate, interface v0.1) declares each service with
  NAMED capability interfaces (`iface`, `preset`) and, for inter-service sessions,
  `provides`/`wants` session NAMES. `init` connects them by name — it never
  interprets a service's protocol (Genode `<provides>`/`<route>`).
- **Capabilities carry a name tag.** A service resolves an endpoint with
  `e::endpoint_named(b"fs-open")` (kernel `SYS_CAP_FIND_NAME`), never by table
  index. `SYS_CAP_COPY` **inherits** the source cap's name, so re-granting a named
  endpoint keeps it resolvable — "grant forgot to tag it" cannot happen.
- **IDL** (`idl/`) generates typed RPC; opcodes are the **stable hash of the
  method name**, so producer/consumer agree across builds independent of order.
  `idlgen.py --selftest` proves it.

## Liveness & fault supervision

- `call_checked(send_ep, reply_ep, word, ticks)` returns `CALL_PEER_DIED` /
  `CALL_TIMEOUT` instead of blocking forever when a server crashes or hangs.
- A crashed **client**'s session is reaped by `SessionTable::reap_dead`.
- `init` is the **fault supervisor**: a faulted service is killed and respawned
  (with restart-storm protection) — "crashed" becomes "restarted".

## What builds (crate inventory)

`easy-os-servers` is one cargo workspace. **Every crate except `easyemu_vmm_rs`
builds from a clean checkout** (the product build produces 30 programs):

- **Product servers/drivers**: `bootinit_rs`, `init_rs` (declarative spawn +
  supervision), `virtio_blk_rs`, `sqfs_rs` (read-only squashfs), `minixfs_rs`
  (read/write minix), `netstack_rs` (TCP client + ICMP), `switchctl_rs`.
- **Desktop chain (wired into boot via init + `/etc/manifest`)**: `virtio_gpu_rs`
  (virtio-gpu scanout driver), `virtio_input_rs` (virtio-input driver),
  `wayland_compositor_rs` (native Wayland compositor), `wayland_client_rs`
  (native Wayland client). init reads the manifest, loads them from the squashfs
  rootfs, and grants each exactly its preset's interfaces — every capability is
  tagged and resolved BY NAME, so grant order is irrelevant. There is no separate
  launcher: init IS the desktop bring-up (the old `desklaunch_rs` was an ordinal-
  wiring duplicate and was deleted).
- **Other feature programs (in the workspace)**: `vmm_rs` (userspace VMM),
  `sqboot`, `sqtest_rs`, `hello_rs`.
- **Test/demo harnesses** (driven by `tests/`): `fsver`, `minixver`, `idlver`,
  `sessionver`, `namever`, `livever`, `reapver`, `resolverver`, `routever`,
  `calc{server,client}_rs`, `skeletondemo`, `fsconcver`, `fsconcwver`, `tcpver`,
  `simplefetch`.
- **`easyemu_vmm_rs` is the ONE exclusion**: it links an external `easyemu_vmm`
  rlib that is not a git dependency, so it cannot build from a clean checkout.

The desktop chain IS wired into boot and verified: `tests/desktop_regress.sh`
boots bootinit -> init -> manifest with `virtio-gpu` + `virtio-keyboard` and
asserts the GPU scans out, the input driver comes up, the compositor composites a
client frame, and the GPU presents the signalled frame (DESKTOP_ALL_PASS). The VMM
chain remains a standalone feature program not part of the default manifest.

## Testing & CI

Local (requires KVM):

```sh
export EASY_KERNEL=/path/to/easy-os-kernel   # build/kernel.elf + testprog/mkmanifest.py
export EASY_USERLAND=$PWD                     # has build/, tools/mkcpio.py
cd build/deps/easy-os-servers && bash tests/run_regress.sh
```

GitHub Actions (manual trigger — Actions tab → *regress* → Run workflow):

1. **kernel** workflow (`easy-os-kernel`): build `kernel.elf`, publish to the
   rolling Release `kernel-latest` (public download URL) + upload artifact.
2. **regress** workflow (`easy-os-servers`): download the kernel from the public
   Release URL (plain `curl`, no third-party action), `cargo build` the workspace,
   require `/dev/kvm` (no TCG fallback), run the full suite, upload serial logs on
   failure.

The suite (14 tests) covers: fs read, minix read/write, IDL RPC, concurrent fs
(2 tests), net (TCP to a host echo), simplefetch (real example.org), per-client
sessions, named-service discovery, liveness (peer-death/timeout), crashed-client
reaping, service auto-restart, and named-session routing.
