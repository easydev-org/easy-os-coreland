# tests/venusprobe/service.ncl — virtio-gpu Venus (Vulkan) probe (Venus smoke).
let lib = import "../../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "venusprobe",
  version = "0.1.0",
  kind = "server",
  provides = [],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 8 },  # IF_DISPLAY (virtio-gpud)
    { kind = "untyped", bits = 22 },      # RAM untyped for probe Frames
  ],
}
