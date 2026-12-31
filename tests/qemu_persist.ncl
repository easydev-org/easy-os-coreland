# Minimal system for the overlay persistence probe (P1 §10.2).
# minixfsd (writable lower) -> vfsd (overlay) -> persistprobe.
let minixfsd = import "../minixfsd/service.ncl" in
let vfsd = import "../vfsd/service.ncl" in
let persistprobe = import "../tests/persistprobe/service.ncl" in
{
  generation = 1,
  services = [
    minixfsd.apply {},
    vfsd.apply { deps = ["minixfsd"] },
    persistprobe.apply { deps = ["vfsd"] },
  ],
}
