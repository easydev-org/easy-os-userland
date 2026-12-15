#!/usr/bin/env python3
"""Generate the easyos server REGISTRY (a NixOS-style package index over OCI/GHCR).

For each built server ELF in `build/*.elf`, emit a registry entry describing how to
fetch and run it. The registry is the artifact a future declarative manager reads to
resolve a user's `services = ["fs", "net", "my-app"]` config into concrete binaries
pulled from GHCR — the "official registry" you asked for.

Output: registry.json, plus a summary table. The ELF itself is published as an OCI
artifact (see .github/workflows/publish.yml) at:
    ghcr.io/<org>/easyos-servers/<name>:<tag>

Entry schema (stable, additive):
    {
      "schema": 1,
      "servers": {
        "<name>": {
          "oci": "ghcr.io/org/easyos-servers/<name>:<tag>",
          "sha256": "<elf digest>",
          "size": <bytes>,
          "provides": ["..."],   # service-session names this server offers (optional)
          "wants": ["..."],      # service-session names it consumes (optional)
          "ifaces": ["..."]      # A-class platform interfaces it needs (optional)
        }, ...
      }
    }

Usage: gen_registry.py <build-dir> <tag> [--org ORG] [--provides name=a,b --wants name=c ...]
"""
import sys, os, json, hashlib, glob, argparse

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("builddir")
    ap.add_argument("tag")
    ap.add_argument("--org", default="easydev-org")
    ap.add_argument("--out", default="registry.json")
    # Simple metadata overrides on the CLI: --meta name:provides=a,b;wants=c
    ap.add_argument("--meta", action="append", default=[],
                    help="name:provides=a,b;wants=c;ifaces=x,y")
    args = ap.parse_args()

    meta = {}
    for m in args.meta:
        # "name:provides=a,b;wants=c"
        name, _, rest = m.partition(":")
        d = {}
        for part in rest.split(";"):
            if not part: continue
            k, _, v = part.partition("=")
            d[k] = [x for x in v.split(",") if x]
        meta[name] = d

    servers = {}
    for path in sorted(glob.glob(os.path.join(args.builddir, "*.elf"))):
        name = os.path.basename(path)[:-4]
        data = open(path, "rb").read()
        digest = hashlib.sha256(data).hexdigest()
        entry = {
            "oci": f"ghcr.io/{args.org}/easyos-servers/{name}:{args.tag}",
            "sha256": digest,
            "size": len(data),
        }
        if name in meta:
            for k in ("provides", "wants", "ifaces"):
                if k in meta[name]:
                    entry[k] = meta[name][k]
        servers[name] = entry

    reg = {"schema": 1, "tag": args.tag, "org": args.org, "servers": servers}
    with open(args.out, "w") as f:
        json.dump(reg, f, indent=2, sort_keys=True)

    print(f"wrote {args.out}: {len(servers)} servers @ tag {args.tag}")
    for name, e in sorted(servers.items()):
        extra = ""
        if "provides" in e: extra += f" provides={e['provides']}"
        if "wants" in e: extra += f" wants={e['wants']}"
        print(f"  {name:<18} {e['size']:>8}B  sha={e['sha256'][:12]}  {e['oci']}{extra}")

if __name__ == "__main__":
    main()
