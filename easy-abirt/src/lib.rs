//! easy-abirt — ABI-neutral runtime for easyos ring-3 ABI servers (lators).
//!
//! Every compatibility layer (unixulator/linuxserver today; darwulator,
//! andrulator, freebsd/illumos servers next) needs the same machinery around
//! its guest ABI:
//!
//!   * [`backend`] — the low-level mechanism interface (`GuestBackend`): frame
//!     and VSpace mapping, untyped retype, capability delete, console, clock.
//!     A server implements it over its own seL4 mechanism layer;
//!   * [`slot`]   — capability-slot recycling (free list over the monotonic
//!     `easy_svc::caps::alloc_slot`);
//!   * [`timer`]  — the kernel notification timer (P1-2 extension) used to
//!     block instead of polling;
//!   * [`mem`]    — guest address spaces: lazy VMAs, materialised Pages, the
//!     4 KiB / 2 MiB Frame pools, the shared FRAME_MAP cache, read-only
//!     file-page cache (FCACHE), COW/huge split, `gread`/`gwrite`, ELF64
//!     loading;
//!   * [`ctx`]    — the x86_64 seL4 TrapFrame register-context conversions
//!     (old trap-word order <-> logical user context <-> SYSCALL_MSG_CTX);
//!   * [`fault`]  — [`FaultPolicy`]: what a page fault means to the guest
//!     (SIGSEGV / STATUS_ACCESS_VIOLATION / guard / commit);
//!   * [`handle`] — [`HandleTable`]: dense reusable ids + dup/close/flags
//!     (Linux fds, Windows HANDLEs, Mach ports);
//!   * [`wait`]   — [`WaitSet`]/[`WaitQueue`]/[`WaitBackend`]: object waits
//!     (epoll/kqueue/evport/IOCP) over a common park/wake/deadline model;
//!   * [`personality`] — [`Personality`]/[`EventLoop`]: the ABI boundary a
//!     lator implements (syscall dispatch, fault handling, parked deadlines,
//!     waiter polling) and the runtime's fault-endpoint loop skeleton.
//!
//! What stays in each server: the ABI itself (syscall numbers, fd tables,
//! signal/epoll/kqueue semantics, struct layouts, ELF interpreter paths).

#![no_std]
#![allow(unsafe_code, dead_code, static_mut_refs, unused_unsafe)]

extern crate alloc;

pub mod sync;
pub mod backend;
pub mod fault;
pub mod handle;
pub mod personality;
pub mod wait;
pub mod ctx;
pub mod mem;
pub mod slot;
pub mod timer;

pub use backend::{backend, set_backend, GuestBackend, TlsReg};
pub use fault::{FaultAction, FaultEvent, FaultPolicy};
pub use handle::HandleTable;
pub use personality::{classify_fault, Event, EventLoop, FaultKind, Outcome, Personality};
pub use wait::{WaitBackend, WaitOutcome, WaitQueue, WaitSet, Waiter};
