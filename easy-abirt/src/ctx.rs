//! Guest register-context conversions for the x86_64 seL4 ABI.
//!
//! Three orders are involved:
//!   * `OLD`  — the trap-frame word order (r15..rax, vector, err, rip, cs,
//!     rflags, rsp, ss) used by the server's own `Proc` register snapshot;
//!   * `LOGICAL` — seL4 `TCB_ReadRegisters`/`WriteRegisters` user context
//!     (FaultIP, RSP, FLAGS, RAX, RBX, RCX, RDX, RSI, RDI, RBP, R8..R15);
//!   * `SYSCALL_MSG_CTX` — the 18-word seL4 UnknownSyscall fault message
//!     layout (RAX..R15, FaultIP, SP, FLAGS) used by the P0-1 syscall
//!     delegation path (`TCB_FLAG_SYSCALL_DELEGATE`).

#[cfg(target_arch = "x86_64")]
pub fn old_to_logical(old: &[u64]) -> [u64; 18] {
    let g = |i: usize| if i < old.len() { old[i] } else { 0 };
    [g(17), g(20), g(19), g(14), g(13), g(12), g(11), g(10), g(9), g(8),
     g(7), g(6), g(5), g(4), g(3), g(2), g(1), g(0)]
}

#[cfg(target_arch = "x86_64")]
pub fn logical_to_old(l: &[u64]) -> [u64; 22] {
    let mut o = [0u64; 22];
    let g = |i: usize| if i < l.len() { l[i] } else { 0 };
    o[17] = g(0); o[20] = g(1); o[19] = g(2); o[14] = g(3); o[13] = g(4);
    o[12] = g(5); o[11] = g(6); o[10] = g(7); o[9] = g(8); o[8] = g(9);
    o[7] = g(10); o[6] = g(11); o[5] = g(12); o[4] = g(13); o[3] = g(14);
    o[2] = g(15); o[1] = g(16); o[0] = g(17);
    o[18] = 0x23; o[21] = 0x1b;
    o
}

/// Build the tran-frame order from a delegated syscall's SYSCALL_MSG_CTX
/// context (no TCB_ReadRegisters). Linux `syscall` leaves RCX = return RIP
/// and R11 = RFLAGS, so those are zero (the SysV ABI caller-saved; the
/// kernel entry stores 0).
#[cfg(target_arch = "x86_64")]
pub fn sysctx_to_old(fr: &[u64; 18]) -> [u64; 22] {
    let mut o = [0u64; 22];
    let g = |i: usize| if i < fr.len() { fr[i] } else { 0 };
    o[14] = g(0); o[13] = g(1); o[12] = 0; o[11] = g(3);
    o[10] = g(4); o[9] = g(5); o[8] = g(6); o[7] = g(7);
    o[6] = g(8); o[5] = g(9); o[4] = 0; o[3] = g(11);
    o[2] = g(12); o[1] = g(13); o[0] = g(14);
    o[17] = g(15); o[20] = g(16); o[19] = g(17);
    o[18] = 0x23; o[21] = 0x1b;
    o
}

/// Build the SYSCALL_MSG_CTX 18-word reply payload from the old trap order.
#[cfg(target_arch = "x86_64")]
pub fn old_to_sysctx(old: &[u64], w: &mut [u64; 18]) {
    let g = |i: usize| if i < old.len() { old[i] } else { 0 };
    w[0] = g(14); w[1] = g(13); w[2] = g(12); w[3] = g(11);
    w[4] = g(10); w[5] = g(9); w[6] = g(8); w[7] = g(7);
    w[8] = g(6); w[9] = g(5); w[10] = g(4); w[11] = g(3);
    w[12] = g(2); w[13] = g(1); w[14] = g(0);
    w[15] = g(17); w[16] = g(20); w[17] = g(19);
}
