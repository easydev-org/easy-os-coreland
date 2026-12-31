# virtio-input/service.ncl — declarative service description (flake-style).
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "virtio-inputd",
  version = "0.1.0",
  kind = "driver",
  provides = [ { kind = 9, name = "virtio-inputd" } ],
  options = {
    dma_bits | default = 21,   # 2 MiB DMA arena
    device_id | default = 18, # virtio DeviceID; init selects the device untyped by scanning for it
  },
  requires_of = fun opts => [
    { kind = "interface", kind_id = 22 }, # IF_PLATFORM: platform device inventory
    { kind = "dma_untyped", bits = opts.dma_bits },
    { kind = "own_ep" },
    { kind = "own_reply" },
  ],
}
