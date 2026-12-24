# easy-os-servers

Canonical user-space **core servers** for easyos, rebuilt on the seL4 ABI
(`easy-os-kernel/easyrt` + shared `easy-abi`). Branch `sel4-align`.

This repository replaces the old `easy-os-userland/build/deps/easy-os-servers`
tree (legacy easyos ABI). It contains only the servers that every system
image, compatibility layer and container runtime needs; higher-level
protocols (Wayland, IDL codegen, manifests) stay in `easy-os-userland`.

## Layout

| crate | kind | role |
|---|---|---|
| `easy-svc` | lib | shared service framework: capability slots/object creation, IPC helpers, `Session`/`Server` loop + reply envelope, startup page, `FsSession` protocol, manifest format |
| `easy-virtio` | lib | easyos `HalTable` glue for the external **`virtio-core`** crate (`easy-vm-virtio`) — no virtio logic is duplicated here |
| `store` | server | persistent content-addressed store + boot generation server (`IF_STORE`): three-region disk layout, chunked put/get/list/gc, atomic A/B generation switch/rollback |
| `init` | root task | parses the service manifest, creates child VSpaces/CNodes/TCBs/SCs, maps images + startup pages, grants caps, supervises |
| `vfsd` | server | shared VFS daemon: FsSession dispatcher (shared `FsSession` protocol) + writable copy-on-write overlay (whiteouts, merge readdir, rename) over a lower fs server |
| `fs-image` | server | read-only fs server for CUBEIMG1 image files (symlink resolution, session roots, EROFS writes) |
| `fs-minix` | server | read/write Minix v1 fs server (direct/single/double-indirect zones, mkdir/unlink/rename/truncate, fsck-clean) |
| `fs-sqfs` | server | read-only SquashFS v4 server (gzip/uncompressed metadata + data blocks, fragments, symlinks, extended inodes) |
| `virtio-blk` | driver | block device server on `virtio-core::blk_dev` |
| `virtio-net` | driver | network device server on `virtio-core::net_dev` |
| `virtio-gpu` | driver | GPU/2D framebuffer server on `virtio-core::gpu_dev` |
| `virtio-input` | driver | input device server on `virtio-core::input_dev` |
| `virtio-rng` | driver | RNG server on `virtio-core::rng_dev` |
| `netstack` | server | TCP/IP gateway over `virtio-net` (smoltcp); currently an ENOSYS stub on `sel4-align` (multi-session TCP/ACL gateway from `main` not yet ported) |
| `console` | server | serialised console output (`DebugPutChar`) |
| `timer` | server | monotonic time / sleep service (read-only clock page) |
| `nameserver` | server | name → endpoint capability registry |
| `displayd` | server | framebuffer buffer manager (mechanism only): arena of scanout buffers, acquire/release/present with ownership, damage rectangles, flush hook to `virtio-gpu`, `OP_GET_FRAME` hands the arena Frame cap to clients; no compositing/window policy |

## Dependencies

* `easyrt` / `easy-abi` from `easydev-org/easy-os-kernel` branch `sel4-align`
  (replaces the deleted `easy-os-easyrt` repo; no manual ABI copies).
* `virtio-core` from `easydev-org/easy-vm-virtio` at rev `021ff3d6`
  (`default-features = false, features = ["freestanding"]`).

## Tests

```sh
bash scripts/test.sh
```

Runs the host unit tests (28 cases) for `easy-svc`, `console`, `timer`,
`nameserver`, `fs-image`, `fs-minix`, `fs-sqfs` and `vfsd`, then builds the
whole workspace for `x86_64-unknown-none`, `aarch64-unknown-none` and
`riscv64gc-unknown-none-elf`. The `fs-minix` real-image cross-check (validated
with `fsck.minix`) and the `fs-sqfs` fixture (built with `mksquashfs`) are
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
and `easy-os-cube` to migrate to these shared servers.
