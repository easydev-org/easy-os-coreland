//! hugever — seL4-sized Frame regression (arch-portable): 2 MiB Frame carved
//! from a 512-page untyped (2 MiB aligned), mapped at a 2 MiB-aligned VA in a
//! new VSpace, run by a delegated task with an independent trap-frame page.
//!   1. guest stores/loads the last qword of the huge page -> syscall 0xE0
//!      (handler checks the value is 0x5a5).
//!   2. handler VSPACE_PROTECTs the huge leaf RO (single call covering 2 MiB)
//!      and resumes; guest's write #PF -> handler restores RW and resumes.
//!   3. guest reads the value -> syscall 0xE1 (handler checks the value is 0x3c3).
//! Also checks that an overlapping 4 KiB VSPACE_MAP over the huge leaf is
//! refused (no implicit splitting).
//! Markers: 0x71F1 ok (bit16), saw_e0 (bit17), saw_e1 (bit18); 0x71F2..0x71F8 fail.
#![no_std]
#![no_main]
use easyrt as e;

const G: &[u8] = include_bytes!("huge_guest.elf");

// Arch VA layout: huge page at a 2 MiB-aligned address in the user range,
// stack just below USER_STACK_TOP (same VA scheme as the arch runners' tests).
#[cfg(target_arch = "x86_64")]
const HUGE_VA: u64 = 0x80_4000_0000;
#[cfg(target_arch = "x86_64")]
const STACK_VA: u64 = 0x80_0020_0000;
#[cfg(target_arch = "aarch64")]
const HUGE_VA: u64 = 0x80_4000_0000;
#[cfg(target_arch = "aarch64")]
const STACK_VA: u64 = 0x80_0020_0000;
#[cfg(target_arch = "riscv64")]
const HUGE_VA: u64 = 0x20_4000_0000;
#[cfg(target_arch = "riscv64")]
const STACK_VA: u64 = 0x20_0020_0000;

// Arch register indices in the shared trap-frame page.
#[cfg(target_arch = "x86_64")]
mod r {
    pub const NR: usize = 14; // rax
    pub const ARG: usize = 9; // rdi
    pub const PC: usize = 17; // rip
    pub const FLAGS: usize = 19; // rflags
    pub const SP: usize = 20; // rsp
    pub const INIT_FLAGS: u64 = 0x202;
}
#[cfg(target_arch = "aarch64")]
mod r {
    pub const NR: usize = 8; // x8
    pub const ARG: usize = 0; // x0
    pub const PC: usize = 31; // elr
    pub const FLAGS: usize = 32; // spsr
    pub const SP: usize = 33; // sp_el0
    pub const INIT_FLAGS: u64 = 0; // EL0t, DAIF unmasked
}
#[cfg(target_arch = "riscv64")]
mod r {
    pub const NR: usize = 16; // a7 (x17 -> regs[16])
    pub const ARG: usize = 9; // a0 (x10 -> regs[9])
    pub const PC: usize = 31; // mepc
    pub const FLAGS: usize = 32; // mstatus
    pub const SP: usize = 1; // saved original sp (regs[1])
    pub const INIT_FLAGS: u64 = 0x80; // MPP=U(00), MPIE=1, MIE=0 -> mret to U-mode
}

fn map_elf(vs: usize, img: &[u8]) -> Option<u64> {
    if img.len() < 64 || &img[0..4] != b"\x7fELF" || img[4] != 2 { return None; }
    let entry = e::rd_u64(img, 24);
    let phoff = e::rd_u64(img, 32) as usize;
    let phentsize = u16::from_le_bytes([img[54], img[55]]) as usize;
    let phnum = u16::from_le_bytes([img[56], img[57]]) as usize;
    let mut pi = 0usize;
    while pi < phnum {
        let off = phoff + pi * phentsize;
        let ptype = u32::from_le_bytes([img[off], img[off+1], img[off+2], img[off+3]]);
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
                if !e::vspace_map_rights(vs, f, va, e::CAP_READ | e::CAP_WRITE | if p_flags & 1 != 0 { e::CAP_EXEC } else { 0 }) { return None; }
                va += 4096;
            }
        }
        pi += 1;
    }
    Some(entry)
}

fn main() -> ! {
    e::log(0x71F0);
    let notif = match e::create_notification(e::CAP_RECV | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x71F2); e::exit(1) }
    };
    // 512-page (2 MiB) untyped, aligned to 2 MiB -> carve one 2 MiB Frame.
    let ut = match e::untyped_create(512) { Some(u) => u, None => { e::log(0x71F2); e::exit(1) } };
    let hf = match e::untyped_retype_frame_sized(ut, 0, e::FRAME_SIZE_2M) {
        Some(f) => f, None => { e::log(0x71F3); e::exit(1) }
    };
    let vs = match e::vspace_create() { Some(v) => v, None => { e::log(0x71F4); e::exit(1) } };
    let entry = match map_elf(vs, G) { Some(x) => x, None => { e::log(0x71F4); e::exit(1) } };
    let st = match e::frame_create() { Some(f) => f, None => { e::log(0x71F4); e::exit(1) } };
    if !e::vspace_map_rights(vs, st, STACK_VA - 4096, e::CAP_READ | e::CAP_WRITE) { e::log(0x71F4); e::exit(1); }
    if !e::vspace_map_rights(vs, hf, HUGE_VA, e::CAP_READ | e::CAP_WRITE) { e::log(0x71F5); e::exit(1); }
    // A 4 KiB frame mapped over the huge leaf MUST be refused (no implicit split).
    let probe = match e::frame_create() { Some(f) => f, None => { e::log(0x71F4); e::exit(1) } };
    if e::vspace_map_rights(vs, probe, HUGE_VA + 4096, e::CAP_READ) { e::log(0x71F6); e::exit(1); }
    // Build task + trap frame.
    let tf = match e::frame_create() { Some(f) => f, None => { e::log(0x71F4); e::exit(1) } };
    let tf_va = match e::map_frame(tf) { Some(v) => v, None => { e::log(0x71F4); e::exit(1) } };
    let tid = match e::create_task_in_vspace(vs, entry, STACK_VA, 0) { Some(t) => t, None => { e::log(0x71F4); e::exit(1) } };
    if !e::set_trap_frame(tid, Some(tf)) || !e::set_handler(tid, notif) { e::log(0x71F4); e::exit(1); }
    {
        let dst = e::slice_at_mut(tf_va, 64 * 8);
        let mut w = [0u64; 64];
        w[r::PC] = entry; w[r::FLAGS] = r::INIT_FLAGS; w[r::SP] = STACK_VA;
        for i in 0..64 { for k in 0..8 { dst[i * 8 + k] = (w[i] >> (k * 8)) as u8; } }
    }
    if !e::start_task(tid) { e::log(0x71F4); e::exit(1); }
    const ST_SYSCALL: u8 = 6;
    let mut saw_e0 = false;
    let mut saw_e1 = false;
    let mut protected = false;
    for _iter in 0..200 {
        let _ = e::notify_try(notif);
        let st = e::task_state(tid);
        if st != e::TASK_FAULTED && st != ST_SYSCALL {
            let _ = e::wait_notify(notif);
            continue;
        }
        let frame = e::slice_at(tf_va, 64 * 8);
        let rd = |idx: usize| -> u64 {
            let mut v = 0u64;
            for k in 0..8 { v |= (frame[idx * 8 + k] as u64) << (k * 8); }
            v
        };
        let ev = rd(e::TF_EVENT);
        let nr = rd(r::NR);
        if ev == e::TF_EVENT_FAULT {
            // Protect RO -> write fault. Restore RW on the huge leaf and resume.
            if !protected {
                if !e::vspace_protect(vs, HUGE_VA, e::CAP_READ | e::CAP_WRITE) { e::log(0x71F7); e::exit(1); }
                protected = true;
                let _ = e::resume_task(tid);
                continue;
            }
            e::log(0x71F8); e::exit(1);
        }
        if ev == e::TF_EVENT_SYSCALL && nr == 0xE0 {
            saw_e0 = rd(r::ARG) == 0x5a5;
            // Protect the whole 2 MiB leaf RO in one call; the next store faults.
            if !e::vspace_protect(vs, HUGE_VA, e::CAP_READ) { e::log(0x71F7); e::exit(1); }
            let _ = e::resume_task(tid);
            continue;
        }
        if ev == e::TF_EVENT_SYSCALL && nr == 0xE1 {
            saw_e1 = rd(r::ARG) == 0x3c3;
            let _ = e::task_kill(tid);
            break;
        }
        let _ = e::resume_task(tid);
    }
    let ok = saw_e0 && saw_e1 && protected;
    e::log(0x71F1 | ((ok as u64) << 16) | ((saw_e0 as u64) << 17) | ((saw_e1 as u64) << 18));
    if ok { e::exit(0) } else { e::exit(1) }
}

e::easy_entry!(main);
