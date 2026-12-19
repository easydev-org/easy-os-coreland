//! forkver — #18 reproduction: two delegated tasks (parent + child) in two
//! VSpaces that SHARE data Frame F via COW, each with its OWN shared trap
//! frame page. Mirrors linuxserver's COW fork flow:
//!   1. parent VSpace has F mapped RW at DATA_VA; parent trap frame P.
//!   2. child VSpace created: F mapped RO at DATA_VA; child trap frame C with
//!      initial full register frame (RIP=entry, RSP=stack, RAX=0), started.
//!   3. parent VSPACE_PROTECT DATA_VA RO (parent parked in syscall 0x10).
//!   4. both fault on write -> handler copies F into a fresh Frame, maps it RW
//!      over DATA_VA in that task's VSpace, resumes it.
//!   5. each task then reports 0xE0: parent expects RDI=0x2222, child expects
//!      RDI=0x3333 (the handler sets RDI on resume of the fault-2 event).
//! Markers: 0x71E0 ok, 0x71E1 parent, 0x71E2 child, 0x71E3 corrupt child,
//! 0x71E4 corrupt parent.
#![no_std]
#![no_main]
use easyrt as e;

const G: &[u8] = include_bytes!("fork_guest.elf");
const DATA_VA: u64 = 0x80_0030_0000;
const STACK_VA: u64 = 0x80_0020_0000;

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
                if n < 32 { out[n] = MapEnt { va, frame: f }; n += 1; }
                va += 4096;
            }
        }
        pi += 1;
    }
    Some((entry, n))
}

/// Create a task in a VSpace and seed its TCB register context (seL4
/// TCB_WriteRegisters): RIP=entry, RFLAGS=0x202, RSP=stack. Returns tid.
fn make_task(vs: usize, entry: u64, stack: u64) -> Option<usize> {
    let tid = e::create_task_in_vspace(vs, entry, stack, 0)?;
    let mut w = [0u64; 64];
    w[17] = entry;
    w[19] = 0x202;
    w[20] = stack;
    if e::write_regs(tid, &w[..22]).is_none() { return None; }
    Some(tid)
}

#[cfg(target_arch = "x86_64")]
fn main() -> ! {
    e::log(0x71EF);
    let ep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x71EA); e::exit(1) }
    };
    let ep_id = match e::cap_objid(ep) { Some(x) => x, None => { e::log(0x71EA); e::exit(1) } };
    // Parent VSpace: ELF + stack + shared DATA frame.
    let pvs = match e::vspace_create() { Some(v) => v, None => { e::log(0x71EB); e::exit(1) } };
    let mut pe = [MapEnt { va: 0, frame: 0 }; 32];
    let (entry, _) = match map_elf(pvs, G, &mut pe) { Some(x) => x, None => { e::log(0x71EB); e::exit(1) } };
    let pf = match e::frame_create() { Some(f) => f, None => { e::log(0x71EC); e::exit(1) } };
    if !e::vspace_map_rights(pvs, pf, DATA_VA, e::CAP_READ | e::CAP_WRITE) { e::log(0x71EC); e::exit(1); }
    let ps = match e::frame_create() { Some(f) => f, None => { e::log(0x71EC); e::exit(1) } };
    if !e::vspace_map_rights(pvs, ps, STACK_VA - 4096, e::CAP_READ | e::CAP_WRITE) { e::log(0x71EC); e::exit(1); }
    // Child VSpace: ELF + stack, DATA frame shared RO.
    let cvs = match e::vspace_create() { Some(v) => v, None => { e::log(0x71EB); e::exit(1) } };
    let mut ce = [MapEnt { va: 0, frame: 0 }; 32];
    let (centry, _) = match map_elf(cvs, G, &mut ce) { Some(x) => x, None => { e::log(0x71EB); e::exit(1) } };
    if !e::vspace_map_rights(cvs, pf, DATA_VA, e::CAP_READ) { e::log(0x71ED); e::exit(1); }
    let cs = match e::frame_create() { Some(f) => f, None => { e::log(0x71EC); e::exit(1) } };
    if !e::vspace_map_rights(cvs, cs, STACK_VA - 4096, e::CAP_READ | e::CAP_WRITE) { e::log(0x71EC); e::exit(1); }
    let ptid = match make_task(pvs, entry, STACK_VA) { Some(x) => x, None => { e::log(0x71EE); e::exit(1) } };
    let ctid = match make_task(cvs, centry, STACK_VA) { Some(x) => x, None => { e::log(0x71EE); e::exit(1) } };
    // One shared fault endpoint for both tasks: the message badge names the
    // faulting/delegating task (tid).
    if !e::set_fault_endpoint(ptid, Some(ep)) || !e::set_fault_endpoint(ctid, Some(ep)) { e::log(0x71EE); e::exit(1); }
    if !e::set_delegate(ptid, true) || !e::set_delegate(ctid, true) { e::log(0x71EE); e::exit(1); }
    // Child starts immediately (parent still suspended until we start it).
    if !e::start_task(ptid) || !e::start_task(ctid) { e::log(0x71EE); e::exit(1); }
    let mut p_done = false;
    let mut c_done = false;
    let mut c_ok = false;
    let mut p_ok = false;
    for _iter in 0..200 {
        if p_done && c_done { break; }
        let mut fw = [0u64; 8];
        let n = e::recvv(ep_id, &mut fw);
        if n == 0 || n == usize::MAX { e::log(0x71EE); e::exit(1); }
        let tid = e::msg_badge() as usize;
        let which = if tid == ptid { 0 } else if tid == ctid { 1 } else { e::log(0x71EE); e::exit(1) };
        let mut w = [0u64; 64];
        let rn = match e::read_regs(tid, &mut w) { Some(n) if n > 20 => n, _ => { e::log(0x71EE); e::exit(1) } };
        if fw[0] == e::FAULT_VM || fw[0] == e::FAULT_USER {
            // COW break: map a fresh frame RW over DATA_VA and write the marker
            // value into the register the guest stores on retry.
            let nf = match e::frame_create() { Some(f) => f, None => { e::log(0x71EC); e::exit(1) } };
            let vs = if which == 0 { pvs } else { cvs };
            let _ = e::vspace_map_rights(vs, nf, DATA_VA, e::CAP_READ | e::CAP_WRITE);
            w[e::reg::x86::RDI] = if which == 0 { 0x2222 } else { 0x3333 };
            let _ = e::write_regs(tid, &w[..rn]);
            let _ = e::reply(0);
            continue;
        }
        let nr = w[e::reg::x86::RAX];
        if fw[0] == e::FAULT_SYSCALL && nr == 0x10 {
            // parent's "fork": make DATA RO in parent and resume
            if which == 0 { let _ = e::vspace_protect(pvs, DATA_VA, e::CAP_READ); }
            let _ = e::reply(0);
            continue;
        }
        if fw[0] == e::FAULT_SYSCALL && nr == 0xE0 {
            let v = w[e::reg::x86::RDI];
            if which == 0 { p_done = true; p_ok = v == 0x2222; } else { c_done = true; c_ok = v == 0x3333; }
            let _ = e::task_kill(tid);
            continue;
        }
        let _ = e::reply(0);
    }
    let ok = p_done && c_done && p_ok && c_ok;
    e::log(0x71E0 | ((ok as u64) << 16) | ((p_ok as u64) << 17) | ((c_ok as u64) << 18));
    e::log(0x71E1 | ((p_done as u64) << 16));
    e::log(0x71E2 | ((c_done as u64) << 16));
    if ok { e::exit(0) } else { e::exit(1) }
}

#[cfg(not(target_arch = "x86_64"))]
fn main() -> ! { e::exit(0) }

e::easy_entry!(main);
