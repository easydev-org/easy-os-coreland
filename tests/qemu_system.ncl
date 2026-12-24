# QEMU integration system: coreland base services + the `capcheck` probe.
let store = import "../store/service.ncl" in
let console = import "../console/service.ncl" in
let timer = import "../timer/service.ncl" in
let virtio-gpu = import "../virtio-gpu/service.ncl" in
let displayd = import "../displayd/service.ncl" in
let capcheck = import "../tests/capcheck/service.ncl" in
let bigsvc = import "../tests/bigsvc/service.ncl" in
let fs-image = import "../fs-image/service.ncl" in
{
  generation = 1,
  services = [
    store.apply {},
    console.apply {},
    timer.apply {},
    virtio-gpu.apply {},
    displayd.apply {
      options = { width = 128, height = 96, bpp = 32 },
      deps = ["virtio-gpu"],
      sc_budget = 200,
      sc_period = 1000,
      priority = 180,
    },
    capcheck.apply { deps = ["displayd", "timer"] },
    bigsvc.apply {},
    fs-image.apply { deps = ["store"] },
  ],
}
