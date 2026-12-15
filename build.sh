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
# Crates kept in-tree but EXCLUDED from the default workspace build (selftest /
# demo scaffolding). They are not compiled unless explicitly requested via
# EASY_SERVERS, so the product build never touches them.
SELFTEST_CRATES="hello_rs virtio_gpu_rs virtio_input_rs vmm_rs wayland_compositor_rs wayland_client_rs desklaunch_rs sqboot sqtest_rs"

# Servers are built via cargo (workspace at $SRV/Cargo.toml); target + codegen
# flags live in $SRV/.cargo/config.toml.

echo "[userland] generating RPC code from IDL"
mkdir -p "$SRV/build"
for idl in idl/*.idl; do
  [ -f "$idl" ] || continue
  base=$(basename "$idl" .idl)
  python3 idl/idlgen.py "$idl" "$SRV/build/${base}_rpc.rs"
done

# Enforce the server conventions (shared-buffer semantics, IDL usage, unsafe
# justification, no bulk-in-IPC). Non-fatal by default (prints a report); set
# EASY_STRICT_CONVENTIONS=1 to fail the build on any violation.
if [ -x python3 ] || command -v python3 >/dev/null 2>&1; then
  echo "[userland] checking server conventions"
  if [ "${EASY_STRICT_CONVENTIONS:-0}" = "1" ]; then
    python3 tools/check_conventions.py "$SRV" --strict || exit 1
  else
    python3 tools/check_conventions.py "$SRV" 2>/dev/null | tail -6
  fi
fi

# ---------------------------------------------------------------------------
# Build all servers with CARGO (each server is its own crate in the workspace at
# $SRV/Cargo.toml). All shared crates (libeasyrt, stdcompat, manifest, wayland,
# smoltcp, miniz_oxide) are pinned by GIT in the workspace's [workspace.dependencies]
# — no local relative paths, so the workspace builds from any checkout. A new
# server is just a new member crate, no edits here.
# Optional EASY_SERVERS="a b c" builds only those (cargo -p); EASY_SKIP="x y" skips.
# ---------------------------------------------------------------------------
echo "[userland] building servers via cargo (workspace at $SRV)"
export CARGO_NET_OFFLINE=true
PKGS=()
if [ -n "${EASY_SERVERS:-}" ]; then
  for n in $EASY_SERVERS; do PKGS+=( -p "$n" ); done
else
  PKGS=( --workspace )
fi
SERVE_BUILD_ARGS=( )
for n in ${EASY_SKIP:-}; do SERVE_BUILD_ARGS+=( --exclude "$n" ); done

# Fill the cargo registry/git cache once (git deps need a one-time fetch). Best
# effort: if offline already has the cache, this fails harmlessly and the
# subsequent --offline build uses the cache.
( cd "$SRV" && cargo fetch 2>/dev/null ) || echo "[userland] cargo fetch skipped (using cache/offline)"
( cd "$SRV" && CARGO_NET_OFFLINE=true cargo build --release --offline "${PKGS[@]}" "${SERVE_BUILD_ARGS[@]}" ) \
    2>&1 | grep -E "^(error|warning: unused|    Finished|   Compiling [a-z])" | tail -20 || true

# Copy each produced bin to $OUT/<name>.elf for the strip/embed step below.
BUILT=0; FAILED=""
RELBIN="$SRV/target/x86_64-unknown-none/release"
for d in "$SRV"/*/; do
  [ -f "$d/src/main.rs" ] || continue
  name="$(basename "$d")"
  [ "$name" = "easyemu_vmm_rs" ] && { echo "[userland] skip $name (external rlib, excluded)"; continue; }
  if [ -z "${EASY_SERVERS:-}" ] && [[ " $SELFTEST_CRATES " == *" $name "* ]]; then continue; fi
  if [ -n "${EASY_SERVERS:-}" ] && [[ " $EASY_SERVERS " != *" $name "* ]]; then continue; fi
  [[ " ${EASY_SKIP:-} " == *" $name "* ]] && continue
  if [ -x "$RELBIN/$name" ]; then
    cp "$RELBIN/$name" "$OUT/$name.elf"; BUILT=$((BUILT+1))
  else
    echo "[userland] WARN: $name not produced by cargo (build error?)" >&2; FAILED="$FAILED $name"
  fi
done
echo "[userland] done: $BUILT programs built${FAILED:+ (FAILED:$FAILED)}"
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
