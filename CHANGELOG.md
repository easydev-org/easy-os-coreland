# Changelog

## Unreleased (v0.0.1 candidate)

Release-candidate notes for the first coreland release. The tag is **not yet
cut**: open issues and the remaining functional gaps listed below are tracked
until the release gate is met.

### Release gate status

Done:
- `easyrt`/`easy-abi` pinned to `easy-os-kernel` tag `v0.0.1` (`Cargo.lock` at
  `6bc2983`, both crates 0.0.1); all workspace/tests/easy-manifests crate
  versions aligned to `0.0.1`.
- warning-free workspace builds on `x86_64-unknown-none`,
  `aarch64-unknown-none`, `riscv64gc-unknown-none-elf` (only the external
  `easy-os-zone/policy` crate still emits 2 unused-import warnings).
- `regress.yml` extended with the issue #46, issue #29/#30, q35 PCI+IOMMU and
  aarch64 EL2 VMM smokes; q35/q35-pci/arch/smoke/persist/selftest jobs run on
  `workflow_dispatch`.
- docs refreshed (README/Develop/coreland.md/ctest.md) to match the current
  layout and test matrix.
- 3D GL (VIRGL) driver, Venus (Vulkan) path and zero-copy hostmem blob access
  (`OP_3D_BLOB_BAR`), each with a QEMU smoke (`GPU_GL_SMOKE_PASS`,
  `GPU_VENUS_SMOKE_PASS`).
- q35 `platformd` #PF fixed via the kernel `set_iopt_ios` fix (kernel `v0.0.1`
  tag moved to `40185a9`; `Cargo.lock` updated).
- `OP_CHMOD` for vfsd overlay modes is covered by `vfsprobe`
  (`vfsprobe: chmod+statfs ok`).
- q35 IOMMU domain × zone is covered by `zoneprobe` (`OP_BIND_DOMAIN` /
  `OP_DESTROY_ZONE`, `domain active=3`).

Still open before tagging (see `Develop.md` §5 / `docs/p0-p2-status.md`):
- cross-reboot persistence: `minixfsd` default backend is a memory Frame, not
  `virtio-blkd`; `persist_smoke.sh` only covers sync/restore within one boot;
- aarch64/riscv64 ring-3 coverage beyond `archprobe` (virtio drivers, netd,
  displayd);
- `reconfigure_boot_smoke.sh` needs the out-of-tree `unixulator` build, so it
  is not wired into CI;
- GitHub Actions `regress.yml` must be dispatched on the release commit and
  confirmed green before the tag (last green dispatch: 2026-12-30, before the
  GL/Venus/zero-copy commits).

### Highlights

- **Zero-copy hostmem blob access**: `virtio-gpud` keeps the Frame caps of
  the mapped hostmem BAR4 pages (granted by init) and hands a page cap to
  clients on request (`OP_3D_BLOB_BAR` → reply word = BAR page count + 4 KiB
  Frame cap). `easy-svc::gpu::GpuClient::blob_bar_page(index)` returns the
  owned Frame; clients map the BAR window into their own VSpace and access
  blob data in place (no `OP_3D_BLOB_READ/WRITE` copy). `venusprobe` maps the
  BAR page and polls the Venus replies directly from the window (and checks
  the copy path still matches).
- **q35 platformd #PF fix (kernel)**: `set_iopt_ios` masked bits 32..47 of
  the IO_PAGE_TABLE base pointer, breaking `sameRegionAs` on the parent
  untyped; the next `Untyped_Retype` then reset the untyped and zeroed the
  service's VSpace page tables (platformd faulted reading the ECAM mapping at
  0x7100_0000_0000). Fixed in `easy-os-kernel` commit `40185a9`; the q35 wait
  loop in `tests/run_qemu.sh` also waits for `ZONEPROBE_OK` now.
- **Vulkan (Venus) device path**: `virtio-gpud` now negotiates
  `VIRTIO_GPU_F_RESOURCE_BLOB` + `VIRTIO_GPU_F_CONTEXT_INIT` on QEMU
  `virtio-gpu-gl-pci,venus=on,blob=on,hostmem=...` and serves the Venus
  (Vulkan) capset: `CTX_CREATE` with `context_init = VIRTIO_GPU_CAPSET_VENUS(4)`,
  HOST3D mappable blob resources (`RESOURCE_CREATE_BLOB` / `RESOURCE_MAP_BLOB`
  into the PCI hostmem BAR4 window / `RESOURCE_UNMAP_BLOB`), `GET_CAPSET_INFO`
  capset enumeration (`capset_find(4)`), and blob read/write through the
  hostmem BAR mapping. `easy-svc::gpu` exposes `blob_create/blob_map/blob_write/
  blob_read/ctx_create(CAPSET_VENUS)/capset_find`. `tests/venusprobe` +
  `tests/gpu_venus_smoke.sh` create a Venus context, map a blob into BAR4,
  submit a Venus stream (`vkEnumerateInstanceVersion` / `vkCreateInstance` /
  `vkEnumeratePhysicalDevices`) via `vkSetReplyCommandStreamMESA` +
  `vkExecuteCommandStreamsMESA` and read back the host render server's replies
  through BAR4 — Vulkan 1.4.297, `VK_SUCCESS`, 5 physical devices —
  `GPU_VENUS_SMOKE_PASS`. No OpenGL API is needed: GL is a guest-side
  translation on top of this Vulkan path.
- **3D GL device driver (`virtio-gpu-gl` / VIRGL)**: `virtio-gpud` now drives
  the virtio-gpu control queue itself (`virtio-gpud/src/gpu.rs`), negotiates
  `VIRTIO_GPU_F_VIRGL` on QEMU `virtio-gpu-gl-pci` (`-display egl-headless,gl=on`)
  and serves the virgl 3D path over `IF_DISPLAY`: context creation, 3D
  resource create/attach, `SUBMIT_3D` virgl command streams, host transfers
  and DMA-backed read/write, alongside the existing 2D scanout. `easy-svc::gpu`
  is the typed client; `tests/gpuprobe` + `tests/gpu_gl_smoke.sh` create a
  real host GL context, render a `CLEAR` into a 32x32 RGBA render target and
  verify the readback pixels (`64,127,191,255`) — `GPU_GL_SMOKE_PASS`.
- Ring-4 coreland on the seL4 ABI (`easyrt` + `easy-abi`): `init` root task
  and capability broker, virtio device drivers, `stored` A/B store,
  `imagefsd`/`minixfsd`/`sqfsd`/`vfsd` filesystems, `netd` TCP/IP, `displayd`
  framebuffer arena, `consoled`/`timerd`/`named`/`memd`/`platformd`,
  `zoned`/`zonepolicyd`, `unixd`, `vmmd`, `audiod`.
- IOMMU/DMA-domain broker (`platformd` `OP_DOMAIN_*` + q35 intel-iommu,
  aarch64 SMMUv3) and per-zone domain teardown.
- Runtime reconfiguration (`reconfigured` Nickel evaluator, `--boot`/`--rollback`
  A/B generation switch, `OP_PUBLISH_IF`, multi-zone `--zone-plan`).
- FsSession / store / generation robustness fixes (issue #29/#30, issue #46
  non-PIE ET_EXEC at 0x401000, displayd multi-head protocol, PCI/ECAM).

### Regression evidence (candidate)

| suite | result |
|---|---|
| `scripts/test.sh` (host unit tests + 3-arch builds + manifest checks) | PASS |
| `tests/issue46_smoke.sh` | ISSUE46_SMOKE_PASS |
| `tests/issue29_30_smoke.sh` | ISSUE29_30_SMOKE_PASS |
| `tests/run_qemu.sh` (microvm KVM) | QEMU_INTEGRATION_PASS |
| `tests/run_qemu_arch.sh aarch64` / `riscv64` | QEMU_ARCH_PASS |
| `tests/minix_smoke.sh`, `poweroff_smoke.sh`, `unix_smoke.sh`, `no_vmm_smoke.sh`, `zonepolicyd_smoke.sh` | PASS |
| `tests/persist_smoke.sh` | PERSIST_SMOKE_PASS |
| `tests/q35_pci_smoke.sh` | Q35_PCI_PASS |
| `tests/vmm_a64_smoke.sh` | VMM_A64_SMOKE_PASS |
| `tests/gpu_gl_smoke.sh` (QEMU q35 + virtio-gpu-gl + egl-headless GL) | GPU_GL_SMOKE_PASS |
| `tests/gpu_venus_smoke.sh` (QEMU q35 + virtio-gpu-gl,venus=on,blob=on,hostmem=32768) | GPU_VENUS_SMOKE_PASS |
