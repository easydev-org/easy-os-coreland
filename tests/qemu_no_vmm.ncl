# Minimal system for issue #27: zoned WITHOUT vmmd (optional IF_VMM must be
# satisfied by a null cap at the startup slot, not a manifest error).
# timerd is included so zoneprobe can spawn a real service in the zone.
let platformd = import "../platformd/service.ncl" in
let timerd = import "../timerd/service.ncl" in
let zoned = import "../zoned/service.ncl" in
let zoneprobe = import "../tests/zoneprobe/service.ncl" in
{
  generation = 1,
  services = [
    platformd.apply {},
    timerd.apply {},
    zoned.apply { deps = ["platformd"], env = [ "ZONE_PLAN=idx=7;zone=plan-7;preset=vm;quota=3;services=;dma=;vm=1" ] },
    zoneprobe.apply { deps = ["zoned"] },
  ],
}
