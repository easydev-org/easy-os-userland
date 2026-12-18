# Architecture & CI (current state)

This page summarises how the system is wired today and how it is validated. It is
the "current state" companion to `writing-a-server.md` (day-1 guide) and the
kernel's `docs/KERNEL-ABI.md` (ABI v2: 25 core syscalls + `INVOKE` capability invocations).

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
     wires their capabilities BY NAME, reconciles to the declared state, and
     supervises them (auto-restart on fault; generations + switch/rollback).
```

The product kernel embeds **no** user programs and **no** guest images — userland
arrives as a separate module. (The old in-kernel self-test cascade was removed.)

## Interfaces: named, order-independent

- **Manifest** (`manifest` crate, wire format v3) declares each service with
  NAMED capability interfaces (`iface`, `preset`), a `zone` name, and, for
  inter-service sessions, `provides`/`wants` session NAMES; v3 adds a top-level
  `zones` section. `init` connects them by name — it never interprets a service's
  protocol (Genode `<provides>`/`<route>`). See `docs/declarative.md` for the
  full manifest/init/zone contract and `build/deps/easy-os-servers/docs/zone.md`
  for the zone isolation details.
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

- **Product servers/drivers**: `bootinit_rs`, `init_rs` (declarative reconcile,
  supervision, generations/rollback), `zonemgr_rs` (per-zone manager),
  `virtio_blk_rs`, `sqfs_rs` (read-only squashfs), `minixfs_rs` (read/write
  minix), `netstack_rs` (TCP client + ICMP), `switchctl_rs`.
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

The suite (`--suite smoke` = 12 core tests; `full` = 27) covers: fs read, minix
read/write, IDL RPC, concurrent fs (read + write), net (TCP to a host echo),
simplefetch (real example.org), per-client sessions, named-service discovery,
liveness (peer-death/timeout), crashed-client reaping, service auto-restart,
named-session routing, the desktop chain (GPU/input/compositor/client), the
zone suite (`zone_regress`, `zone_sub_regress`, `zone_dyn_regress`: isolation,
per-zone manager, dynamic spawn, quotas, fragment update, fs/net isolation,
dynamic zones), the 8-zone HTTP boot test (`zone_http8_regress`: 8 zones + 1
subzone each serving their own HTML on port 8080..8087/8090), and the
declarative switch CLI (`switch_regress`, `switch_edit_regress`: diff/switch/
rollback, `--set` edits, init-validated staged manifests). The two concurrent-fs
tests are load-sensitive stress tests and get a single retry on a loaded runner.

### base-linux: running easyos natively on Linux (direction 2)

The same easyos programs — same source, same `easyrt` typed API — build and run
as **ordinary Linux processes**, with no hypervisor/QEMU. The seam is `easyrt`'s
single unsafe primitive (`sys::raw3`/`raw4`), whose body is cfg-switched by target:
`int $0x80` on the microkernel, a real `syscall` to a Linux-primitive dispatcher
on `x86_64-unknown-linux-gnu`. Endpoint/session → `AF_UNIX SOCK_SEQPACKET`,
shared page → `memfd`+`mmap`, notification → `eventfd`, capability → an fd,
`spawn` → `fork`+`execveat` of a memfd image (caps pinned to fixed fd ranges and
rebuilt by `adopt()`), name-based caps (`endpoint_named`) → an FNV name table.
Programs use `easyrt::easy_entry!(main)` (a no-op on the kernel) so one source
serves both worlds. Full design: `easy-os-easyrt/base-linux.md`.

Run it (no KVM needed):

```sh
cd build/deps/easy-os-easyrt   && bash tests/base_linux_regress.sh  # A1–A3: 6 datapath tests
cd build/deps/easy-os-servers  && bash tests/base_linux_a4.sh       # A4: the REAL calcserver, native
cd build/deps/easy-os-servers  && bash tests/base_linux_boot.sh     # A5: the REAL init + /etc/manifest, native
```

**A5 is the real system, not a component**: the launcher plays bootinit, spawns
the actual `init_rs` suspended, grants it the manifest region + fs-open/ctl caps,
releases it; init reads `/etc/manifest` (inline-ELF services, no block device),
spawns `echosrv` (provides=echo) + `echocli` (wants=echo) as separate processes,
routes the named session, and the client's call completes — `BASE_LINUX_BOOT_PASS`.

CI: the servers `regress` workflow has a second job, **base-linux**, that runs
BOTH `base_linux_a4.sh` (real calcserver) and `base_linux_boot.sh` (real
init+manifest boot) on the standard runner (no KVM/qemu). The `easy-os-easyrt`
repo also has its own `base-linux` workflow for the A1–A3 datapath tests.

Honest ceiling: base-linux has no kernel-enforced capabilities and cannot map
memory into another process's address space, so it is a **development / CI /
debug** platform, not a security boundary.
