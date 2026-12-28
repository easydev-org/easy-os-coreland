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
  ],
  options = {
    width | default = 64,
    height | default = 48,
    bpp | default = 32,
    heads | default = 1,       # scanout heads (multi-head desktops, 1..=4)
    frame_bits | default = 21, # 2 MiB per arena Frame (seL4 frame size)
  },
  # seL4 only has 4 KiB / 2 MiB / 1 GiB Frames, so the arena is N x 2 MiB
  # Frames: N = ceil(3 * width * height * (bpp/8) / 2 MiB), at least 1.
  # displayd maps frame i at ARENA_VA + i*2MiB and hands it out via
  # OP_GET_FRAME with arg = i (OP_FRAME_COUNT reports N).
  requires_of = fun opts =>
    let arena_bytes = 3 * opts.heads * opts.width * opts.height * (opts.bpp / 8) in
    let frames =
      if arena_bytes <= 0 then
        1
      else
        std.number.ceil (arena_bytes / (std.number.pow 2 opts.frame_bits))
    in
    [
      { kind = "own_ep" },
      { kind = "own_reply" },
    ]
    @ std.array.generate (fun _i => { kind = "alloc_frame", bits = opts.frame_bits }) frames
    @ [ { kind = "interface", kind_id = 8 } ],
  env_of = fun opts =>
    [
      "DISPLAY_GEO=%{std.string.from_number opts.width}:%{std.string.from_number opts.height}:%{std.string.from_number opts.bpp}",
    ]
    @ (if opts.heads > 1 then
         [ "DISPLAY_HEADS=%{std.string.from_number opts.heads}" ]
       else []),
}
