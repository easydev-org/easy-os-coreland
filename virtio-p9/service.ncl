# virtio-p9/service.ncl — declarative service description (flake-style).
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "virtio-p9",
  version = "0.1.0",
  kind = "driver",
  provides = [ { kind = 2, name = "virtio-p9" } ],
  options = {
    dma_bits | default = 21,   # 2 MiB DMA arena
    device_id | default = 9, # virtio DeviceID; init selects the device untyped by scanning for it
  },
  requires_of = fun opts => [
    { kind = "interface", kind_id = 22 }, # IF_PLATFORM: platform device inventory
    { kind = "alloc_frame", bits = opts.dma_bits },
    { kind = "own_ep" },
    { kind = "own_reply" },
  ],
}
