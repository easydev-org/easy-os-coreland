# Minimal system for the P6.23 ACPI S5 power-off smoke.
let platform = import "../platform/service.ncl" in
let console = import "../console/service.ncl" in
let timer = import "../timer/service.ncl" in
let poweroff = import "../tests/poweroff/service.ncl" in
{
  generation = 1,
  services = [
    platform.apply {},
    console.apply {},
    timer.apply {},
    poweroff.apply { deps = ["platform"] },
  ],
}
