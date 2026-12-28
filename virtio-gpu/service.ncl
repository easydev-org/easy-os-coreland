# virtio-gpu/service.ncl — declarative service description (flake-style).
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "virtio-gpu",
  version = "0.1.0",
  kind = "driver",
  provides = [ { kind = 8, name = "virtio-gpu" } ],
  options = {
    dma_bits | default = 21,   # 2 MiB DMA arena
    device_id | default = 16, # virtio DeviceID; init selects the device untyped by scanning for it
    width | default = 1024,
    height | default = 768,
    bpp | default = 32,
  },
  requires_of = fun opts => [
    { kind = "interface", kind_id = 22 }, # IF_PLATFORM: platform device inventory
    { kind = "alloc_frame", bits = opts.dma_bits },
    { kind = "own_ep" },
    { kind = "own_reply" },
    # Second 2 MiB DMA Frame (cap slots 4..): seL4's largest RAM Frame is
    # 2 MiB, and the 1024x768x32 scanout resource is 3 MiB. easy-virtio maps
    # consecutive 2 MiB DMA Frames as one contiguous arena when physically
    # contiguous.
    { kind = "alloc_frame", bits = opts.dma_bits },
  ],
  env_of = fun opts => [
    "DISPLAY_GEO=%{std.string.from_number opts.width}:%{std.string.from_number opts.height}:%{std.string.from_number opts.bpp}",
  ],
}
