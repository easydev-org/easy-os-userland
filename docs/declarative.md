# Declarative system configuration (manifest v3 + init + zones)

This page describes how easyos is configured as code: the **manifest** describes
the desired system, **init** converges the running system to it, and **zone
managers** converge each zone's private fragment independently. All of this is
ring-3 policy — the kernel knows nothing about manifests, services or zones.

## 1. Layers

```
global manifest (/etc/manifest, v3)              owned by init_rs
├── services (root zone): name, path, ifaces=, provides=, wants=, persist=
├── zones section: {name, cfg_path, manager}
│     └── zone fragment (/etc/zone-<name>.manifest)  owned by zonemgr_rs
│           └── services inside the zone
└── subzones (created at run time by a zone manager, OP_SUBZONE)
```

- `manifest` crate (`easy-os-userland/manifest`) is the shared parser/builder
  (`#![no_std]`, zero-copy, no allocation).
- `init_rs` parses the global manifest, spawns services, wires named sessions and
  supervises them.
- `zonemgr_rs` parses the zone fragment (delivered as a private `SharedRegion`
  cap named `zone-cfg`) and does the same for the zone's services.

## 2. Manifest v3 wire format

All words are little-endian u64; byte strings are padded to 8 bytes.

```
[magic = "EASYMFST" u64] [version = 3 u64] [n_services u64]
n_services × {
  [name_len][name]  (identity within a zone; MAX_NAME = 31)
  [zone_len][zone]  (v2+; empty = root zone; MAX_ZONE = 31)
  [path_len][path]  (VFS path of the image, or "" for inline ELF)
  [need u64]        (CapNeed bitmask convenience, usually 0)
  [flags u64]       (bit0 = persist)
  [n_ifaces u64] n_ifaces × { [name_len][name][arg u64] }
                    ← typed capability interfaces, BY NAME
  [n_provides u64] n_provides × { [len][name] }   (session names provided)
  [n_wants u64]    n_wants × { [len][name] }      (session names wanted; "zone::name" = explicit cross-zone edge)
  [elf_len u64][elf bytes]                        (absent/0 when path service)
}
[n_zones u64] n_zones × { [name][cfg_path][manager] }   (v3 only)
```

- Interfaces are **named** (`fs-open-send`, `net-session:9999`, `subzone-admin`,
  `zone-cfg-region`, `zone-admin`, …). Unknown names are a hard parse error, not
  a silent misroute. There is deliberately no integer "role".
- `mkmanifest.py` (kernel repo, `testprog/`) builds the wire format from CLI
  specs: `name=,zone=,path=,persist=,ifaces=,preset=,provides=,wants=` and
  `--zone name,cfg=/etc/foo.manifest,manager=zonemgr`.
- Wire compatibility is checked by the kernel-independent `manifest` crate tests
  and by `examples/parse_file.rs`.

## 3. Named sessions and routing

- A service lists `provides=echo` (it serves the session `echo`) and/or
  `wants=echo` (it needs a client cap to `echo`).
- `init` mints an endpoint pair per provided name and grants the consumer a SEND
  cap to the provider — keyed by **`(zone, name)`**.
- Identities are per zone: two zones may both provide `echo` without collision.
- Without a `zone::` prefix, a `want` resolves **only inside the consumer's own
  zone**. Cross-zone edges must be explicit: `wants=a::echo`.
- Unresolvable wants are left unwired and logged (`EF2F WANT_UNRESOLVED`).

## 4. Declarative convergence (`init_rs`)

`init_rs` is a desired-state reconciler:

- **Boot**: parse manifest → for each service `spawn_suspended` → grant exactly
  the declared interfaces (`wire_iface`) → `start_task`. Services never run
  before their caps are wired.
- **Reconcile loop** (each tick + on `RECONCILE`): diff the desired set
  `(zone, name)` against the running set:
  - not desired → `task_kill`;
  - desired but not running → spawn from VFS path, re-apply interfaces and named
    routing;
  - already running → untouched (no restart).
  It is idempotent and stops when a pass changes nothing.
- **Fault supervision**: init registers as supervisor of every service. A fault
  parks the task in `ST_FAULTED`; init kills it and reconcile respawns it.
  Restart-storm protection keyed by service name (5 restarts within 500 ticks)
  marks a service failed until a fresh generation.
- **Generations / switch / rollback**: the boot manifest is kept as generation 1.
  A control endpoint (`init-ctl`) accepts:
  - `RECONCILE (1001)` — re-read the live manifest region and converge;
  - `SWITCH (1002)` — copy a new manifest staged in the control SharedPage into
    the manifest region and converge;
  - `ROLLBACK (1003)` — restore generation 1 and converge;
  - `CREATE_ZONE (1004)` / `DESTROY_ZONE (1005)` — dynamic zones (see §5).
- **`switchctl` CLI**: an argv-driven front-end over `init-ctl` (argv comes
  from the startup page; the boot image can ship `/etc/switch.argv`):
  - `switchctl diff [PATH] [--root DIR] [--set SPEC]...` — parse the target
    manifest, diff it against the live generation (services added/removed/
    changed/same, zones added/removed/same), print `switchctl: + name` lines on
    the console and log a compact summary (`0xC5C0 | added<<16 | removed<<24 |
    changed<<32 | same<<40`);
  - `switchctl switch [PATH] [--root DIR] [--set SPEC]...` — validate the target
    manifest, stage it into the control page, send `SWITCH`; init validates the
    staged bytes (magic + full parse) before copying them into the live region
    and reconciling (bad stage => `EF09`, no partial apply);
  - `switchctl rollback` — `ROLLBACK` (restore generation 1);
  - `switchctl reconcile` — `RECONCILE` (re-read the live region).
  `PATH` is read from the fs session (`fs-open-send`, rooted at `--root` /
  `ZONE_FS_ROOT`); without `PATH` the target is the control page content.
  `--set` edits the target before diffing/switching: `add=<name>:<path>[/persist]`,
  `drop=<name>`, `zone=<name>:<cfg>:<mgr>`. With no argv at all (older boot
  images) `switchctl` falls back to the legacy SWITCH + ROLLBACK demo.
- **Security of the control plane**: `init-ctl` is only granted to services that
  declare `ifaces=zone-admin`.

## 5. Zones

A zone is a ring-3 policy boundary, not a kernel object:

- **capability isolation** — caps are minted only within the zone; there is no
  global pid namespace, only caps;
- **independent address space** — one VSpace per task;
- **independent supervisor subtree** — zone services are children of the zone
  manager; killing the manager kills the whole subtree (kernel recursive
  teardown), so a zone is reclaimed atomically.

### Zone manager (`zonemgr_rs`)

The manager holds only its private fragment region (`zone-cfg`) plus the caps
init granted it. It exposes:

- `zone-ctl` (to every service in the zone): `SPAWN(1010)` dynamic instance,
  `KILL(1011)`, `STATUS(1012)`, `DECLARE(1013)`.
- `zone-admin-ctl` (only to services declaring `ifaces=subzone-admin`):
  `RECONCILE`, `SET_QUOTA/QUOTA`, `UPDATE_FRAG/ROLLBACK_FRAG/GEN` (8-generation
  hot fragment update), `SUBZONE`, `SET_MEM_QUOTA/ALLOC_PAGES/FREE_PAGES/MEM_USED`,
  `SET_SC_QUOTA/ALLOC_SC/FREE_SC`, `SET_NET_QUOTA/NET_QUOTA`.
- Privileged ops on the plain endpoint are denied (`0x6396`).

Quotas enforced by the manager: dynamic-service count, memory pages (untyped
pool carved by the manager), CPU time (SchedContext budget/period bound to each
spawned task), concurrent outbound TCP sessions (ACL pushed to netstack).

### Two-layer zone networking (loopback + one published port)

A zone's services never learn an external port. Inside a zone every service
uses a private loopback address `127.<p>.<q>.<r>` derived from the zone badge
(`name_hash("/z/<zone>")`); several internal services may listen on the same
internal port (e.g. every zone's HTTP server listens on internal port 80 in
`zone_http8_regress`). Two interfaces drive it:

- `net-local:<port>` on a service: the manager registers `(label, port)` as a
  **loopback-only** allowance and forwards a badged `net-open-send` cap; the
  service reads `ZONE_LOCAL_PORT=<port>` from its startup env and calls
  `TcpSession::listen_local(port)` / `connect_local(port)`.
- `net-publish:<ext>:<local>` in the zone fragment: the single external port
  this zone publishes (fragment-level policy, applied by the manager to
  netstack; `arg = (ext << 16) | local`). netstack keeps the external listener
  at `<ext>` on the virtio-net interface and bridges it to `127.x.y.z:<local>`
  over an in-process loopback smoltcp interface. A `net-local` port without a
  matching `net-publish` is unreachable from outside.

The legacy `net-session:<port>` interface (service listens directly on the
external interface at `<port>`) remains supported for older fragments/tests.
`locver` verifies the model from inside a zone: env has only `ZONE_LOCAL_PORT`,
undeclared loopback ports are denied, internal loopback HTTP works, and the
internal-only port (9000) is unreachable externally.

### Subzones and dynamic zones

- A manager with admin authority may create a subzone (`OP_SUBZONE`): a child
  manager with the same isolation contract (private fragment, badged fs/net
  caps) and **none** of the parent's control caps.
- A service declaring `ifaces=zone-admin` may ask init to `CREATE_ZONE` (spawn a
  new manager for a supplied fragment in a SharedPage) or `DESTROY_ZONE` (kill
  the manager → subtree reclaimed). `zoneadm` exercises this.

### Isolation details

- **FS**: services receive a badged `fs-open-send` cap; the badge
  (`name_hash("/z/<zone>")`) is kernel-stamped and binds the session root. `..`
  and other-zone paths are refused.
- **Net**: no raw `net-device`; services get a badged `net-open-send` cap and an
  ACL entry `(zone_label, port)` in netstack. Unlisted ports are refused.
- **Capability hygiene**: forwarded zone caps are SEND-only (no GRANT) so a
  service cannot re-mint another zone's badge.

See `easy-os-servers/docs/zone.md` for the full zone contract and markers.

## 6. Relationship to the kernel

The kernel provides only mechanisms used by this layer: capability copy/derive/
revoke, `SharedRegion`/`Frame`/`VSpace` mapping, `TCB` spawn/kill/suspend/start,
fault delegation (`TCB_SET_SUPERVISOR` + Notification), `SchedContext`
configuration, and task-ownership checks. The earlier in-kernel declarative
topology prototype (`topology::apply` / `SYS_TOPO_APPLY`) was archived; the
declarative layer now lives entirely in ring 3, and the kernel ABI document
states that topology reconcile is a user-space library over the cap primitives.

## 7. Tests

- `zone_regress.sh` — zone isolation and explicit `zone::name` edges.
- `zone_sub_regress.sh` — per-zone manager, private fragment, dynamic spawn/kill,
  subzone, quotas, fragment hot update, fs/net isolation.
- `zone_dyn_regress.sh` — dynamic zone create/destroy via `zone-admin`.
- All three run on x86_64 KVM and (via `zone_regress_arch.sh`) aarch64/riscv64
  TCG in the servers `regress` workflow.
