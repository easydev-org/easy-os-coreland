# tests/bigpool/service.ncl — issue #11 regression probe: a declared 128 MiB
# untyped plus base objects exceeds the old 128 MiB service-arena cap.
let lib = import "../../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "bigpool",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 7, name = "bigpool" } ],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "untyped", bits = 27 },  # 128 MiB pool
  ],
}
