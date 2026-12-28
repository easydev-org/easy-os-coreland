# Example system configuration — evaluated directly by `easy-manifests`
# (no JSON intermediate). Each repository's `service.ncl` is imported and
# parameterized through its `options`; `apply` merges the override over the
# defaults and derives env/argv/resources.
let platform = import "../platform/service.ncl" in
let store = import "../store/service.ncl" in
let console = import "../console/service.ncl" in
let timer = import "../timer/service.ncl" in
let virtio-gpu = import "../virtio-gpu/service.ncl" in
let displayd = import "../displayd/service.ncl" in
{
  generation = 1,
  services = [
    platform.apply {},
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
  ],
}
