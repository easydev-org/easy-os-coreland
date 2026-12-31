# tests/persistprobe/service.ncl — overlay persistence probe (P1 §10.2).
let lib = import "../../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "persistprobe",
  version = "0.1.0",
  kind = "server",
  provides = [],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 2 }, # IF_FS_OPEN (vfsd overlay over minixfsd)
  ],
}
