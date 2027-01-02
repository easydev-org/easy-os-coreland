# Develop.md — easy-os-coreland developer guide

This document is for developers working on the `easy-os-coreland` repository
(and its sibling `easy-os-kernel`). It records the repository layout, goals,
current state, verification commands, completed work, open issues, and the
next concrete steps.

Last updated: 2027-01-02
Branch: `main`
HEAD: `2c8a9af` (`vmmd: assign EPT ASID before mapping frames`, release-candidate
hardening on top; see `CHANGELOG.md` for the v0.0.1 gate)

## 1. Repository overview

`easy-os-coreland` contains the ring-3 core services and the service manager
(`init`) that run on the seL4-aligned easyos microkernel (`easy-os-kernel`).
Design constraints:

- Align with seL4 semantics/ABI. Do **not** add easyos-private syscalls,
  object types, or capability extensions. Service-level protocols live in
  `easy-svc`, not in the kernel.
- No compromise fixes or structural deviations. Performance must not come
  from incomplete implementations or bugs.
- Only modify `easy-os-coreland` and `easy-os-kernel`. Do not modify
  `easy-os-zone` or `easy-os-userland`.
- Benchmark runs only on GitHub Actions (same-runner A/B for performance
  changes); local QEMU is for correctness regression.
- Commit identity: `easyos <easyos@localhost>`; push with
  `https_proxy=http://mihomo.infra.svc.cluster.local:7890`.
- After coreland changes run `scripts/test.sh` and the QEMU regression
  (`tests/run_qemu.sh` via `KVM_HOST`, or `tests/run_qemu_arch.sh
  aarch64|riscv64` for TCG). After kernel changes run the three-architecture
  ktest, `easyrt/tests/abi_check.py`, `testprog/idl_test/run.sh`, and
  `easyrt/tests/base_linux_regress.sh`.

### Key crates / files

| Path | Purpose |
|---|---|
| `easy-svc/` | Shared service framework: `session` (Server trait, Request/Reply), `ipc` (seL4 IPC, `RECV_SLOT = 128`), `caps` (slot allocator, `Untyped_Retype`, `frame_map` with explicit page tables), `startup` (startup page `EASYSVC1` at `STARTUP_VA`), `service` (manifest capability declarations), typed clients (`fs`, `net`, `display`, `name`, `platform`, `timer`, `memmgr`, `rng`, `initctl`), `fsd` (`FsSession` protocol), `store` (on-disk store + A/B boot), `loader`, `manifest`. |
| `init/` | Root task / service manager. Reads the manifest from the disk store, spawns services, supervises faults/restarts, implements `IF_INIT_CTL` (`OP_PING/STAT/SERVICE_INFO/NAME/RESTART/SPAWN/WAIT/KILL/EXIT/IRQ_ISSUE`), grants capabilities from `service.ncl` declarations. |
| `platformd/` | Platform mechanism service (`IF_PLATFORM = 22`): virtio-mmio device inventory (`OP_DEVICE_COUNT/INFO/LIST/DEVICE_BY_ID`), IRQ issue (`OP_IRQ_ISSUE`), PCI/ECAM config read/enum (`OP_PCI_READ/OP_PCI_ENUM`). |
| `stored/`, `virtio-blkd`, `virtio-gpud`, `virtio-netd`, `virtio-*` | Device drivers; all virtio drivers now get their MMIO Frame from `platformd` (`IF_PLATFORM`) at startup via `easy-virtio::init`. |
| `virtio-gpud/` | virtio-gpu server (2D scanout + 3D VIRGL + Venus/Vulkan): `src/gpu.rs` owns the control queue (virtio-core transport/queue/HAL), negotiates `VIRTIO_GPU_F_VIRGL`, `F_RESOURCE_BLOB` and `F_CONTEXT_INIT` on `virtio-gpu-gl-pci`, maps the hostmem BAR4 window (8 pages granted by init), and serves the 3D opcodes (`OP_CAPS`/`OP_3D_CTX_CREATE(capset)`/`RES_CREATE`/`RES_ATTACH`/`SUBMIT`/`TRANSFER_TO_HOST`/`TRANSFER_FROM_HOST`/`RES_READ`/`RES_WRITE`/`RES_UNREF`/`CAPSET_INFO(index)`/`CAPSET_FIND`/`BLOB_CREATE`/`BLOB_MAP`/`BLOB_UNMAP`/`BLOB_WRITE`/`BLOB_READ`); `easy-svc::gpu` is the client ; `OP_3D_BLOB_BAR` hands a hostmem BAR4 page Frame cap to a client for zero-copy blob access |
| `displayd/` | Display server: 3-buffer pools per head (multi-head up to `MAX_HEADS = 4`), damage tracking, single head-scoped protocol `OP_HEAD_COUNT/OP_ACQUIRE_HEAD/OP_RELEASE_HEAD/OP_PRESENT_HEAD/OP_PRESENTED_HEAD/OP_DAMAGE_HEAD/OP_DAMAGE_TAKE_HEAD` + `OP_GET_FRAME`; `DISPLAY_HEADS` env; legacy single-head op codes removed. |
| `netd/` | smoltcp-based TCP/ICMP stack over `virtio-netd`; per-badge ACL/quota policy (`netd/src/policy.rs`, `OP_POLICY_SET/GET`), `NetClient`/`NetPolicyClient`. |
| `vfsd/` | Writable copy-on-write overlay over a lower fs server. `MAX_ENTRIES = 1024`, 2 MiB path storage, 4 x 2 MiB arena, path/data free-lists, `dump_upper` (`CUBELAYER1`), `OP_DUMP_OVERLAY`, `OP_SYMLINK`, directory rename, 2 MiB shared lower-forwarding frame (`SHM_LEN`). |
| `imagefsd/`, `minixfsd/`, `sqfsd/` | Read-only/disk filesystem servers implementing `Lower`. |
| `stdcompat/`, `memd/`, `easy-alloc/` | `stdcompat` = no_std std-style layer (async `block_on`, `Mutex`/`Condvar`, `thread`, time, io, collections) using the shared `easy-alloc` allocator; Memory manager service (`IF_MEMMGR`, arena carving, quota, `MAX_LEASES = 1024`) and `no_std` allocator (grows in >=256 KiB chunks via memd). |
| `easy-virtio/` | Virtio HAL + device init; `init(did)` queries `platformd OP_DEVICE_BY_ID`, maps the MMIO Frame; `init_caps` is the root-task path. |
| `tests/` | QEMU integration probes: `capcheck`, `bigsvc`, `memcheck`, `safecheck`, `resilience`, `bigpool`, `dynprobe`, `dynchild`, `vfsprobe`, `archprobe`, `idl_safe`. |
| `tests/run_qemu.sh` | x86_64 microvm QEMU/KVM integration (manifest + services + probes + QMP screendump check). Runs locally or inside a KVM pod via `KVM_HOST=kubectl:<ns>:<pod>`. |
| `tests/run_qemu_arch.sh <aarch64|riscv64>` | TCG QEMU regression for arm/riscv: boots kernel + `init` + `platformd` + `consoled` + `timerd` + `archprobe` from a disk manifest. |
| `tests/qemu_system.ncl` | Full x86 test system manifest (platformd first so drivers get MMIO frames from it). |
| `tests/qemu_system_arch.ncl` | Minimal arm/riscv manifest. |
| `scripts/test.sh` | Host tests (unit tests, 3-arch bare-metal builds, manifest/ELF checks, IDL safe codecs). |
| `docs/ctest.md` | Regression description and record of all mechanism additions. |
| `.github/workflows/regress.yml` | Single verified job `coreland-selftest` (`coreland-host-and-qemu`): runs `scripts/test.sh` + `tests/run_qemu.sh` on a KVM runner. Manual `workflow_dispatch` only. |

## 2. Current state (all pushed)

### Verification commands and last observed results

```sh
cd /home/easy-os-kernel/easy-os-coreland
export PATH=$HOME/.cargo/bin:$PATH
bash scripts/test.sh                 # -> IDL_SAFE_CODECS_OK / SERVERS_TESTS_PASS
KVM_HOST=kubectl:sandbox:ehypdev-fork6 QEMU_TIMEOUT=90 bash tests/run_qemu.sh
# -> QEMU_INTEGRATION_PASS, SCREENDUMP 1024x768 nonblack=3072 painted=3072,
#    DYNPROBE_OK, DYNCHILD_STARTUP_OK, VFSPROBE_OK, CAPCHECK_OK, SAFECHECK_OK
QEMU_TIMEOUT=60 bash tests/run_qemu_arch.sh aarch64   # -> QEMU_ARCH_PASS aarch64
QEMU_TIMEOUT=60 bash tests/run_qemu_arch.sh riscv64   # -> QEMU_ARCH_PASS riscv64
```

- Latest `scripts/test.sh`: exit 0 (`SERVERS_TESTS_PASS`, `IDL_SAFE_CODECS_OK`).
- Latest x86 QEMU: `QEMU_INTEGRATION_PASS` (includes `[dynprobe] platform pci
  ecam ok devices=1 vendor0=6966`, `[dynprobe] PlatformClient ok devices=3`,
  `[dynprobe] platform irq issue ok`, `[vfsprobe] overlay symlink ok`).
- Latest arm/riscv QEMU: `QEMU_ARCH_PASS` for both.
- GitHub Actions `coreland-host-and-qemu` was last dispatched and verified
  green at `dea86c6` (run `52408022093`); newer commits (`4c35211`,
  `354bea8`, `04a80da`) have not been re-dispatched — run
  `gh workflow run regress.yml --ref main` after any further change.
- Kernel `main` = `9916e7f` (issue #40 on top of `1da01e34`): ktest x86_64 KVM
  644 passed / 0 failed, aarch64 TCG 532/0, riscv64 TCG 527/0; `abi_check.py`
  → `ABI_CHECK_PASS`;
  `testprog/idl_test/run.sh` → `ALL PASS`; `easyrt/tests/base_linux_regress.sh`
  → `BASELINUX_ALL_PASS`.

### Open issues

- (none) — #18 (IOMMU/DMA-domain brokering) and #19 (ACPI discovery/power)
  are implemented and verified on q35+intel-iommu / microvm; details below.

### Closed issues (this work cycle)

| Repo | # | Summary |
|---|---|---|
| coreland | #1 | platformd mechanism services, netd policy boundary, displayd multi-head, CI (closed; residuals tracked as #17–#20) |
| coreland | #7 | memd `MAX_LEASES = 1024`, easy-alloc grows in >=256 KiB chunks |
| coreland | #8 | `FsClient` 2 MiB bulk frame for large reads |
| coreland | #9 | typed clients (`DisplayClient`, `NetClient`, `TcpSession`, `RngClient`, `NameClient`) |
| coreland | #10 | `IF_INIT_CTL OP_SPAWN/OP_WAIT/OP_KILL/OP_EXIT` + 8 dynamic slots |
| coreland | #11 | init arena sizing for declared untyped caps |
| coreland | #12 | interface resolution excludes own endpoint (imagefsd -> vfsd -> probe) |
| coreland | #13 | `FsSession` monotonic 2 MiB private mapping window (`FRAME_WIN_BASE`), never reused |
| coreland | #14 | virtio-gpud scanout resource creation, displayd arena -> scanout via `OP_PRESENT_HEAD` |
| coreland | #15 | `OP_SPAWN` single-cap `SPAWN_BLOB` + manifest+`SPAWN_HAS_STARTUP` fallback + dynchild regression |
| coreland | #16 | vfsd overlay limits (1024 entries, 2 MiB paths, 4 x 2 MiB arena, reclaim) + `OP_DUMP_OVERLAY` (`CUBELAYER1`) |
| coreland | #17 | platformd PCI/ECAM config read/enum (`OP_PCI_READ/ENUM`), init ECAM frame grant |
| coreland | #20 | aarch64/riscv64 QEMU regression (`tests/run_qemu_arch.sh`, `tests/archprobe`) + arch-portable init/services |
| coreland | #21 | vfsd 2 MiB shared session frame for large-I/O lower forwarding |
| coreland | #22 | `FsSession OP_SYMLINK` + `Overlay::symlink` + directory rename |
| kernel | #38 | `easyrt::safe` fault delegation, full register ctx, CNode copy/mint, `ProcessBuilder` grants/startup page, `Process` wait/kill, `Endpoint::recv_fault`, `FaultMessage`, `DeferredReply` |
| kernel | #39 | VSpace teardown O(pages log entries): ownership snapshots, batched PMM frees, sorted boot-untyped ranges |
| coreland | #19 | ACPI table discovery + power management mechanism: `easy-svc::acpi` host-testable parser (RSDP/XSDT/RSDT/FADT/`_S5`), kernel exposes non-RAM PVH intervals + GED page as device untypeds, `platformd` maps the ACPI table block and GED page and serves `OP_ACPI_RSDP`/`OP_ACPI_FIND`/`OP_ACPI_READ`/`OP_POWER_OFF`/`OP_RESET`, `dynprobe` asserts RSDP/FACP/DSDT + reset register; verified x86 QEMU (`rsdp=0xf5560 facp=0x3ffffe31 reset=0xfea00202`) |
| kernel | perf | mcbench cross-VSpace sel4bench-caliber pair (client in its own VSpace): same-vspace 646/645 vs cross-vspace 1164/1165 cycles/op; run_bench.sh parses `MCBENCH sel4bench-cross` (commit `8c4d1b5`) |
| kernel | #40 | TCB embedded slots are first-class MDB CTEs (`tcb_cte_register`/`tcb_install_cap`, seL4 `TCB_PTR_CTE_PTR`/`installTCBCap`), boot path `cteInsert` under InitThread* slots, `tcb_embedded_refs` compensation removed (commit `6a34bde`) |
| kernel | #40 | Frame cap finalisation O(1) for final Frame/PageTable caps: `finaliseCap(cap, final, ...)` with `isFinalCapability` from MDB neighbours, leaf fast path `object::destroy_leaf_final` (no `any_cap_to` / `revoke_object_everywhere` sweep), `tcb_embedded_refs` for non-MDB TCB slots; ktest `tests/finalise.rs` (1024 duplicate Frame deletes in 0 ticks) |

## 3. Recent commit history (coreland)

```
04a80da platform: PCI/ECAM config-space read/enum opcodes + init ECAM frame grant (issue #17)
354bea8 vfsd/fs: OP_SYMLINK overlay symlink creation + directory rename (issue #22)
4c35211 vfsd: 2 MiB shared session frame for large-I/O lower forwarding (issue #21)
d375a01 init: arch-portable virtio window scan offsets (x86/aarch64 0x200 stride, riscv 4 KiB pages)
fc8fac3 arch: boot coreland on aarch64/riscv64 ... + archprobe QEMU regression (issue #20)
dea86c6 vfsd: scale overlay to desktop workload ... + OP_DUMP_OVERLAY (issue #16)
f9a6c48 dynprobe: exercise seL4 IRQHandler bind/ack/clear on the platform-issued cap; docs
03bfdaa tests/run_qemu.sh: wait for all probe verdicts before screendump (fixes CI race under load)
5099fce ci: drop stale regress jobs ... keep verified coreland-selftest job
16030f6 init/easy-svc: OP_SPAWN single-cap SPAWN_BLOB + manifest+SPAWN_HAS_STARTUP fallback; dynchild QEMU regression (issue #15)
caf5771 docs: record DTB virtio scan verification (aarch64/riscv64) and platform wiring
8538a45 platform: IRQ issue mechanism (IF_INIT_CTL OP_IRQ_ISSUE delegated via platform)
944b865 platform: wire virtio drivers to obtain MMIO frames via IF_PLATFORM OP_DEVICE_BY_ID (issue #1)
b0c0a9f platform: device inventory mechanism service (IF_PLATFORM) + host tests (issue #1)
9503536 coreland: netstack policy boundary (ACL/quota over badge-scoped cap grant), displayd multi-head (issue #1)
```

Kernel `main` = `9916e7f` (`kernel: O(1) leaf finalisation path for final
Frame/PageTable caps (issue #40)`, on top of `1da01e34` VSpace teardown #39).

## 4. Architecture notes worth knowing

- **Fixed VAs are architecture-portable now**: riscv64 Sv39 has a 39-bit user
  window (< `0x40_0000_0000`). `init`, `displayd`, `netd`, `imagefsd`,
  `vfsd`, `easy-virtio` and `easy-svc::store` use `#[cfg(target_arch =
  "riscv64")]` constants for their fixed VAs (e.g. `init` `DISK_MANIFEST_VA`,
  `CLEAN_VA`, `WORK_TMP_VA`, `IMG_LOAD_VA`, `VIRTIO_SCAN_VA`, `STORE_BUF_VA`,
  `CHILD_BOOTINFO_VA`, `ipb_va`, `sp_va`, dyn_spawn scratch VAs; `vfsd`
  `SHM_VA = 0x3D_0000_0000` 2 MiB-aligned, `ARENA_VA`, `PATHS_VA`;
  `easy-virtio` `DMA_VA_FIXED`; `easy-svc::store::STORE_FRAME_VA`).
- **Child initial registers** in `init::spawn_inner` are per-arch seL4
  `UserContext` order: x86_64 9 words `[entry, rsp, rflags, ..., rdi]`,
  aarch64 4 words `[entry, sp_el0, spsr, x0]`, riscv64 17 words `[entry, ra,
  sp, gp, ..., a0]`; the cap register carries the BootInfo VA.
- **DT virtio scan** (`init::scan_virtio_devices`): each 4 KiB device untyped
  is its own window; aarch64 scans 0x200-strided offsets in the page, riscv64
  scans offset 0 only (reading past 0 on QEMU riscv can access-fault).
- **EL0 counter access**: riscv `rdtime` / aarch64 `mrs cntvct_el0` trap from
  U-mode because the kernel does not enable `mcounteren.TM` /
  `CNTKCTL_EL1.EL0VCTEN`. `easy-virtio::h_now_us` uses the clock page `ns`
  field on arm/riscv (x86 still uses TSC).
- **`init` supervisor receive slot**: `ipc::set_recv_slot(SELF_CNODE,
  RECV_SLOT, ROOT_DEPTH)` is set before every `recv_with_badge`, otherwise
  transferred capabilities (spawn frames, IRQHandler, ECAM frame) are not
  installed.
- **Platform device frames**: `init` copies the scanned virtio device Frames
  into `platformd`'s startup caps at child slots 64.. (after the declared caps)
  and sets `PLATFORM_DEVS=<did>:<off>,...` env. On x86 it also retypes the
  first ECAM config page (0xe000_0000) **before** the virtio scan (the scan
  walks the same huge device untyped and would consume `free_index`), grants
  it to `platformd` and sets `ECAM_BASE=0xe0000000`.
- **x86 QEMU** now uses `-machine microvm,pcie=on,...` in `tests/run_qemu.sh`
  so ECAM exists; the host bridge is 00:00.0 (`1b36:0008`).
- **vfsd overlay**: entries `MAX_ENTRIES = 1024`, path storage 2 MiB Frame
  (`paths_bits = 21`), arena 4 x 2 MiB, free-lists for both path and data
  ranges (`free_path`/`free_arena_range`), `dump_upper` exports `CUBELAYER1`
  (whiteouts as `KIND_WHITEOUT` empty data), `symlink`/directory `rename`,
  lower `IpcLower` shared frame is 2 MiB (`shm_bits = 21`).
- **QEMU script**: waits for every probe verdict (`CAPCHECK_OK`, `SAFECHECK_OK`,
  `BIGSVC_OK`, `MEMCHECK_OK`, `RESILIENCE_OK`, `BIGPOOL_OK`, `DYNPROBE_OK`,
  `VFSPROBE_OK`, `DYNCHILD_STARTUP_OK`) before taking the QMP screendump.
- **3D GL smoke**: `tests/gpu_gl_smoke.sh` boots q35 + `-device virtio-gpu-gl-pci
  -display egl-headless,gl=on` (host OpenGL via virglrenderer, KVM) with
  `init`/`platformd`/`consoled`/`timerd`/`virtio-gpud`/`gpuprobe` and asserts
  the virgl context, 3D resource, `SUBMIT_3D` clear and readback
  (`GPU_GL_SMOKE_PASS`). Host needs `libvirglrenderer1` and a working EGL
  device (the pod has `/dev/dri/renderD128`).
- **Vulkan (Venus) smoke**: `tests/gpu_venus_smoke.sh` boots q35 +
  `-device virtio-gpu-gl-pci,venus=on,blob=on,hostmem=32768 -display
  egl-headless,gl=on` with `virtio-gpud`/`venusprobe` and asserts the Venus
  capset, `CTX_CREATE(context_init=VENUS)`, blob create/map into BAR4 and a
  Venus command round-trip (`vkEnumerateInstanceVersion`/`vkCreateInstance`/
  `vkEnumeratePhysicalDevices` replies read back through BAR4) —
  `GPU_VENUS_SMOKE_PASS`. Host needs `virgl-server` (`virgl_render_server`)
  and a working host Vulkan driver; `init` grants up to 8 pages per BAR so
  the 32 KiB hostmem window fits.
- **CI**: `.github/workflows/regress.yml` has `coreland-selftest`,
  `coreland-q35`, `coreland-arch` (aarch64/riscv64 matrix), `coreland-smoke`,
  `coreland-issues` (issue #46, #29/#30, q35 PCI+IOMMU) and `coreland-persist`;
  all are manual `workflow_dispatch`. `reconfigure_boot_smoke.sh` needs the
  out-of-tree `unixulator` build and is not wired into CI.
- **Dependencies**: `easyrt`/`easy-abi` are pinned to kernel tag `v0.0.1`
  (`Cargo.toml` + `Cargo.lock`). Bump the tag and refresh `Cargo.lock` together
  with a kernel release.

## 5. Remaining work / next steps

### coreland #18 — IOMMU / DMA-domain brokering
Kernel already has: ACPI DMAR discovery (`acpi::parse_dmar`, `dmar_count`),
`OT_X86_IO_PAGE_TABLE` + `X86IOPageTable_Map/Unmap` (`INV_X86IOPAGETABLEMAP`,
`easyrt::iopt_map/iopt_unmap`), `X86_Page_MapIO` (`frame_map_io`), master
IOSpace cap at `CAP_IO_SPACE` (slot 8, only created when `dmar_count() > 0`),
and `IOSpace` CapData via `CNode_Mint/Mutate` (`update_cap_data`: domainID
bits 32..47, bus/dev/fun bits 48..63). Not yet exposed through `platformd` or
`easy-svc`. Suggested work: add a `platformd` opcode set for DMA domains
(create domain -> IOSpace cap, map Frame into domain -> `frame_map_io`,
bind device rid) and a client; test with `intel-iommu` QEMU device (needs a
q35 machine / `-device intel-iommu`; microvm has no DMAR).

### coreland #19 — ACPI table discovery + power management (landed, QEMU power-off smoke pending)
- `easy-svc/src/acpi.rs`: host-testable parser — RSDP (v1/v2 checksums,
  BIOS-area 16-byte scan), SDT header, XSDT/RSDT entry lists, FADT
  (PM1a_CNT_BLK, ACPI 2.0+ RESET_REG/RESET_VALUE, ACPI 5.0 hw-reduced
  SLEEP_CONTROL/STATUS GAS, flags bit 10 RESET_REG_SUP / bit 20
  HW_REDUCED_ACPI), DSDT `_S5` SLP_TYP scan, `sleep_ctl_s5()`.
- Kernel (`a00257c`): x86 boot exposes PVH non-RAM intervals (ACPI table
  block, BIOS/RSDP area) as device untypeds (seL4 `create_untypeds`
  semantics) and splits the PCI/MMIO hole around the hw-reduced ACPI GED
  page `0xfea00000`; `acpi_mapped` also accepts the BIOS area.
- `platformd`: init discovers the RSDP by scanning the BIOS device untyped,
  grants the ACPI table pages + GED page Frames and passes `ACPI_RSDP_PA` /
  `ACPI_ROOT_PA` / `ACPI_TABLE_BASE` / `ACPI_GED_BASE`; platformd maps the
  table block read-only at `ACPI_VA` and GED read/write at `GED_VA`, parses
  the FADT, and serves `OP_ACPI_RSDP` (8), `OP_ACPI_FIND` (9),
  `OP_ACPI_READ` (10), `OP_POWER_OFF` (11), `OP_RESET` (12).
  `PlatformClient` has `acpi_rsdp/acpi_find/acpi_read/power_off/reset`.
- `dynprobe` asserts RSDP in the BIOS area, FACP with RESET_REG_SUP +
  HW_REDUCED_ACPI, non-zero reset GAS/value, DSDT discoverable, and an
  out-of-range ACPI read rejected. QEMU output:
  `[dynprobe] acpi rsdp=0xf5560 facp=0x3ffffe31 reset=0xfea00202`.
- Remaining: a real `OP_POWER_OFF` smoke (writing SLP_TYP|SLP_EN to the GED
  sleep-control register should make QEMU exit; not wired into the shared
  QEMU regression because it terminates the machine) and legacy PM1a I/O
  port path (needs an IOPort cap in platformd; hw-reduced platforms only).

### Optional follow-ups (not issues yet)
- `OP_CHMOD` for overlay modes (issue #22 left it optional; `dump_upper`
  currently emits fixed modes 040755 / 120777 / 100644).
- Multi-bus ECAM mapping (only the first 4 KiB ECAM page is granted today,
  covering bus 0 device 0 function 0) and BAR/MMIO programming in `platformd`.
- aarch64/riscv64 ring-3 driver tests beyond `archprobe` (e.g. virtio-gpud /
  netd on those arches).
- Re-run `gh workflow run regress.yml --ref main` for the commits after
  `dea86c6` and confirm the GitHub Actions job is green.

## 6. Quick command reference

```sh
# coreland host tests
cd /home/easy-os-kernel/easy-os-coreland && PATH=$HOME/.cargo/bin:$PATH bash scripts/test.sh

# x86 QEMU integration (KVM pod)
KVM_HOST=kubectl:sandbox:ehypdev-fork6 QEMU_TIMEOUT=90 bash tests/run_qemu.sh

# arm/riscv TCG QEMU
QEMU_TIMEOUT=60 bash tests/run_qemu_arch.sh aarch64
QEMU_TIMEOUT=60 bash tests/run_qemu_arch.sh riscv64

# CI dispatch
export https_proxy=http://mihomo.infra.svc.cluster.local:7890
gh workflow run regress.yml --ref main && gh run list --workflow regress.yml --limit 1

# kernel tests
cd /home/easy-os-kernel/easy-os-kernel
PATH=$HOME/.cargo/bin:$PATH bash ktest/build.sh aarch64
PATH=$HOME/.cargo/bin:$PATH bash ktest/build.sh riscv64
# x86 ktest needs KVM (run inside kubectl -n sandbox exec ehypdev-fork6)
python3 easyrt/tests/abi_check.py
bash testprog/idl_test/run.sh
bash easyrt/tests/base_linux_regress.sh
```
