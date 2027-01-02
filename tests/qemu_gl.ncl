# QEMU virtio-gpu-gl (virgl) 3D smoke: minimal system with the GPU server.
let platformd = import "../platformd/service.ncl" in
let consoled = import "../consoled/service.ncl" in
let timerd = import "../timerd/service.ncl" in
let virtio-gpud = import "../virtio-gpud/service.ncl" in
let gpuprobe = import "../tests/gpuprobe/service.ncl" in
{
  generation = 1,
  services = [
    platformd.apply {},
    consoled.apply {},
    timerd.apply {},
    virtio-gpud.apply {},
    gpuprobe.apply { deps = ["virtio-gpud"] },
  ],
}
