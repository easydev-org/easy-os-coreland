# tests/zonepolicyd/service.ncl — zone-policy resident reconcile daemon.
let lib = import "../../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "zonepolicyd",
  version = "0.1.0",
  kind = "server",
  provides = [],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 23 }, # IF_ZONE_ADMIN_CTL (zone-admin-ctl)
  ],
}
