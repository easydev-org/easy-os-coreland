# easy-os-coreland — ring-4 coreland for easyos

`easy-os-coreland` is the mechanism layer between the kernel (ring 0) and
userland (ring 5). It replaces the retired `easy-os-servers` repository.
Branch: `main`.

```
ring 0   kernel (easy-os-kernel)            seL4 mechanisms only
ring 4   coreland (this repo)               init, drivers, store/fs, netd,
                                            displayd, timer/console/nameserver
ring 5   userland                           ABI servers (linuxserver/darwinserver/
                                            andrulator), compositors/WM, zone
                                            managers, easy-os-zone/orchestration
         application                        browsers, native apps, guest apps
```

## What lives here

| crate | kind | role |
|---|---|---|
| `easy-svc` | lib | shared service framework: capability slots/object creation, receive-slot IPC helpers, `Session`/`Server` loop + reply envelope, startup page, `FsSession` protocol, TCP terminal protocol (`easy_svc::net`), manifest format, `ServiceDecl`/`service.ncl` contract |
| `easy-virtio` | lib | easyos `HalTable` glue for the external `virtio-core` crate (`easy-vm-virtio`) |
| `easy-manifests` | host tool | Nickel `service.ncl` + ELF `.easy_svc_meta` → `EASYSVM2` manifest + three-region A/B virtio-blk boot disk |
| `init` | root task | the single root task: parses `EASYSVM2`, creates child VSpaces/CNodes/TCBs/SCs, maps images + startup pages, grants caps, spawns services |
| `virtio-blk/net/gpu/input/rng/serial/balloon` | drivers | virtio-mmio device servers on `virtio-core`; each declares its virtio DeviceID; **only these hold device untyped Frames and DMA** (no scsi/p9/vsock/snd servers exist) |
| `stored` | server | persistent content-addressed store + A/B generation manager (`IF_STORE`) over a boot-disk Frame |
| `imagefsd`, `minixfsd`, `sqfsd` | servers | filesystem backends (`FsSession`, `IF_FS_OPEN`) |
| `vfsd` | server | writable copy-on-write overlay over a lower fs server |
| `netd` | server | TCP/IP stack over `virtio-netd` (smoltcp); no device access; bulk data via client Frame caps |
| `displayd` | server | framebuffer arena / buffer lifecycle / damage mechanism (`IF_DISPLAY_MGR`); `OP_GET_FRAME` hands clients the arena Frame cap; no window policy |
| `consoled`, `timerd`, `named` | servers | base mechanisms |
| `platformd` | server | platform mechanism service (`IF_PLATFORM`): virtio-mmio/PCI inventory, IRQ issue, ACPI, DMA-domain broker (`OP_DOMAIN_*`) |
| `memd` | server | memory manager (`IF_MEMMGR`): arena carving, quota, leases; backs `easy-alloc` heap growth |
| `zoned`, `zonepolicyd` | servers | zone manager (spawn/kill, edges, domain bind/destroy) and resident zone-policy reconcile daemon |
| `unixd` | server | AF_UNIX socketpair + SCM_RIGHTS server |
| `vmmd` | server | VM/VCPU broker (`IF_VMM`): x86 VMX and aarch64 EL2 guest runs, EPT/stage-2 roots |
| `audiod` | server | audio sink server (virtio-snd device on `virtio-core`) |
| `stdcompat`, `easy-alloc`, `easy-abirt`, `easy-manifests` | libs/tools | no_std std-style layer, allocator, ABI-neutral lator runtime, host Nickel manifest tool |

## Coreland boundary rules

1. **Only coreland holds hardware**: device untypeds, DMA Frames, the boot disk
   Frame, and the root `init` capability. Drivers stay in coreland while they
   need raw MMIO/DMA; a driver may move to userland only under an IOMMU that
   restricts its DMA, not by convention.
2. **Userland gets only declared endpoints and protocol-delivered Frames**:
   `IF_*` interface capabilities, `displayd::OP_GET_FRAME`, FsSession/net TCP
   data Frame caps. It never gets device memory or `AllocFrame`-class raw
   memory.
3. **Mechanism only**: ACL/publish/quota policy (network), window/compositor
   policy (display), zone/compat/orchestration policy and ABI servers live in
   userland. Coreland does not encode them.
4. **Kernel stays seL4**: no easyos extension syscalls/objects are added for
   server convenience; capability transfer follows seL4 receive-slot semantics
   (`easy_svc::ipc::RECV_SLOT = 128`).

## Build / test

```sh
export PATH="$HOME/.cargo/bin:$PATH"
bash scripts/test.sh          # host unit tests + 3 bare-metal targets + manifest tool
cmake -S tests/ctest -B build/ctest && ctest --test-dir build/ctest --output-on-failure
```

`tests/ctest` registers `coreland_host` (`scripts/test.sh`) and `coreland_qemu`
(`tests/run_qemu.sh`, KVM) — see `docs/ctest.md`.

## Dynamic memory (`memd`, issue #4)

seL4 only allocates objects from `Untyped_Retype` sources, so a service cannot
grow past the RAM untypeds its parent carved at spawn time. coreland now has:

* **`init` startup page**: every granted capability is listed (up to
  `startup::MAX_CAPS = 64`), no 8-cap truncation; `easy_svc::caps::untyped_list()`
  enumerates all RAM untypeds granted to a service (BootInfo + startup page).
* **`memd` service** (`IF_MEMMGR = 21`): owns a large RAM untyped pool from
  the manifest, splits it into arenas, and brokers power-of-two child untyped
  caps to clients through the seL4 receive slot. Protocol: `OP_ALLOC(1)`,
  `OP_FREE(2)`, `OP_STATS(3)`, `OP_SET_QUOTA(4)` (admin-only quota, 0 =
  unlimited). Client API: `easy_svc::memmgr::MemClient`.
* **`tests/memcheck`**: QEMU regression for >8 startup caps, all granted
  untypeds, and the full `memd` alloc/retype/free/stats/quota cycle.

## Fault supervision, restart and `IF_INIT_CTL` (issue #1)

* **Per-service object arena**: each service gets one child RAM untyped
  (16..128 MiB, sized from its declared `alloc_frame`/`untyped` caps and image
  frames). Every service object (VSpace, root CNode, image/stack/arena Frames,
  TCB, SchedContext, PageTables, declared child untypeds) is carved from that
  arena, so `CNode_Revoke` on the arena reclaims the whole service atomically.
  Permanent caps (request endpoint, Reply object, interface endpoints, badged
  fault-endpoint cap, device untypeds, persistent clean image Frames) live
  outside the arena and survive restarts.
* **Fault supervision**: every service TCB is configured with an init fault
  endpoint (`TCB_SetSchedParams` fault cap, badged `service_index + 1`). Init
  blocks on the shared fault/control endpoint; a fault message triggers the
  manifest restart policy (`on_fault` / `always`): reclaim the arena and
  respawn the service from its cached clean image frames with
  `SVC_RESTART=<n>` in the startup env (`never` leaves it stopped).
* **`IF_INIT_CTL` (`easy-svc::initctl`, kind 12)**: init's control endpoint is
  an unbadged copy of the same endpoint (faults carry a non-zero badge, Calls
  badge 0; one blocking receive serves both). Ops: `OP_PING`, `OP_STAT`
  (service count + total restarts), `OP_SERVICE_INFO` (restart count + policy),
  `OP_SERVICE_NAME`, `OP_RESTART` (reclaim + respawn a service on demand).
  Manifest validation accepts `IF_INIT_CTL` as root-provided.
* **QEMU regression**: `tests/resilience` first verifies the control endpoint
  calls, faults on purpose, and the restarted instance checks `SVC_RESTART=1`
  and the advanced restart counter before printing `RESILIENCE_OK`
  (`run_qemu.sh` requires `CAPCHECK_OK`, `BIGSVC_OK`, `MEMCHECK_OK`,
  `SAFECHECK_OK` and `RESILIENCE_OK`).

## Known remaining work

* `IF_ZONE_ADMIN` / dynamic zone create-destroy policy lives in userland zone
  managers (manifest fragments); init exposes only the mechanism endpoint above.
* Platform mechanism services (PCI/ECAM, IRQ/MSI routing, IOMMU/DMA, power/ACPI)
  are not split out yet; `init` currently scans device untypeds directly.
* aarch64/riscv64 DTB virtio scan needs on-hardware verification (the x86
  microvm path is the one exercised so far).
