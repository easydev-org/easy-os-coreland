# Zones (easy-os-userland#3)

A **zone** is an isolation boundary in ring 3. It is not a kernel object: the
kernel only provides capability tables, per-task address spaces and task
ownership checks. A zone is the combination of:

1. **Capability isolation** — caps are minted and granted only inside a zone.
   There is no global pid/namespace: an object is reachable only through a cap
   held by the task.
2. **An independent address space** — every task has its own page tables.
3. **An independent supervisor subtree** — a zone's services are children of its
   zone manager. Killing the manager kills the whole subtree (kernel
   `kill_task` recursive teardown), so a zone can be reclaimed atomically.

## Manifest (wire v2/v3)

- Each service record has a `zone` name (v2). Empty = root zone. Identity is
  `(zone, name)`, so two zones may declare services with the same name.
- v3 adds a top-level `zones` section: `{name, cfg_path, manager}`. `cfg_path`
  is the VFS path of the zone's private manifest fragment; `manager` is the
  logical name of the service that owns the zone.
- The zone manager service declares `ifaces=zone-cfg-region` in the global
  manifest. `init` loads the fragment from the VFS, copies it into a private
  `SharedRegion` (capability named `zone-cfg`, header `[u64 zone_name_len]
  [zone pad8][u64 frag_len][fragment]`) and grants it **only** to that manager.

## Named sessions

- A provider registers `(zone, provides-name)`.
- A consumer's `wants=name` resolves only to a provider in the **same** zone.
- A cross-zone edge is explicit: `wants=zone::name` resolves to the provider of
  `name` in `zone`. `init` wires the edge only because the manifest declared it.

## Zone manager (`zonemgr`, coreland crate)

`zonemgr` is the coreland implementation of the zone manager mechanism:
`easy-svc/src/zone.rs` holds the host-testable zone state (`ZoneMgr`: per-zone
dynamic-instance quota, pid ownership, fragment generation) and the wire op
codes; `zonemgr/` is the ring-3 service that delegates actual task creation to
`init`'s `IF_INIT_CTL` (`OP_SPAWN`/`OP_WAIT`/`OP_KILL`), so there is still
exactly one spawner. `tests/zoneprobe` is the QEMU regression (zone-ctl /
zone-admin-ctl PING, quota, spawn/kill, cross-zone kill denied, generation).

The manager reads its fragment, spawns/reconciles the zone's services and
supervises them (fault delegation). It exposes two endpoints:

| endpoint | ops | granted to |
|---|---|---|
| `zone-ctl` | `OP_SPAWN(1010)` `OP_KILL(1011)` `OP_STATUS(1012)` `OP_DECLARE(1013)` | every service in the zone |
| `zone-admin-ctl` | `OP_RECONCILE(1001)` `OP_SUBZONE(1014)` `OP_SET_QUOTA(1015)` `OP_QUOTA(1016)` `OP_UPDATE_FRAG(1017)` | only services whose fragment declares `ifaces=subzone-admin` |

Privileged ops on the plain endpoint are denied (`0x6396`) and return
`u64::MAX`.

- **Dynamic instances**: `OP_SPAWN` starts a service not declared in the
  fragment. A per-zone quota (`OP_SET_QUOTA`, 0 = unlimited, max `MAX_DYN`)
  limits how many dynamic instances may be alive; declared services are always
  allowed (the fragment is their authorization).
- **Subzones**: `OP_SUBZONE` spawns a child zone-manager with its own private
  fragment region (from `/etc/zone-sub.manifest`) and the manager's `fs-open`
  cap only. It cannot reach the parent zone's services.
- **Hot fragment update / rollback**: `OP_UPDATE_FRAG` takes a SharedPage cap
  `[u64 len][fragment]`, pushes a new fragment generation and converges
  immediately (removed services killed, added services spawned, named sessions
  re-routed). The manager keeps a ring of up to 8 generations; `OP_ROLLBACK_FRAG`
  steps back one generation (repeatable), `OP_GEN` returns the generation count.
- **Per-zone memory quota**: the manager is the zone's memory broker. It owns an
  untyped pool; `OP_SET_MEM_QUOTA`/`OP_MEM_QUOTA`/`OP_ALLOC_PAGES`/`OP_FREE_PAGES`/
  `OP_MEM_USED` let an admin cap and account the zone's page budget (requests over
  quota are refused, `0x639B`).
- **Zone-scoped nameserver**: every service in the zone gets SEND on the zone's
  private `zone-ns` endpoint (`NS_REGISTER`/`NS_RESOLVE`); names registered in a
  zone are invisible to other zones.
- **Per-zone resource isolation**: the manager forwards device/shared-buffer caps
  (`blk-data-rw`, `net-device`, `disk-region`, `guest-ram-region`) to a service
  only if the manager itself holds that cap (i.e. init/manifest authorized the
  zone). Otherwise the request is denied (`0x63DA`).

## Dynamic zones (init)

A service in the root zone declaring `ifaces=zone-admin` holds a SEND cap to
init's control endpoint and may send:

- `CREATE_ZONE(1004)` with a SharedPage cap `[u64 name_len][name pad8]
  [u64 frag_len][fragment]` — init spawns `/bin/zonemgr` with that fragment and
  returns the zone id.
- `DESTROY_ZONE(1005)` with the zone id in the high 32 bits — init kills the
  manager; the kernel subtree-kill reclaims the whole zone.

- **Per-zone scheduling-context (SC) quota**: the manager also brokers CPU time.
  `OP_SET_SC_QUOTA`/`OP_SC_QUOTA`/`OP_SC_USED`/`OP_ALLOC_SC`/`OP_FREE_SC`
  (admin only, 1025..1029) cap the total budget (ticks per 100-tick period)
  shared by the zone; `apply_sc_quota` binds each spawned service to a bounded
  budget via `set_sched_context(tid, budget, period)`. Over-quota allocation is
  refused (`0x639D`, marker `0x63BB`).
- **Zone argv/env startup channel**: when the manager spawns a declared service
  it also maps a startup page (`build_startup_page`), so the child sees
  `argv[0]="zone-svc"`, `argv[1]=<manifest name>` and `ZONE=1` through the
  normal `startup_argv`/`startup_env` API (marker `0x63BC`).

## Subzone inheritance (unified contract)

A subzone is created by the parent zone manager (`OP_SUBZONE`, admin-only) and
gets the SAME zone isolation authority as a top-level zone, never the parent's
control plane:

- its own private `zone-cfg` fragment region (`SharedRegion`, only it holds it);
- the shared `fs-open-send` (GRANT, unbadged — the manager loads its services
  from the shared root) so the subzone manager can badge copies with
  `name_hash("/z/sub")` for its own services;
- `net-open-send` (GRANT) + `net-policy-send` so it can open per-zone TCP
  sessions and register its own port ACL with netstack;
- **not** the parent's `zone-ctl` / `zone-ns` / `zone-admin-ctl` caps, so it
  cannot reach or control the parent zone's services or the root zone.

A service in a subzone therefore sees exactly the same contract as a top-level
zone service: badged `fs-open-send` rooted at `/z/sub`, badged `net-open-send`
with a per-zone port ACL, `ZONE=1` + `ZONE_FS_ROOT=/z/sub` in its startup env,
and no raw `net-device`. `zonever` asks its manager for `OP_SUBZONE` and the
subzone manager spawns `/bin/subver`, which asserts the full fs/net contract
(marker `0x63F0`, `sub_iso` in the zone tests).

## Capability hygiene

Crucial zone caps forwarded to a zone service are **SEND-only (no GRANT)**:
badged `fs-open-send`, badged `net-open-send`, `zone-ctl`, `zone-ns`, and
`zone-admin-ctl` (to services declaring `subzone-admin`). A service cannot
re-mint a cap with another zone's badge; only the zone manager (which holds the
unbadged cap with GRANT) can mint per-zone badged copies.

Declared, dynamic and respawned services all share the same startup contract
(`spawn_env`: argv=[zone-svc,<name>], env ZONE=1 / ZONE_FS_ROOT) and the same SC
quota binding.

## Portable regression suite

The full zone suite runs on all three architectures and is exercised by CI:
`zone_regress_arch.sh` (sourced by `run_regress_aarch64.sh` and
`run_regress_riscv.sh`) boots the real init + per-zone manager + dynamic
`zoneadm` under QEMU/TCG. `zoneadm` waits 5000 ticks before `DESTROY_ZONE` so
the TCG-based ARM/RISC-V runs have time to complete the zonever checks (x86 KVM
completes much faster).

## Tests

- `zone_regress.sh` — in-zone routing, isolation (blocked cross-zone want),
  explicit `zone::name` edge.
- `zone_sub_regress.sh` — per-zone manager, private fragment region, dynamic
  spawn/kill, admin-only subzone, quota, hot fragment update.
- `zone_dyn_regress.sh` — dynamic zone create/destroy via `zone-admin`.

## Per-zone filesystem isolation (seL4/Genode session-root model)

A zone does not receive the raw `fs-open` cap. The zone manager holds the
delegated `fs-open-send` cap and forwards it to a service only when the zone
fragment declares `ifaces=fs-open-send`, minted with a **badge**
(`CAP_COPY_NAMED` a3) whose value is `name_hash("/z/<zone>")` — the zone's
private root path. The fs servers (`sqfs_rs`, `minixfs_rs`) use the kernel
delivery badge as per-session policy state:

- On `OPEN`, `SessionSlot.label` captures the badge of the caller's
  open-endpoint cap (kernel-stamped; the client cannot forge it).
- `SOP_SET_ROOT` (0x50) binds the session to a directory path. The server
  accepts it only when `label != 0 && name_hash(path) == label`, resolves the
  path in the shared tree, and records `(session_id -> root inode)`.
- Every subsequent request (`SOP_SIZE/READ/WRITE/STAT`) resolves its path
  **relative to that root**; `..` is rejected, and an unbadged/legacy session
  only sees the global root.

Consequences:
- No separate slice server and no capacity partitioning: a zone sees a
  subdirectory view of the shared tree; capacity/quota is accounted separately.
- A zone cannot read outside its root: `..`, other-zone absolute paths, and
  global-root paths all return ERR_NOENT; asking for a different root through a
  zone-badged cap fails `SOP_SET_ROOT` (badge mismatch).
- The zone manager passes the root path in the startup env (`ZONE_FS_ROOT=...`)
  so a zone service can open its rooted session directly.

Tests assert marker `0x63BD` (`fs_ok`): inside read succeeds, traversal into
`/z/b` or `/top.txt` fails, and re-rooting to another zone's path is refused.

## Per-zone network isolation (netstack multi-session + per-zone ACL)

Zone services never receive the raw `net-device` (virtio-net MMIO) cap: holding
it would let a zone emit/read arbitrary frames and bypass all policy. Instead:

1. `init` mints two endpoints: `net-open-recv` (TCP session OPEN) and
   `net-policy-recv` (ACL registration).
2. The root-zone `netstack` service (manifest `preset=net`) receives RECV on
   both. It runs one smoltcp TCP socket per client session (up to
   `MAX_SESSIONS`) and serves each over its own session endpoint from
   `easyrt::SessionTable`.
3. A zone manager declares `ifaces=net-open-send,net-policy-send` in the global
   manifest, so it holds SEND on both endpoints. A zone service declares
   `ifaces=net-session:PORT` (arg = allowed remote port); the manager:
   - sends `[0x7501, zone_label, PORT]` on `net-policy-send` to register the
     ACL entry, where `zone_label = name_hash("/z/<zone>")` (the same badge as
     the fs root);
   - forwards a copy of `net-open-send`, tagged `net-open-send` and **badged
     with `zone_label`** (`cap_copy_named_badged`).
4. On session OPEN, netstack captures the caller's open-endpoint badge as the
   session label (`Request.label`). `SOP_CONNECT` and `SOP_LISTEN` are allowed
   only when `(label, port)` is in the ACL; other ports answer 0 and log
   `0x7502` (CONNECT_DENIED). The per-session ops are
   `SOP_CONNECT(0x7410), SOP_LISTEN(0x7411), SOP_STATE(0x7412), SOP_CLOSE(0x7413),
   SOP_WRITE(0x7414), SOP_READ(0x7415)`; the client side is `easyrt::TcpSession`.
5. The legacy shared `tcp-*` terminal stays for the root-zone net client
   (`tcpver`/`simplefetch`) and `base-linux`; zone isolation uses sessions.

Tests assert marker `0x63D5` (`net_ok`): with allow-list port 9999 a session
connects to 10.0.2.2:9999 and listens on 9999, while connect to 9999-1 and
listen on port 1 are refused, and the service must not hold `net-device`.
`zonever` only passes when both the fs and net isolation checks pass.

### Per-zone network quota

The manager also caps how many concurrent outbound TCP CONNECT sessions a zone
may hold (`OP_SET_NET_QUOTA=1030`, admin only; `OP_NET_QUOTA=1031`). Setting a
non-zero quota pushes `[0x7502, zone_label, quota]` to netstack's policy
endpoint; netstack refuses further CONNECTs for that label with `0x7505`
(`CONN_QUOTA_EXCEEDED`) until a session closes or the quota is lifted. Listen
sessions are not counted (they are governed by the port ACL). `zonever` asserts
marker `0x63D6`: quota=1 allows one connect, refuses a second concurrent
connect, and lifting the quota allows connecting again.
