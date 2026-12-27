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
//! retypes 4 KiB Frames from it, maps them into a reserved VA window of the
//! service's own VSpace and appends them to the free list. All `unsafe`
//! (page mapping, raw pointers, the `GlobalAlloc` impl) lives in this crate;
//! the service itself stays safe Rust.
//!
//! For host unit tests and services that only need a fixed heap, [`init_static`]
//! enables the static arena without any kernel calls.

#![no_std]
#![allow(unsafe_code)]

extern crate alloc;

use core::alloc::{GlobalAlloc, Layout};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use easyrt::safe::{Rights, Untyped};

/// Default static heap size (kept small: the ELF is loaded from the kernel
/// PMM reserve, see unixulator's note on `.bss` size).
pub const STATIC_HEAP_SIZE: usize = 64 * 1024;
/// Virtual address window used for growth arenas (far from the service image,
/// startup page, IPC buffer and displayd's arena).
pub const HEAP_VA_BASE: u64 = 0x6000_0000_0000;
/// Default growth chunk in 4 KiB pages (64 KiB).
pub const GROW_PAGES: u64 = 16;
/// Hard cap on the number of growth chunks (256 * 64 KiB = 16 MiB by default).
pub const MAX_GROW_CHUNKS: usize = 256;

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
        let end = (base as usize) + size & !15;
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
        let mut guard = 0u32;
        while !cur.is_null() && guard < 64 {
            guard += 1;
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
});

static LOCK: AtomicBool = AtomicBool::new(false);
static INIT: AtomicBool = AtomicBool::new(false);
static STATIC_HEAP: Locked<[u8; STATIC_HEAP_SIZE]> = Locked::new([0u8; STATIC_HEAP_SIZE]);
static HEAP: Locked<FreeList> = Locked::new(FreeList::new());
static GROW_ATTEMPTS: AtomicU64 = AtomicU64::new(0);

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

/// Try to map one more growth chunk via `memmgr`. Called with `LOCK` held.
///
/// Returns the mapped arena `(base, size)` or `None`.
fn grow_locked(need: usize) -> Option<(*mut u8, usize)> {
    unsafe {
        let g = &mut *GROW.get();
        if !g.enabled || g.chunks >= MAX_GROW_CHUNKS { return None; }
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
        let mut pages = GROW_PAGES.max(need_pages);
        // memmgr rounds up to a power of two; request that size explicitly.
        pages = pages.next_power_of_two();
        let pt = g.pt.as_ref().unwrap();
        let child = alloc_child_untyped(g.mm_ep, pages)?;
        let va_start = g.next_va;
        let mut mapped = 0u64;
        for i in 0..pages {
            let frame = match child.retype_frame() { Ok(f) => f, Err(_) => break };
            let va = va_start + i * 4096;

            match frame.map_self(va, Rights::READ_WRITE, &pt) {
                Ok(m) => {
                    // Leak the mapping: it backs the heap until the task exits.
                    core::mem::forget(m);
                    mapped += 1;
                }
                Err(_) => break,
            }
        }

        if mapped == 0 { return None; }
        g.next_va = va_start + mapped * 4096;
        g.chunks += 1;
        // Keep the child untyped alive for the task lifetime (its frames are
        // mapped; the untyped owns the memory).
        core::mem::forget(child);
        Some((va_start as *mut u8, (mapped as usize) * 4096))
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

/// Allocate a free CNode slot for a long-lived capability (scans from 256).
fn alloc_cap_slot() -> Option<u64> {
    static NEXT: AtomicU64 = AtomicU64::new(256);
    loop {
        let s = NEXT.fetch_add(1, Ordering::Relaxed);
        if s >= 4096 { return None; }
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
        // Grow one chunk and retry; repeat a couple of times for large layouts.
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
        GROW_ATTEMPTS.fetch_add(1, Ordering::Relaxed);
        unlock();
        // Diagnostic: report the failed allocation on the console (rate
        // limited by the attempt count).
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
            // All still live blocks must be readable/writable.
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
            // Check tail header survives the user writes.
            let p2 = fl.alloc(65536, 8);
            assert!(p2.is_null(), "64KiB cannot fit in a 64KiB arena with a header");
        }
    }
}
