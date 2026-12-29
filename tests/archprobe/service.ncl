# tests/archprobe/service.ncl — aarch64/riscv64 platform inventory + IRQ probe (issue #20).
let lib = import "../../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "archprobe",
  version = "0.1.0",
  kind = "server",
  provides = [],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 22 }, # IF_PLATFORM
    { kind = "untyped", bits = 20 },      # Notification retype
  ],
}
