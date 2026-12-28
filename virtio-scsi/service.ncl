# virtio-scsi/service.ncl — declarative service description (flake-style).
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "virtio-scsi",
  version = "0.1.0",
  kind = "driver",
  provides = [ { kind = 3, name = "virtio-scsi" } ],
  options = {
    dma_bits | default = 21,   # 2 MiB DMA arena
    device_id | default = 8, # virtio DeviceID; init selects the device untyped by scanning for it
  },
  requires_of = fun opts => [
    { kind = "interface", kind_id = 22 }, # IF_PLATFORM: platform device inventory
    { kind = "alloc_frame", bits = opts.dma_bits },
    { kind = "own_ep" },
    { kind = "own_reply" },
  ],
}
