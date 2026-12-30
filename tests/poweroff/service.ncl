# tests/poweroff/service.ncl — P6.23 ACPI S5 power-off smoke probe.
let lib = import "../../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "poweroff",
  version = "0.1.0",
  kind = "server",
  provides = [],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 22 }, # IF_PLATFORM (ACPI power off)
  ],
}
