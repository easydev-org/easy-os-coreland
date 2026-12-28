# tests/resilience/service.ncl — fault-supervision and IF_INIT_CTL probe.
#
# The service is spawned with the `always` restart policy: on its first start
# it exercises init's IF_INIT_CTL control endpoint and then faults on purpose;
# init's fault supervisor reclaims its arena and respawns it from the cached
# clean image frames, and the restarted instance reports RESILIENCE_OK.
let lib = import "../../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "resilience",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 7, name = "resilience" } ],
  restart = "always",
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 12 }, # IF_INIT_CTL (root task init)
    { kind = "untyped", bits = 20 },
  ],
}
