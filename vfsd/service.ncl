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
    shm_bits | default = 21,     # 2 MiB shared session frame (issue #21: large-I/O forwarding)
    arena_bits | default = 21,   # 2 MiB per overlay arena Frame
    arena_frames | default = 4,  # 4 x 2 MiB = 8 MiB overlay arena (issue #16)
    paths_bits | default = 21,   # 2 MiB path storage (issue #16)
    lower_fs | default = 2,      # interface kind of the lower fs server
  },
  requires_of = fun opts => [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = opts.lower_fs },
    { kind = "own_reply" },
    { kind = "alloc_frame", bits = opts.shm_bits },
  ]
  @ std.array.generate (fun _i => { kind = "alloc_frame", bits = opts.arena_bits }) opts.arena_frames
  @ [ { kind = "alloc_frame", bits = opts.paths_bits } ],
}
