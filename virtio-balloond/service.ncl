# virtio-balloon/service.ncl — declarative service description (flake-style).
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "virtio-balloond",
  version = "0.1.0",
  kind = "driver",
  provides = [ { kind = 17, name = "virtio-balloond" } ],
  options = {
    dma_bits | default = 21,   # 2 MiB DMA arena
    device_id | default = 5, # virtio DeviceID; init selects the device untyped by scanning for it
  },
  requires_of = fun opts => [
    { kind = "interface", kind_id = 22 }, # IF_PLATFORM: platform device inventory
    { kind = "dma_untyped", bits = opts.dma_bits },
    { kind = "own_ep" },
    { kind = "own_reply" },
  ],
}
