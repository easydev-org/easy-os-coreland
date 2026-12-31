# unixd/service.ncl — AF_UNIX socketpair + SCM_RIGHTS daemon (POSIX gap 10.5).
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "unixd",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 25, name = "af_unix" } ],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 13 }, # IF_ZONE_CTL (cross-zone edge check)
  ],
}
