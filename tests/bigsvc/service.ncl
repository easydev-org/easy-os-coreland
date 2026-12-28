# tests/bigsvc/service.ncl — >2 MiB service-image regression probe.
let lib = import "../../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "bigsvc",
  version = "0.1.0",
  kind = "server",
  provides = [],
  requires = [ { kind = "own_ep" }, { kind = "own_reply" } ],
}
