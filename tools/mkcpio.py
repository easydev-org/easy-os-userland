#!/usr/bin/env python3
"""mkcpio.py — build a CPIO (newc) initramfs from FILE:DEST specs.

Standard Linux/seL4 initramfs format (kernel.org driver-api/early-userspace).
Records are flat and self-describing; no filesystem. The kernel's boot path walks
records to find /init; bootinit walks them to extract blk/fs/services.

Usage: mkcpio.py OUT.cpio FILE[:/path] ... [DIR:/path/dir ...]
"""
import os
import sys

SECTOR = 4  # newc aligns to 4 bytes

def align4(n):
    return (n + 3) & ~3

def parse_spec(spec):
    if spec.startswith("DIR:"):
        rest = spec[4:]
        name = rest.split(":", 1)[1] if ":" in rest else (rest if rest.startswith("/") else "/" + rest)
        return name, None, True
    if ":" in spec and spec.split(":", 1)[1].startswith("/"):
        host, name = spec.split(":", 1)
        return name, host, False
    return "/" + os.path.basename(spec), spec, False

def strip_copy(path):
    import subprocess
    out = path + ".stripped"
    try:
        subprocess.run(["strip", "-s", "-o", out, path], check=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        with open(out, "rb") as f:
            data = f.read()
        os.unlink(out)
        return data
    except Exception:
        with open(path, "rb") as f:
            return f.read()

def rec(name, data, mode, ino):
    nb = name.encode() + b"\0"
    hdr = "070701"
    fields = [ino & 0xffffffff, mode, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(nb), 0]
    for f in fields:
        hdr += "%08x" % (f & 0xffffffff)
    out = hdr.encode()
    # out already 110 bytes (6 + 13*8)
    out += nb
    out += b"\0" * (align4(len(out)) - len(out))
    out += data
    out += b"\0" * (align4(len(out)) - len(out))
    return out

def main(argv):
    if len(argv) < 2:
        sys.stderr.write(__doc__)
        return 2
    out_path = argv[1]
    img = bytearray()
    ino = 1
    # ensure /bin dir exists implicitly through DIR: specs
    for spec in argv[2:]:
        name, host, is_dir = parse_spec(spec)
        if not name.startswith("/"):
            name = "/" + name
        if is_dir:
            img += rec(name, b"", 0o40755, ino)
        else:
            data = strip_copy(host) if os.environ.get("EASY_KEEP_DEBUG") is None else open(host, "rb").read()
            img += rec(name, data, 0o100755, ino)
        ino += 1
    # trailer
    img += rec("TRAILER!!!", b"", 0, 0)
    with open(out_path, "wb") as f:
        f.write(img)
    print(f"wrote {out_path}: {len(img)} bytes, {ino} entries (cpio newc)")
    return 0

if __name__ == "__main__":
    sys.exit(main(sys.argv))
