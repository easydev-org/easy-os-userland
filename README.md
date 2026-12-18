# easy-userland

User-space for the [easy-microkernel](https://github.com/easydev-org/easy-microkernel)
(**easyos**) — a capability-based microkernel with no POSIX and no libc. All
services here are ring-3 programs that hold only the capabilities they are
granted and communicate by IPC.

## Layout

```
easyrt/        no_std Rust user-space runtime (the only place `unsafe` lives):
                typed syscalls, IPC, cap passing, shared pages/regions, spawn.
servers/        capability-native servers (console, timer, calc, shm, caps, ...).
wayland/        a NATIVE Wayland implementation (no libwayland): wire codec,
                object model, core interface definitions. Host-testable.
compositor/     a software Wayland compositor server (ring 3) built on wayland/.
build.sh        builds every program to build/<name>.elf (x86_64-unknown-none).
```

## Why not libwayland?

libwayland depends on POSIX (unix sockets, SCM_RIGHTS fd passing, poll, malloc,
libc). easyos has none of those. The Wayland **wire protocol itself is tiny** —
messages are a stream of 32-bit words (`object_id`, `(size<<16)|opcode`, then
arguments) — and its object/opcode model maps naturally onto capabilities:
"pass a wl_buffer" becomes "transfer a shared-memory capability", which the
kernel already does natively and more safely than an fd. So we implement the
protocol directly rather than port libwayland.

See `wayland/README.md` for the protocol coverage and roadmap, and
`docs/wayland-design.md` for the architecture.

## Build

```
rustup target add x86_64-unknown-none
./build.sh            # -> build/*.elf
```

The `wayland` codec also builds and unit-tests on the host:

```
cd wayland && cargo test
```
## Capability model (no numeric IDs anywhere)

Every endpoint, page, region, device and notification is a **capability**
(object id + a name tag), resolved through the capability table. There are **no
numeric endpoint ids**. A service finds a boot-granted endpoint **by name**
(`e::endpoint_named(b"fs-open")`), not by an index; the kernel resolves it via the
cap's name tag (`SYS_CAP_FIND_NAME`). Re-granting a named cap keeps its name
(`SYS_CAP_COPY` inherits it), so a forgotten re-tag can never make an endpoint
unresolvable. See `docs/writing-a-server.md` §9 and the kernel `docs/KERNEL-ABI.md`
"Name-based capabilities".

## Interfaces & routing

- **Manifest** (`manifest` crate, wire format v3) declares services with NAMED
  capability interfaces (`iface` / `preset`), a `zone` name, and, for
  inter-service sessions, `provides` / `wants` **session names**. See
  `docs/declarative.md` for the manifest v3 format, init's reconcile loop /
  generations, and the zone contract. `init` wires them BY NAME — it never interprets a
  service's protocol (the Genode `<provides>`/`<route>` model). Any two
  components, built independently, interconnect by the shared name.
- **IDL** (`idl/`) generates typed RPC (structs, enums, codecs, dispatch) from a
  `.idl`; opcodes are the **stable hash of the method name** (not declaration
  order), so producer and consumer agree across builds. `idlgen.py --selftest`
  proves order-independence.

## Testing & CI

The full regression runs on GitHub Actions (KVM required, no TCG) — see
`docs/writing-a-server.md` §10. Locally:

```sh
export EASY_KERNEL=/path/to/easy-os-kernel   # has build/kernel.elf + testprog/mkmanifest.py
export EASY_USERLAND=$PWD                     # this repo
cd build/deps/easy-os-servers && bash tests/run_regress.sh
```

(The test scripts require `EASY_KERNEL`/`EASY_USERLAND`; there is no `/root`
default.)

## Kernel self-tests — removed

The kernel no longer carries an in-kernel self-test cascade or embedded
test/guest images; the product kernel embeds **no** user programs (init arrives
via `-initrd`). All validation is the userspace QEMU regressions above.
