//! `init` control endpoint protocol (`IF_INIT_CTL = 12`).
//!
//! The root task `init` exposes a single request endpoint of interface kind
//! `IF_INIT_CTL` to services that declare `interface kind_id = 12` (normally
//! only privileged zone managers): control-plane clients use it to query and
//! drive service lifecycle. It is pure mechanism (no policy): reconciliation,
//! quotas and zone layout stay in userland zone managers.
//!
//! Wire shape: the usual session request (Call with `label = op`,
//! `word0 = arg`) and a one-word `Reply` envelope (`Reply::ok(value)` /
//! `Reply::err(errno)`):
//!
//! ```text
//! OP_PING          (1): -> 0x494e4954 ("INIT")
//! OP_STAT          (2): -> (service_count & 0xffff) | (restarts << 16)
//! OP_SERVICE_INFO  (3): word0 = service index
//!                          -> (restart_count & 0xffff) | ((restart_policy & 0xff) << 24)
//! OP_RESTART       (4): word0 = service index -> restart the service (0)
//! OP_SERVICE_NAME  (5): word0 = service index
//!                          -> word0 = name length (0 when absent),
//!                             word1/word2 = first 16 name bytes LE
//!   OP_SPAWN         (6): word0 = flags (bit0: from manifest name, bit1: startup frame)
//!                            word1 = image length (image Frame mode)
//!                            word2 = name hash (manifest mode) | entry (0 = ELF e_entry)
//!                            word3 = priority (0 = 100)
//!                            word4 = sc_budget (0 = 100)
//!                            word5 = sc_period (0 = 100)
//!                            word6 = n_caps, word7.. = manifest cap words
//!                            extra cap0 = ELF image Frame (image Frame mode)
//!                            extra cap1 = startup strings Frame:
//!                              [u32 argv_len][u32 env_len][argv bytes][env bytes]
//!                          -> word0 = dynamic slot index (pid)
//!   OP_WAIT          (7): word0 = pid -> word0 = 0 running, 1 exited (reaped)
//!   OP_KILL          (8): word0 = pid -> 0 (reclaim + mark exited)
//!   OP_EXIT          (9): sent by a spawned child (badged IF_INIT_CTL) ->
//!                           marks the child exited (0)
//! ```
//!
//! `OP_SERVICE_NAME` therefore needs no capability transfer: service names are
//! bounded to 24 bytes by the manifest record layout.
//!
//! `OP_RESTART` destroys the target service's object arena and spawns a fresh
//! instance from the on-disk manifest image with `SVC_RESTART=<n>` appended to
//! its startup environment. The same path is used by init's fault supervisor
//! when a service faults and its manifest restart policy is `on_fault` or
//! `always`.

pub const OP_PING: u32 = 1;
pub const OP_STAT: u32 = 2;
pub const OP_SERVICE_INFO: u32 = 3;
pub const OP_RESTART: u32 = 4;
pub const OP_SERVICE_NAME: u32 = 5;
pub const OP_SPAWN: u32 = 6;
pub const OP_WAIT: u32 = 7;
pub const OP_KILL: u32 = 8;
pub const OP_EXIT: u32 = 9;
/// Issue an seL4 IRQHandler (x86: X86IRQIssueIRQHandlerIOAPIC, arm/riscv:
/// IRQIssueIRQHandlerTrigger) via the root task's non-derivable IRQControl
/// capability. word0 = irq, word1 = flags (arch payload), word2 = dest slot
/// hint; the issued IRQHandler capability is transferred back in the reply.
pub const OP_IRQ_ISSUE: u32 = 10;
/// Dynamic configuration: word0 = service index, word1 = restart policy
/// (`RESTART_*`), word2 = max restarts (0 = default). Returns 0.
pub const OP_SET_POLICY: u32 = 11;
/// Query service health: word0 = service index ->
/// `0` running, `1` exited/unhealthy, `2` stopped by policy.
pub const OP_HEALTH: u32 = 12;
/// Issue an x86 IOPort capability for [first_port, last_port] (root task
/// holds the IOPortControl cap); the issued cap is transferred back.
pub const OP_IOPORT_ISSUE: u32 = 13;
/// Dynamic capability grant (P0-dyn): word0 = service index, word1 = interface
/// kind (IF_*), word2 = destination slot in the child's CSpace (>= 40),
/// word3 = badge (0 = unbadged). Returns the granted slot.
pub const OP_GRANT_CAP: u32 = 14;
/// Dynamic capability revoke (P0-dyn): word0 = service index, word1 = slot in
/// the child's CSpace. Deletes the capability from the child's CNode -> 0.
pub const OP_REVOKE_CAP: u32 = 15;
/// Minimum dynamic capability slot in a child's CSpace (startup caps are
/// below this).
pub const DYN_CAP_MIN_SLOT: u64 = 40;
/// Dependency query (P0-dyn): word0 = service index -> word0 = number of
/// dependencies (0..8), word1..word4 = dependency indices (8 bytes each, LE).
pub const OP_DEPS: u32 = 16;
/// Maximum dependencies recorded per service (dependency graph).
pub const MAX_DEPS: usize = 8;
/// Runtime configuration overlay (nix-like `configuration.nix` applied live):
/// word0 = service index, word1 = flags (bit0 = restart the service now),
/// word2 = priority (0 = keep), word3 = sc_budget (0 = keep),
/// word4 = sc_period (0 = keep), word5 = restart policy (0..2, 0xff = keep),
/// extra cap 0 (optional) = startup-strings Frame
/// `[u32 argv_len][u32 env_len][argv bytes][env bytes]` (same format as
/// OP_SPAWN). The overlay is stored per service and used on the next
/// (re)spawn; with flag bit0 the service is restarted immediately (and its
/// dependents cascade). Returns 0.
pub const OP_APPLY_OVERRIDE: u32 = 17;
/// Clear the runtime override of a service (word0 = service index) -> 0.
pub const OP_CLEAR_OVERRIDE: u32 = 18;
/// Apply a whole new EASYSVM3 manifest at runtime (P0-manifest): word0 =
/// flags (`APPLY_MANIFEST_RESTART`), word1 = manifest byte length; extra cap
/// 0 = a Frame holding the EASYSVM3 bytes. init diffs the new service table
/// against the running one: added services are spawned (their ELF image is
/// reused from a running service with the same image hash), removed services
/// are killed and reclaimed, changed services are restarted (with their
/// dependents) when the restart flag is set; unchanged services keep running.
/// Returns the number of services in the new manifest, or errno.
pub const OP_APPLY_MANIFEST: u32 = 19;
/// Roll back to the previously applied manifest (same diff semantics) -> the
/// service count of the restored manifest, or errno.
pub const OP_ROLLBACK_MANIFEST: u32 = 20;
/// Current active manifest generation -> generation id (0 when none).
pub const OP_MANIFEST_GEN: u32 = 21;
/// Read the active manifest bytes (P0-manifest): extra cap 0 = a Frame of at
/// least the manifest size; init copies the active EASYSVM3 bytes into it and
/// returns the byte length.
pub const OP_MANIFEST_READ: u32 = 22;
/// Publish a provider endpoint at runtime (P0-2): word0 = interface kind
/// (IF_*), extra cap 0 = endpoint cap. The caller (e.g. linuxserver serving
/// IF_RECONFIG on a dedicated endpoint) hands init the endpoint so services
/// declared later (or restarted via OP_APPLY_MANIFEST/OP_RESTART) resolve it
/// through interface kind -> endpoint. Returns 1 on success.
pub const OP_PUBLISH_IF: u32 = 23;
/// Stage a patched next-generation manifest into the inactive A/B boot slot
/// so the *next* boot switches to it (NixOS `--boot`): word0 = flags;
/// extra cap 0 = Frame with the next-generation EASYSVM3 bytes. init stages
/// the active manifest with `PFLAG_SWITCH` set back into its own slot and the
/// candidate (generation > current) into the inactive slot. The commit point
/// is the boot-time switch in init (single CRC-protected current-sector
/// rewrite). Reply = staged generation, or errno.
pub const OP_MANIFEST_BOOT: u32 = 24;
/// `OP_APPLY_MANIFEST` flags: restart services whose configuration changed.
pub const APPLY_MANIFEST_RESTART: u64 = 1 << 0;
/// `OP_APPLY_OVERRIDE` flags.
pub const OVR_RESTART: u64 = 1 << 0;

/// Default restart budget before a service is marked unhealthy (stopped).
pub const DEFAULT_MAX_RESTARTS: u32 = 5;
/// `OP_SPAWN` flags.
pub const SPAWN_FROM_MANIFEST: u64 = 1 << 0;
pub const SPAWN_HAS_STARTUP: u64 = 1 << 1;
/// Single-cap spawn blob (issue #15): cap0 is one Frame holding
/// `[u64 magic "EASYSPN1"][u64 elf_len][elf bytes padded to 8][u32 argv_len]
/// [u32 env_len][argv bytes][env bytes]`. Works with seL4's single
/// receive-slot capability transfer (ELF image and startup strings together).
pub const SPAWN_BLOB: u64 = 1 << 2;
pub const SPAWN_BLOB_MAGIC: u64 = u64::from_le_bytes(*b"EASYSPN1");

/// Maximum capability words accepted by one `OP_SPAWN` request.
pub const SPAWN_MAX_CAPS: usize = 9;

/// FNV-1a 32-bit name hash (matches `easy_svc::name::name_hash`).
pub fn name_hash(name: &[u8]) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for &b in name {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Pack the 7 fixed `OP_SPAWN` header words plus capability words.
pub fn spawn_words(flags: u64, image_len: u64, name_hash_or_entry: u64,
                   priority: u64, budget: u64, period: u64, caps: &[u64]) -> [u64; 16] {
    let mut w = [0u64; 16];
    w[0] = flags;
    w[1] = image_len;
    w[2] = name_hash_or_entry;
    w[3] = priority;
    w[4] = budget;
    w[5] = period;
    let n = caps.len().min(SPAWN_MAX_CAPS);
    w[6] = n as u64;
    for i in 0..n { w[7 + i] = caps[i]; }
    w
}

/// Encode a spawn blob: ELF image + startup strings in one Frame.
/// Returns the number of bytes written, or 0 if `out` is too small.
pub fn encode_spawn_blob(out: &mut [u8], elf: &[u8], argv: &[u8], env: &[u8]) -> usize {
    let elf_pad = (elf.len() + 7) & !7;
    let need = 16 + elf_pad + 8 + argv.len() + env.len();
    if out.len() < need { return 0; }
    out[0..8].copy_from_slice(&SPAWN_BLOB_MAGIC.to_le_bytes());
    out[8..16].copy_from_slice(&(elf.len() as u64).to_le_bytes());
    out[16..16 + elf.len()].copy_from_slice(elf);
    for b in &mut out[16 + elf.len()..16 + elf_pad] { *b = 0; }
    let o = 16 + elf_pad;
    out[o..o + 4].copy_from_slice(&(argv.len() as u32).to_le_bytes());
    out[o + 4..o + 8].copy_from_slice(&(env.len() as u32).to_le_bytes());
    out[o + 8..o + 8 + argv.len()].copy_from_slice(argv);
    out[o + 8 + argv.len()..need].copy_from_slice(env);
    need
}

/// Decode a spawn blob: returns `(elf, argv, env)` slices.
pub fn decode_spawn_blob(buf: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    if buf.len() < 24 { return None; }
    if u64::from_le_bytes(buf[0..8].try_into().unwrap()) != SPAWN_BLOB_MAGIC { return None; }
    let elf_len = u64::from_le_bytes(buf[8..16].try_into().unwrap()) as usize;
    let elf_pad = (elf_len + 7) & !7;
    let o = 16usize.checked_add(elf_pad)?.checked_add(8)?;
    if o > buf.len() { return None; }
    let al = u32::from_le_bytes(buf[o - 8..o - 4].try_into().unwrap()) as usize;
    let el = u32::from_le_bytes(buf[o - 4..o].try_into().unwrap()) as usize;
    if o + al + el > buf.len() { return None; }
    Some((&buf[16..16 + elf_len], &buf[o..o + al], &buf[o + al..o + al + el]))
}

/// Decode the startup strings frame passed to `OP_SPAWN`:
/// `[u32 argv_len][u32 env_len][argv bytes][env bytes]`.
pub fn decode_startup_strings(frame: &[u8]) -> Option<(&[u8], &[u8])> {
    if frame.len() < 8 { return None; }
    let al = u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]) as usize;
    let el = u32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]]) as usize;
    if 8 + al + el > frame.len() { return None; }
    Some((&frame[8..8 + al], &frame[8 + al..8 + al + el]))
}

/// Encode the startup strings frame (inverse of [`decode_startup_strings`]).
pub fn encode_startup_strings(out: &mut [u8], argv: &[u8], env: &[u8]) -> usize {
    let need = 8 + argv.len() + env.len();
    if out.len() < need { return 0; }
    out[0..4].copy_from_slice(&(argv.len() as u32).to_le_bytes());
    out[4..8].copy_from_slice(&(env.len() as u32).to_le_bytes());
    out[8..8 + argv.len()].copy_from_slice(argv);
    out[8 + argv.len()..need].copy_from_slice(env);
    need
}

/// Reply value of `OP_PING` ("INIT" little-endian).
pub const PING_MAGIC: u64 = 0x494e_4954;

/// Pack `OP_STAT`: service count (low 16 bits) + total restarts (high bits).
#[inline]
pub const fn pack_stat(services: u64, restarts: u64) -> u64 {
    (services & 0xffff) | ((restarts & 0xffff_ffff) << 16)
}
#[inline]
pub const fn unpack_stat_services(v: u64) -> u64 { v & 0xffff }
#[inline]
pub const fn unpack_stat_restarts(v: u64) -> u64 { v >> 16 }

/// Pack `OP_SERVICE_INFO`: restart count (low 16 bits) + policy (bits 24..32).
#[inline]
pub const fn pack_service_info(restarts: u64, policy: u8) -> u64 {
    (restarts & 0xffff) | ((policy as u64) << 24)
}
#[inline]
pub const fn unpack_service_restarts(v: u64) -> u64 { v & 0xffff }
#[inline]
pub const fn unpack_service_policy(v: u64) -> u8 { ((v >> 24) & 0xff) as u8 }

/// Environment variable name prefix carrying the restart generation added by
/// init on respawn (`SVC_RESTART=<n>`).
pub const RESTART_ENV_KEY: &[u8] = b"SVC_RESTART=";

// ---- Fault-message layout (seL4_Fault_tag, MCS) ---------------------------
//
// A faulting service's fault endpoint delivers a message whose MessageInfo
// label is the seL4_FaultType tag. init's supervisor only needs to tell
// "fault happened" (any non-zero tag) from a normal message; the tag values
// mirror `abi/src/abi_consts.rs`.
pub const SE_FAULT_NULL: u64 = 0;
pub const SE_FAULT_CAP: u64 = 1;
pub const SE_FAULT_UNKNOWN_SYSCALL: u64 = 2;
pub const SE_FAULT_USER_EXCEPTION: u64 = 3;
pub const SE_FAULT_TIMEOUT: u64 = 5;
pub const SE_FAULT_VM: u64 = 6;

/// True when a message label is a seL4 fault tag.
#[inline]
pub const fn is_fault_label(label: u64) -> bool {
    label != SE_FAULT_NULL && label <= 0x40
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_roundtrip() {
        let v = pack_stat(11, 3);
        assert_eq!(unpack_stat_services(v), 11);
        assert_eq!(unpack_stat_restarts(v), 3);
    }

    #[test]
    fn service_info_roundtrip() {
        let v = pack_service_info(2, crate::service::RESTART_ALWAYS);
        assert_eq!(unpack_service_restarts(v), 2);
        assert_eq!(unpack_service_policy(v), crate::service::RESTART_ALWAYS);
    }

    #[test]
    fn set_policy_and_health_opcodes() {
        assert_eq!(OP_SET_POLICY, 11);
        assert_eq!(OP_HEALTH, 12);
        assert_eq!(OP_IOPORT_ISSUE, 13);
        assert_eq!(OP_GRANT_CAP, 14);
        assert_eq!(OP_REVOKE_CAP, 15);
        assert_eq!(DYN_CAP_MIN_SLOT, 40);
        assert_eq!(OP_DEPS, 16);
        assert_eq!(MAX_DEPS, 8);
        assert_eq!(OP_APPLY_OVERRIDE, 17);
        assert_eq!(OP_CLEAR_OVERRIDE, 18);
        assert_eq!(OVR_RESTART, 1);
        assert_eq!(OP_APPLY_MANIFEST, 19);
        assert_eq!(OP_ROLLBACK_MANIFEST, 20);
        assert_eq!(OP_MANIFEST_GEN, 21);
        assert_eq!(OP_MANIFEST_READ, 22);
        assert_eq!(OP_PUBLISH_IF, 23);
        assert_eq!(OP_MANIFEST_BOOT, 24);
        assert_eq!(APPLY_MANIFEST_RESTART, 1);
        assert_eq!(DEFAULT_MAX_RESTARTS, 5);
    }

    #[test]
    fn ping_magic_is_init() {
        assert_eq!(PING_MAGIC, 0x494e_4954);
    }

    #[test]
    fn spawn_words_and_startup_roundtrip() {
        let caps = [crate::service::CAP_OWN_EP, crate::service::CAP_OWN_REPLY,
                    crate::service::CAP_IF_KIND | 12];
        let w = spawn_words(SPAWN_FROM_MANIFEST | SPAWN_HAS_STARTUP, 4096, 0x1234, 120, 200, 1000, &caps);
        assert_eq!(w[0], SPAWN_FROM_MANIFEST | SPAWN_HAS_STARTUP);
        assert_eq!(w[1], 4096);
        assert_eq!(w[2], 0x1234);
        assert_eq!(w[3], 120);
        assert_eq!(w[4], 200);
        assert_eq!(w[5], 1000);
        assert_eq!(w[6], 3);
        assert_eq!(&w[7..10], &caps);
        assert_eq!(name_hash(b"timer"), crate::name::name_hash(b"timer"));
        let mut buf = [0u8; 64];
        let n = encode_startup_strings(&mut buf, b"child\0--x\0", b"DYN=1\0");
        assert_eq!(n, 8 + 10 + 6);
        let (a, e) = decode_startup_strings(&buf[..n]).unwrap();
        assert_eq!(a, b"child\0--x\0");
        assert_eq!(e, b"DYN=1\0");
        assert!(decode_startup_strings(&buf[..4]).is_none());
        // Single-cap spawn blob carries ELF + argv + env together (issue #15).
        let mut blob = [0u8; 128];
        let elf = b"\x7fELFxyz";
        let n = encode_spawn_blob(&mut blob, elf, b"child\0--x\0", b"DYN=1\0");
        assert!(n > 0);
        let (e, a, v) = decode_spawn_blob(&blob[..n]).unwrap();
        assert_eq!(e, elf);
        assert_eq!(a, b"child\0--x\0");
        assert_eq!(v, b"DYN=1\0");
        assert!(decode_spawn_blob(&blob[..8]).is_none());
    }
}
