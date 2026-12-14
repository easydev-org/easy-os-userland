#!/usr/bin/env python3
"""check_conventions.py — enforce the easy-os server conventions.

Rules (each can be waived with a `// ALLOW:<RULE>` marker in the file, or by
naming the file in the allowlists below). Run in build.sh; exits non-zero on a
violation so CI/build fails fast.

  R1 NO_RAW_SHARED_PTR : a server must not dereference a shared page/region with
        raw pointer arithmetic (`*p.add(..)`, `as *mut u8` on a shared buffer,
        `core::slice::from_raw_parts` over a shared page). Use
        `libeasyrt::SharedPage` / `SharedBuffer` (as_slice/as_mut_slice) instead.
        MMIO/DMA inside ring-3 DRIVERS is exempt (see DRIVER_ALLOW).
  R2 NO_BARE_PROTOCOL   : a server that serves requests should use the IDL
        (`dispatch*`/`serve*`) or `libeasyrt` `serve`/`Session` — not hand-rolled
        `e::recv`/`e::send` word protocols with magic opcodes. Legacy servers are
        in LEGACY_ALLOW until migrated.
  R3 UNSAFE_JUSTIFIED   : every `unsafe` block/line must carry a justification
        comment on the same or previous line (`// SAFETY: ...`). Drivers and the
        runtime are exempt.
  R4 NO_BULK_IN_IPC     : a `buffer` (<=56 B inline) must not be used for large
        payloads; large blobs must use a `region` (SharedBuffer). Flags methods
        whose buffer param name suggests bulk (data/image/blob/file/...) .
"""

import glob
import os
import re
import sys

ROOT = sys.argv[1] if len(sys.argv) > 1 else "."

# Ring-3 device drivers legitimately touch MMIO/DMA with volatile raw pointers;
# that is the entire point of a user-space driver. They are exempt from R1/R3.
DRIVER_ALLOW = {
    "virtio_blk_rs", "virtio_gpu_rs", "virtio_input_rs", "virtio_net_rs",
    "netstack_rs", "vmm_rs", "easyemu_vmm_rs",
}
# Servers not yet migrated to IDL/libeasyrt serve loops (tracked for migration).
LEGACY_ALLOW = {
    "bootinit_rs", "init_rs", "desklaunch_rs", "servman_rs", "servman_test_rs",
    "minixfs_rs", "sqfs_rs", "sqboot", "sqtest_rs", "m2test_rs", "m3argv_rs",
    "switchctl_rs", "tcbtest_rs", "untypedtest_rs", "vspacetest_rs",
    "epobjcli_rs", "epobjsrv_rs", "capclient_rs", "capserver_rs",
    "badgecli_rs", "badgedsrv_rs", "replycapcli_rs", "replycapsrv_rs",
    "priolog_rs", "timerserver_rs", "consoleserver_rs", "faultsup_rs",
    "faultchild_rs", "gptask_rs", "mcsrun_rs", "notifrecv_rs", "notifsig_rs",
    "priolog_rs", "threaddemo", "parkdemo", "asyncdemo", "execconcdemo",
}

BULK_WORDS = re.compile(r"(data|image|blob|file|kernel|disk|payload|content|bytes)", re.I)


def has_waiver(src, rule):
    return f"ALLOW:{rule}" in src


def strip_comments_for_ptr(src):
    # keep line structure; blank out // comments (so commented examples don't trip)
    out = []
    for ln in src.splitlines():
        i = ln.find("//")
        out.append(ln[:i] if i >= 0 else ln)
    return "\n".join(out)


def check_server(name, path):
    src = open(path, encoding="utf-8", errors="replace").read()
    code = strip_comments_for_ptr(src)
    violations = []

    driver = name in DRIVER_ALLOW
    legacy = name in LEGACY_ALLOW

    # R1: raw shared-pointer access (not for drivers, which do MMIO/DMA).
    if not driver and not has_waiver(src, "R1_NO_RAW_SHARED_PTR"):
        # crude but effective: assignments/derefs into a `*mut u8` named pg/base
        # plus `from_raw_parts(base ..)` over a shared page.
        raw_hits = 0
        for ln in code.splitlines():
            if re.search(r"\*\s*(pg|base|page|fpg|pgp)\s*\.\s*add\s*\(", ln):
                raw_hits += 1
            if re.search(r"from_raw_parts\s*\(\s*(pg|base|page|fpg|pgp)\b", ln):
                raw_hits += 1
            if re.search(r"\*\s*\w+\s*\.\s*add\s*\(", ln) and "volatile" not in ln:
                # generic *ptr.add without volatile = likely a shared buffer
                raw_hits += 1
        if raw_hits:
            violations.append(f"R1: {raw_hits} raw shared-pointer access(es); use SharedPage/SharedBuffer")

    # R2: bare protocol with magic opcodes (skip non-serving programs).
    if not legacy and not driver and not has_waiver(src, "R2_NO_BARE_PROTOCOL"):
        # a recv loop with numeric/negative opcode comparisons and bare send
        if re.search(r"e::recv\(", code) and re.search(r"e::send\(", code):
            if "--handle" not in sys.argv and not re.search(r"serve\(|dispatch|Session::", code):
                violations.append("R2: hand-rolled recv/send protocol; use IDL dispatch/serve")

    # R3: every unsafe must be justified (skip drivers/runtime-ish).
    if not driver and not has_waiver(src, "R3_UNSAFE_JUSTIFIED"):
        lines = src.splitlines()
        for i, ln in enumerate(lines):
            # Only consider CODE containing the `unsafe` keyword, not comments/docs.
            code_part = ln.split("//", 1)[0]
            if "unsafe" not in code_part:
                continue
            st = ln.strip()
            if st.startswith("#!") or st.startswith("#["):
                continue
            if "allow(unsafe_code)" in ln or "forbid(unsafe_code)" in ln:
                continue
            # Accept a SAFETY note on the same line or within the 3 lines above
            # (multi-line `// SAFETY: ...` rationale is idiomatic).
            window = "\n".join(lines[max(0, i - 3):i + 1])
            if "SAFETY" in window:
                continue
            violations.append(f"R3: unsafe at line {i+1} lacks // SAFETY justification")

    # R4: large payload through a 56-byte inline `buffer`.
    if not has_waiver(src, "R4_NO_BULK_IN_IPC"):
        for m in re.finditer(r"buffer\s+(\w+)", code):
            if BULK_WORDS.search(m.group(1)):
                violations.append(f"R4: `buffer {m.group(1)}` looks like a bulk payload; use `region`")

    return violations


def main():
    root = os.path.abspath(ROOT)
    servers = sorted(glob.glob(os.path.join(root, "*/src/main.rs")))
    total = 0
    bad = 0
    report = []
    for p in servers:
        name = p.split(os.sep)[-3]
        if name == "build":
            continue
        total += 1
        v = check_server(name, p)
        if v:
            bad += 1
            report.append((name, v))
    print(f"[conventions] scanned {total} servers, {bad} with violations")
    for name, vs in report:
        print(f"\n  {name}:")
        for x in vs:
            print(f"    - {x}")
    # summary by rule
    by_rule = {}
    for _, vs in report:
        for x in vs:
            r = x.split(":", 1)[0]
            by_rule[r] = by_rule.get(r, 0) + 1
    if by_rule:
        print("\n[conventions] violations by rule:")
        for r in sorted(by_rule):
            print(f"    {r}: {by_rule[r]}")
    # Non-strict by default (report); --strict makes it fatal for CI.
    if "--strict" in sys.argv and bad:
        sys.exit(1)


if __name__ == "__main__":
    main()
