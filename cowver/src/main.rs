//! cowver — issue #16 regression: VSPACE_PROTECT on a parked task's VSpace must
//! invalidate the task's TLB (no stale writable entry), so user-space COW fork
//! works.
//!
//! The server builds a VSpace from Frames (ELF segments of cow_guest + a data
//! page + stack), maps the data page RW at a fixed VA, creates a TCB with a
//! shared trap frame, starts it, and:
//!   1. guest writes 0x1111, traps nr=0x10: server protects the data page RO
//!      (VSPACE_PROTECT READ|USER) and resumes the guest.
//!   2. guest's second store MUST #PF (TF_EVENT_FAULT at the store PC). The
//!      server restores the page RW (VSPACE_PROTECT READ|WRITE|USER), resumes.
//!   3. guest loads 0x2222 and traps nr=0xE0 → success marker.
//! On x86_64 only (TLB/PCID issue). Other arches: trivial pass marker.
//! Success: 0x64F0 COW_ALL_OK.
#![no_std]
#![no_main]
use easyrt as e;

const G: &[u8] = include_bytes!("cow_guest.elf");
const DATA_VA: u64 = 0x80_0030_0000;
const STACK_VA: u64 = 0x80_0020_0000; // top of stack

// Minimal ELF64 loader: maps each PT_LOAD segment's pages into Frames in `vs`.
// Returns (entry, list of (va, frame_slot) mapped) so caller can keep caps alive.
#[derive(Clone, Copy)]
struct MapEnt { va: u64, frame: usize }

fn map_elf(vs: usize, img: &[u8], out: &mut [MapEnt; 32]) -> Option<(u64, usize)> {
    if img.len() < 64 || &img[0..4] != b"\x7fELF" || img[4] != 2 { return None; }
    let entry = e::rd_u64(img, 24);
    let phoff = e::rd_u64(img, 32) as usize;
    let phentsize = u16::from_le_bytes([img[54], img[55]]) as usize;
    let phnum = u16::from_le_bytes([img[56], img[57]]) as usize;
    let mut n = 0usize;
    let mut pi = 0usize;
    while pi < phnum {
        let off = phoff + pi * phentsize;
        let ptype = u32::from_le_bytes([img[off], img[off+1], img[off+2], img[off+3]]) as u64;
        if ptype == 1 {
            let p_flags = u32::from_le_bytes([img[off+4], img[off+5], img[off+6], img[off+7]]);
            let p_offset = e::rd_u64(img, off + 8) as usize;
            let p_vaddr = e::rd_u64(img, off + 16);
            let p_filesz = e::rd_u64(img, off + 32) as usize;
            let p_memsz = e::rd_u64(img, off + 40) as usize;
            let va0 = p_vaddr & !0xfff;
            let end = p_vaddr + p_memsz as u64;
            let mut va = va0;
            while va < end {
                let f = e::frame_create()?;
                // copy file bytes for this page (if any) into the frame via map_frame
                let fva = e::map_frame(f)?;
                let dst = unsafe { core::slice::from_raw_parts_mut(fva as *mut u8, 4096) };
                for k in 0..4096 {
                    let a = va + k as u64;
                    if a >= p_vaddr && a < p_vaddr + p_filesz as u64 {
                        let src = p_offset + (a - p_vaddr) as usize;
                        if src < img.len() { dst[k] = img[src]; }
                    }
                }
                let _ = e::unmap_frame(f);
                let mok = e::vspace_map_rights(vs, f, va, e::CAP_READ | e::CAP_WRITE | if p_flags & 1 != 0 { e::CAP_EXEC } else { 0 });
                if !mok { return None; }
                if n < 32 { out[n] = MapEnt { va, frame: f }; n += 1; }
                va += 4096;
            }
        }
        pi += 1;
    }
    Some((entry, n))
}

#[cfg(target_arch = "x86_64")]
fn x86_main() -> ! {
    e::log(0x64EF); // COWVER_UP
    let notif = match e::create_notification(e::CAP_RECV | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x64F1); e::exit(1) }
    };
    let vs = match e::vspace_create() { Some(v) => v, None => { e::log(0x64F2); e::exit(1) } };
    let mut ents = [MapEnt { va: 0, frame: 0 }; 32];
    let r = map_elf(vs, G, &mut ents);
    let (entry, nmap) = match r { Some(x) => x, None => { e::log(0x64F3); e::exit(1) } };
    // data page
    let df = match e::frame_create() { Some(f) => f, None => { e::log(0x64F4); e::exit(1) } };
    if !e::vspace_map_rights(vs, df, DATA_VA, e::CAP_READ | e::CAP_WRITE) { e::log(0x64F5); e::exit(1); }
    // stack page
    let sf = match e::frame_create() { Some(f) => f, None => { e::log(0x64F6); e::exit(1) } };
    if !e::vspace_map_rights(vs, sf, STACK_VA - 4096, e::CAP_READ | e::CAP_WRITE) { e::log(0x64F7); e::exit(1); }
    // trap frame page
    let tf = match e::frame_create() { Some(f) => f, None => { e::log(0x64F8); e::exit(1) } };
    let tf_va = match e::map_frame(tf) { Some(v) => v, None => { e::log(0x64F9); e::exit(1) } };
    let tid = match e::create_task_in_vspace(vs, entry, STACK_VA, 0) { Some(t) => t, None => { e::log(0x64FA); e::exit(1) } };
    if !e::set_trap_frame(tid, Some(tf)) { e::log(0x64FB); e::exit(1); }
    if !e::set_handler(tid, notif) { e::log(0x64FC); e::exit(1); }
    // Pre-seed the initial frame: rip=entry, rsp=STACK_VA, rflags=0x202, cs/ss handled by enter_user_frame.
    {
        let dst = e::slice_at_mut(tf_va, 64 * 8);
        let mut w = [0u64; 64];
        w[17] = entry;
        w[19] = 0x202;
        w[20] = STACK_VA;
        for i in 0..64 { for k in 0..8 { dst[i * 8 + k] = (w[i] >> (k * 8)) as u8; } }
    }
    if !e::start_task(tid) { e::log(0x64FD); e::exit(1); }
    let mut protected = false;
    let mut fault_seen = false;
    let mut got_val = 0u64;
    let mut need_wait = true;
    for _ in 0..12 {
        if need_wait { let _ = e::wait_notify(notif); }
        need_wait = true;
        let frame = e::slice_at(tf_va, 64 * 8);
        let rd = |idx: usize| -> u64 {
            let mut v = 0u64;
            for k in 0..8 { v |= (frame[idx * 8 + k] as u64) << (k * 8); }
            v
        };
        let ev = rd(e::TF_EVENT);
        if ev == e::TF_EVENT_FAULT {
            let pc = rd(e::TF_FAULT_PC);
            fault_seen = pc != 0;
            // restore write access, resume the faulting store
            let _ = e::vspace_protect(vs, DATA_VA, e::CAP_READ | e::CAP_WRITE);
            // ReplyRecv-style combined resume + wait (seL4 analogue): this
            // returns the next event, so skip the top-of-loop wait.
            let _ = e::resume_and_wait(tid, notif);
            need_wait = false;
            continue;
        }
        if ev != e::TF_EVENT_SYSCALL { continue; }
        let nr = rd(e::reg::x86::RAX);
        if nr == 0x10 {
            // first write done: protect RO, resume -> next store must fault
            if !e::vspace_protect(vs, DATA_VA, e::CAP_READ) { e::log(0x64FE); e::exit(1); }
            protected = true;
            let _ = e::resume_and_wait(tid, notif);
            need_wait = false;
            continue;
        }
        if nr == 0xE0 {
            got_val = rd(e::reg::x86::RDI);
            let _ = e::resume_task(tid);
            break;
        }
        let _ = e::resume_task(tid);
    }
    let _ = e::task_kill(tid);
    // #17 mechanism check: read-only clock page carries a high-resolution
    // counter/HZ and advances nanosecond time (TSC on x86, CNTVCT on arm, time
    // on riscv); it is mapped into server-created VSpaces too.
    // Wait for at least one timer tick so the clock page has advanced.
    e::sleep(2);
    let (c0, hz) = e::clock_counter();
    let ns = e::clock_ns();
    let clk_ok = hz != 0 && c0 != 0 && ns > 0;
    e::log(0x64F6 | ((clk_ok as u64) << 16) | ((hz != 0) as u64) << 17);
    let ok = protected && fault_seen && got_val == 0x2222 && clk_ok;
    e::log(0x64F0 | ((ok as u64) << 16) | ((protected as u64) << 17) | ((fault_seen as u64) << 18) | ((got_val & 0xffff) << 32));
    if ok { e::exit(0) } else { e::exit(1) }
}

#[cfg(not(target_arch = "x86_64"))]
fn x86_main() -> ! {
    e::log(0x64F0 | (1u64 << 16));
    e::exit(0)
}

fn main() -> ! { x86_main() }
e::easy_entry!(main);
