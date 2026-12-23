# virtio-vsock/service.ncl — declarative service description (flake-style).
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "virtio-vsock",
  version = "0.1.0",
  kind = "driver",
  provides = [ { kind = 4, name = "virtio-vsock" } ],
  options = {
    dma_bits | default = 21,   # 2 MiB DMA arena
    device_index | default = 0, # n-th seL4 device untyped (virtio-mmio window)
  },
  requires_of = fun opts => [
    { kind = "device_untyped", index = opts.device_index },
    { kind = "alloc_frame", bits = opts.dma_bits },
    { kind = "own_ep" },
    { kind = "own_reply" },
  ],
}
