# vfsd/service.ncl — declarative service description (flake-style).
#
# vfsd is the writable copy-on-write overlay daemon over a lower fs server.
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "vfsd",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 2, name = "vfsd" } ],
  options = {
    shm_bits | default = 12,     # 4 KiB shared session frame
    arena_bits | default = 22,   # 4 MiB overlay arena
    paths_bits | default = 16,   # 64 KiB path storage
    lower_fs | default = 2,      # interface kind of the lower fs server
  },
  requires_of = fun opts => [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = opts.lower_fs },
    { kind = "own_reply" },
    { kind = "alloc_frame", bits = opts.shm_bits },
    { kind = "alloc_frame", bits = opts.arena_bits },
    { kind = "alloc_frame", bits = opts.paths_bits },
  ],
}
