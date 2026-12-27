# memmgr/service.ncl — dynamic RAM untyped manager (coreland memory broker).
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "memmgr",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 21, name = "memmgr" } ],
  options = {
    pool_bits | default = 24,   # 16 MiB pool untyped; split into child untypeds
  },
  requires_of = fun opts => [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "untyped", bits = opts.pool_bits },
  ],
  env_of = fun opts => [
    "MEMMGR_POOL_BITS=%{std.string.from_number opts.pool_bits}",
  ],
}
