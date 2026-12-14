# sqfs_rs — read-only squashfs v4 filesystem server

A userspace, ring-3 filesystem server that reads **squashfs v4** images (the
compressed read-only format used by live CDs, snaps, embedded roots) and serves
them over the **same capability IPC shape as easyfs**, so clients are unchanged —
only the on-disk format differs.

## Why

easyfs is our boot/root volume (tiny, writable, no journal, no compression). It is
not meant to hold large compressed trees. squashfs is the standard for
"many files, read-only, compressed" and has authoritative tooling (`mksquashfs`,
`unsquashfs`) we can validate against byte-for-byte.

## Format support

- squashfs v4, **gzip/zlib** compression only (miniz_oxide, pure Rust, no_std).
- inode types: basic/extended directory, basic file, symlink.
- file data: multi-block + fragment (tail-end) packing, sparse blocks.
- limits: metadata blocks 8 KiB, file decoded through a 64 KiB buffer; read-only.

## IPC (ep50 req / ep51 reply, data in SharedPage#0 — same as easyfs)

| req | meaning |
|-----|---------|
| -1  | stop |
| -3  | mount → page[0..]="squashfs", reply 1 |
| -10 | PATH_OPEN: path@1024; reply (len<<16)\|1, or bit63 set for a dir, 0 if missing |
| -11 | READ_CHUNK: chunk@1288; reply n; data at page[512..] (512 B chunk) |
| -17 | STAT: path@1024; reply (1<<63\|size); page[0..8]=size, page[8]=1 dir/2 file |

## Verification

Read a genuine `mksquashfs` image in-guest and compared FNV-1a of every file to
the host (`unsquashfs` + host hash): identical for a small fragment-packed file,
a 20 KB multi-block compressed file, and a nested subdirectory file. See
`../sqboot` + `../sqtest_rs` for the isolated test harness.
