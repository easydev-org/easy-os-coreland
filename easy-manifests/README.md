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

## Note on the boot payload

A real multi-server boot needs the ELF images inside the payload, not just the
metadata. The manifest built from an ELF directory embeds each ELF image and
records its entry point from the ELF header. For quick single-service boots in
QEMU the current boot path still loads `init` itself as `-initrd`; use the
manifest payload and a proper `init` image once `init` is also packaged into
the payload (boot-payload Frame caps are already implemented in the kernel and
`init` maps them).
