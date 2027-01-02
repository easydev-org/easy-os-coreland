# tests/gpuprobe/service.ncl — virtio-gpu 3D (VIRGL) probe (GL smoke).
let lib = import "../../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "gpuprobe",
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
