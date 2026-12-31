# vmmd/service.ncl — ring-3 VMM service over the seL4 VCPU ABI.
# Owns VCPU / EPT objects (retyped from a RAM untyped) and runs a minimal
# 64-bit guest through SYS_VM_ENTER; the easyos-side entry of the
# easy-hypervisor VMM (crates/easyos-vmm in easy-hypervisor).
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "vmmd",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 24, name = "vmmd" } ],
  requires = [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "untyped", bits = 22 }, # 4 MiB RAM untyped: VCPU/EPT/Frames
  ],
}
