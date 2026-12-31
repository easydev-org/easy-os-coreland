# fs-sqfs/service.ncl — declarative service description (flake-style).
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "sqfsd",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 2, name = "sqfsd" } ],
  options = {
    image_bits | default = 21, # 2 MiB image window
  },
  requires_of = fun opts => [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "alloc_frame", bits = opts.image_bits },
  ],
}
