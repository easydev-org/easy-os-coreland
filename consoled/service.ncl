# console/service.ncl — declarative service description (flake-style).
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "consoled",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 5, name = "consoled" } ],
  options = {},
  requires = [ { kind = "own_ep" }, { kind = "own_reply" } ],
}
