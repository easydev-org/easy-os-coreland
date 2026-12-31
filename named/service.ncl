# nameserver/service.ncl — declarative service description (flake-style).
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "named",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 7, name = "named" } ],
  options = {},
  requires = [ { kind = "own_ep" }, { kind = "own_reply" } ],
}
