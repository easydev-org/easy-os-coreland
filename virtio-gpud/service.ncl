# virtio-gpu/service.ncl — declarative service description (flake-style).
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "virtio-gpud",
  version = "0.1.0",
  kind = "driver",
  provides = [ { kind = 8, name = "virtio-gpud" } ],
  options = {
    dma_bits | default = 22,   # 4 MiB DMA arena (contiguous PA; 3 MiB scanout)
    device_id | default = 16, # virtio DeviceID; init selects the device untyped by scanning for it
    width | default = 1024,
    height | default = 768,
    bpp | default = 32,
  },
  requires_of = fun opts => [
    { kind = "interface", kind_id = 22 }, # IF_PLATFORM: platform device inventory
    { kind = "dma_untyped", bits = opts.dma_bits },
    { kind = "own_ep" },
    { kind = "own_reply" },
  ],
  env_of = fun opts => [
    "DISPLAY_GEO=%{std.string.from_number opts.width}:%{std.string.from_number opts.height}:%{std.string.from_number opts.bpp}",
  ],
}
