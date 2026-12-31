# tests/unixprobe/service.ncl — AF_UNIX socketpair + SCM_RIGHTS probe.
let lib = import "../../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "unixprobe",
  version = "0.1.0",
  kind = "server",
  provides = [],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 25 }, # IF_AF_UNIX (unixd)
  ],
}
