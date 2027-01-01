//! `IF_RECONFIG` protocol (shared configuration evaluator → zone managers).
//!
//! One shared evaluator (the `reconfigured` service, running inside a
//! linuxserver instance) evaluates the host/zone configuration and publishes a
//! *desired service plan* per zone. Each zone's `zoned` manager is the
//! activator: it calls the evaluator and reconciles its own zone's dynamic
//! instances (spawn missing, kill extras, bump the zone generation) through
//! its existing `IF_INIT_CTL` delegation, so `IF_INIT_CTL` is never handed to
//! the evaluator (P0-2 multi-zone shared evaluator).
//!
//! Wire protocol (word messages on the `IF_RECONFIG` endpoint, badge 0):
//!   OP_PING      (1): -> protocol magic [`PING_MAGIC`]
//!   OP_PLAN_COUNT(2): word0 = zone id -> number of desired service instances
//!   OP_PLAN_ITEM (3): word0 = zone id, word1 = index -> service name hash
//!                     (u32, `easy_svc::name::name_hash`) or errno ENOENT
//!   OP_GEN       (4): -> evaluator configuration generation.
//!
//! The plan lists one entry per desired instance (two equal hashes = two
//! replicas). With no evaluator attached a `zoned` manager can fall back to a
//! static per-zone plan from its `ZONE_RECONFIG_PLAN` startup env, parsed by
//! [`parse_static_plan`] (same `idx=a,b|c=d` shape used by the zone plan).

use crate::errno;

pub const IF_RECONFIG: u16 = 27;

pub const OP_PING: u32 = 1;
pub const OP_PLAN_COUNT: u32 = 2;
pub const OP_PLAN_ITEM: u32 = 3;
pub const OP_GEN: u32 = 4;

pub const PING_MAGIC: u64 = 0x5243_4647; // "RCFG"

/// Maximum desired instances per zone (matches `zone::MAX_DYN`).
pub const MAX_PLAN: usize = 16;

/// Static per-zone plan from a `ZONE_RECONFIG_PLAN` env value:
/// `idx=svc,svc|idx=svc`. Returns the desired plan for `zone` (name hashes,
/// one per desired instance), or 0 entries when none is declared.
pub fn parse_static_plan(buf: &[u8], zone: u8, out: &mut [u32]) -> usize {
    let mut n = 0usize;
    for rec in buf.split(|&c| c == b'|') {
        if rec.is_empty() { continue; }
        let Some(eq) = rec.iter().position(|&c| c == b'=') else { continue };
        let key = &rec[..eq];
        let mut idx: u32 = 0;
        let mut any = false;
        for &c in key {
            if c.is_ascii_digit() { idx = idx * 10 + (c - b'0') as u32; any = true; }
        }
        if !any || idx != zone as u32 { continue; }
        for svc in rec[eq + 1..].split(|&c| c == b',') {
            // Trailing NUL padding (fixed-size env buffer) is not part of the
            // name: trim it before hashing.
            let mut len = svc.len();
            while len > 0 && svc[len - 1] == 0 { len -= 1; }
            let svc = &svc[..len];
            if svc.is_empty() || n >= out.len() { continue; }
            out[n] = crate::name::name_hash(svc);
            n += 1;
        }
    }
    n
}

/// Standard error for a missing plan entry.
pub const ENOENT: u32 = errno::ENOENT;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_plan_parses_per_zone() {
        let buf = b"0=timerd,timerd,netd|7=timerd";
        let mut out = [0u32; MAX_PLAN];
        let n = parse_static_plan(buf, 0, &mut out);
        assert_eq!(n, 3);
        assert_eq!(out[0], crate::name::name_hash(b"timerd"));
        assert_eq!(out[1], out[0]);
        assert_eq!(out[2], crate::name::name_hash(b"netd"));
        let mut out2 = [0u32; MAX_PLAN];
        assert_eq!(parse_static_plan(buf, 7, &mut out2), 1);
        assert_eq!(out2[0], crate::name::name_hash(b"timerd"));
        assert_eq!(parse_static_plan(buf, 3, &mut out2), 0);
        // 3=timerd (no trailing pipe) and a NUL-padded fixed buffer -> one
        // entry for zone 3 with the exact name hash.
        let mut out3 = [0u32; MAX_PLAN];
        let n3 = parse_static_plan(b"3=timerd", 3, &mut out3);
        assert_eq!(n3, 1);
        assert_eq!(out3[0], crate::name::name_hash(b"timerd"));
        let mut padded = [0u8; 64];
        padded[..12].copy_from_slice(b"3=timerd|7=x");
        let mut out4 = [0u32; MAX_PLAN];
        assert_eq!(parse_static_plan(&padded, 3, &mut out4), 1);
        assert_eq!(out4[0], crate::name::name_hash(b"timerd"));

        // Empty / malformed input yields no entries.
        assert_eq!(parse_static_plan(b"", 0, &mut out2), 0);
        assert_eq!(parse_static_plan(b"garbage", 0, &mut out2), 0);
    }

    #[test]
    fn protocol_constants() {
        assert_eq!(IF_RECONFIG, 27);
        assert_eq!(OP_PING, 1);
        assert_eq!(OP_PLAN_COUNT, 2);
        assert_eq!(OP_PLAN_ITEM, 3);
        assert_eq!(OP_GEN, 4);
        assert_eq!(PING_MAGIC, 0x5243_4647);
    }
}
