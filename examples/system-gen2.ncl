# Second generation of the example system — staged into the inactive A/B slot
# of the disk image (`easy-manifests --disk out.img --nickel examples/system.ncl
# --next-nickel examples/system-gen2.ncl ...`).
let stored = import "../stored/service.ncl" in
let consoled = import "../consoled/service.ncl" in
let timerd = import "../timerd/service.ncl" in
let virtio-gpud = import "../virtio-gpud/service.ncl" in
let displayd = import "../displayd/service.ncl" in
{
  generation = 2,
  services = [
    stored.apply {},
    consoled.apply {},
    timerd.apply {},
    virtio-gpud.apply {},
    displayd.apply {
      options = { width = 160, height = 120, bpp = 32 },
      deps = ["virtio-gpud"],
      sc_budget = 300,
      sc_period = 1000,
      priority = 180,
    },
  ],
}
