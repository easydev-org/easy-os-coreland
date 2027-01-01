# zonemgr/service.ncl — coreland zone manager (mechanism layer).
# Owns zone bookkeeping (quota, generation, pid ownership) and delegates
# actual task creation to init's IF_INIT_CTL (single spawner).
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "zoned",
  version = "0.1.0",
  kind = "server",
  provides = [
    { kind = 13, name = "zone-ctl" },        # IF_ZONE_CTL (every zone service)
    { kind = 23, name = "zone-admin-ctl" },  # IF_ZONE_ADMIN_CTL (admins only)
  ],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 12 }, # IF_INIT_CTL (delegated spawn/kill)
    { kind = "interface", kind_id = 22 }, # IF_PLATFORM (DMA-domain teardown on zone exit)
    { kind = "interface", kind_id = 24, optional = true }, # IF_VMM (vmmd zone VM backend, optional: issue #27)
    { kind = "interface", kind_id = 27, optional = true }, # IF_RECONFIG (shared config evaluator, optional: P0-2)
  ],
}
