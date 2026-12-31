# store/service.ncl — declarative service description (flake-style).
#
# store owns the shared virtio-blk disk device and serves the persistent
# three-region disk (boot A/B generations, content-addressed store, data).
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "stored",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 15, name = "stored" } ],
  options = {
    dma_bits | default = 21,   # 2 MiB DMA arena
    device_id | default = 2,   # virtio-blk DeviceID
  },
  requires_of = fun opts => [
    { kind = "interface", kind_id = 22 }, # IF_PLATFORM: platform device inventory
    { kind = "dma_untyped", bits = opts.dma_bits },
    { kind = "own_ep" },
    { kind = "own_reply" },
  ],
}
