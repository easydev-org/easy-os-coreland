# cprobe — C server probe for the easy-svc C ABI (P1-6).
let lib = import "../../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "cprobe",
  version = "0.1.0",
  kind = "server",
  provides = [],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 6 }, # IF_TIMER
  ],
}
