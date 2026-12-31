# Minimal system for aarch64/riscv64 QEMU regression (issue #20):
# platformd inventory + IRQ delivery (archprobe). Boots from the disk manifest.
let platformd = import "../platformd/service.ncl" in
let consoled = import "../consoled/service.ncl" in
let timerd = import "../timerd/service.ncl" in
let archprobe = import "../tests/archprobe/service.ncl" in
{
  generation = 1,
  services = [
    platformd.apply {},
    consoled.apply {},
    timerd.apply {},
    archprobe.apply { deps = ["platformd"] },
  ],
}
