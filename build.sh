#!/usr/bin/env bash
# Build Rust user-space programs (no_std, x86_64-unknown-none) linking libeasyrt.
# Output: userland/build/<name>.elf  (ELF64 EXEC at 0x8000000000, entry _start)
set -eu
export PATH=/root/.cargo/bin:$PATH
cd "$(dirname "$0")"
OUT=build
mkdir -p "$OUT" servers/build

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
for idl in idl/*.idl; do
  [ -f "$idl" ] || continue
  base=$(basename "$idl" .idl)
  python3 idl/idlgen.py "$idl" "servers/build/${base}_rpc.rs"
done

echo "[userland] building libeasyrt rlib"
rustc "${COMMON[@]}" --crate-type=rlib --crate-name libeasyrt \
  -o "$OUT/libeasyrt.rlib" libeasyrt/src/lib.rs

echo "[userland] building manifest rlib (declarative config)"
rustc "${COMMON[@]}" --crate-type=rlib --crate-name manifest \
  -o "$OUT/libmanifest.rlib" manifest/src/lib.rs

echo "[userland] building stdcompat rlib (no_std tokio-compat layer)"
rustc "${COMMON[@]}" --crate-type=rlib --crate-name stdcompat \
  --extern libeasyrt="$OUT/libeasyrt.rlib" \
  -o "$OUT/libstdcompat.rlib" stdcompat/src/lib.rs

echo "[userland] building wayland protocol rlib (no_std, host-testable)"
rustc "${COMMON[@]}" --crate-type=rlib --crate-name wayland \
  -o "$OUT/libwayland.rlib" wayland/src/lib.rs

# Build each program in servers/<dir>/src/main.rs
for d in servers/*/; do
  [ -f "$d/src/main.rs" ] || continue
  name="$(basename "$d")"
  echo "[userland] building $name"
  rustc "${COMMON[@]}" --extern libeasyrt="$OUT/libeasyrt.rlib" \
    --extern wayland="$OUT/libwayland.rlib" \
    --extern manifest="$OUT/libmanifest.rlib" \
    --extern stdcompat="$OUT/libstdcompat.rlib" \
    -C link-arg=-nostdlib \
    -C link-arg=-static \
    -C link-arg=-no-pie \
    -C link-arg=--image-base=0x8000000000 \
    -C link-arg=--build-id=none \
    -o "$OUT/$name.elf" "$d/src/main.rs"
done
echo "[userland] done: $(ls "$OUT"/*.elf 2>/dev/null | wc -l) programs"
# Wrap each .elf as a linkable binary object (symbols _binary_build_<name>_elf_start/end)
for d in servers/*/; do
  [ -f "$d/src/main.rs" ] || continue
  name="$(basename "$d")"
  ld -r -b binary -o "$OUT/${name}_elf.o" "$OUT/$name.elf"
done
echo "[userland] wrapped $(ls "$OUT"/*_elf.o 2>/dev/null | wc -l) as .o"
