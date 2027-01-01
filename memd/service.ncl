# memmgr/service.ncl — dynamic RAM untyped manager (coreland memory broker).
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "memd",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 21, name = "memd" } ],
  options = {
    # 128 MiB pool untyped (8 x 16 MiB arenas): a lator's DEX parser / guest
    # heap needs several 16 MiB easy-alloc growth chunks; the old 16 MiB
    # default could not even satisfy one 16 MiB chunk (issue #30).
    pool_bits | default = 27,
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
