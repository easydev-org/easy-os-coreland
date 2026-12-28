# tests/vfsprobe/service.ncl — chained interface resolution probe (issue #12).
# fs-image provides IF_FS_OPEN (2); vfsd provides IF_FS_OPEN (2) and requires
# IF_FS_OPEN as its lower backend (self excluded -> fs-image); vfsprobe
# requires IF_FS_OPEN and is listed after vfsd -> gets vfsd (overlay).
let lib = import "../../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "vfsprobe",
  version = "0.1.0",
  kind = "server",
  provides = [],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 2 }, # IF_FS_OPEN (vfsd overlay)
  ],
}
