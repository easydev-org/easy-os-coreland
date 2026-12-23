# Persistent store and atomic generation switching

`store` is a core mechanism server (`IF_STORE`, kind 15) that owns a persistent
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

1. `easy-manifests --disk out.img --payload payload.bin --nickel sys.ncl
   --next-nickel sys2.ncl ...` lays out the disk, stores every ELF in the
   content store, writes generation 1 into slot 1 as `current`, and optionally
   stages generation 2 into slot 0 (inactive). The disk image is appended to the
   boot payload and referenced from the manifest header (`PFLAG_DISK`,
   `PFLAG_SWITCH`).
2. `init` passes the disk image to `store` as a `CAP_BOOT_DISK` Frame (copied
   into a RAM frame from the payload).
3. With `PFLAG_SWITCH`, `init` reads the staged slot's generation, calls
   `OP_GEN_SWITCH` (the single CRC-protected `current` sector rewrite is the
   commit point: a crash before it leaves the old generation active), then reads
   the active manifest back from `store` and spawns the services it names.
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

* `cargo test -p store --lib` — chunked put/get, list/gc, A/B switch/rollback
  over a 2 MiB memory-backed disk.
* `cargo test -p easy-svc --lib` — layout superblock, content store, A/B
  switch/rollback, CRC vectors.
* `scripts/test.sh` builds the boot payload + disk image (`--disk --payload
  --switch --next-nickel`) and verifies the outputs.
* QEMU (microvm, x86_64): boot with the payload shows
  `[init] generation switch: 1 -> 2 (slot 0)` and services from generation 2
  being spawned.
