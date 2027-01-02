# easy-os-coreland

Ring-4 **coreland** for easyos, rebuilt on the seL4 ABI
(`easy-os-kernel/easyrt` + shared `easy-abi`).

Coreland is the mechanism layer between the kernel and userland: `init`
(the single root task and capability broker), hardware drivers, storage and
filesystem servers, the TCP/IP stack, display buffer management and base
mechanisms (`timerd`, `consoled`, `named`). Everything here is policy-free
mechanism; ABI compatibility servers, desktop/window policy, zone managers,
orchestration and applications live in userland (`easy-os-userland`,
`unixulator`, `darwulator`, `andrulator`, `easy-os-zone`) and reach coreland
only through declared interface endpoints and Frame capabilities.

This repository replaces the retired `easy-os-servers` repository on branch
`main`.

## Version and dependencies

- Version: `0.0.1` (release candidate; the `v0.0.1` tag is cut only after the
  open issues and functional gaps in `CHANGELOG.md` are closed).
- Kernel dependency: `easyrt` / `easy-abi` are pinned to `easy-os-kernel` tag
  `v0.0.1` (`Cargo.toml` workspace dependency + `Cargo.lock`); build coreland
  against the matching kernel tag. `virtio-core` is pinned by `rev`, `smoltcp`
  by tag `v0.11.0`.

## Layout

| crate | kind | role |
|---|---|---|
| `easy-svc` | lib | shared service framework: capability slots/object creation, IPC helpers, `Session`/`Server` loop + reply envelope, startup page, `FsSession` protocol, manifest format |
| `easy-abirt` | lib | ABI-neutral runtime for ring-3 ABI servers (lators: unixulator, windulator, darwulator, andrulator): `GuestBackend` trait, guest address spaces / VMAs / Pages / huge pages / COW / FCACHE, ELF64 loader, capability-slot recycling, kernel notification timer, x86_64 register-context conversions. Mechanism only; the ABI personality stays in each lator |
| `easy-virtio` | lib | easyos `HalTable` glue for the external **`virtio-core`** crate (`easy-vm-virtio`) — no virtio logic is duplicated here |
| `stdcompat` | lib | no_std std-style layer for services (async `block_on`, `Mutex`/`Condvar`, `thread`, `Instant`/`Duration`/`Sleep`, `io`, `collections`); uses the shared `easy-alloc` global allocator |
| `stored` | server | persistent content-addressed store + boot generation server (`IF_STORE`): three-region disk layout, chunked put/get/list/gc, atomic A/B generation switch/rollback |
| `init` | root task | parses the service manifest, creates child VSpaces/CNodes/TCBs/SCs, maps images + startup pages, grants caps, supervises faults and restarts services, exposes the `IF_INIT_CTL` control endpoint |
| `vfsd` | server | shared VFS daemon: FsSession dispatcher (shared `FsSession` protocol) + writable copy-on-write overlay (whiteouts, merge readdir, rename) over a lower fs server |
| `imagefsd` | server | read-only fs server for CUBEIMG1 image files (symlink resolution, session roots, EROFS writes) |
| `minixfsd` | server | read/write Minix v1 fs server (direct/single/double-indirect zones, mkdir/unlink/rename/truncate, fsck-clean) |
| `sqfsd` | server | read-only SquashFS v4 server (gzip/uncompressed metadata + data blocks, fragments, symlinks, extended inodes) |
| `virtio-blkd` | driver | block device server on `virtio-core::blk_dev` |
| `virtio-netd` | driver | network device server on `virtio-core::net_dev` |
| `virtio-gpud` | driver | GPU/2D framebuffer server on `virtio-core::gpu_dev` |
| `virtio-inputd` | driver | input device server on `virtio-core::input_dev` |
| `virtio-rngd` | driver | RNG server on `virtio-core::rng_dev` |
| `netd` | server | TCP/IP stack over `virtio-netd` (smoltcp): connect/listen/read/write/state/close over Frame-cap bulk buffers; ACL/publish/quota policy belongs to userland zone managers |
| `consoled` | server | serialised console output (`DebugPutChar`) |
| `timerd` | server | monotonic time / sleep service (read-only clock page) |
| `named` | server | name → endpoint capability registry |
| `displayd` | server | framebuffer buffer manager (mechanism only): arena of scanout buffers (N x 2 MiB Frames for the configured geometry), acquire/release/present with ownership, damage rectangles, flush hook to `virtio-gpud`, `OP_FRAME_COUNT`/`OP_GET_FRAME` (arg = frame index) hand arena Frame caps to clients; no compositing/window policy |

## Layering (coreland vs userland)

```
kernel   ring 0: seL4 mechanisms only (caps, VSpace, TCB, IPC, Untyped, Page_Map)
coreland ring 4: init + drivers + stored/imagefsd + netd + displayd + timerd/consoled/named
userland ring 5: ABI servers (linuxserver/darwinserver/andrulator), compositors/WM,
                 zone managers, easy-os-zone (policy/orchestration), registry/updater
application   : browsers, native apps, guest apps (least-privilege capability profile)
```

Coreland trusts nobody above it to implement hardware mechanisms: only
coreland tasks hold device untypeds, DMA Frames, the boot disk Frame and the
root CNodes. Userland receives declared interface endpoints (and Frames handed
over by coreland protocols such as `displayd::OP_GET_FRAME` or FsSession data
Frames), never raw device memory. Drivers stay in coreland because virtio-mmio
MMIO + DMA are hardware-level authority until a platform provides an IOMMU
that can restrict a driver's DMA window.

## Dependencies

* `easyrt` / `easy-abi` from `easydev-org/easy-os-kernel` branch `main`
  (replaces the deleted `easy-os-easyrt` repo; no manual ABI copies).
* `virtio-core` from `easydev-org/easy-vm-virtio` at rev `021ff3d6`
  (`default-features = false, features = ["freestanding"]`).

## Tests

```sh
bash scripts/test.sh                      # host unit tests + 3-arch builds + manifest checks
cmake -S tests/ctest -B build/ctest       # CTest wrapper (host + QEMU integration)
ctest --test-dir build/ctest --output-on-failure
```

See [`docs/ctest.md`](docs/ctest.md) for what `coreland_host` and
`coreland_qemu` assert (issue #2 regressions: ELF entry point, ncl/meta cap
mismatch, IF_STORE ordering, displayd multi-frame arena, disk rootfs).

Runs the host unit tests (28 cases) for `easy-svc`, `consoled`, `timerd`,
`named`, `imagefsd`, `minixfsd`, `sqfsd` and `vfsd`, then builds the
whole workspace for `x86_64-unknown-none`, `aarch64-unknown-none` and
`riscv64gc-unknown-none-elf`. The `minixfsd` real-image cross-check (validated
with `fsck.minix`) and the `sqfsd` fixture (built with `mksquashfs`) are
generated under `/tmp/mtest` when those tools are present and skipped
otherwise.

## Build

```sh
cargo build --workspace --target x86_64-unknown-none   # or aarch64-unknown-none /
                                                      # riscv64gc-unknown-none-elf
```

## Conventions (shared by all servers)

* **Capabilities**: init grants interface caps into the startup page cap table;
  servers allocate their own objects from the boot untyped with
  `Untyped_Retype` into their root CNode via `easy-svc::caps`.
* **IPC**: `Call` on the server's request endpoint with a Reply object
  (`easy-svc::session`); replies are one-word envelopes
  (`Reply::ok(v)` / `Reply::err(errno)`, bit 63 = error).
* **Bulk data**: zero-copy through a caller-owned Frame mapped into the
  server VSpace (passed as an extra capability / its mapped VA), never large
  inline messages.
* **Startup page**: argv/env + granted cap slot list at `STARTUP_VA`, built by
  `easy-svc::startup` and mapped by `init`.
* **No easyos extension syscalls**: only the seL4 syscall/invocation set.

## Migration

See [`docs/migration.md`](docs/migration.md). Issues were filed on
`easy-os-userland`, `unixulator`, `easy-os-darwulator`, `easy-os-andrulator`
and `easy-os-zone` to migrate to these shared servers.
