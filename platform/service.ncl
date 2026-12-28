# platform/service.ncl — platform mechanism service: device inventory.
# Owns virtio-mmio device discovery (from the boot device untypeds) and serves
# the inventory over IF_PLATFORM so drivers receive their MMIO Frame caps from
# platform instead of init knowing device IDs.
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "platform",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 22, name = "platform" } ],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 12 }, # IF_INIT_CTL: root-task IRQ issue
  ],
}
