//! stdcompat — tokio-compatible layer on easyos, NO POSIX.
//!
//! Phase A (done): async/await + block_on, Instant/Duration (vDSO clock),
//! Mutex/Condvar, real shared-vspace threads, park/unpark.
//! Phase A+ (this revision): a global allocator (untyped-backed bump), so
//! `alloc`/`Box`/`Vec`/`Arc` work and the executor can own `Box<dyn Future>`;
//! and a PARK-BASED block_on (Pending -> thread::park, wake -> unpark) instead of
//! the old busy-yield spin.

#![no_std]

extern crate alloc;

use core::future::Future;
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

// ============================================================================
// Global allocator: a bump allocator over an untyped region obtained from the
// kernel (SYS_UNTYPED_CREATE -> SYS_REGION_CREATE(from untyped) -> SYS_REGION_MAP).
// This is the seL4 way to get memory: ask the kernel for untyped, carve a region.
// ============================================================================

// ============================================================================
// Global allocator: use `easy-alloc` (the shared coreland allocator), not a
// second bump allocator. `easy_alloc::init_static()` gives a fixed static heap;
// `easy_alloc::init_memmgr(ep, untyped)` lets it grow through the memmgr
// service. `init_heap` is kept as a stdcompat-compatible entry point.
// ============================================================================

/// Ensure the global heap is available (call once early). Idempotent.
/// Uses the shared `easy-alloc` allocator (`easy_alloc::init_static`); a
/// service that wants memmgr-backed growth calls `easy_alloc::init_memmgr`.
pub fn init_heap(_pages: u64) { easy_alloc::init_static(); }

// ============================================================================
// Waker + park-based executor.
// ============================================================================

use core::sync::atomic::AtomicUsize;
static WAKE_FLAG: AtomicBool = AtomicBool::new(false);

fn wake_fn(_: *const ()) {
    // Wake the thread that is currently parked in block_on (if any).
    WAKE_FLAG.store(true, Ordering::SeqCst);
}

fn waker() -> Waker {
    fn clone(_: *const ()) -> RawWaker { RawWaker::new(core::ptr::null(), &VTABLE) }
    fn wake(d: *const ()) { wake_fn(d) }
    fn wake_by_ref(d: *const ()) { wake_fn(d) }
    fn drop(_: *const ()) {}
    static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, wake, wake_by_ref, drop);
    unsafe { Waker::from_raw(RawWaker::new(core::ptr::null(), &VTABLE)) }
}

/// Drive `fut` to completion. On Pending, yield the CPU (seL4 has no
/// park/unpark primitive; the scheduler yield lets other threads run and the
/// waker flag is checked again on the next poll).
pub fn block_on<F: Future>(fut: F) -> F::Output {
    let mut fut = fut;
    // SAFETY: `fut` lives in this frame and is never moved after pinning.
    let mut fut = unsafe { Pin::new_unchecked(&mut fut) };
    let w = waker();
    let mut cx = Context::from_waker(&w);
    loop {
        WAKE_FLAG.store(false, Ordering::SeqCst);
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(v) => return v,
            Poll::Pending => {
                if !WAKE_FLAG.load(Ordering::SeqCst) {
                    // No wake arrived while polling: yield until one does.
                    while !WAKE_FLAG.load(Ordering::SeqCst) {
                        unsafe { easyrt::yield_now(); }
                    }
                }
            }
        }
    }
}

/// Yield once (a future that completes after a single scheduler yield).
pub struct YieldNow(bool);
impl YieldNow { pub fn new() -> Self { YieldNow(false) } }
impl Default for YieldNow { fn default() -> Self { Self::new() } }
impl Future for YieldNow {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 { Poll::Ready(()) } else { self.0 = true; cx.waker().wake_by_ref(); Poll::Ready(()) }
    }
}

// ============================================================================
// Time
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub struct Duration { pub secs: u64, pub nanos: u32 }
impl Duration {
    pub const ZERO: Duration = Duration { secs: 0, nanos: 0 };
    pub const fn from_secs(s: u64) -> Self { Duration { secs: s, nanos: 0 } }
    pub const fn from_millis(ms: u64) -> Self { Duration { secs: ms / 1000, nanos: (ms % 1000) as u32 * 1_000_000 } }
    pub const fn from_nanos(n: u64) -> Self { Duration { secs: n / 1_000_000_000, nanos: (n % 1_000_000_000) as u32 } }
    pub const fn as_millis(&self) -> u64 { self.secs * 1000 + (self.nanos / 1_000_000) as u64 }
    pub const fn as_nanos(&self) -> u128 { (self.secs as u128) * 1_000_000_000 + (self.nanos as u128) }
}

/// Ticks-per-second for `easyrt::clock_ticks()`. easyrt no longer exports a
/// clock_hz(); the value differs by backend: base-linux clock_ticks() is
/// milliseconds (1000 Hz), the bare-metal microkernel clock page ticks at 100 Hz
/// (timer::init(100)). SYS_SLEEP / Sleep below take ticks in this same unit.
#[inline]
fn tick_hz() -> u64 {
    // stdcompat's clock is easyrt::clock::now_ns() (nanoseconds).
    1_000_000_000
}
#[inline]
fn clock_ticks() -> u64 { easyrt::clock::now_ns() }

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Instant { ticks: u64 }
impl Instant {
    #[inline] pub fn now() -> Instant { Instant { ticks: clock_ticks() } }
    #[inline] pub fn duration_since(&self, earlier: Instant) -> Duration {
        let d = self.ticks.saturating_sub(earlier.ticks);
        let hz = tick_hz().max(1);
        let nanos = (d as u128) * 1_000_000_000 / (hz as u128);
        Duration { secs: (nanos / 1_000_000_000) as u64, nanos: (nanos % 1_000_000_000) as u32 }
    }
    #[inline] pub fn elapsed(&self) -> Duration { Instant::now().duration_since(*self) }
    #[inline] pub fn checked_duration_since(&self, earlier: Instant) -> Option<Duration> {
        if self.ticks >= earlier.ticks { Some(self.duration_since(earlier)) } else { None }
    }
}

/// A future that resolves after a duration (blocks the thread via SYS_SLEEP; a
/// timer reactor can later replace this with an async wait — same interface).
pub struct Sleep { ticks: u64, done: bool }
impl Sleep {
    pub fn new(d: Duration) -> Self {
        let hz = tick_hz().max(1);
        let mut ticks = (d.as_nanos() * (hz as u128) / 1_000_000_000) as u64;
        if ticks == 0 && d.as_nanos() > 0 { ticks = 1; }
        Sleep { ticks, done: false }
    }
    pub fn from_ticks(t: u64) -> Self { Sleep { ticks: t, done: false } }
}
impl Future for Sleep {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        // Cooperative wait in one poll (a reactor would register a timer + return
        // Pending; the interface is identical for callers).
        if !self.done {
            self.done = true;
            // No kernel sleep syscall in the seL4 ABI: yield until the deadline
            // passes on the monotonic clock.
            let hz = tick_hz().max(1);
            let deadline = clock_ticks().saturating_add(self.ticks * 1_000_000_000 / hz);
            while clock_ticks() < deadline { unsafe { easyrt::yield_now(); } }
        }
        cx.waker().wake_by_ref();
        Poll::Ready(())
    }
}

// ============================================================================
// Sync: Mutex (park-based blocking), Condvar (Notification-backed).
// ============================================================================

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};

pub struct Mutex<T> {
    locked: AtomicBool,
    owner: AtomicUsize,     // tid currently holding (for park-based handoff)
    data: UnsafeCell<T>,
}
unsafe impl<T: Send> Send for Mutex<T> {}
unsafe impl<T: Send> Sync for Mutex<T> {}
pub struct MutexGuard<'a, T> { m: &'a Mutex<T> }

impl<T> Mutex<T> {
    pub const fn new(v: T) -> Self {
        Mutex { locked: AtomicBool::new(false), owner: AtomicUsize::new(0), data: UnsafeCell::new(v) }
    }
    pub fn lock(&self) -> MutexGuard<'_, T> {
        while self.locked.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            // Park briefly instead of spinning: the holder will unpark us on unlock.
            // Yield to let the holder run (seL4 has no park primitive).
            unsafe { easyrt::yield_now(); }
        }
        self.owner.store(1, Ordering::SeqCst);
        MutexGuard { m: self }
    }
    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        if self.locked.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok() {
            self.owner.store(1, Ordering::SeqCst);
            Some(MutexGuard { m: self })
        } else { None }
    }
}
impl<'a, T> Deref for MutexGuard<'a, T> { type Target = T; fn deref(&self) -> &T { unsafe { &*self.m.data.get() } } }
impl<'a, T> DerefMut for MutexGuard<'a, T> { fn deref_mut(&mut self) -> &mut T { unsafe { &mut *self.m.data.get() } } }
impl<'a, T> Drop for MutexGuard<'a, T> {
    fn drop(&mut self) {
        self.m.owner.store(0, Ordering::SeqCst);
        self.m.locked.store(false, Ordering::Release);
    }
}

pub struct Condvar { notif: Option<usize> }
impl Condvar {
    pub const fn with_notification(slot: usize) -> Self { Condvar { notif: Some(slot) } }
    pub const fn new() -> Self { Condvar { notif: None } }
    pub fn notify_one(&self) { if let Some(s) = self.notif { unsafe { easyrt::nbsend(s as u64, easyrt::mi_new(0, 0, 0, 0), &[], &[]); } } }
    pub fn notify_all(&self) { if let Some(s) = self.notif { unsafe { easyrt::nbsend(s as u64, easyrt::mi_new(0, 0, 0, 0), &[], &[]); } } }
    pub fn wait(&self) {
        match self.notif { Some(s) => { let _ = unsafe { easyrt::wait(s as u64) }; }, None => unsafe { easyrt::yield_now() } }
    }
}
impl Default for Condvar { fn default() -> Self { Self::new() } }

// ============================================================================
// thread
// ============================================================================

pub mod thread {
    use easyrt as e;

    // ---- seL4 object helpers (the only place stdcompat touches easyrt caps) ----
    fn frame4k_type() -> u64 {
        #[cfg(target_arch = "x86_64")]
        { e::OT_X86_4K }
        #[cfg(target_arch = "aarch64")]
        { e::OT_ARM_SMALL_PAGE }
        #[cfg(target_arch = "riscv64")]
        { e::OT_RISCV_4K_PAGE }
    }
    fn pagetable_type(level: u8) -> u64 {
        #[cfg(target_arch = "x86_64")]
        { match level { 1 => e::OT_X86_PDPT, 2 => e::OT_X86_PAGE_DIRECTORY, _ => e::OT_X86_PAGE_TABLE } }
        #[cfg(target_arch = "aarch64")]
        { let _ = level; e::OT_ARM_PAGE_TABLE }
        #[cfg(target_arch = "riscv64")]
        { let _ = level; e::OT_RISCV_PAGE_TABLE }
    }
    static NEXT_SLOT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(64);
    fn alloc_slot() -> Option<u64> {
        for _ in 0..4096 {
            let s = NEXT_SLOT.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            if s == 4095 { continue; }
            if unsafe { e::debug_cap_identify(s) == 0 } { return Some(s); }
        }
        None
    }
    fn find_ram_untyped() -> Option<u64> {
        unsafe {
            let (start, end) = e::bootinfo_region(e::BI_UNTYPED);
            let cnt = end.saturating_sub(start).min(e::MAX_NUM_BOOTINFO_UNTYPED_CAPS as u64);
            let mut best = 0u64;
            let mut best_bits = 0u64;
            for i in 0..cnt {
                let (_, bits, dev) = e::bootinfo_untyped_desc(i as usize);
                if !dev && bits > best_bits { best_bits = bits; best = start + i; }
            }
            if best != 0 { Some(best) } else { None }
        }
    }
    /// Map a 4 KiB frame at `va`, creating missing intermediate page tables
    /// from the same untyped (seL4 Page_Map: missing table -> FailedLookup).
    unsafe fn map_frame_alloc(frame: u64, va: u64) -> Result<(), e::Error> {
        let mut last = Ok(());
        for attempt in 0..=4u8 {
            match e::frame_map(frame, e::SELF_VSPACE, va, e::CAP_READ_WRITE, 0) {
                Ok(()) => return Ok(()),
                Err(e::Error::FailedLookup) => {
                    last = Err(e::Error::FailedLookup);
                    if attempt == 4 { break; }
                    let ut = match find_ram_untyped() { Some(u) => u, None => break };
                    let pt_slot = match alloc_slot() { Some(s) => s, None => break };
                    #[cfg(target_arch = "x86_64")]
                    let level = (attempt + 1).min(3);
                    #[cfg(not(target_arch = "x86_64"))]
                    let level = 3u8;
                    let ty = pagetable_type(level);
                    if e::untyped_retype(ut, ty, 12, e::SELF_CNODE, 0, 0, pt_slot, 1).is_err() { break; }
                    #[cfg(target_arch = "x86_64")]
                    let r = match level { 1 => e::pdpt_map(pt_slot, e::SELF_VSPACE, va, 0),
                                          2 => e::page_directory_map(pt_slot, e::SELF_VSPACE, va, 0),
                                          _ => e::page_table_map(pt_slot, e::SELF_VSPACE, va, 0) };
                    #[cfg(not(target_arch = "x86_64"))]
                    let r = e::page_table_map(pt_slot, e::SELF_VSPACE, va, 0);
                    if r.is_err() { let _ = e::cnode_delete(pt_slot, e::ROOT_DEPTH as u64); break; }
                }
                Err(er) => return Err(er),
            }
        }
        last
    }

    /// Create a thread (TCB + SchedContext from a RAM untyped), configure it
    /// to run `f(arg)` on its own stack and resume it. Returns the TCB slot
    /// (thread id) on success. seL4 ABI: no kernel thread_create syscall; the
    /// caller builds the object (seL4 root-task style).
    pub fn spawn_on_stack(f: extern "C" fn(u64) -> !, stack_top: u64, arg: u64) -> Option<usize> {
        unsafe {
            let ut = find_ram_untyped()?;
            let tcb = alloc_slot()?;
            if e::untyped_retype(ut, e::OT_TCB, 0, e::SELF_CNODE, 0, 0, tcb, 1).is_err() { return None; }
            let sc = alloc_slot()?;
            if e::untyped_retype(ut, e::OT_SCHED_CONTEXT, 7, e::SELF_CNODE, 0, 0, sc, 1).is_err() { return None; }
            let ipb = alloc_slot()?;
            if e::untyped_retype(ut, frame4k_type(), 12, e::SELF_CNODE, 0, 0, ipb, 1).is_err() { return None; }
            let ipb_va = 0x7000_2000_0000u64 + (tcb & 0xff) * 0x1000;
            if map_frame_alloc(ipb, ipb_va).is_err() { return None; }
            if e::tcb_configure(tcb, e::SELF_CNODE, 0, e::SELF_VSPACE, 0, ipb_va, ipb).is_err() { return None; }
            if e::tcb_set_sched_params(tcb, e::SELF_TCB, 100, 100, sc, 0).is_err() { return None; }
            let entry = f as usize as u64;
            #[cfg(target_arch = "x86_64")]
            let regs: [u64; 9] = [entry, stack_top, 0x202, 0, 0, 0, 0, 0, arg];
            #[cfg(target_arch = "aarch64")]
            let regs: [u64; 4] = [entry, stack_top, 0, arg];
            #[cfg(target_arch = "riscv64")]
            let regs: [u64; 17] = {
                let mut r = [0u64; 17];
                r[0] = entry; r[2] = stack_top; r[16] = arg;
                r
            };
            if e::tcb_write_registers(tcb, false, regs.len() as u64, &regs).is_err() { return None; }
            if e::tcb_resume(tcb).is_err() { return None; }
            let _ = arg;
            Some(tcb as usize)
        }
    }
    pub fn yield_now() { unsafe { e::yield_now(); } }
    /// No kernel park/unpark primitive in the seL4 ABI: yield while waiting.
    pub fn park() { unsafe { e::yield_now(); } }
    pub fn unpark(_tid: usize) -> bool { true }
    pub fn current_id() -> usize { 1 }
}

// ============================================================================
// alloc-shaped re-exports: so shared code can write `plat::alloc_re::Vec<T>`
// on easyos and `std`-equivalents on Linux with the same source shape.
// ============================================================================

pub mod alloc_re {
    pub use alloc::vec::Vec;
    pub use alloc::string::String;
    pub use alloc::string::ToString;
    pub use alloc::boxed::Box;
    pub use alloc::sync::Arc;
    pub use alloc::rc::Rc;
    pub use alloc::borrow::ToOwned;
    pub use alloc::format;
    pub use alloc::vec;
    pub use alloc::collections::VecDeque;
    pub use alloc::collections::BTreeMap;
    pub use alloc::collections::BTreeSet;
}

// ============================================================================
// io: a std::io-shaped subset (Error/ErrorKind/Read/Write). easyos has no fds;
// these are implemented over capability/IPC sinks by callers. The traits let
// device models (e.g. UART sinks) stay generic without pulling in std.
// ============================================================================

pub mod io {
    use alloc::string::String;
    use alloc::boxed::Box;

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum ErrorKind {
        NotFound,
        PermissionDenied,
        InvalidInput,
        InvalidData,
        WriteZero,
        UnexpectedEof,
        WouldBlock,
        Interrupted,
        Other,
    }

    #[derive(Clone, Debug)]
    pub struct Error {
        kind: ErrorKind,
        msg: Option<String>,
    }

    impl Error {
        pub fn new(kind: ErrorKind, msg: &str) -> Error {
            Error { kind, msg: Some(String::from(msg)) }
        }
        pub fn other(msg: &str) -> Error { Error::new(ErrorKind::Other, msg) }
        pub fn kind(&self) -> ErrorKind { self.kind }
        /// A short human-readable detail (empty if none). std exposes `to_string`;
        /// we provide the same name for source compatibility.
        pub fn to_string(&self) -> String {
            match &self.msg { Some(m) => m.clone(), None => String::new() }
        }
    }

    impl core::fmt::Display for Error {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            match &self.msg { Some(m) => f.write_str(m), None => f.write_str("io error") }
        }
    }

    pub type Result<T> = core::result::Result<T, Error>;

    /// std::io::Read-shaped trait.
    pub trait Read {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize>;
        fn read_exact(&mut self, mut buf: &mut [u8]) -> Result<()> {
            while !buf.is_empty() {
                let n = self.read(buf)?;
                if n == 0 { return Err(Error::new(ErrorKind::UnexpectedEof, "eof")); }
                let tmp = buf; buf = &mut tmp[n..];
            }
            Ok(())
        }
    }

    /// std::io::Write-shaped trait.
    pub trait Write {
        fn write(&mut self, buf: &[u8]) -> Result<usize>;
        fn flush(&mut self) -> Result<()> { Ok(()) }
        fn write_all(&mut self, mut buf: &[u8]) -> Result<()> {
            while !buf.is_empty() {
                let n = self.write(buf)?;
                if n == 0 { return Err(Error::new(ErrorKind::WriteZero, "write zero")); }
                buf = &buf[n..];
            }
            Ok(())
        }
    }

    /// A zero-length sink (std::io::sink equivalent).
    pub struct Sink;
    impl Write for Sink {
        fn write(&mut self, buf: &[u8]) -> Result<usize> { Ok(buf.len()) }
        fn flush(&mut self) -> Result<()> { Ok(()) }
    }

    /// Boxed writers so callers can hand a `dyn Write` around like std.
    pub type BoxWrite = Box<dyn Write + Send>;
}

// ============================================================================
// collections re-export (std::collections subset used by shared code).
// ============================================================================

pub mod collections {
    pub use alloc::collections::VecDeque;
    pub use alloc::collections::BTreeMap;
    pub use alloc::collections::BTreeSet;
}

// ============================================================================
// process/env: minimal shims. easyos has no process env/PID; these return
// harmless defaults so shared code path-compiles. `id()` uses self tid.
// ============================================================================

pub mod process {
    pub fn id() -> u32 { 1 }
}

pub mod env {
    use alloc::string::String;
    /// No environment on easyos: always None. (Shared code that gates optional
    /// behavior on an env var simply takes the default branch.)
    pub fn var_os(_key: &str) -> Option<String> { None }
    pub fn var(_key: &str) -> Option<String> { None }
}


// ============================================================================
// `plat` uniform surface: top-level names that mirror the `std::` paths shared
// code uses, so `use stdcompat as plat;` (easyos) and `use std as plat;`
// (Linux) make the SAME source compile. Only the alias line differs per target.
// ============================================================================
pub use alloc::vec::Vec;
pub use alloc::string::String;
pub use alloc::boxed::Box;
pub use alloc::sync::Arc;
pub use alloc::format;
pub use alloc::vec;
pub use io::{Read, Write, Error as IoError, Result as IoResult, ErrorKind as IoErrorKind};
pub use collections::{VecDeque, BTreeMap, BTreeSet};
