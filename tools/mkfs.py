#!/usr/bin/env python3
"""mkfs.py — build an easyfs v2 disk image with PATH-addressed files.

easyfs v2 on-disk layout (backward compatible with v1):
  sector 0: superblock
    [0:8]    magic "EASYFS01"
    [8:16]   file count (u64 LE)
    [16:]    file table, 64-byte entries:
               name[48]            (a PATH, e.g. "/bin/hello"; NUL-padded)
               data_sector (u64)   @ +48
               length      (u64)   @ +56
  file data laid out from sector 1, ceil(len/512) sectors each.

NOTE on v1 compatibility: v1 used name[32] + data_sector@32 + length@40 with
64-byte entries. v2 widens the name to 48 bytes so paths like "/bin/hello" fit
with room; the reader (easyfs_rs v2) keys off a version byte. This tool writes
version 2. Files are addressed by PATH, so directories are implicit in the name
("/bin/x" and "/srv/y" live in one flat table; a real hierarchical VFS with
inode/dir objects is M1.5).

Usage:
  mkfs.py OUT.img FILE1[:/path/name] FILE2[:/path/name] ...
  # FILE with no :/name keeps its basename; ELF files are stripped unless
  # ENV EASY_KEEP_DEBUG=1 is set.

Design choice: the disk is addressed by the fs server which reads via the ring-3
blk driver, one 512B sector at a time. To keep boot images tiny we strip ELFs
(hello goes from ~738 KB to ~1.2 KB = 2 sectors).
"""
import os
import struct
import subprocess
import sys

SECTOR = 512
MAGIC = b"EASYFS02"        # v2 magic (v1 was EASYFS01)
NAME_FIELD = 48            # name[48] @ 0
DSEC_OFF = 48              # data_sector (u64) @ 48
LEN_OFF = 56               # length (u64) @ 56
ENTRY = 64
MAX_FILES = 64             # entries may span multiple sectors; reader walks count


def strip_copy(path):
    """Return the bytes of a stripped copy of `path` (ELFs only)."""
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


def parse_spec(spec):
    """FILE[:/path/name] -> (path_on_disk, host_file)"""
    if ":" in spec and spec.split(":", 1)[1].startswith("/"):
        host, name = spec.split(":", 1)
        return name, host
    return "/" + os.path.basename(spec), spec


def main(argv):
    if len(argv) < 3:
        sys.stderr.write(__doc__)
        return 2
    out = argv[1]
    specs = argv[2:]

    entries = []  # (name, data_bytes)
    for spec in specs:
        name, host = parse_spec(spec)
        if not name.startswith("/"):
            name = "/" + name
        if name.encode()[:NAME_FIELD - 1].count(b"\x00"):
            sys.stderr.write(f"name too long: {name}\n")
            return 2
        data = strip_copy(host) if not os.environ.get("EASY_KEEP_DEBUG") else open(host, "rb").read()
        entries.append((name, data))

    if len(entries) > MAX_FILES:
        sys.stderr.write(f"too many files ({len(entries)} > {MAX_FILES})\n")
        return 2

    # Superblock sector 0: header + table (table may span sectors if >8 entries).
    img = bytearray(SECTOR)
    img[0:8] = MAGIC
    struct.pack_into("<Q", img, 8, len(entries))

    cursector = 1
    # First, place data so we know each data_sector; then write the table.
    data_blobs = []
    for name, data in entries:
        nsec = (len(data) + SECTOR - 1) // SECTOR
        data_blobs.append((cursector, data, nsec))
        cursector += nsec

    total = cursector * SECTOR
    img.extend(b"\x00" * (total - len(img)))

    # Table starts at offset 16; write entries (spanning sectors as needed).
    for i, ((name, _data), (dsec, data, _nsec)) in enumerate(zip(entries, data_blobs)):
        off = 16 + i * ENTRY
        if off + ENTRY > len(img):
            img.extend(b"\x00" * (off + ENTRY - len(img)))
        nb = name.encode()[:NAME_FIELD]
        img[off:off + len(nb)] = nb
        struct.pack_into("<Q", img, off + DSEC_OFF, dsec)
        struct.pack_into("<Q", img, off + LEN_OFF, len(data))
        # data
        doff = dsec * SECTOR
        img[doff:doff + len(data)] = data

    with open(out, "wb") as f:
        f.write(img)

    # Report
    print(f"wrote {out}: {len(entries)} files, {len(img)} bytes ({len(img)//SECTOR} sectors)")
    for (name, _d), (dsec, data, nsec) in zip(entries, data_blobs):
        print(f"  {name:24s} {len(data):8d} bytes  sect {dsec}..{dsec+nsec-1}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
