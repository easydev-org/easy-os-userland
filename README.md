# easy-userland

User-space for the [easy-microkernel](https://github.com/easydev-org/easy-microkernel)
(**easyos**) — a capability-based microkernel with no POSIX and no libc. All
services here are ring-3 programs that hold only the capabilities they are
granted and communicate by IPC.

## Layout

```
libeasyrt/        no_std Rust user-space runtime (the only place `unsafe` lives):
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
