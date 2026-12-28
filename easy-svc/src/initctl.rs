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
    fn ping_magic_is_init() {
        assert_eq!(PING_MAGIC, 0x494e_4954);
    }
}
