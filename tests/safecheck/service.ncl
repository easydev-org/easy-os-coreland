# tests/safecheck/service.ncl — QEMU probe for the safe-Rust service layer.
#
# The probe itself is #![deny(unsafe_code)]: it only uses easyrt::safe and
# easy-alloc. It declares 2 untypeds (one for page tables, one for the heap)
# plus IF_MEMMGR and IF_TIMER.
let lib = import "../../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "safecheck",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 7, name = "safecheck" } ],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 21 }, # IF_MEMMGR
    { kind = "interface", kind_id = 6 },  # IF_TIMER
    { kind = "untyped", bits = 20 },      # page-table untyped
    { kind = "untyped", bits = 20 },      # static-heap / fallback untyped
  ],
}
