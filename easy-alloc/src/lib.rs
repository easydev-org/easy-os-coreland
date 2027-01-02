//! easy-alloc — `alloc` support for easyos services.
//!
//! A service that wants `Vec`/`Box`/`BTreeMap` links this crate:
//!
//! ```ignore
//! #![no_std]
//! #![no_main]
//! #![deny(unsafe_code)]
//! extern crate alloc;
//! use alloc::vec::Vec;
//!
//! fn main() -> ! {
//!     easy_alloc::init_memmgr(mm_ep, pt_untyped);
//!     let mut v: Vec<u32> = Vec::new();
//!     v.push(1);
//!     ...
//! }
//! ```
//!
//! The allocator is a first-fit free-list over a small static heap that grows
//! on demand. Growth asks the coreland `memmgr` service for a child untyped,
//! retypes a contiguous batch of 4 KiB Frames from it (`Untyped::retype_frames_at`),
//! maps them into a reserved VA window of the service's own VSpace and appends
//! them to the free list. The mapped pages are backed by raw CNode slots (no
//! per-page `easyrt::safe` ownership: one Frame cap per page would otherwise
//! occupy the process CSpace), so heap size is bounded by memmgr's quota, not
//! by the capability table. All `unsafe` (page mapping, raw pointers, the
//! `GlobalAlloc` impl) lives in this crate; the service itself stays safe Rust.
//!
//! For host unit tests and services that only need a fixed heap, [`init_static`]
//! enables the static arena without any kernel calls.

#![no_std]
#![allow(unsafe_code)]

extern crate alloc;

use core::alloc::{GlobalAlloc, Layout};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use easyrt::safe::Untyped;

/// Default static heap size (kept small: the ELF is loaded from the kernel
/// PMM reserve, see unixulator's note on `.bss` size).
pub const STATIC_HEAP_SIZE: usize = 64 * 1024;
/// Virtual address window used for growth arenas (far from the service image,
/// startup page, IPC buffer and displayd's arena).
pub const HEAP_VA_BASE: u64 = 0x6000_0000_0000;
/// Default minimum growth chunk in 4 KiB pages: 256 KiB (64 pages). A 64 KiB
/// floor exhausted a fixed lease table after 128 * 64 KiB = 8 MiB when a
/// service grew incrementally (issue #7); 256 KiB keeps the lease count low
/// while still allowing small pools to satisfy a request (fallback halves).
pub const GROW_PAGES: u64 = 64;
/// Default cap on the number of growth chunks (each chunk is sized to the
/// request, up to [`MAX_CHUNK_PAGES`]); real heap size is bounded by the
/// memmgr quota, not this chunk count.
pub const MAX_GROW_CHUNKS: usize = 4096;
/// Maximum chunk size requested in one memmgr allocation (in pages, power of
/// two): 65536 pages = 256 MiB; memmgr answers ENOSPC when the pool is
/// smaller, and `alloc` falls back to smaller chunks for small requests.
pub const MAX_CHUNK_PAGES: u64 = 65536;

/// One free block header stored at the start of the free block itself.
#[repr(C)]
struct FreeBlock {
    size: usize,
    next: *mut FreeBlock,
}

/// A simple first-fit free-list allocator over a set of arenas.
///
/// This is the pure, testable core; the `GlobalAlloc` glue and the kernel
/// growth path live below.
pub struct FreeList {
    head: *mut FreeBlock,
    initialised: bool,
}

// The allocator is only used from the single service thread (the same
// invariant as unixulator's heap); it is protected by `LOCK` in the glue.
unsafe impl Send for FreeList {}

impl FreeList {
    pub const fn new() -> FreeList {
        FreeList { head: ptr::null_mut(), initialised: false }
    }

    /// Initialise with a single arena `[base, base + size)`.
    ///
    /// # Safety
    /// `base` must be valid, writable, 16-byte aligned memory of `size`
    /// bytes that stays alive for as long as the allocator is used.
    pub unsafe fn init(&mut self, base: *mut u8, size: usize) {
        self.head = ptr::null_mut();
        self.initialised = true;
        self.add_arena(base, size);
    }

    /// Add a new arena to the free list (coalescing with adjacent blocks).
    ///
    /// # Safety
    /// Same requirements as [`init`](Self::init) for the new arena.
    pub unsafe fn add_arena(&mut self, base: *mut u8, size: usize) {
        if size < core::mem::size_of::<FreeBlock>() + 16 { return; }
        let base = (base as usize + 15) & !15;
        let end = ((base as usize) + size) & !15;
        if end <= base + core::mem::size_of::<FreeBlock>() { return; }
        let block = base as *mut FreeBlock;
        (*block).size = end - base;
        (*block).next = ptr::null_mut();

        // Insert sorted by address.
        let mut prev: *mut FreeBlock = ptr::null_mut();
        let mut cur = self.head;
        while !cur.is_null() && (cur as usize) < (block as usize) {
            prev = cur;
            cur = (*cur).next;
        }
        if prev.is_null() { self.head = block; } else { (*prev).next = block; }
        (*block).next = cur;
        // Coalesce with the next block when adjacent.
        if !cur.is_null() && (block as usize) + (*block).size == cur as usize {
            (*block).size += (*cur).size;
            (*block).next = (*cur).next;
        }
        // Coalesce with the previous block when adjacent.
        if !prev.is_null() && (prev as usize) + (*prev).size == block as usize {
            (*prev).size += (*block).size;
            (*prev).next = (*block).next;
        }
    }

    /// Allocate `size` bytes aligned to `align` (power of two).
    ///
    /// # Safety
    /// The allocator must have been initialised with a valid arena.
    pub unsafe fn alloc(&mut self, size: usize, align: usize) -> *mut u8 {
        if !self.initialised { return ptr::null_mut(); }
        let align = align.max(16);
        let size = (size.max(1) + 15) & !15;
        let mut prev: *mut FreeBlock = ptr::null_mut();
        let mut cur = self.head;
        // No fixed scan cap: a fragmented heap must not spuriously fail an
        // allocation that fits in a later block.
        while !cur.is_null() {
            let base = cur as usize;
            let blk_size = (*cur).size;

            let user = (base + 16 + align - 1) & !(align - 1);
            let need_end = user + size;
            if need_end <= base + blk_size {
                let next = (*cur).next;
                let rem = base + blk_size - need_end;
                let used = if rem >= core::mem::size_of::<FreeBlock>() + 16 {
                    // Split: keep the leading allocated part, free the tail.
                    let tail = need_end as *mut FreeBlock;
                    (*tail).size = rem;
                    (*tail).next = next;

                    if prev.is_null() { self.head = tail; } else { (*prev).next = tail; }
                    need_end - base
                } else {
                    if prev.is_null() { self.head = next; } else { (*prev).next = next; }
                    blk_size
                };
                let hdr = (user - 16) as *mut usize;
                *hdr = base;
                *((user - 8) as *mut usize) = used;
                return user as *mut u8;
            }

            prev = cur;
            cur = (*cur).next;
        }
        ptr::null_mut()
    }

    /// Free a pointer previously returned by [`alloc`](Self::alloc).
    ///
    /// # Safety
    /// `ptr` must come from this allocator and not be freed twice.
    pub unsafe fn dealloc(&mut self, ptr: *mut u8) {
        if ptr.is_null() { return; }
        let base = *((ptr as usize - 16) as *const usize);
        let size = *((ptr as usize - 8) as *const usize);
        if size < 16 { return; }
        self.add_arena(base as *mut u8, size);
    }

    /// Total free bytes in the free list.
    pub fn free_bytes(&self) -> usize {
        let mut total = 0usize;
        let mut cur = self.head;
        unsafe {
            while !cur.is_null() {
                total += (*cur).size;
                cur = (*cur).next;
            }
        }
        total
    }
}

// ---------------------------------------------------------------------------
// Growth from the coreland memory manager
// ---------------------------------------------------------------------------

struct GrowState {
    enabled: bool,
    mm_ep: u64,
    pt_untyped_slot: u64,
    /// Page-table untyped adopted from `pt_untyped_slot` on first growth.
    pt: Option<Untyped>,
    next_va: u64,
    chunks: usize,
    max_chunks: usize,
}

/// `UnsafeCell` wrapper that is `Sync`: all access goes through `LOCK`, and a
/// service is single-threaded (allocations never re-enter the kernel growth
/// path while the lock is held).
struct Locked<T>(core::cell::UnsafeCell<T>);
unsafe impl<T> Sync for Locked<T> {}
impl<T> Locked<T> {
    const fn new(v: T) -> Locked<T> { Locked(core::cell::UnsafeCell::new(v)) }
    unsafe fn get(&self) -> *mut T { self.0.get() }
}

static GROW: Locked<GrowState> = Locked::new(GrowState {
    enabled: false,
    mm_ep: 0,
    pt_untyped_slot: 0,
    pt: None,
    next_va: HEAP_VA_BASE,
    chunks: 0,
    max_chunks: MAX_GROW_CHUNKS,
});

static LOCK: AtomicBool = AtomicBool::new(false);
static INIT: AtomicBool = AtomicBool::new(false);
static STATIC_HEAP: Locked<[u8; STATIC_HEAP_SIZE]> = Locked::new([0u8; STATIC_HEAP_SIZE]);
static HEAP: Locked<FreeList> = Locked::new(FreeList::new());
static GROW_ATTEMPTS: AtomicU64 = AtomicU64::new(0);
static GROW_FAIL_LOGGED: AtomicBool = AtomicBool::new(false);

/// Number of allocations that failed after all growth attempts (diagnostics).
pub fn grow_failures() -> u64 {
    GROW_ATTEMPTS.load(Ordering::Relaxed)
}

/// Append the decimal form of `v` to a diagnostic buffer.
fn put_num(msg: &mut [u8], n: &mut usize, mut v: u64) {
    let mut digits = [0u8; 20];
    let mut k = 0usize;
    if v == 0 { digits[0] = b'0'; k = 1; }
    while v > 0 { digits[k] = b'0' + (v % 10) as u8; k += 1; v /= 10; }
    while k > 0 { k -= 1; if *n < msg.len() { msg[*n] = digits[k]; *n += 1; } }
}

fn lock() {
    while LOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        core::hint::spin_loop();
    }
}
fn unlock() { LOCK.store(false, Ordering::Release); }

fn ensure_init() {
    if INIT.load(Ordering::Acquire) { return; }
    lock();
    if !INIT.load(Ordering::Acquire) {
        unsafe {
            let base = STATIC_HEAP.get() as *mut u8;
            (*HEAP.get()).init(base, STATIC_HEAP_SIZE);
        }
        INIT.store(true, Ordering::Release);
    }
    unlock();
}

/// Enable the static heap only (no kernel calls; host tests / small services).
pub fn init_static() {
    ensure_init();
}

/// Enable growth through the coreland `memmgr` endpoint `mm_ep`, using
/// `pt_untyped_slot` for the explicit PageTable objects needed to map heap
/// pages into this task's VSpace. Both must be valid startup capabilities.
pub fn init_memmgr(mm_ep: u64, pt_untyped_slot: u64) {
    ensure_init();
    lock();
    unsafe {
        let g = &mut *GROW.get();
        g.enabled = mm_ep != 0 && pt_untyped_slot != 0;
        g.mm_ep = mm_ep;
        g.pt_untyped_slot = pt_untyped_slot;
        g.pt = None;
    }
    unlock();
}

/// Override the growth chunk cap (number of memmgr allocations). The default
/// is [`MAX_GROW_CHUNKS`].
pub fn set_max_chunks(n: usize) {
    lock();
    unsafe { (*GROW.get()).max_chunks = n; }
    unlock();
}

/// Bytes currently free across all arenas (diagnostics / tests).
pub fn free_bytes() -> usize {
    ensure_init();
    lock();
    let n = unsafe { (*HEAP.get()).free_bytes() };
    unlock();
    n
}

/// Number of growth chunks mapped so far.
pub fn grow_chunks() -> usize {
    lock();
    let n = unsafe { (*GROW.get()).chunks };
    unlock();
    n
}

/// Bytes of heap mapped by growth so far.
pub fn grow_bytes() -> usize {
    lock();
    let n = unsafe { ((*GROW.get()).next_va - HEAP_VA_BASE) as usize };
    unlock();
    n
}

/// Try to map one more growth chunk via `memmgr`. Called with `LOCK` held.
///
/// Returns the mapped arena `(base, size)` or `None`.
fn grow_locked(need: usize) -> Option<(*mut u8, usize)> {
    unsafe {
        let g = &mut *GROW.get();
        if !g.enabled || g.chunks >= g.max_chunks { return None; }
        // Adopt the page-table untyped once; it stays owned by this allocator
        // for the lifetime of the service.
        if g.pt.is_none() {
            match Untyped::from_slot(g.pt_untyped_slot) {
                Ok(u) => g.pt = Some(u),
                Err(_) => return None,
            }
        }
        // Size the chunk so the requesting allocation fits with room to spare
        // (seL4: allocate a child untyped of the next power-of-two page count).
        let need_pages = ((need + 16 + 4095) / 4096) as u64 + 8;
        let mut pages = GROW_PAGES.max(need_pages).next_power_of_two().min(MAX_CHUNK_PAGES);
        // If memmgr cannot satisfy the request (pool smaller / fragmented),
        // fall back to smaller power-of-two chunks so a large allocation still
        // succeeds by growing several chunks.
        let mut attempts = 0u32;
        loop {
            if let Some(child) = alloc_child_untyped(g.mm_ep, pages) {
                if let Some(r) = map_chunk(g, child, pages) { return Some(r); }
            }
            attempts += 1;
            if pages <= GROW_PAGES || attempts >= 8 { return None; }
            pages = (pages / 2).max(GROW_PAGES);
        }
    }
}

/// Retype `pages` Frames from `child` into contiguous raw slots and map them
/// at the allocator's next VA. On success the child untyped is leaked (it
/// owns the heap memory for the task lifetime) and the arena is returned.
unsafe fn map_chunk(g: &mut GrowState, child: Untyped, pages: u64) -> Option<(*mut u8, usize)> {
    let va_start = g.next_va;
    // One batched Untyped_Retype for all Frames of the chunk into contiguous
    // raw slots (issue #36: avoids per-page safe-slot churn).
    let frame_base = match easyrt::safe::reserve_slots(pages) {
        Some(b) => b,
        None => { core::mem::forget(child); return None; }
    };
    if child.retype_frames_at(frame_base, pages).is_err() {
        for s in 0..pages { easyrt::safe::release_slot(frame_base + s); }
        core::mem::forget(child);
        return None;
    }
    let pt = g.pt.as_ref().unwrap();
    let mut mapped = 0u64;
    for i in 0..pages {
        let va = va_start + i * 4096;
        match map_raw_frame(frame_base + i, va, pt) {
            Ok(()) => mapped += 1,
            Err(_) => break,
        }
    }
    if mapped == 0 { core::mem::forget(child); return None; }
    g.next_va = va_start + mapped * 4096;
    g.chunks += 1;
    // Keep the child untyped alive for the task lifetime (its frames are
    // mapped; the untyped owns the memory).
    core::mem::forget(child);
    Some((va_start as *mut u8, (mapped as usize) * 4096))
}

/// Map a raw Frame capability at `frame_slot` into the calling task's VSpace,
/// creating the explicit PageTable path from `pt` when needed (the same
/// Page_Map + explicit PageTable retype sequence as `Frame::map_self`, but
/// without owning/deleting the Frame cap).
unsafe fn map_raw_frame(frame_slot: u64, va: u64, pt: &Untyped) -> Result<(), easyrt::Error> {
    let vs = easyrt::SELF_VSPACE;
    let mut last = easyrt::Error::FailedLookup;
    for _attempt in 0..4u8 {
        match easyrt::frame_map(frame_slot, vs, va, easyrt::CAP_READ_WRITE, 0) {
            Ok(()) => return Ok(()),
            Err(easyrt::Error::FailedLookup) => {
                last = easyrt::Error::FailedLookup;
                #[cfg(target_arch = "x86_64")]
                let level = (_attempt + 1).min(3);
                #[cfg(not(target_arch = "x86_64"))]
                let level = 3u8;
                let ty = pt_type_for_level(level);
                let pt_slot = next_pt_slot();
                if pt_slot != 0 && pt.retype_at(ty, 12, pt_slot, 1).is_ok() {
                    let label = pt_map_label(level);
                    if easyrt::invoke(pt_slot, label, &[va, 0], &[vs]).is_err() {
                        let _ = easyrt::cnode_delete(pt_slot, easyrt::ROOT_DEPTH as u64);
                    }
                }
            }
            Err(e) => { last = e; break; }
        }
    }
    Err(last)
}

/// Reserve a free CNode slot for a temporary PageTable object from the safe
/// allocator's tracking (so it never collides with heap Frame slots).
fn next_pt_slot() -> u64 {
    // PageTable caps live for the task lifetime; reserve_slots keeps them
    // tracked in the safe allocator's bitmap.
    easyrt::safe::reserve_slot().unwrap_or(0)
}

fn pt_type_for_level(level: u8) -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        match level {
            1 => easyrt::OT_X86_PDPT,
            2 => easyrt::OT_X86_PAGE_DIRECTORY,
            _ => easyrt::OT_X86_PAGE_TABLE,
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        let _ = level;
        easyrt::OT_ARM_PAGE_TABLE
    }
    #[cfg(target_arch = "riscv64")]
    {
        let _ = level;
        easyrt::OT_RISCV_PAGE_TABLE
    }
}

fn pt_map_label(level: u8) -> u32 {
    #[cfg(target_arch = "x86_64")]
    {
        match level {
            1 => easyrt::arch_labels::INV_X86PDPTMAP,
            2 => easyrt::arch_labels::INV_X86PAGEDIRECTORYMAP,
            _ => easyrt::arch_labels::INV_X86PAGETABLEMAP,
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        let _ = level;
        easyrt::arch_labels::INV_ARMPAGETABLEMAP
    }
    #[cfg(target_arch = "riscv64")]
    {
        let _ = level;
        easyrt::arch_labels::INV_RISCVPAGETABLEMAP
    }
}

/// Ask `memmgr` for a child untyped of `pages` pages using the raw seL4
/// receive-slot protocol (same wire as `easy_svc::memmgr::MemClient`).
unsafe fn alloc_child_untyped(ep: u64, pages: u64) -> Option<Untyped> {
    let label: u64 = 1; // OP_ALLOC
    let want = pages.max(1);
    let bits = (want - 1).next_power_of_two().trailing_zeros();
    let size_bits = bits as u64 + 12;
    let info = easyrt::mi_new(label, 0, 0, 1);
    easyrt::ipc_set_receive_slot(easyrt::SELF_CNODE, easyrt::safe::RECV_SLOT, easyrt::ROOT_DEPTH as u64);
    let _ = easyrt::call(ep, info, &[want], &[]);
    let mut words = [0u64; 16];
    let (rinfo, n) = easyrt::ipc_get_msg(&mut words);
    if n == 0 { return None; }
    let reply = words[0];
    if reply & (1u64 << 63) != 0 || reply == 0 {
        return None;
    }
    if (easyrt::mi_extra_caps(rinfo) as u64) == 0 { return None; }
    if easyrt::debug_cap_identify(easyrt::safe::RECV_SLOT) != 2 { return None; }
    // Move the delivered child untyped out of RECV_SLOT: the receive slot must
    // stay empty for the next capability transfer (seL4 getReceiveSlots
    // refuses to install into an occupied slot). The destination slot stays
    // owned by the allocator for the task lifetime.
    let dest = alloc_cap_slot()?;
    if easyrt::cnode_move(dest, easyrt::ROOT_DEPTH as u64,
                          easyrt::SELF_CNODE, easyrt::safe::RECV_SLOT,
                          easyrt::ROOT_DEPTH as u64, easyrt::SELF_CNODE).is_err() {
        return None;
    }
    Untyped::from_slot_with_bits(dest, size_bits as u8).ok()
}

/// Allocate a free CNode slot for a long-lived capability (the child untyped
/// cap of each growth chunk). Scans from 256 up to the root CNode's size
/// (from BootInfo `BI_INIT_THREAD_CNODE_SIZE_BITS`, default 4096 slots).
fn alloc_cap_slot() -> Option<u64> {
    static NEXT: AtomicU64 = AtomicU64::new(256);
    let bits = unsafe { easyrt::bi(easyrt::BI_INIT_THREAD_CNODE_SIZE_BITS) };
    let limit = if bits >= 12 && bits <= 20 { 1u64 << bits } else { 4096 };
    loop {
        let s = NEXT.fetch_add(1, Ordering::Relaxed);
        if s >= limit { return None; }
        if s == easyrt::safe::RECV_SLOT { continue; }
        if unsafe { easyrt::debug_cap_identify(s) } == 0 { return Some(s); }
    }
}

// ---------------------------------------------------------------------------
// GlobalAlloc glue
// ---------------------------------------------------------------------------

/// The global allocator installed for any binary that links `easy-alloc`.
pub struct EasyAlloc;

unsafe impl GlobalAlloc for EasyAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ensure_init();
        lock();
        let p = (*HEAP.get()).alloc(layout.size(), layout.align());
        if !p.is_null() {
            unlock();
            return p;
        }
        // Grow one chunk and retry; repeat for large layouts.
        for _ in 0..4 {
            if let Some((base, size)) = grow_locked(layout.size()) {
                (*HEAP.get()).add_arena(base, size);
                let p = (*HEAP.get()).alloc(layout.size(), layout.align());
                if !p.is_null() {
                    unlock();
                    return p;
                }
            } else {
                break;
            }
        }
        let fails = GROW_ATTEMPTS.fetch_add(1, Ordering::Relaxed) + 1;
        // Diagnose the final growth failure once (issue #30: silent null made
        // services panic in alloc with no hint that memmgr was the cause).
        if !GROW_FAIL_LOGGED.swap(true, Ordering::Relaxed) {
            let g = &*GROW.get();
            let mut msg = [0u8; 128];
            let mut n = 0usize;
            let put = |msg: &mut [u8], n: &mut usize, s: &[u8]| {
                for &c in s { if *n < msg.len() { msg[*n] = c; *n += 1; } }
            };
            put(&mut msg, &mut n, b"[easy-alloc] grow failed: need=");
            put_num(&mut msg, &mut n, layout.size() as u64);
            put(&mut msg, &mut n, b" chunks=");
            put_num(&mut msg, &mut n, g.chunks as u64);
            put(&mut msg, &mut n, b" max=");
            put_num(&mut msg, &mut n, g.max_chunks as u64);
            put(&mut msg, &mut n, b" enabled=");
            put_num(&mut msg, &mut n, g.enabled as u64);
            put(&mut msg, &mut n, b"\n");
            easyrt::console_write(&msg[..n]);
        }
        let _ = fails;
        unlock();
        ptr::null_mut()
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        lock();
        (*HEAP.get()).dealloc(ptr);
        unlock();
    }
}

#[global_allocator]
static ALLOC: EasyAlloc = EasyAlloc;

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(align(16))]
    struct Arena([u8; 8192]);
    #[repr(align(16))]
    struct SmallArena([u8; 4096]);

    #[test]
    fn alloc_free_coalesce() {
        let mut arena = Arena([0u8; 8192]);
        let mut fl = FreeList::new();
        unsafe {
            fl.init(arena.0.as_mut_ptr(), arena.0.len());
            let before = fl.free_bytes();
            let a = fl.alloc(64, 16);
            assert!(!a.is_null());
            let b = fl.alloc(128, 32);
            assert!(!b.is_null());
            assert_eq!(b as usize % 32, 0);
            let c = fl.alloc(256, 16);
            assert!(!c.is_null());
            let used = fl.free_bytes();
            assert!(used < before);
            fl.dealloc(b);
            fl.dealloc(a);
            fl.dealloc(c);
            // All blocks freed and coalesced back into one arena.
            assert_eq!(fl.free_bytes(), before);
        }
    }

    #[test]
    fn vec_growth_pattern() {
        let mut arena = Arena([0u8; 8192]);
        let mut fl = FreeList::new();
        unsafe {
            fl.init(arena.0.as_mut_ptr(), arena.0.len());
            // Simulate Vec growth: alloc new, copy, free old.
            let mut ptrs: alloc::vec::Vec<(*mut u8, usize)> = alloc::vec::Vec::new();
            for cap in [16usize, 32, 64, 128, 256, 512] {
                let size = cap * 8;
                let p = fl.alloc(size, 8);
                assert!(!p.is_null(), "alloc {size} failed");
                ptrs.push((p, size));
                if ptrs.len() > 1 {
                    let (old, oldsz) = ptrs[ptrs.len() - 2];
                    fl.dealloc(old);
                    let _ = oldsz;
                }
            }
            for &(p, size) in &ptrs[1..] {
                core::ptr::write_bytes(p, 0x5a, size);
            }
        }
    }

    #[test]
    fn alignment_and_oom() {
        let mut arena = SmallArena([0u8; 4096]);
        let mut fl = FreeList::new();
        unsafe {
            fl.init(arena.0.as_mut_ptr(), arena.0.len());
            let a = fl.alloc(1, 16);
            assert!(!a.is_null());
            let b = fl.alloc(1, 256);
            assert!(!b.is_null());
            assert_eq!(b as usize % 256, 0);
            let huge = fl.alloc(1 << 20, 16);
            assert!(huge.is_null());
            fl.dealloc(a);
            fl.dealloc(b);
        }
    }

    #[test]
    fn many_small_blocks() {
        // Fragmented heap: more than 64 blocks before a fitting hole.
        let mut arena = Arena([0u8; 8192]);
        let mut fl = FreeList::new();
        unsafe {
            fl.init(arena.0.as_mut_ptr(), arena.0.len());
            let mut ptrs = alloc::vec::Vec::new();
            for _ in 0..80 {
                let p = fl.alloc(16, 16);
                assert!(!p.is_null());
                ptrs.push(p);
            }
            for i in (0..ptrs.len()).step_by(2) { fl.dealloc(ptrs[i]); }
            // A 32-byte allocation must find one of the 80 free holes.
            let big = fl.alloc(32, 16);
            assert!(!big.is_null(), "allocation failed despite free holes");
        }
    }
}

#[cfg(test)]
mod growth_tests {
    use super::*;
    #[repr(align(16))]
    struct A64([u8; 65536]);
    #[test]
    fn vec_growth_32k_to_64k() {
        let mut arena = A64([0u8; 65536]);
        let mut fl = FreeList::new();
        unsafe {
            fl.init(arena.0.as_mut_ptr(), 65536);
            let p1 = fl.alloc(32768, 8);
            assert!(!p1.is_null());
            for i in 0..32768usize { *p1.add(i) = (i & 0xff) as u8; }
            let p2 = fl.alloc(65536, 8);
            assert!(p2.is_null(), "64KiB cannot fit in a 64KiB arena with a header");
            fl.dealloc(p1);
            // After freeing p1 the whole arena coalesces; 32 KiB fits again.
            let p3 = fl.alloc(32768, 8);
            assert!(!p3.is_null());
        }
    }
}
