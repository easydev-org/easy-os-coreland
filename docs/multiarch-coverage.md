# x86 microkernel regress ↔ arm/riscv base-linux coverage map

This file documents precisely what the 15-test x86 **microkernel** regression
(`tests/run_regress.sh`, QEMU/KVM, real kernel + services) covers, and which of
those scenarios are exercised on **aarch64 / riscv64** by the base-linux suite
(`tests/base_linux_*.sh`, run natively on arm64 and under `qemu-aarch64`/
`qemu-riscv64` in CI). It exists so we never claim "the same full suite runs on
arm" when a given scenario is only covered on x86.

## Where each suite runs

| Suite | Environment | Kernel? |
|---|---|---|
| `run_regress.sh` (15 tests) | x86_64 + QEMU/KVM microvm | real easyos microkernel + ring-3 services |
| `base_linux_*.sh` (9 tests) | native Linux, incl. arm64; and `qemu-aarch64`/`qemu-riscv64` | **no** — services are host processes (easyrt base-linux backend) |

The microkernel suite exercises the **kernel mechanisms** (vspace, faults,
scheduling, IPC rendezvous under the real kernel). The base-linux suite exercises
the **same service binaries and their IPC/RPC/session/name-registry logic** but on
Linux mechanisms (memfd/socketpair/eventfd/SCM_RIGHTS), not the microkernel.

Where the very same verifier binaries can compile for both worlds (namever,
routever, etc.), the base-linux test builds and runs the **identical source** —
so it is the same logic, not a re-implementation.

## Test-by-test mapping

| # | x86 microkernel test | asserts | arm/riscv base-linux counterpart | covered? |
|---|---|---|---|---|
| 1 | `fs_regress` | squashfs read server, all size classes | `base_linux_sqfs` (sqfs read) + `base_linux_fs` (minixfs) | ✅ read paths |
| 2 | `minix_regress` | minixfs dataspace read | `base_linux_fs` (minixfs mount + read) | ✅ |
| 3 | `minix_write` | minixfs write | `base_linux_fs` (client WROTE + READ BACK) | ✅ |
| 4 | `idl_regress` | typed IDL RPC wire transport | `base_linux_a4` (typed IDL RPC add/mul) | ✅ |
| 5 | `fs_conc_regress` | concurrent multi-client sqfs | — | ❌ **x86 only** |
| 6 | `fs_concw_regress` | concurrent multi-client minix write | — | ❌ **x86 only** |
| 7 | `net_regress` | netstack TCP over virtio-net | `base_linux_net` (netstack over host TCP) | ✅ |
| 8 | `simplefetch_regress` | real public HTTPS fetch | — (needs real net; arm base uses host sockets) | ⚠️ logical `base_linux_net`, not real fetch |
| 9 | `session_regress` | per-client Session framework | — (Session is a microkernel-lib construct; boot/product exercise sessions indirectly) | ⚠️ partial |
| 10 | `name_regress` | named-service registry (resolve by name) | **`base_linux_name`** — runs the SAME namever (nameserver+provider+resolver); resolver gets the echo cap BY NAME and calls it | ✅ |
| 11 | `live_regress` | liveness / crash-resilience | — | ❌ **x86 only** |
| 12 | `reap_regress` | crashed-client session reaping | — | ❌ **x86 only** |
| 13 | `resilience_regress` | fault-supervision auto-restart | — | ❌ **x86 only** |
| 14 | `route_regress` | named service-session routing (manifest v5) | — (init routing exercised by `base_linux_boot`/`base_linux_product` via manifest, but not the named-route test) | ⚠️ partial |
| 15 | `desktop_regress` | compositor + client frame + scanout | `base_linux_desktop` (compositor + frame) + `base_linux_product` | ✅ |

Legend: ✅ covered by an arm/riscv base-linux test (ideally the same verifier
source); ⚠️ partially / logically covered; ❌ only runs on x86 KVM (microkernel-
specific kernel mechanism or a service the base-linux subset does not boot).

## Two real bugs found while building `base_linux_name`

Running the actual name-registry verifier on the base-linux backend exposed two
genuine bugs, both fixed (so this is coverage, not just a new test):

1. **easyrt base-linux capability end selection.** `grant_hash` chose the end of an
   endpoint socketpair by a per-slot grant counter, which is only correct for one
   server + one client. With one receiver + N senders (ns ← provider + resolver)
   the second sender received the receiver's own end and blocked forever. Fixed to
   select by the capability's RIGHTS (RECV→server end, SEND→peer end).
2. **easyos kernel `SYS_SPAWN_SUSPEND` did not set `child.parent`.** `SYS_SPAWN`
   links the child to its spawner (so `wait()` works) but the suspended variant did
   not, so any suspend→grant→start→`wait` child (the name verifier, and init
   services that later wait) hung. Fixed with `spawn_child_suspended`.

## Honest summary

- **Covered on arm/riscv (base-linux):** fs read/write (sqfs, minixfs), typed
  IDL RPC, netstack TCP, desktop compositing, whole-product boot (fs+net+desktop
  under real init), and **name-based service discovery** (`base_linux_name`, the
  same namever source) — i.e. the substrate for #1–#4, #7, #10, #15.
- **Not covered on arm/riscv:** #5, #6 (concurrency), #11 (live), #12 (reap),
  #13 (resilience), and fully #9 (Session framework) / #14 (named routing). These
  assert microkernel-runtime behaviour or boot services the base-linux subset does
  not include.

**Therefore "the exact 15-test microkernel suite passes on qemu-aarch64/riscv"
is NOT true today.** Running it on arm/riscv requires porting the full
microkernel boot (EL0 svc→dispatch, paging/context-switch, virtio-blk, init from
initrd) so the real kernel boots init+services there — tracked as the remaining
gap. What IS true and CI-verified: the base-linux suite (fs/idl/net/desktop/
name/product) passes on aarch64 and riscv64 under qemu, and x86 runs the full
15-test regress green.
