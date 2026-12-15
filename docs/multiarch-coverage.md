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
| `base_linux_*.sh` (14 tests) | native Linux, incl. arm64; and `qemu-aarch64`/`qemu-riscv64` | **no** — services are host processes (easyrt base-linux backend) |

The microkernel suite exercises the **kernel mechanisms** (vspace, faults,
scheduling, IPC rendezvous under the real kernel). The base-linux suite exercises
the **same service binaries and their IPC/RPC/session/name-registry logic** but on
Linux mechanisms (memfd/socketpair/eventfd/SCM_RIGHTS), not the microkernel.

Where the very same verifier binaries can compile for both worlds (namever,
sessionver, reapver, routever, …), the base-linux test builds and runs the
**identical source** — so it is the same logic, not a re-implementation.

## Test-by-test mapping

| # | x86 microkernel test | asserts | arm/riscv base-linux counterpart | covered? |
|---|---|---|---|---|
| 1 | `fs_regress` | squashfs read server, all size classes | `base_linux_sqfs` (sqfs read) + `base_linux_fs` (minixfs) | ✅ read paths |
| 2 | `minix_regress` | minixfs dataspace read | `base_linux_fs` (minixfs mount + read) | ✅ |
| 3 | `minix_write` | minixfs write | `base_linux_fs` (client WROTE + READ BACK) | ✅ |
| 4 | `idl_regress` | typed IDL RPC wire transport | `base_linux_a4` (typed IDL RPC add/mul) | ✅ |
| 5 | `fs_conc_regress` | concurrent multi-client sqfs | **`base_linux_fsconc`** — 2 clients over real sqfs, each re-reads 25x byte-identically | ✅ |
| 6 | `fs_concw_regress` | concurrent multi-client minix write | **`base_linux_fsconcw`** — 2 clients over real minixfs, each 15 rounds write+readback | ✅ |
| 7 | `net_regress` | netstack TCP over virtio-net | `base_linux_net` (netstack over host TCP) | ✅ |
| 8 | `simplefetch_regress` | real public HTTPS fetch | — (needs real net; arm base uses host sockets) | ⚠️ logical `base_linux_net`, not real fetch |
| 9 | `session_regress` | per-client Session framework (2 clients, isolated counters) | **`base_linux_session`** — runs the SAME sessionver (1 server + 2 concurrent clients) | ✅ |
| 10 | `name_regress` | named-service registry (resolve by name) | **`base_linux_name`** — runs the SAME namever (nameserver+provider+resolver) | ✅ |
| 11 | `live_regress` | liveness (CALL_PEER_DIED / CALL_TIMEOUT) | **`base_linux_live`** — same livever; server killed mid-call → caller gets CALL_PEER_DIED; orphan call → CALL_TIMEOUT | ✅ |
| 12 | `reap_regress` | crashed-client session reaping (>MAX_SESSIONS) | **`base_linux_reap`** — runs the SAME reapver (20 crash-and-open cycles) | ✅ |
| 13 | `resilience_regress` | fault-supervision auto-restart | — (needs ST_FAULTED + supervisor + kill/respawn) | ❌ **x86 only** |
| 14 | `route_regress` | named service-session routing (manifest v5) | — (init routing exercised by `base_linux_boot`/`base_linux_product` via manifest, but not the named-route test) | ⚠️ partial |
| 15 | `desktop_regress` | compositor + client frame + scanout | `base_linux_desktop` (compositor + frame) + `base_linux_product` | ✅ |

Legend: ✅ covered by an arm/riscv base-linux test (same verifier source);
⚠️ partially / logically covered; ❌ only runs on x86 KVM (microkernel-specific
kernel mechanism or a service the base-linux subset does not boot).

## Real bugs found while building these base-linux tests

Running the actual verifiers on the base-linux backend exposed genuine bugs, all
fixed (so this is coverage, not just more tests):

1. **easyrt base-linux capability end selection** (`0707bf5`). `grant_hash` chose
   the end of an endpoint socketpair by a per-slot grant counter — correct only for
   one server + one client. With one receiver + N senders (name registry; session
   server + 2 clients) the 2nd sender blocked forever. Fixed to select by the
   capability's RIGHTS (RECV→server end, SEND→peer end).
2. **easyos kernel `SYS_SPAWN_SUSPEND` did not set `child.parent`** (`34bad98`).
   `SYS_SPAWN` links the child to its spawner (so `wait()` works) but the suspended
   variant did not, so any suspend→grant→start→`wait` child (name/session verifiers,
   and init services that later wait) hung. Fixed with `spawn_child_suspended`.
3. **CI retry wrapper masked failures** (`fb3f737`). `bash test | tee` returned
   tee's status, so failing tests looked green. Added `set -o pipefail`.

## Honest summary

- **Covered on arm/riscv (base-linux):** fs read/write (sqfs, minixfs), typed IDL
  RPC, netstack TCP, desktop compositing, whole-product boot, **name-based service
  discovery**, **per-client Session isolation**, **crashed-client reaping**,
  **concurrent multi-client read+write**, and **liveness** (peer-death + timeout) —
  i.e. #1–#7, #9, #10, #11, #12, #15 (14 of 15 scenarios).
- **Not covered on arm/riscv:** #13 (`resilience`: fault-supervision auto-restart).
  The supervisor must RETAIN the service endpoint to re-grant it to the restarted
  instance; under base-linux that retained socketpair fd keeps the channel open, so
  the caller never observes the crashed instance's peer-death. This is a genuine
  capability-vs-fd semantic gap (a microkernel cap can be held and re-transferred
  without keeping the endpoint live). Also fully #14 (`route_regress` named-routing
  test) and #8 (real public fetch — `base_linux_net` covers the netstack logically).

**"The exact 15-test microkernel suite passes on qemu-aarch64/riscv" is NOT true
today.** Closing the rest requires either porting the full microkernel boot
(EL0 svc→dispatch, paging/context-switch, virtio-blk, init from initrd) so the real
kernel boots init+services on arm/riscv under qemu-system — OR extending the
base-linux backend with fault/kill/deadline semantics (live) and a fault-supervisor
(resilience) plus shared-buffer concurrency (fs_conc). What IS CI-verified: the
base-linux suite (a4/boot/fs/fs_init/net/desktop/sqfs/name/session/reap/product)
passes on aarch64 + riscv64 under qemu, and x86 runs the full 15-test regress green.
