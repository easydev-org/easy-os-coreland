# Minimal aarch64 EL2 system for the vmmd VCPU smoke (P2.2):
# vmmd builds a stage-2 root + VCPU and runs a `hvc #0` guest -> VCPUFault.
let vmmd = import "../vmmd/service.ncl" in
let vmmprobe = import "../tests/vmmprobe/service.ncl" in
let consoled = import "../consoled/service.ncl" in
let timerd = import "../timerd/service.ncl" in
{
  generation = 1,
  services = [
    consoled.apply {},
    timerd.apply {},
    vmmd.apply {},
    vmmprobe.apply { deps = ["vmmd"] },
  ],
}
