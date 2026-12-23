# Migration to the shared servers (issue template)

Status: `easy-os-servers` branch `sel4-align` has been rewritten for the
seL4 ABI. The plan for every other repository:

1. **easyrt dependency** — point `easyrt` at
   `easydev-org/easy-os-kernel` branch `sel4-align` (the old
   `easy-os-easyrt` repo was deleted and merged into the kernel repo).
   The ABI is the shared `easy-abi` crate; all old easyos extension APIs
   (`Session/Server/ClientSession`, `SharedBuffer`, `endpoint_named`,
   `cap_copy_named`, `spawn_suspended`, `build_startup_page`, `region_*`,
   `SYS_LOG/EXIT/SLEEP/SELF/INVOKE`) are gone.
2. **Service framework** — depend on `easy-svc` instead of reimplementing
   IPC/session/reply/startup/fs wire protocol.
3. **Drivers** — use the shared `virtio-blk`/`virtio-net`/`virtio-gpu`/
   `virtio-input`/`virtio-rng` servers (built on external `virtio-core`)
   instead of hand-written virtio-mmio loops.
4. **Filesystem** — clients talk to `vfsd` (shared FsSession protocol); lower
   layers are `fs-image`/`fs-minix`/`fs-sqfs`. Local `imagefs_rs` and
   `linuxserver` VFS lower should become `vfsd` clients.
5. **Spawning/startup** — `init` is the single service manager. Cube/zone/
   compat servers should produce an `easy-svc::manifest` archive (or keep their
   own orchestration but reuse the `easy-svc::startup` page convention and
   `loader` layout) instead of duplicating TCB/VSpace setup.

## Repository-specific work

### easy-os-userland
* `build.sh`: remove `fetch_dep easy-os-easyrt`; depend on
  `easy-os-kernel` (`easyrt`, `easy-abi`) and `easy-os-servers` (`easy-svc`).
* Move `manifest/` service description onto `easy-svc::manifest` (or make it
  a generator for it).
* Keep `idl/`, `wayland/`, `netlib/`, `tools/`; IDL-generated code should
  target `easy-svc::session` (`Request`/`Action::Reply`/`Reply`) instead of
  the removed `easyrt::Session`.
* **Wayland decision**: the Wayland wire protocol stack (`wayland/`) stays in
  userland as a library; the compositor (`wayland_compositor_rs`) is a
  *display policy* server and should live in `easy-os-userland/wayland` (or a
  separate repo), not in core `easy-os-servers` — only the low-level
  `virtio-gpu` device server belongs to core servers.

### unixulator (linuxserver)
* Depend on `easy-os-kernel/easyrt` + `easy-svc`; port VFS lower to
  `vfsd` FsSession (`easy-svc::fs`); remove its own `virtio`-touching code
  (use `virtio-blk`/`virtio-gpu`/`virtio-input`/`virtio-net` servers).
* Startup argv/env from `easy-svc::startup`; shared display frames via
  `virtio-gpu` server (gpud path).

### easy-os-darwulator
* Add an easyos backend using `easyrt` (`easy_entry!`) + `easy-svc`:
  startup page, `virtio-blk` for persistence, `virtio-gpu` for display,
  `console`/`timer` services; no private startup protocol.
* Share `font`/raster/framebuffer primitives with andrulator (propose a
  `easy-gfx` crate in `easy-os-userland`).

### easy-os-andrulator
* Replace the local virtio-blk driver in `crates/server/src/store.rs` with
  the shared `virtio-blk` server (or `easy-virtio` HAL).
* Replace `easyrt::region_create_scatter`/`cap_slot_named`/`build_startup_page`
  with `easy-svc` equivalents (startup page, Frame + `Page_Map` shared
  regions, capability slots from the manifest).
* Use `console`/`timer` servers instead of direct `clock_millis`/`sleep`.
* Share font/raster with darwulator.

### easy-os-cube
* `imagefs_rs` → retire in favour of `fs-image` (same CUBEIMG1 format,
  shared FsSession protocol) or contribute CUBEIMG1 support to `fs-image`.
* `cube_rs` runtime/orchestration should spawn via `init`/`easy-svc::manifest`
  instead of its own `build_startup_page`/`spawn_suspended` sequence.
* `desktop_rs/gpud` → use `virtio-gpu` server + `virtual display` client
  library; `rngd` → use `virtio-rng` server.
* Point `easyrt` at `easy-os-kernel` `sel4-align`.
