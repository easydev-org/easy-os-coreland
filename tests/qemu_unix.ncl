# Minimal system for the AF_UNIX socketpair + SCM_RIGHTS QEMU probe (P2-3).
# zoned needs IF_ZONE_CTL (cross-zone authorization), and its manifest
# requires IF_INIT_CTL / IF_PLATFORM / IF_VMM providers (platformd + vmmd).
let platformd = import "../platformd/service.ncl" in
let vmmd = import "../vmmd/service.ncl" in
let zoned = import "../zoned/service.ncl" in
let unixd = import "../unixd/service.ncl" in
let unixprobe = import "../tests/unixprobe/service.ncl" in
{
  generation = 1,
  services = [
    platformd.apply {},
    vmmd.apply {},
    zoned.apply { deps = ["platformd", "vmmd"] },
    unixd.apply { deps = ["zoned"] },
    unixprobe.apply { deps = ["unixd"] },
  ],
}
