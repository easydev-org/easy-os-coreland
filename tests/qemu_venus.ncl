# QEMU virtio-gpu Venus (Vulkan) smoke: minimal system with the GPU server.
let platformd = import "../platformd/service.ncl" in
let consoled = import "../consoled/service.ncl" in
let timerd = import "../timerd/service.ncl" in
let virtio-gpud = import "../virtio-gpud/service.ncl" in
let venusprobe = import "../tests/venusprobe/service.ncl" in
{
  generation = 1,
  services = [
    platformd.apply {},
    consoled.apply {},
    timerd.apply {},
    virtio-gpud.apply {},
    venusprobe.apply { deps = ["virtio-gpud"] },
  ],
}
