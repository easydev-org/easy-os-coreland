# tests/dynchild/service.ncl — child for OP_SPAWN startup-strings regression.
let lib = import "../../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "dynchild",
  version = "0.1.0",
  kind = "server",
  provides = [],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
  ],
}
