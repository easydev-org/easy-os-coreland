# Minimal system for the P6.23 ACPI S5 power-off smoke.
let platformd = import "../platformd/service.ncl" in
let consoled = import "../consoled/service.ncl" in
let timerd = import "../timerd/service.ncl" in
let poweroff = import "../tests/poweroff/service.ncl" in
{
  generation = 1,
  services = [
    platformd.apply {},
    consoled.apply {},
    timerd.apply {},
    poweroff.apply { deps = ["platformd"] },
  ],
}
