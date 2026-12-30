# Minimal system for the fs-minix writable filesystem probe (P3.11/P3.13).
# fs-minix is the only IF_FS_OPEN provider, so minixprobe's kind-2 cap is
# fs-minix (in qemu_system.ncl the last kind-2 provider is vfsd).
let fs-minix = import "../fs-minix/service.ncl" in
let minixprobe = import "../tests/minixprobe/service.ncl" in
{
  generation = 1,
  services = [
    fs-minix.apply {},
    minixprobe.apply {},
  ],
}
