# tests/capcheck/service.ncl — integration probe declared like any service.
let lib = import "../../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "capcheck",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 7, name = "capcheck" } ],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 14 }, # IF_DISPLAY_MGR
    { kind = "interface", kind_id = 6 },  # IF_TIMER
    { kind = "untyped", bits = 20 },      # RAM untyped for self-allocation
    { kind = "interface", kind_id = 2 },  # IF_FS_OPEN (fs-image, disk rootfs)
  ],
}
