# tests/zoneprobe/service.ncl — zone manager (zonemgr) QEMU probe.
let lib = import "../../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "zoneprobe",
  version = "0.1.0",
  kind = "server",
  provides = [],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 13 }, # IF_ZONE_CTL (zone-ctl)
    { kind = "interface", kind_id = 23 }, # IF_ZONE_ADMIN_CTL (zone-admin-ctl)
  ],
}
