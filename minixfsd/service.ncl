# fs-minix/service.ncl — declarative service description (flake-style).
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "minixfsd",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 2, name = "minixfsd" } ],
  options = {
    data_bits | default = 20, # RAM untyped for the 4 KiB block-RPC Frame
  },
  requires_of = fun opts => [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 3 }, # IF_BLK_REQ: virtio-blkd block device
    { kind = "untyped", bits = opts.data_bits }, # RAM untyped for the 4 KiB data Frame
  ],
}
