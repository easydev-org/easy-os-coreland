# tests/memcheck/service.ncl — QEMU integration probe for issue #4.
#
# Declares MORE THAN 8 capability requirements on purpose: init must list every
# granted cap in the startup page (no 8-cap truncation) and the probe verifies
# that startup::cap_slot(8) and startup::cap_slot(9) resolve to its last two
# RAM untyped caps.
let lib = import "../../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "memcheck",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 7, name = "memcheck" } ],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 21 }, # IF_MEMMGR
    { kind = "interface", kind_id = 6 },  # IF_TIMER
    { kind = "untyped", bits = 14 },      # extra RAM untyped #1 (16 KiB)
    { kind = "untyped", bits = 14 },      # extra RAM untyped #2 (16 KiB)
    { kind = "untyped", bits = 14 },      # extra RAM untyped #3 (16 KiB)
    { kind = "untyped", bits = 14 },      # extra RAM untyped #4 (16 KiB)
    { kind = "untyped", bits = 14 },      # extra RAM untyped #5 (16 KiB) -> slot 8
    { kind = "untyped", bits = 14 },      # extra RAM untyped #6 (16 KiB) -> slot 9
  ],
}
