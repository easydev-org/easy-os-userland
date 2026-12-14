#!/usr/bin/env python3
"""mkfs.py — build an easyfs v3 disk image (multi-sector table + directories).

Layout:
  sectors 0..T: superblock + file table (spans as many sectors as needed)
    [0:8]   magic "EASYFS03"
    [8:16]  entry count (u64 LE)
    [16:]   entries, 64 bytes: name[48], data_sector(u64)@48, length(u64)@56
            (length bit63 = directory flag)
  file data from sector T+1.

Usage: mkfs.py OUT.img FILE[:/path] ... [DIR:/path/dir ...]
"""
import os
import struct
import subprocess
import sys

SECTOR = 512
MAGIC = b"EASYFS03"
NAME_FIELD = 48
DSEC_OFF = 48
LEN_OFF = 56
ENTRY = 64
TABLE_OFF = 16
DIR_BIT = 1 << 63


def strip_copy(path):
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
    if spec.startswith("DIR:"):
        rest = spec[4:]
        name = rest.split(":", 1)[1] if ":" in rest else (rest if rest.startswith("/") else "/" + rest)
        return True, name, None
    if ":" in spec and spec.split(":", 1)[1].startswith("/"):
        host, name = spec.split(":", 1)
        return False, name, host
    return False, "/" + os.path.basename(spec), spec


def main(argv):
    if len(argv) < 2:
        sys.stderr.write(__doc__)
        return 2
    out = argv[1]
    entries = []
    for spec in argv[2:]:
        is_dir, name, host = parse_spec(spec)
        if not name.startswith("/"):
            name = "/" + name
        if len(name.encode()) > NAME_FIELD - 1:
            sys.stderr.write(f"name too long: {name}\n"); return 2
        data = b"" if is_dir else (
            open(host, "rb").read() if os.environ.get("EASY_KEEP_DEBUG") else strip_copy(host))
        entries.append((name, data, is_dir))

    table_bytes = TABLE_OFF + len(entries) * ENTRY
    data_start = (table_bytes + SECTOR - 1) // SECTOR
    placements = []
    cur = data_start
    for name, data, is_dir in entries:
        placements.append((name, data, is_dir, cur))
        if not is_dir:
            cur += (len(data) + SECTOR - 1) // SECTOR
    # Reserve free sectors after the last file so the volume can grow: a new file
    # gets data_sector = high_water (the end of current data) on create, and its
    # WRITE lands in this reserve. Without it a freshly-built image is exactly
    # full and every create+write would run past the end of the block device.
    try:
        reserve = int(os.environ.get("EASY_RESERVE_SECTORS", "2048"))
    except ValueError:
        reserve = 2048
    total = max(cur, data_start) + max(0, reserve)

    img = bytearray(total * SECTOR)
    img[0:8] = MAGIC
    struct.pack_into("<Q", img, 8, len(placements))
    for i, (name, data, is_dir, dsec) in enumerate(placements):
        off = TABLE_OFF + i * ENTRY
        nb = name.encode()[:NAME_FIELD]
        img[off:off + len(nb)] = nb
        struct.pack_into("<Q", img, off + DSEC_OFF, dsec)
        struct.pack_into("<Q", img, off + LEN_OFF, (DIR_BIT if is_dir else len(data)))
        if not is_dir and data:
            img[dsec * SECTOR: dsec * SECTOR + len(data)] = data

    with open(out, "wb") as f:
        f.write(img)
    print(f"wrote {out}: {len(placements)} entries, {len(img)} bytes ({len(img)//SECTOR} sectors, data@ {data_start})")
    print(f"free: {max(0, reserve)} sectors ({max(0, reserve)*SECTOR} bytes) reserved for growth")
    for name, data, is_dir, dsec in placements:
        print(f"  {'dir' if is_dir else str(len(data))+':':>8} {name}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
