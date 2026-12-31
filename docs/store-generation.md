# Persistent stored and atomic generation switching

`stored` is a core mechanism server (`IF_STORE`, kind 15) that owns a persistent
block-device Frame and partitions it into three regions
(`easy_svc::store`):

```
sector 0              disk superblock  ("EASYDSK1": region table + CRC32)
boot region           slot 0 / slot 1  ("EASYBOOT" + manifest payload, CRC32)
                      current         ("EASYCUR1": generation + slot + CRC32)
store region          superblock      ("EASYSTR1": next_free, count, CRC32)
                      index           256 entries x 32 bytes {hash, start, len, used}
                      data            append-only blocks keyed by 64-bit FNV-1a hash
data region           writable user data blocks
```

## Store protocol (`easy_svc::store`)

`OP_GET` / `OP_PUT` / `OP_LIST` / `OP_INFO` / `OP_GC` operate on the immutable
content-addressed region (hash = the manifest `image_hash`). Payloads are
transferred in inline chunks (<= 448 bytes per message) so no capability
transfer or shared mapping is needed. `OP_GC(keep[])` compacts live entries
forward and rewrites the index.

Generation operations:

| op | meaning |
|---|---|
| `OP_GEN_CURRENT` | active `(generation, slot, len, crc_ok)` |
| `OP_GEN_READ` | chunked read of the active manifest (`slot=0xff`) or a specific slot |
| `OP_GEN_STAGE` | write `(generation, payload)` into `slot` (verifies on read-back) |
| `OP_GEN_COMMIT` | make `(generation, slot)` current (single CRC-protected sector rewrite) |
| `OP_GEN_SWITCH` | atomically activate a staged slot |
| `OP_GEN_ROLLBACK` | reactivate the other valid slot |

The client side is `easy_svc::store::client::StoreClient`.

## Atomic switch semantics

1. `easy-manifests --disk out.img --nickel sys.ncl --next-nickel sys2.ncl ...`
   lays out the disk, stores every ELF in the content store, writes generation
   1 into slot 1 as `current`, and optionally stages generation 2 into slot 0
   (inactive). The disk is attached to QEMU as a virtio-blk device; there is no
   boot payload: `init` reads the manifest and every service ELF from the disk
   itself.
2. `init` drives the virtio-blk device directly (seL4 device untyped + DMA
   Frame cap), reads the active manifest from the boot region, and spawns each
   service by loading its ELF segments straight from the content store (keyed
   by `image_hash`) into the child's own image frames (no whole-image staging
   buffer and no fixed image size cap). `stored` is spawned last and takes
   ownership of the same virtio-blk device at runtime.
3. With `PFLAG_SWITCH` in the manifest header, `init` activates the staged
   slot (the single CRC-protected `current` sector rewrite is the commit point:
   a crash before it leaves the old generation active).
4. `OP_GEN_ROLLBACK` re-commits the other valid slot.

## Boot integration fixes found while bringing this up

* `init` loads ELF `PT_LOAD` segments by virtual address (file offsets do not
  equal `vaddr - IMAGE_BASE`).
* Child CSpace/CPtr lookups use the seL4 depth (radix 12, guard_size 52) and
  child CNodes receive the fixed root slots `InitThreadTCB` (1),
  `InitThreadCNode` (2), `InitThreadVSpace` (3), `InitThreadIPCBuffer` (10).
* Each child gets its own read-only BootInfo page (at `0x8700000000`) with
  `BI_IPC_BUFFER` set and passed in `rdi`, so `easyrt` binds the IPC buffer.

## Tests

* `cargo test -p stored --lib` — chunked put/get, list/gc, A/B switch/rollback
  over a 2 MiB memory-backed disk.
* `cargo test -p easy-svc --lib` — layout superblock, content store, A/B
  switch/rollback, CRC vectors.
* `scripts/test.sh` builds the boot disk image (`--disk --switch
  --next-nickel`) and verifies the output.
* QEMU (microvm, x86_64): boot with `-drive`/`-device virtio-blk-device` shows
  `[init] disk manifest: generation=...` and all services spawned from the disk.
