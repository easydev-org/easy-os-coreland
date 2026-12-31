# Example system configuration — evaluated directly by `easy-manifests`
# (no JSON intermediate). Each repository's `service.ncl` is imported and
# parameterized through its `options`; `apply` merges the override over the
# defaults and derives env/argv/resources.
let platformd = import "../platformd/service.ncl" in
let stored = import "../stored/service.ncl" in
let consoled = import "../consoled/service.ncl" in
let timerd = import "../timerd/service.ncl" in
let virtio-gpud = import "../virtio-gpud/service.ncl" in
let displayd = import "../displayd/service.ncl" in
{
  generation = 1,
  services = [
    platformd.apply {},
    stored.apply {},
    consoled.apply {},
    timerd.apply {},
    virtio-gpud.apply {},
    displayd.apply {
      options = { width = 128, height = 96, bpp = 32 },
      deps = ["virtio-gpud"],
      sc_budget = 200,
      sc_period = 1000,
      priority = 180,
    },
  ],
}
