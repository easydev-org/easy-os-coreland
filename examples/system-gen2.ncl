# Second generation of the example system — staged into the inactive A/B slot
# of the disk image (`easy-manifests --disk out.img --nickel examples/system.ncl
# --next-nickel examples/system-gen2.ncl ...`).
let store = import "../store/service.ncl" in
let console = import "../console/service.ncl" in
let timer = import "../timer/service.ncl" in
let virtio-gpu = import "../virtio-gpu/service.ncl" in
let displayd = import "../displayd/service.ncl" in
{
  generation = 2,
  services = [
    store.apply {},
    console.apply {},
    timer.apply {},
    virtio-gpu.apply {},
    displayd.apply {
      options = { width = 160, height = 120, bpp = 32 },
      deps = ["virtio-gpu"],
      sc_budget = 300,
      sc_period = 1000,
      priority = 180,
    },
  ],
}
