# netstack/service.ncl — declarative service description (flake-style).
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "netstack",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 4, name = "netstack" } ],
  options = {
    net_if | default = 4, # virtio-net interface kind
  },
  requires_of = fun opts => [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = opts.net_if },
  ],
}
