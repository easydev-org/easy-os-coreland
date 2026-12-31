# tests/zonepolicyprobe/service.ncl — zone-policy (reconcile/self-heal) QEMU probe.
let lib = import "../../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "zonepolicyprobe",
  version = "0.1.0",
  kind = "server",
  provides = [],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 23 }, # IF_ZONE_ADMIN_CTL (zone-admin-ctl)
  ],
}
