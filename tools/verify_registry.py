#!/usr/bin/env python3
"""Verify a generated registry.json is well-formed and self-consistent.

Fails (exit 1) if the schema is wrong, a server is missing its OCI ref or sha256,
or an OCI ref does not encode the server's own name — the cheap guard that keeps a
declarative manager from resolving a service to the wrong binary.
"""
import sys, json, re

def main():
    path = sys.argv[1] if len(sys.argv) > 1 else "registry.json"
    reg = json.load(open(path))
    errs = []
    if reg.get("schema") != 1:
        errs.append(f"schema != 1 (got {reg.get('schema')})")
    servers = reg.get("servers")
    if not isinstance(servers, dict) or not servers:
        errs.append("no servers")
        servers = {}
    for name, e in servers.items():
        for k in ("oci", "sha256", "size"):
            if not e.get(k):
                errs.append(f"{name}: missing {k}")
        if e.get("sha256") and not re.fullmatch(r"[0-9a-f]{64}", e["sha256"]):
            errs.append(f"{name}: bad sha256")
        oci = e.get("oci", "")
        if name not in oci:
            errs.append(f"{name}: oci ref does not contain the name: {oci}")
        if not oci.startswith("ghcr.io/"):
            errs.append(f"{name}: oci ref not on ghcr.io: {oci}")
    if errs:
        print("REGISTRY INVALID:")
        for x in errs: print("  " + x)
        return 1
    print(f"REGISTRY OK: {len(servers)} servers, schema {reg['schema']}, tag {reg.get('tag')}")
    return 0

if __name__ == "__main__":
    sys.exit(main())
