# Minimal system for aarch64/riscv64 QEMU regression (issue #20):
# platform inventory + IRQ delivery (archprobe). Boots from the disk manifest.
let platform = import "../platform/service.ncl" in
let console = import "../console/service.ncl" in
let timer = import "../timer/service.ncl" in
let archprobe = import "../tests/archprobe/service.ncl" in
{
  generation = 1,
  services = [
    platform.apply {},
    console.apply {},
    timer.apply {},
    archprobe.apply { deps = ["platform"] },
  ],
}
