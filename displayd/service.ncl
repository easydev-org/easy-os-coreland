# displayd/service.ncl — declarative service description (flake-style).
#
# displayd owns the framebuffer arena and buffer/damage state. Its geometry is
# fully parameterized: override `options = { width = 128, height = 96 }` in the
# system config and the manifest env `DISPLAY_GEO=<w>:<h>:<bpp>` follows.
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "displayd",
  version = "0.1.0",
  kind = "server",
  provides = [
    { kind = 14, name = "displayd" },
    { kind = 8, name = "fb" },
  ],
  options = {
    width | default = 64,
    height | default = 48,
    bpp | default = 32,
    arena_bits | default = 22, # 4 MiB framebuffer arena
  },
  requires_of = fun opts => [
    { kind = "own_ep" },
    { kind = "own_reply" },
    { kind = "alloc_frame", bits = opts.arena_bits },
    { kind = "interface", kind_id = 8 },
  ],
  env_of = fun opts => [
    "DISPLAY_GEO=%{std.string.from_number opts.width}:%{std.string.from_number opts.height}:%{std.string.from_number opts.bpp}",
  ],
}
