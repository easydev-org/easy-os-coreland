# tests/dynprobe/service.ncl — dynamic spawn / wait / kill probe (issue #10).
let lib = import "../../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "dynprobe",
  version = "0.1.0",
  kind = "server",
  provides = [],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 12 }, # IF_INIT_CTL
    { kind = "interface", kind_id = 6 },  # IF_TIMER
    { kind = "interface", kind_id = 14 }, # IF_DISPLAY_MGR (DisplayClient)
    { kind = "interface", kind_id = 7 },  # IF_NAME (NameClient)
    { kind = "untyped", bits = 20 },      # Frame for NameClient::list
    { kind = "interface", kind_id = 4 },  # IF_NET_REQ (netstack policy)
    { kind = "interface", kind_id = 22 }, # IF_PLATFORM (device inventory)
  ],
}
