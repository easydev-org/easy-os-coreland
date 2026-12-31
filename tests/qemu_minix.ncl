# Minimal system for the minixfsd writable filesystem probe (P3.11/P3.13).
# minixfsd is the only IF_FS_OPEN provider, so minixprobe's kind-2 cap is
# minixfsd (in qemu_system.ncl the last kind-2 provider is vfsd).
let minixfsd = import "../minixfsd/service.ncl" in
let minixprobe = import "../tests/minixprobe/service.ncl" in
let virtio_blkd = import "../virtio-blkd/service.ncl" in
let platformd = import "../platformd/service.ncl" in
{
  generation = 1,
  services = [
    platformd.apply {},
    virtio_blkd.apply { deps = ["platformd"] },
    minixfsd.apply { deps = ["virtio-blkd"] },
    minixprobe.apply {},
  ],
}
