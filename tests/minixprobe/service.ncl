# tests/minixprobe/service.ncl — fs-minix writable filesystem persistence probe.
# Requires a block Frame (image_bits) holding a Minix v1 image; writes a file
# and reads it back through the fs-minix FsSession server (P3.11).
let lib = import "../../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "minixprobe",
  version = "0.1.0",
  kind = "server",
  provides = [],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "untyped", bits = 20 },     # RAM untyped for the FsClient scratch Frame
    { kind = "interface", kind_id = 2 }, # IF_FS_OPEN (minixfsd)
  ],
}
