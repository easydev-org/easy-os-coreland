# nameserver/service.ncl — declarative service description (flake-style).
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "nameserver",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 7, name = "nameserver" } ],
  options = {},
  requires = [ { kind = "own_ep" }, { kind = "own_reply" } ],
}
