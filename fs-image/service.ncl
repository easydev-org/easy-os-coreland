# fs-image/service.ncl — declarative service description (flake-style).
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "fs-image",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 2, name = "fs-image" } ],
  options = {
    image_bits | default = 21, # 2 MiB legacy embedded-image window
    cache_bits | default = 21, # 2 MiB per metadata-cache arena frame
    cache_frames | default = 4, # 4 x 2 MiB = 8 MiB cache for large rootfs metadata
  },
  requires_of = fun opts => [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 15 }, # IF_STORE: read disk rootfs on demand
    { kind = "alloc_frame", bits = opts.image_bits },
  ]
  @ std.array.generate (fun _i => { kind = "alloc_frame", bits = opts.cache_bits }) opts.cache_frames,
}
