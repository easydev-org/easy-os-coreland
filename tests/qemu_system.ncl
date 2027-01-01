# QEMU integration system: coreland base services + the `capcheck` probe.
let stored = import "../stored/service.ncl" in
let consoled = import "../consoled/service.ncl" in
let timerd = import "../timerd/service.ncl" in
let named = import "../named/service.ncl" in
let netd = import "../netd/service.ncl" in
let platformd = import "../platformd/service.ncl" in
let virtio-netd = import "../virtio-netd/service.ncl" in
let virtio-gpud = import "../virtio-gpud/service.ncl" in
let displayd = import "../displayd/service.ncl" in
let capcheck = import "../tests/capcheck/service.ncl" in
let bigsvc = import "../tests/bigsvc/service.ncl" in
let imagefsd = import "../imagefsd/service.ncl" in
let memd = import "../memd/service.ncl" in
let memcheck = import "../tests/memcheck/service.ncl" in
let safecheck = import "../tests/safecheck/service.ncl" in
let resilience = import "../tests/resilience/service.ncl" in
let bigpool = import "../tests/bigpool/service.ncl" in
let dynprobe = import "../tests/dynprobe/service.ncl" in
let zoned = import "../zoned/service.ncl" in
let vmmd = import "../vmmd/service.ncl" in
let vmmprobe = import "../tests/vmmprobe/service.ncl" in
let zoneprobe = import "../tests/zoneprobe/service.ncl" in
let zonepolicyprobe = import "../tests/zonepolicyprobe/service.ncl" in
let vfsd = import "../vfsd/service.ncl" in
let vfsprobe = import "../tests/vfsprobe/service.ncl" in
let dynchild = import "../tests/dynchild/service.ncl" in
{
  generation = 1,
  services = [
    # platformd mechanism service: device inventory endpoint (IF_PLATFORM).
    # Listed first so drivers obtain their MMIO Frame caps from it at startup.
    platformd.apply {},
    stored.apply {},
    consoled.apply {},
    # issue #11 probe: a declared 128 MiB untyped (== the old arena cap) must
    # be carved from init's boot untyped, not sized into the service arena.
    bigpool.apply {},
    timerd.apply {},
    named.apply {},
    virtio-netd.apply {},
    netd.apply { deps = ["virtio-netd"] },
    virtio-gpud.apply {},
    # 1024x768x32 x3 buffers = 9 MiB -> 5 x 2 MiB arena Frames (issue #2 item 4).
    displayd.apply {
      options = { width = 1024, height = 768, bpp = 32 },
      deps = ["virtio-gpud"],
      sc_budget = 200,
      sc_period = 1000,
      priority = 180,
    },
    imagefsd.apply { deps = ["stored"] },
    # issue #12 probe: chained IF_FS_OPEN resolution imagefsd -> vfsd -> probe.
    vfsd.apply { deps = ["imagefsd"] },
    vfsprobe.apply { deps = ["vfsd"] },
    # 32 MiB pool for the 1 GiB QEMU regression: the default is now 128 MiB
    # (issue #30) but this manifest also carves bigpool's 128 MiB untyped, and
    # a 1 GiB VM does not have room for 26 service arenas + both pools. The
    # safe-Rust probe only grows a >16 MiB Vec (issue #6/#36).
    memd.apply { options = { pool_bits = 25 } },
    capcheck.apply { deps = ["displayd", "timerd", "imagefsd"] },
    # ring-3 VMM over the seL4 VCPU ABI (minimal guest: CPUID + HLT exits).
    # Listed before zoned so zoned's optional IF_VMM cap resolves to vmmd
    # (P3.1 zone VM backend).
    vmmd.apply {},
    # coreland zone manager (mechanism): zone-ctl/zone-admin-ctl over init.
    # ZONE_PLAN (easy-os-zone `zone-plan --zone-env` line format) is applied
    # at startup: zone 7 gets quota 3 + a vmmd VM (1 guest page).
    zoned.apply { env = [ "ZONE_PLAN=idx=7;zone=plan-7;preset=vm;quota=3;services=;dma=;vm=1", "ZONE_RECONFIG_PLAN=3=timerd" ] },
    # issue #10 probe: IF_INIT_CTL dynamic OP_SPAWN / OP_WAIT / OP_KILL.
    dynprobe.apply { deps = ["timerd", "displayd", "named", "netd", "platformd"] },
    # issue #15 spawn-with-startup-strings child (idle unless spawned with marker)
    dynchild.apply {},
    bigsvc.apply {},
    # issue #4 probe: >8 startup caps + dynamic RAM via IF_MEMMGR.
    memcheck.apply { deps = ["memd", "timerd"] },
    # safe-Rust probe: #![deny(unsafe_code)] service over easyrt::safe/easy-alloc.
    safecheck.apply { deps = ["memd", "timerd"] },
    # fault-supervision / IF_INIT_CTL probe: faults once, init respawns it.
    resilience.apply {},
    # zone manager probe (last: it spawns/kills dynamic instances): zone-ctl /
    # zone-admin-ctl spawn/kill/quota/gen.
    zoneprobe.apply { deps = ["zoned"] },
    # easy-os-zone policy driver probe (P0-2): reconcile/self-heal over zoned
    # OP_SPAWN/KILL/PID_ALIVE (2 replicas -> kill -> restart -> max_restarts ->
    # unhealthy).
    zonepolicyprobe.apply { deps = ["zoned"] },
    # vmmd protocol probe: ping / vm_create / vcpu_run (cpuid+hlt) / exitinfo / destroy.
    vmmprobe.apply { deps = ["vmmd"] },
  ],
}
