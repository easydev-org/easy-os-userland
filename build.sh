#!/usr/bin/env bash
# easy-os-userland — pure build orchestrator (NO vendored library code; NO submodules).
#
# The actual user-space libraries and programs live in their own repos:
#   easydev-org/easy-os-libeasyrt   -> src/lib.rs        (the runtime syscall wrappers)
#   easydev-org/easy-os-stdcompat   -> src/lib.rs        (no_std tokio-compat layer)
#   easydev-org/easy-os-servers     -> <name>/src/main.rs (the servers/drivers/programs)
# This repo keeps only the glue: idl/, wayland/, manifest/, docs/ and this script.
#
# At build time we clone the three dependency repos into build/deps/ (gitignored,
# never committed — no code duplication) and build everything against them.
set -eu
export PATH=/root/.cargo/bin:$PATH
cd "$(dirname "$0")"

OUT=build
DEPS="$OUT/deps"
mkdir -p "$OUT" "$DEPS"

ORG="${EASY_ORG:-easydev-org}"
# Pin to main; override with EASY_REF_* for reproducibility if needed.
fetch_dep() {
  local name="$1" url="https://github.com/${ORG}/$1.git" dst="$DEPS/$1"
  if [ -d "$dst/.git" ]; then
    if [ "${EASY_NO_RESET:-0}" = "1" ]; then
      echo "[userland] keeping existing $name (EASY_NO_RESET=1)"
    else
      git -C "$dst" fetch -q origin 2>/dev/null || true
      git -C "$dst" reset -q --hard "${2:-origin/main}" 2>/dev/null || true
    fi
  else
    git clone -q --depth 1 "$url" "$dst" 2>/dev/null || { echo "[userland] ERROR cloning $url" >&2; exit 1; }
  fi
}
echo "[userland] fetching deps into $DEPS (no submodules, no vendored copies)"
fetch_dep easy-os-libeasyrt
fetch_dep easy-os-stdcompat
fetch_dep easy-os-servers

LIBRT="$DEPS/easy-os-libeasyrt"
STDC="$DEPS/easy-os-stdcompat"
SRV="$DEPS/easy-os-servers"

TARGET=x86_64-unknown-none
COMMON=(
  --edition 2021
  --target "$TARGET"
  -C panic=abort
  -C relocation-model=pic
  -C opt-level=2
  -C debuginfo=0
)

echo "[userland] generating RPC code from IDL"
mkdir -p "$SRV/build"
for idl in idl/*.idl; do
  [ -f "$idl" ] || continue
  base=$(basename "$idl" .idl)
  python3 idl/idlgen.py "$idl" "$SRV/build/${base}_rpc.rs"
done

echo "[userland] building libeasyrt rlib"
rustc "${COMMON[@]}" --crate-type=rlib --crate-name libeasyrt \
  -o "$OUT/libeasyrt.rlib" "$LIBRT/src/lib.rs"

echo "[userland] building stdcompat rlib (no_std tokio-compat layer)"
rustc "${COMMON[@]}" --crate-type=rlib --crate-name stdcompat \
  --extern libeasyrt="$OUT/libeasyrt.rlib" \
  -o "$OUT/libstdcompat.rlib" "$STDC/src/lib.rs"

echo "[userland] building manifest rlib (declarative config)"
rustc "${COMMON[@]}" --crate-type=rlib --crate-name manifest \
  -o "$OUT/libmanifest.rlib" manifest/src/lib.rs

echo "[userland] building wayland protocol rlib (no_std, host-testable)"
rustc "${COMMON[@]}" --crate-type=rlib --crate-name wayland \
  -o "$OUT/libwayland.rlib" wayland/src/lib.rs

# Build the vendored network library (smoltcp + deps) to rlibs for the no_std
# x86_64-unknown-none target. It is VENDORED (netlib/vendor) and built OFFLINE, so
# the build never needs the network. The kernel has zero net code; netstack_rs is a
# userspace TCP/IP service that links these rlibs.
NETLIB="$OUT/netlib"
if [ -d "netlib/vendor" ]; then
  echo "[userland] building vendored netlib (smoltcp) -> $NETLIB"
  ( cd netlib && CARGO_NET_OFFLINE=true cargo build --release --offline --target x86_64-unknown-none ) \
      >/dev/null 2>&1 || echo "[userland] WARN: netlib build failed (netstack_rs may not build)"
  rm -rf "$NETLIB"; mkdir -p "$NETLIB"
  find netlib/target/x86_64-unknown-none/release -name '*.rlib' -exec cp {} "$NETLIB/" \; 2>/dev/null || true
fi

# Build each program in the servers repo. Its sources use include!("../../build/x_rpc.rs"),
# and live at $SRV/<name>/src/main.rs, so RPC output goes to $SRV/build/.
for d in "$SRV"/*/; do
  [ -f "$d/src/main.rs" ] || continue
  name="$(basename "$d")"
  # easyemu_vmm_rs links an external libeasyemu_vmm rlib that build.sh does not
  # produce; skip it so the rest of the userland builds cleanly.
  if [ "$name" = "easyemu_vmm_rs" ]; then echo "[userland] skip $name (external rlib)"; continue; fi
  echo "[userland] building $name"
  EXTRA_NET=()
  if [ "$name" = "netstack_rs" ] && [ -d "$NETLIB" ]; then
    SMOLTCP_RLIB="$(ls "$NETLIB"/libsmoltcp-*.rlib 2>/dev/null | head -1)"
    if [ -n "$SMOLTCP_RLIB" ]; then
      EXTRA_NET=( -L "$NETLIB" --extern "smoltcp=$SMOLTCP_RLIB" )
    fi
  fi
  if [ "$name" = "sqfs_rs" ] && [ -d "$NETLIB" ]; then
    MINIZ_RLIB="$(ls "$NETLIB"/libminiz_oxide-*.rlib 2>/dev/null | head -1)"
    if [ -n "$MINIZ_RLIB" ]; then
      EXTRA_NET=( -L "$NETLIB" --extern "miniz_oxide=$MINIZ_RLIB" )
    fi
  fi
  rustc "${COMMON[@]}" --extern libeasyrt="$OUT/libeasyrt.rlib" \
    --extern wayland="$OUT/libwayland.rlib" \
    --extern manifest="$OUT/libmanifest.rlib" \
    --extern stdcompat="$OUT/libstdcompat.rlib" \
    "${EXTRA_NET[@]}" \
    -C link-arg=-nostdlib \
    -C link-arg=-static \
    -C link-arg=-no-pie \
    -C link-arg=--image-base=0x8000000000 \
    -C link-arg=--build-id=none \
    -o "$OUT/$name.elf" "$d/src/main.rs"
done
echo "[userland] done: $(ls "$OUT"/*.elf 2>/dev/null | wc -l) programs"
# Wrap each .elf as a linkable binary object (symbols _binary_build_<name>_elf_start/end).
# STRIP first: these are embedded as data in the kernel image, and the unstripped
# ELFs are ~700KB each almost entirely of debug sections (a stripped one is 1-7KB
# and loads identically — the ELF loader only needs program headers + LOAD data).
# Strip into a file literally named "<name>_elf" placed under build/, then wrap it
# with `ld -r -b binary` from within build/ so the produced symbols are exactly
# _binary_build_<name>_elf_start / _end (what the kernel + desktop reference).
SHIM="$(cd "$OUT" && pwd)/_shim"; rm -rf "$SHIM"; mkdir -p "$SHIM"
OUTABS="$(cd "$OUT" && pwd)"
for e in "$OUT"/*.elf; do
  [ -f "$e" ] || continue
  name="$(basename "$e" .elf)"
  strip -s -o "$SHIM/${name}_elf" "$e" 2>/dev/null || cp "$e" "$SHIM/${name}_elf"
  # Wrap from inside _shim so the symbol is _binary_<name>_elf_start/end.
  ( cd "$SHIM" && ld -r -b binary -o "${name}_elf.o" "${name}_elf" )
  # Move to OUT and rename symbols to the historical _binary_build_<name>_elf_*.
  mv "$SHIM/${name}_elf.o" "$OUTABS/${name}_elf.o"
  objcopy --redefine-sym "_binary_${name}_elf_start=_binary_build_${name}_elf_start" \
          --redefine-sym "_binary_${name}_elf_end=_binary_build_${name}_elf_end" \
          --redefine-sym "_binary_${name}_elf_size=_binary_build_${name}_elf_size" \
          "$OUTABS/${name}_elf.o" 2>/dev/null || true
done
rm -rf "$SHIM"
echo "[userland] wrapped $(ls "$OUT"/*_elf.o 2>/dev/null | wc -l) as .o"
