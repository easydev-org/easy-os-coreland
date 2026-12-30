# tests/capcheck/service.ncl — integration probe declared like any service.
let lib = import "../../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "capcheck",
  version = "0.1.0",
  kind = "server",
  provides = [],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 14 }, # IF_DISPLAY_MGR
    { kind = "interface", kind_id = 6 },  # IF_TIMER
    { kind = "untyped", bits = 22 },      # RAM untyped for self-allocation (4 MiB: 2 MiB bulk FsSession frame)
    { kind = "interface", kind_id = 2 },  # IF_FS_OPEN (fs-image, disk rootfs)
    { kind = "interface", kind_id = 15 }, # IF_STORE (boot generation A/B API, P3.12)
  ],
}
