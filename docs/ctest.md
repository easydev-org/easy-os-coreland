# coreland CTest regression suite

CTest is the single entry point that guards coreland against regressions.
It wraps the two existing suites so CI, developers and release checks all run
the same assertions:

```sh
cmake -S tests/ctest -B build/ctest
ctest --test-dir build/ctest --output-on-failure
```

`tests/ctest/CMakeLists.txt` registers:

| test | what it runs | pass marker | covers |
|---|---|---|---|
| `coreland_host` | `scripts/test.sh` | `SERVERS_TESTS_PASS` | host unit tests for the workspace libs/services (see `scripts/test.sh` for the current `-p` list); 3-arch bare-metal workspace builds; `easy-manifests --check` (`.easy_svc_meta` vs `service.ncl` requires/provides); every service ELF has a non-zero entry point (`easy_entry!`); manifest v3 rootfs record + disk blob layout |
| `coreland_qemu` | `tests/run_qemu.sh` | `QEMU_INTEGRATION_PASS` | real kernel + `init` + coreland services in QEMU/KVM: `CAPCHECK_OK` (startup page, timerd Call/Reply, displayd multi-frame arena for 1024x768x32, disk rootfs read through `imagefsd` -> `IF_STORE`), `BIGSVC_OK` (>2 MiB ELF loaded straight from the disk store), `MEMCHECK_OK` (issue #4: >8 startup caps, all granted untypeds usable, `memd` alloc/retype/free/stats/quota), `SAFECHECK_OK` (`#![deny(unsafe_code)]` service over `easyrt::safe` stage 2: typed + IDL-generated timerd clients, frame map/unmap, MMIO/DMA, ProcessBuilder, `easy-alloc` growing `Vec`/`BTreeMap` through `memd`) |

`coreland_qemu` is enabled automatically when `/dev/kvm` exists or
`KVM_HOST=kubectl:<ns>:<pod>` is set, and can be forced with
`-DCORELAND_ENABLE_QEMU=ON`. With `KVM_HOST`, set `EASY_KERNEL` to the kernel
repo root and export `KVM_HOST` in the environment before `ctest`.

## What regressions it catches

These are the concrete failures from issue #2 and the seL4 Page_Table
migration, now guarded:

* **missing `easy_entry!`** — `scripts/test.sh` checks every built ELF's entry
  point is not `0x0` (the original `imagefsd` linked at `0x0`).
* **`service.ncl` vs `.easy_svc_meta` cap mismatch** — `easy-manifests --check`
  compares the `requires` words derived from `service.ncl` against the ELF's
  embedded declaration and exits non-zero on any difference (e.g. a missing
  `interface kind_id = 15` for `IF_STORE`).
* **interface ordering (`stored` spawned last)** — `init` pre-creates every
  provider's endpoint before spawning, so `imagefsd` resolves `IF_STORE` and
  the `capcheck` probe reads `/hello.txt` from the disk rootfs blob via the
  store server at runtime.
* **displayd arena size** — the manifest geometry is 1024x768x32 (3 buffers =
  9 MiB) and `displayd/service.ncl` expands it into 5 x 2 MiB `alloc_frame`
  caps; `capcheck` verifies `OP_FRAME_COUNT == 5` and maps the last frame with
  `Page_Map`.
* **explicit PageTable objects** — every service maps Frames through
  `easy_svc::caps::frame_map`, which retypes PageTable objects on
  `FailedLookup`; the QEMU probe exercises this for displayd, imagefsd, stored
  and capcheck's own untyped-allocated Frame.
* **manifest v3 disk rootfs** — the host check asserts the `imagefsd` record
  has non-zero `rootfs_hash`/`rootfs_len` and that the rootfs bytes live in the
  disk content store (not in the ELF); the QEMU probe reads them back over IPC.

## Large-rootfs metadata regression (issue #3)

* `easy-svc` host test `content_store_caches_index_across_reads` asserts the
  parsed 256-entry content-store index is loaded once (16-block bulk read) and
  reused for subsequent `OP_GET`s, with cache invalidation on mutation.
* `imagefsd` host tests `blobfs_cached_index_lookup_is_constant_ipc` and
  `blobfs_cached_matches_uncached_and_respects_arena_size` assert the cached
  BlobFs entry/path/hash index answers lookups in constant metadata reads and
  matches the on-demand backend (a tiny arena degrades safely).
* `coreland_qemu` now builds a 2000-entry CUBEIMG1 rootfs; `capcheck` performs
  200 `stat`s through `imagefsd` -> `stored` and fails if they take more than
  10 seconds (currently ~20 ms, vs. minutes with the old linear scans).

## Dynamic memory manager regression (issue #4)

* `easy-svc` startup page now advertises every granted cap (`MAX_CAPS = 64`,
  `build()` rejects overflow instead of truncating); `startup_page_many_caps`
  asserts a 12-cap list round-trips and an overflow is rejected.
* `memd` is a coreland memory broker on `IF_MEMMGR (21)`: it owns a RAM
  untyped pool from the manifest (`{ kind = "untyped", bits = 24 }`), splits it
  into arena untypeds, carves power-of-two child untypeds on `OP_ALLOC`,
  transfers the child cap through the seL4 receive slot, recycles it on
  `OP_FREE`, and accounts per-client usage/quota (`OP_STATS` / `OP_SET_QUOTA`).
* `easy_svc::memmgr::MemClient` is the client API (`alloc_pages`,
  `free_bits`, `stats`, `set_quota_pages`).
* `tests/memcheck` declares 10 requirements (6 RAM untypeds + 2 interfaces +
  own ep/reply), asserts `startup::cap_slot(8/9)` are untypeds, retypes from
  every granted untyped, allocates a 32 KiB child untyped from `memd`,
  retypes Frames from it, frees it, checks accounting, enforces a 64-page
  quota, and re-allocates 16 pages within quota.
* Kernel fix (easy-os-kernel `31f8cf1c`): a child untyped carved at offset 0
  of its parent shared the parent's base and shrank the global untyped
  extent, so the parent's next retype silently created zero caps. `ktest`
  covers `cap_untyped_child_small_offset0`, `cap_untyped_big_batch_two_caps_present`
  and `cap_untyped_overfull_not_enough_memory`.

## CI (issue #1)

`.github/workflows/regress.yml` has a `coreland-selftest` job (manual
`workflow_dispatch`) that checks out `easy-os-coreland` and `easy-os-kernel`
(`main`) side by side on a KVM-enabled runner and runs:

1. `scripts/test.sh` (host unit tests, 3-arch workspace builds, manifest checks);
2. `tests/run_qemu.sh` (real kernel + base services + probes, including the
   QMP `screendump` scanout check). The script waits for every probe verdict
   (`CAPCHECK_OK`/`SAFECHECK_OK`/`BIGSVC_OK`/`MEMCHECK_OK`/`RESILIENCE_OK`/
   `BIGPOOL_OK`/`DYNPROBE_OK`/`VFSPROBE_OK`/`DYNCHILD_STARTUP_OK`) before
   taking the screendump, so CI load cannot race the fixed timeout.

The workflow was reduced to this single verified job: the older `regress-*`
jobs referenced `tests/run_regress*.sh` and `tests/base_linux_*.sh` from a
previous repository layout and are not present here. Kernel aarch64/riscv64
DTB virtio scan coverage lives in `easy-os-kernel`'s ktest workflow
(`[mk-arm] virtio slots=32`, `[mk-rv] virtio slots=8`).

## Mechanism additions (issue #1)

* **netd policy boundary** — `easy_svc::net::NetPolicyClient` over a
  badged admin endpoint cap configures per-client-badge ACL (connect/listen
  rules) and a concurrent-socket quota; `netd` enforces them (`EACCES` for
  ACL denials, `ENOSPC` for quota) and exposes `OP_POLICY_GET` stats.
  Default policy (no entry) is allow-all. Host tests live in
  `netstack/src/policy.rs`; QEMU `dynprobe` exercises ACL + quota + clear.
* **platformd IRQ handling** — `dynprobe` binds the IRQHandler returned by
  `platformd OP_IRQ_ISSUE` to a fresh Notification, calls `IRQHandler_Ack` and
  `IRQHandler_Clear` (seL4 IRQHandler API via `easyrt::safe::IrqHandler`), and
  verifies the notification signals, proving the transferred cap is a usable
  seL4 IRQHandler rather than a slot number.
* **displayd multi-head** — `Display::with_heads(w, h, bpp, heads)` and the
  `OP_ACQUIRE_HEAD`/`OP_PRESENT_HEAD`/`OP_PRESENTED_HEAD`/`OP_HEAD_COUNT`
  opcodes (`DISPLAY_HEADS` env); `DisplayClient` has matching head methods.
  Host tests in `displayd/src/tests_host.rs` cover two heads with independent
  pools, presentation and damage.
* **vfsd overlay limits + dump (issue #16)** — `MAX_ENTRIES = 1024`,
  per-entry path/data free-lists (unlink/rename/overwrite reclaim both),
  `vfsd` path storage 2 MiB and 4 x 2 MiB arena Frames (`service.ncl`), and
  `FsSession OP_DUMP_OVERLAY (0x60)` + `FsClient::dump_overlay` exporting the
  overlay as `CUBELAYER1` (whiteouts as `KIND_WHITEOUT`, empty data). Host
  tests cover 300-entry/18 KiB-path desktop-shaped workload, space reuse and
  dump round-trip; QEMU `vfsprobe` verifies the dump end-to-end.
* **vfsd large-I/O forwarding (issue #21)** — the `IpcLower` shared session
  frame is 2 MiB (`shm_bits = 21`), so a lower `OP_READ_AT` forwards a full
  client read per IPC (2 MiB - 256 B) instead of 3840-byte chunks; `SHM_VA` is
  mapped at a 2 MiB-aligned VA on all architectures.
* **vfsd symlink + dir rename (issue #22)** — `FsSession OP_SYMLINK (0x61)` +
  `FsClient::symlink` / `Lower::symlink` create overlay symlinks
  (`Overlay::symlink`, EEXIST/ENOENT/ENOTDIR semantics), and `Overlay::rename`
  supports directory renames (rewrites every overlay entry under the moved
  prefix, whiteouts a lower source dir). Host tests cover symlink
  create/readlink/stat/dump and dir rename; QEMU `vfsprobe` exercises
  `OP_SYMLINK` + `readlink` + `dump_overlay` end to end.
* **platformd PCI/ECAM (issue #17)** — `init` retypes the first 4 KiB ECAM
  config-space Frame (0xe000_0000, QEMU microvm `pcie=on`) from the ECAM
  device untyped before the virtio scan and grants it to `platformd`;
  `platformd` maps it at `ECAM_VA` and serves `OP_PCI_READ (6)` (config read
  1/2/4 bytes, alignment/range checked) and `OP_PCI_ENUM (7)` (vendor|device,
  ENOENT when absent); `PlatformClient::pci_read/pci_enum` + host tests in
  `platform/src/lib.rs`. QEMU `dynprobe` enumerates 00:00.0 (1b36:0008 host
  bridge), checks class 0x06 and rejects an unaligned read.
* **platformd service** — `platformd` exposes the virtio-mmio device inventory
  (`IF_PLATFORM = 22`, `OP_DEVICE_BY_ID` returns the MMIO Frame cap, `OP_IRQ_ISSUE`
  issues an IRQHandler via the root task's `IF_INIT_CTL OP_IRQ_ISSUE`); every
  virtio driver and `stored` obtain their MMIO frame from `platformd` at startup
  instead of `init` wiring `VirtioDevice` caps. Host tests live in
  `platform/src/lib.rs`, `easy-svc/src/platform.rs` and `easy-svc/src/initctl.rs`.
  DTB scan verification: kernel `ktest` on aarch64 reports `[mk-arm] virtio
  slots=32` (506 passed), on riscv64 `[mk-rv] virtio slots=8` (501 passed).

## 3D GL (virgl) smoke

`tests/gpu_gl_smoke.sh` runs the minimal `tests/qemu_gl.ncl` system on QEMU
q35 with `-device virtio-gpu-gl-pci -display egl-headless,gl=on` (host GL via
virglrenderer, KVM required). `gpuprobe` checks that `virtio-gpud` negotiated
`VIRTIO_GPU_F_VIRGL`, that the virgl capset is advertised, creates a virgl
context + 32x32 RGBA 3D render-target resource, submits a virgl command stream
(surface/blend/DSA/rasterizer/framebuffer/viewport/scissor/CLEAR) with
`SUBMIT_3D`, reads the pixels back with `TRANSFER_FROM_HOST_3D` and verifies
the clear colour (64,127,191,255). Pass marker: `GPU_GL_SMOKE_PASS`.

## Vulkan (Venus) smoke

`tests/gpu_venus_smoke.sh` runs the minimal `tests/qemu_venus.ncl` system on
QEMU q35 with `-device virtio-gpu-gl-pci,venus=on,blob=on,hostmem=32768
-display egl-headless,gl=on` (host Vulkan via virglrenderer's render server,
KVM required). `venusprobe` checks `OP_CAPS` (VIRGL + BLOB + CONTEXT_INIT +
hostmem BAR mapped), the Venus capset id 4, `CTX_CREATE(context_init=VENUS)`,
creates a HOST3D mappable blob and maps it into the hostmem BAR4, submits a
Venus stream (`vkEnumerateInstanceVersion`, `vkCreateInstance`,
`vkEnumeratePhysicalDevices`) wrapped in `vkSetReplyCommandStreamMESA` +
`vkExecuteCommandStreamsMESA`, and reads the host replies back through the
BAR4 mapping (Vulkan >= 1.1, VK_SUCCESS, >= 1 physical device). Pass marker:
`GPU_VENUS_SMOKE_PASS`.

### Zero-copy BAR blob access

`venusprobe` also exercises the zero-copy path: it asks `virtio-gpud` for the
hostmem BAR4 page cap (`OP_3D_BLOB_BAR` -> 8 pages + a 4 KiB Frame), maps the
BAR page into its own VSpace, and reads the Venus replies directly from the
mapped window (no `OP_3D_BLOB_READ` copy); the copy path is still checked to
return the same bytes.
