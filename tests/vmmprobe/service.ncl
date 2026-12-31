# tests/vmmprobe/service.ncl — vmmd protocol QEMU probe.
let lib = import "../../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "vmmprobe",
  version = "0.1.0",
  kind = "server",
  provides = [],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 24 }, # IF_VMM (vmmd)
  ],
}
