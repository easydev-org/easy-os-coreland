# QEMU integration system: coreland base services + the `capcheck` probe.
let store = import "../store/service.ncl" in
let console = import "../console/service.ncl" in
let timer = import "../timer/service.ncl" in
let nameserver = import "../nameserver/service.ncl" in
let netstack = import "../netstack/service.ncl" in
let platform = import "../platform/service.ncl" in
let virtio-net = import "../virtio-net/service.ncl" in
let virtio-gpu = import "../virtio-gpu/service.ncl" in
let displayd = import "../displayd/service.ncl" in
let capcheck = import "../tests/capcheck/service.ncl" in
let bigsvc = import "../tests/bigsvc/service.ncl" in
let fs-image = import "../fs-image/service.ncl" in
let fs-minix = import "../fs-minix/service.ncl" in
let minixprobe = import "../tests/minixprobe/service.ncl" in
let memmgr = import "../memmgr/service.ncl" in
let memcheck = import "../tests/memcheck/service.ncl" in
let safecheck = import "../tests/safecheck/service.ncl" in
let resilience = import "../tests/resilience/service.ncl" in
let bigpool = import "../tests/bigpool/service.ncl" in
let dynprobe = import "../tests/dynprobe/service.ncl" in
let vfsd = import "../vfsd/service.ncl" in
let vfsprobe = import "../tests/vfsprobe/service.ncl" in
let dynchild = import "../tests/dynchild/service.ncl" in
{
  generation = 1,
  services = [
    # platform mechanism service: device inventory endpoint (IF_PLATFORM).
    # Listed first so drivers obtain their MMIO Frame caps from it at startup.
    platform.apply {},
    store.apply {},
    console.apply {},
    # issue #11 probe: a declared 128 MiB untyped (== the old arena cap) must
    # be carved from init's boot untyped, not sized into the service arena.
    bigpool.apply {},
    timer.apply {},
    nameserver.apply {},
    virtio-net.apply {},
    netstack.apply { deps = ["virtio-net"] },
    virtio-gpu.apply {},
    # 1024x768x32 x3 buffers = 9 MiB -> 5 x 2 MiB arena Frames (issue #2 item 4).
    displayd.apply {
      options = { width = 1024, height = 768, bpp = 32 },
      deps = ["virtio-gpu"],
      sc_budget = 200,
      sc_period = 1000,
      priority = 180,
    },
    # P3.11: writable Minix v1 filesystem server listed BEFORE fs-image so
    # the last IF_FS_OPEN provider before vfsd is still fs-image; minixprobe
    # is listed right after fs-minix so it gets fs-minix as its provider.
    fs-minix.apply {},
    minixprobe.apply { deps = ["fs-minix"] },
    fs-image.apply { deps = ["store"] },
    # issue #12 probe: chained IF_FS_OPEN resolution fs-image -> vfsd -> probe.
    vfsd.apply { deps = ["fs-image"] },
    vfsprobe.apply { deps = ["vfsd"] },
    # 32 MiB pool: the safe-Rust probe grows a >16 MiB Vec through memmgr
    # (issue #6/#36: the old 4096-slot table capped growth at ~16 MiB).
    memmgr.apply { options = { pool_bits = 25 } },
    capcheck.apply { deps = ["displayd", "timer", "fs-image"] },
    # issue #10 probe: IF_INIT_CTL dynamic OP_SPAWN / OP_WAIT / OP_KILL.
    dynprobe.apply { deps = ["timer", "displayd", "nameserver", "netstack", "platform"] },
    # issue #15 spawn-with-startup-strings child (idle unless spawned with marker)
    dynchild.apply {},
    bigsvc.apply {},
    # issue #4 probe: >8 startup caps + dynamic RAM via IF_MEMMGR.
    memcheck.apply { deps = ["memmgr", "timer"] },
    # safe-Rust probe: #![deny(unsafe_code)] service over easyrt::safe/easy-alloc.
    safecheck.apply { deps = ["memmgr", "timer"] },
    # fault-supervision / IF_INIT_CTL probe: faults once, init respawns it.
    resilience.apply {},
  ],
}
