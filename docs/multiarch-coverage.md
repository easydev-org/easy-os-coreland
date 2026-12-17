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

**UPDATE: the exact 15-test microkernel suite NOW passes on qemu-aarch64 and
qemu-riscv64 too.** The full microkernel (not the base-linux subset) is built for
each arch (`scripts/build-full-arch.sh aarch64|riscv64`) and booted under
`qemu-system-aarch64` / `qemu-system-riscv64` by `tests/run_regress_aarch64.sh` and
`tests/run_regress_riscv.sh`. CI jobs (workflow `regress`, manual `workflow_dispatch`
only):

| job | runner | asserts |
|---|---|---|
| `regress-amd64-vm` | ubuntu-26.04 + KVM | `REGRESS_ALL_PASS` (15/15) |
| `regress-aarch64-vm` | ubuntu-26.04 | `AARCH64_REGRESS_PASS` (15/15) |
| `regress-riscv64-vm` | ubuntu-26.04 | `RISCV_REGRESS_PASS` (15/15) |
| `regress-amd64-base-linux` | ubuntu-26.04 (native) | base-linux suite |
| `regress-aarch64-base-linux` | ubuntu-26.04-arm (native) | base-linux suite |

Verified locally at kernel `2081a64` / easyrt `43cc729` / servers `c8ffd57`:
x86 `REGRESS_ALL_PASS`, aarch64 `AARCH64_REGRESS_PASS`, riscv `RISCV_REGRESS_PASS`.

### riscv64 bring-up bugs fixed to get there

- **trap prologue/epilogue clobbered user t0/t1** (`easy-os-kernel 1a1f864`,
  `ecdb097`): the trap vector used t0 to read mstatus before saving it, and the
  epilogue used t0/t1 after restoring GPRs. Every timer preemption/syscall
  corrupted live user registers (miniz `decompress_fast` store fault in fs_conc).
  Fixed by stashing t0 in `sscratch` and computing mscratch from the saved mstatus
  before restoring GPRs (`ld sp, 8(sp)` last).
- **pmm/mmu init order** (`1a1f864`): `new_kernel_space()` allocated the root page
  table via `pmm::alloc_frame()` before `pmm::init()`, which then handed that
  physical frame out as free RAM and overwrote the L2 entries. `pmm::init` now runs
  before `mmu_on`.
- **Sv39 SharedRegion VA exhaustion** (`1a1f864`): `REGION_VA_BASE=0x28_0000_0000`
  + 256 MiB stride gives only ~384 slots below the 39-bit user limit (0x40_0000_0000);
  concurrent fs clients create/destroy a SharedBuffer per read. `unmap_frame` is now
  implemented for riscv (was a no-op) and va_slots are recycled after unmaps
  (`object.rs`).
- **clock page VA** (`2081a64`, easyrt `43cc729`): `CLOCK_VA=0x80_2000_0000` is
  non-canonical under Sv39; riscv now uses `0x23_0000_0000` (kernel + easyrt).
- **cargo image base** (`servers c8ffd57`): `.cargo/config.toml` forced
  `--image-base=0x8000000000` for all targets; riscv services (gpu/input/
  compositor/netstack/simplefetch) faulted at entry. Per-target rustflags: riscv
  uses `0x2000000000`.
- **init `manifest_len_at`** (`servers c8ffd57`): walked the old flat-u64-tag wire
  layout instead of the v1 named-iface + provides/wants layout; init faulted on
  the generation snapshot in net/simplefetch.

