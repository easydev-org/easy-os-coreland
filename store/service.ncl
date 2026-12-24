# store/service.ncl — declarative service description (flake-style).
#
# store owns the persistent block-device regions (boot A/B generations, the
# immutable content-addressed store, and the writable data region) and serves
# the generation/store protocol (IF_STORE).
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "store",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 15, name = "store" } ],
  options = {
    disk_bits | default = 21, # 2 MiB block-device frame
  },
  requires_of = fun opts => [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "boot_disk", bits = opts.disk_bits },
  ],
  # The map size follows the declared BootDisk frame size (2^disk_bits), so
  # the server never assumes a hardcoded 2 MiB frame.
  env_of = fun opts => [
    "STORE_DISK_BITS=%{std.string.from_number opts.disk_bits}",
  ],
}
