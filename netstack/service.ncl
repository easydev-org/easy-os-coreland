# netstack/service.ncl — TCP/IP stack over the shared virtio-net device server.
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "netstack",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 4, name = "netstack" } ],
  options = {
    net_if | default = 18, # IF_NET_DEV: virtio-net raw-frame interface kind
    scratch_bits | default = 12, # 4 KiB frame for TX/RX bulk data
  },
  requires_of = fun opts => [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = opts.net_if },
    { kind = "alloc_frame", bits = opts.scratch_bits },
  ],
}
