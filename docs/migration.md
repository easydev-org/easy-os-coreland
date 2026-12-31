# Migration to the shared servers (issue template)

Status: the core servers now live in `easy-os-coreland` (branch `main`,
replacing the retired `easy-os-servers` repo) and are aligned to the seL4
ABI. The plan for every other repository:

1. **easyrt dependency** — point `easyrt` at
   `easydev-org/easy-os-kernel` branch `main` (the old
   `easy-os-easyrt` repo was deleted and merged into the kernel repo).
   The ABI is the shared `easy-abi` crate; all old easyos extension APIs
   (`Session/Server/ClientSession`, `SharedBuffer`, `endpoint_named`,
   `cap_copy_named`, `spawn_suspended`, `build_startup_page`, `region_*`,
   `SYS_LOG/EXIT/SLEEP/SELF/INVOKE`) are gone.
2. **Service framework** — depend on `easy-svc` instead of reimplementing
   IPC/session/reply/startup/fs wire protocol.
3. **Drivers** — use the shared `virtio-blkd`/`virtio-netd`/`virtio-gpud`/
   `virtio-inputd`/`virtio-rngd` servers (built on external `virtio-core`)
   instead of hand-written virtio-mmio loops.
4. **Filesystem** — clients talk to `vfsd` (shared FsSession protocol); lower
   layers are `imagefsd`/`minixfsd`/`sqfsd`. Local `imagefs_rs` and
   `linuxserver` VFS lower should become `vfsd` clients.
5. **Capability transfer (seL4 extra caps)** — a client sends a capability by
   putting its own CPtr in the IPC buffer `caps[i]` and setting `extraCaps`.
   The kernel installs it into the receiver's single receive slot
   (`receiveCNode`/`receiveIndex`/`receiveDepth`); the server convention is
   `easy_svc::ipc::RECV_SLOT` (128), and `session::serve` releases it after
   each request. The server maps received Frame caps with `Page_Map` into its
   own VSpace (`easy_svc::ipc::with_recv_frame`) and sends its own Frame caps
   with `Action::ReplyCaps`. Do **not** write a CPtr into `caps_or_badges`:
   seL4 only writes unwrapped endpoint badges there, and the kernel must not
   be changed to accommodate a server protocol.
6. **Spawning/startup** — `init` is the single root task and service manager.
   Every other server (including andrulator, unixulator, compositors, zone
   components) is an **ordinary user-space task** started by `init` from the
   manifest with the shared startup page; none of them is loaded by the kernel
   as a root task. The kernel only loads `init` (the root task ELF, via the
   standard boot module/initrd); `init` reads the manifest and all service
   ELFs from the virtio-blk boot disk (there is no boot payload).
7. **Kernel device access** — MMIO windows are seL4 device untypeds in BootInfo
   (`isDevice=1`): a driver receives a Frame cap retyped from the matching
   device untyped and calls `Page_Map` (device attributes). Device untyped
   selection must use the hardware fact (`device_untyped { device_id = .. }`
   for virtio-mmio: init scans for the virtio DeviceID; or `base = ..` for a
   physical-MMIO window). Do not rely on BootInfo slot order / a `device_index`:
   seL4 `create_untypeds_for_region` does not order device untypeds by slot.
8. **Display** — `virtio-gpud` owns the device/scanout; `displayd` (coreland server)
   owns the shared framebuffer arena, buffer acquire/release/present ownership
   and damage tracking. Linux `/dev/fb0`, Android `SurfaceFlinger`-like
   compositors and Wayland/X11 compositors stay in userland and talk to
   displayd; no compositing/window policy belongs to core servers.

## Repository-specific work

### easy-os-userland
* `build.sh`: remove `fetch_dep easy-os-easyrt`; depend on
  `easy-os-kernel` (`easyrt`, `easy-abi`) and `easy-os-coreland` (`easy-svc`).
* Move `manifest/` service description onto `easy-svc::manifest` (or make it
  a generator for it).
* Keep `idl/`, `wayland/`, `netlib/`, `tools/`; IDL-generated code should
  target `easy-svc::session` (`Request`/`Action::Reply`/`Reply`) instead of
  the removed `easyrt::Session`.
* **Wayland decision**: the Wayland wire protocol stack (`wayland/`) stays in
  userland as a library; the compositor (`wayland_compositor_rs`) is a
  *display policy* server and should live in `easy-os-userland/wayland` (or a
  separate repo), not in core `easy-os-coreland` — only the low-level
  `virtio-gpud` device server belongs to core servers.

### unixulator (linuxserver)
* Depend on `easy-os-kernel/easyrt` + `easy-svc`; port VFS lower to
  `vfsd` FsSession (`easy-svc::fs`); remove its own `virtio`-touching code
  (use `virtio-blkd`/`virtio-gpud`/`virtio-inputd`/`virtio-netd` servers).
* Startup argv/env from `easy-svc::startup`; `/dev/fb0` maps the arena Frame
  from `displayd` (same offsets) and forwards damage/present to `displayd`
  instead of launcher-named `fb0-buf` SharedPages.

### easy-os-darwulator
* Add an easyos backend using `easyrt` (`easy_entry!`) + `easy-svc`:
  startup page, `virtio-blkd` for persistence, `virtio-gpud` for display,
  `consoled`/`timerd` services; no private startup protocol.
* Share `font`/raster/framebuffer primitives with andrulator (propose a
  `easy-gfx` crate in `easy-os-userland`).

### easy-os-andrulator
* `andrulator-server` stays an **ordinary user-space server** started by `init`
  (manifest) — it must NOT become the kernel root task; the old `launch.rs`
  root-task/spawn_suspended pattern is replaced by `init` + startup page, the
  same as unixulator and compositors.
* Replace the local virtio-blk driver in `crates/server/src/store.rs` with
  the shared `virtio-blkd` server (or `easy-virtio` HAL).
* Display: use `displayd` (acquire framebuffer buffers, damage rectangles,
  present) backed by `virtio-gpud`; share the same buffer/damage protocol as
  unixulator's `/dev/fb0` path.
* Replace `easyrt::region_create_scatter`/`cap_slot_named`/`build_startup_page`
  with `easy-svc` equivalents (startup page, Frame + `Page_Map` shared
  regions, capability slots from the manifest).
* Use `consoled`/`timerd` servers instead of direct `clock_millis`/`sleep`.
* Share font/raster with darwulator.

### easy-os-zone
* `imagefs_rs` → retire in favour of `imagefsd` (same CUBEIMG1 format,
  shared FsSession protocol) or contribute CUBEIMG1 support to `imagefsd`.
* `easy-os-zone` (zone policy/orchestration) should spawn via `init`/`easy-svc::manifest`
  instead of its own `build_startup_page`/`spawn_suspended` sequence.
* `desktop_rs/gpud` → use `virtio-gpud` server + `virtual display` client
  library; `rngd` → use `virtio-rngd` server.
* Point `easyrt` at `easy-os-kernel` `main`.
