# easy-os-coreland — ring-4 coreland for easyos

`easy-os-coreland` is the mechanism layer between the kernel (ring 0) and
userland (ring 5). It replaces the retired `easy-os-servers` repository.
Branch: `main`.

```
ring 0   kernel (easy-os-kernel)            seL4 mechanisms only
ring 4   coreland (this repo)               init, drivers, store/fs, netstack,
                                            displayd, timer/console/nameserver
ring 5   userland                           ABI servers (linuxserver/darwinserver/
                                            andrulator), compositors/WM, zone
                                            managers, cube/orchestration
         application                        browsers, native apps, guest apps
```

## What lives here

| crate | kind | role |
|---|---|---|
| `easy-svc` | lib | shared service framework: capability slots/object creation, receive-slot IPC helpers, `Session`/`Server` loop + reply envelope, startup page, `FsSession` protocol, TCP terminal protocol (`easy_svc::net`), manifest format, `ServiceDecl`/`service.ncl` contract |
| `easy-virtio` | lib | easyos `HalTable` glue for the external `virtio-core` crate (`easy-vm-virtio`) |
| `easy-manifests` | host tool | Nickel `service.ncl` + ELF `.easy_svc_meta` → `EASYSVM2` manifest + three-region A/B virtio-blk boot disk |
| `init` | root task | the single root task: parses `EASYSVM2`, creates child VSpaces/CNodes/TCBs/SCs, maps images + startup pages, grants caps, spawns services |
| `virtio-blk/net/gpu/input/rng/serial/scsi/p9/vsock/balloon/snd` | drivers | virtio-mmio device servers on `virtio-core`; each declares its virtio DeviceID; **only these hold device untyped Frames and DMA** |
| `store` | server | persistent content-addressed store + A/B generation manager (`IF_STORE`) over a boot-disk Frame |
| `fs-image`, `fs-minix`, `fs-sqfs` | servers | filesystem backends (`FsSession`, `IF_FS_OPEN`) |
| `vfsd` | server | writable copy-on-write overlay over a lower fs server |
| `netstack` | server | TCP/IP stack over `virtio-net` (smoltcp); no device access; bulk data via client Frame caps |
| `displayd` | server | framebuffer arena / buffer lifecycle / damage mechanism (`IF_DISPLAY_MGR`); `OP_GET_FRAME` hands clients the arena Frame cap; no window policy |
| `console`, `timer`, `nameserver` | servers | base mechanisms |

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

## Dynamic memory (`memmgr`, issue #4)

seL4 only allocates objects from `Untyped_Retype` sources, so a service cannot
grow past the RAM untypeds its parent carved at spawn time. coreland now has:

* **`init` startup page**: every granted capability is listed (up to
  `startup::MAX_CAPS = 64`), no 8-cap truncation; `easy_svc::caps::untyped_list()`
  enumerates all RAM untypeds granted to a service (BootInfo + startup page).
* **`memmgr` service** (`IF_MEMMGR = 21`): owns a large RAM untyped pool from
  the manifest, splits it into arenas, and brokers power-of-two child untyped
  caps to clients through the seL4 receive slot. Protocol: `OP_ALLOC(1)`,
  `OP_FREE(2)`, `OP_STATS(3)`, `OP_SET_QUOTA(4)` (admin-only quota, 0 =
  unlimited). Client API: `easy_svc::memmgr::MemClient`.
* **`tests/memcheck`**: QEMU regression for >8 startup caps, all granted
  untypeds, and the full `memmgr` alloc/retype/free/stats/quota cycle.

## Known remaining work

* `init` exposes no `IF_INIT_CTL` / `IF_ZONE_ADMIN` control endpoint yet
  (dynamic zones/manifest reconcile are pending).
* Platform mechanism services (PCI/ECAM, IRQ/MSI routing, IOMMU/DMA, power/ACPI)
  are not split out yet; `init` currently scans device untypeds directly.
* `store` maps a fixed 2 MiB boot-disk Frame; align with the declared
  `device_untyped` (virtio DeviceID 2) + a DMA arena Frame; `init` drives the
  same device directly to read the manifest/images before spawning `store`.
* aarch64/riscv64 DTB virtio scan needs on-hardware verification (the x86
  microvm path is the one exercised so far).
