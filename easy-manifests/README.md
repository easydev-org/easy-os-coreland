# easy-manifests — auto-discovering manifest builder

Builds the boot manifest (`EASYSVM1`) by scanning server **ELF binaries** for
their embedded declarative record (`.easy_svc_meta` section, magic
`EASYMET1`). No server list is hard-coded: any server that declares its
`service.rs` and calls `easy_svc::embed_service!(SERVICE);` is picked up
automatically — adding a new server needs no change to this tool.

## Usage

```sh
# scan a directory of server ELFs (or pass individual files)
cargo build --manifest-path easy-manifests/Cargo.toml --target x86_64-unknown-linux-gnu
./easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests out.bin ELF_DIR
```

The manifest record carries everything the server declared: name, flags,
argv/env, the provides interface bitmask (bit k = IF_* kind k) and the encoded
capability requirements (`OwnEndpoint`, `OwnReply`, `Interface(kind)`,
`DeviceUntyped(n)`, `AllocFrame(bits)`). `init` wires those capabilities into
the child's CNode at startup slots 16+ (see `docs/migration.md`).

## Boot disk

There is no boot payload. The kernel passes only the root task (`init`) ELF;
the manifest and every service ELF live on a three-region virtio-blk boot disk
built with `--disk out.img`. `init` reads the manifest and the images from the
disk content store (keyed by `image_hash`) and drives the virtio-blk device
directly through seL4 device/DMA capabilities; `store` then owns the disk at
runtime. The manifest records each service's `image_hash` and `image_len`;
the image bytes are not embedded in the manifest when `--disk` is used.
