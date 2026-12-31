# platform/service.ncl — platform mechanism service: device inventory.
# Owns virtio-mmio device discovery (from the boot device untypeds) and serves
# the inventory over IF_PLATFORM so drivers receive their MMIO Frame caps from
# platform instead of init knowing device IDs.
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "platformd",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 22, name = "platformd" } ],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "interface", kind_id = 12 }, # IF_INIT_CTL: root-task IRQ issue
    # issue #18: DMA-domain broker resources. `init` appends the root task's
    # master IOSpace cap (x86 VT-d, only when ACPI DMAR exists) after the
    # declared caps and sets IOMMU_LEVELS=<n> (0 = no IOMMU).
    { kind = "io_space" },     # master IOSpace cap (present only when a DMAR IOMMU exists)
    # init appends after the declared caps: the master IOSpace cap (x86 VT-d,
    # only when ACPI DMAR exists), then IOMMU_PAGES 4 KiB IOPageTable Frames
    # retyped from init's boot untyped (x86 only, when DMAR exists), plus the
    # env `IOMMU_LEVELS=<n>` (0 = no IOMMU) and `IOMMU_PAGES=<n>`.
  ],
}
