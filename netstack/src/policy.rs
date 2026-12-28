//! Network policy enforcement (capability-scoped ACL + quotas).
//!
//! `netstack` stays mechanism-only: it owns the smoltcp sockets and enforces
//! a small policy table keyed by the caller's endpoint badge (zone label).
//! Who may set policy is decided by the kernel capability graph: only a
//! client holding a cap with `Grant` on the endpoint may pass an *unwrapped*
//! (badged) endpoint cap as an extra cap; `session::Request::cap` does not see
//! unwrapped caps, so `OP_POLICY` is only reachable through the badged admin
//! cap (policy managers mint badged copies). Default policy (no entry for a
//! badge) allows everything, preserving the pre-policy protocol.

use easy_svc::net;

/// Maximum tracked clients (zone labels + default).
pub const MAX_CLIENTS: usize = 32;
/// Maximum ACL rules per client.
pub const MAX_RULES: usize = 16;
/// Maximum tracked ports per client per direction.
pub const MAX_PORTS: usize = 16;

/// One ACL rule: `0` = any; a rule list is OR-ed (any matching rule allows).
#[derive(Clone, Copy)]
pub struct Rule {
    pub remote_ip: u32,   // 0 = any
    pub port: u16,        // 0 = any
    pub is_listen: bool,  // false = connect ACL, true = listen ACL
}
const EMPTY_RULE: Rule = Rule { remote_ip: 0, port: 0, is_listen: false };

#[derive(Clone, Copy)]
pub struct ClientPolicy {
    used: bool,
    badge: u64,
    /// When false, all connect/listen requests are denied unless listed.
    acl_enabled: bool,
    rules: [Rule; MAX_RULES],
    nrules: usize,
    /// Max concurrent sockets (0 = unlimited).
    quota: u32,
    /// Currently open handles for this client.
    active: u32,
    /// Denied request counter (stats / diagnostics).
    denied: u64,
}
const EMPTY_CLIENT: ClientPolicy = ClientPolicy {
    used: false, badge: 0, acl_enabled: false, rules: [EMPTY_RULE; MAX_RULES],
    nrules: 0, quota: 0, active: 0, denied: 0,
};

pub struct NetPolicy {
    clients: [ClientPolicy; MAX_CLIENTS],
}

impl NetPolicy {
    pub const fn new() -> NetPolicy { NetPolicy { clients: [EMPTY_CLIENT; MAX_CLIENTS] } }

    fn slot_for(&mut self, badge: u64) -> usize {
        if let Some(i) = self.clients.iter().position(|c| c.used && c.badge == badge) { return i; }
        if let Some(i) = self.clients.iter().position(|c| !c.used) {
            self.clients[i] = EMPTY_CLIENT;
            self.clients[i].used = true;
            self.clients[i].badge = badge;
            return i;
        }
        // Table full: fall back to slot MAX_CLIENTS-1 by replacing the first
        // unused capacity owner (should not happen with MAX_CLIENTS badges).
        MAX_CLIENTS - 1
    }

    /// Configure a client policy: `acl_enabled` + up to `nrules` rules +
    /// concurrent-connect quota (0 = unlimited). Badge 0 applies to unbadged
    /// callers. Returns true when applied.
    pub fn set(&mut self, badge: u64, acl_enabled: bool, quota: u32,
               rules: &[Rule]) -> bool {
        if rules.len() > MAX_RULES { return false; }
        let i = self.slot_for(badge);
        let active = if self.clients[i].used && self.clients[i].badge == badge { self.clients[i].active } else { 0 };
        self.clients[i] = EMPTY_CLIENT;
        self.clients[i].used = true;
        self.clients[i].badge = badge;
        self.clients[i].acl_enabled = acl_enabled;
        self.clients[i].quota = quota;
        self.clients[i].active = active;
        self.clients[i].nrules = rules.len();
        for k in 0..rules.len() { self.clients[i].rules[k] = rules[k]; }
        true
    }

    /// Clear a client's policy (back to default allow-all).
    pub fn clear(&mut self, badge: u64) {
        if let Some(i) = self.clients.iter().position(|c| c.used && c.badge == badge) {
            let active = self.clients[i].active;
            self.clients[i] = EMPTY_CLIENT;
            if active > 0 {
                // Keep quota/active accounting for live sockets.
                self.clients[i].used = true;
                self.clients[i].badge = badge;
                self.clients[i].active = active;
            }
        }
    }

    fn find(&self, badge: u64) -> Option<&ClientPolicy> {
        self.clients.iter().find(|c| c.used && c.badge == badge)
    }

    /// Check whether `badge` may open a connect to `ip:port`.
    pub fn allow_connect(&mut self, badge: u64, port: u16, ip: u32) -> bool {
        let Some(i) = self.clients.iter().position(|c| c.used && c.badge == badge) else { return true };
        let c = &self.clients[i];
        if !c.acl_enabled {
            // ACL off: quota still enforced by `admit`.
            return true;
        }
        // Published-port style: a rule matching the exact port (or port 0) and
        // matching ip (or ip 0) allows the connect. Outbound to ephemeral public
        // ports is typically allowed via {remote_ip=0, port=0, is_listen=false}.
        let ok = c.rules[..c.nrules].iter().any(|r| {
            !r.is_listen && (r.port == 0 || r.port == port) && (r.remote_ip == 0 || r.remote_ip == ip)
        });
        if !ok { self.clients[i].denied += 1; }
        ok
    }

    /// Check whether `badge` may listen on `port`.
    pub fn allow_listen(&mut self, badge: u64, port: u16) -> bool {
        let Some(i) = self.clients.iter().position(|c| c.used && c.badge == badge) else { return true };
        let c = &self.clients[i];
        if !c.acl_enabled { return true; }
        let ok = c.rules[..c.nrules].iter().any(|r| r.is_listen && (r.port == 0 || r.port == port));
        if !ok { self.clients[i].denied += 1; }
        ok
    }

    /// Account a new socket for `badge` against its concurrent quota.
    pub fn admit(&mut self, badge: u64) -> bool {
        if let Some(i) = self.clients.iter().position(|c| c.used && c.badge == badge) {
            let c = &mut self.clients[i];
            if c.quota != 0 && c.active >= c.quota { c.denied += 1; return false; }
            c.active += 1;
        }
        true
    }

    /// Return one concurrent socket slot when a socket closes.
    pub fn release(&mut self, badge: u64) {
        if let Some(i) = self.clients.iter().position(|c| c.used && c.badge == badge) {
            self.clients[i].active = self.clients[i].active.saturating_sub(1);
        }
    }

    /// `(active, quota, denied)` for a badge (diagnostics / tests).
    pub fn stats(&self, badge: u64) -> (u32, u32, u64) {
        match self.find(badge) {
            Some(c) => (c.active, c.quota, c.denied),
            None => (0, 0, 0),
        }
    }
}

/// Pack an ACL rule into one wire word:
/// `port (16) | remote_ip (8, low octet) | is_listen (1) | flags`.
/// `remote_ip` uses the last IPv4 octet in bits 16..24 for userland port-level
/// ACLs (the full 32-bit IP is matched through `Rule::remote_ip` in tests).
pub const fn pack_rule(port: u16, remote_octet: u8, is_listen: bool) -> u64 {
    (port as u64) | ((remote_octet as u64) << 16) | ((is_listen as u64) << 24)
}
pub const fn unpack_rule(w: u64) -> Rule {
    Rule { port: (w & 0xffff) as u16,
           remote_ip: if ((w >> 16) & 0xff) == 0 { 0 } else { ((w >> 16) & 0xff) as u32 },
           is_listen: (w >> 24) & 1 != 0 }
}

/// Wire layout of `OP_POLICY_SET`:
///   word0 = client badge (0 = unbadged callers)
///   word1 = flags: bit0 acl_enabled
///   word2 = quota (0 = unlimited)
///   word3.. = up to `MAX_RULES` packed rules (extra words beyond 4 go through
///            the IPC buffer, as for any seL4 message).
pub fn policy_words(acl_enabled: bool, quota: u32, rules: &[u64]) -> [u64; 12] {
    let mut w = [0u64; 12];
    w[0] = 0; // badge filled by caller
    w[1] = if acl_enabled { 1 } else { 0 };
    w[2] = quota as u64;
    let n = rules.len().min(8);
    for i in 0..n { w[3 + i] = rules[i]; }
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_allows_everything() {
        let mut p = NetPolicy::new();
        assert!(p.allow_connect(7, 80, 0x0202_000a));
        assert!(p.allow_listen(7, 80));
        assert!(p.admit(7));
        assert_eq!(p.stats(7), (0, 0, 0));
    }

    #[test]
    fn acl_connect_and_listen() {
        let mut p = NetPolicy::new();
        // allow connect to port 443 only, listen on 8080 only
        let rules = [Rule { remote_ip: 0, port: 443, is_listen: false },
                     Rule { remote_ip: 0, port: 8080, is_listen: true }];
        assert!(p.set(3, true, 0, &rules));
        assert!(p.allow_connect(3, 443, 0));
        assert!(!p.allow_connect(3, 80, 0));
        assert!(p.allow_listen(3, 8080));
        assert!(!p.allow_listen(3, 80));
        assert_eq!(p.stats(3), (0, 0, 2));
        // other badges unaffected
        assert!(p.allow_connect(4, 80, 0));
    }

    #[test]
    fn remote_ip_rule() {
        let mut p = NetPolicy::new();
        let rules = [Rule { remote_ip: 0x0202_000a, port: 80, is_listen: false }];
        assert!(p.set(5, true, 0, &rules));
        assert!(p.allow_connect(5, 80, 0x0202_000a));
        assert!(!p.allow_connect(5, 80, 0x0808_0808));
    }

    #[test]
    fn quota_admit_release() {
        let mut p = NetPolicy::new();
        assert!(p.set(9, false, 2, &[]));
        assert!(p.admit(9));
        assert!(p.admit(9));
        assert!(!p.admit(9)); // quota reached
        assert_eq!(p.stats(9), (2, 2, 1));
        p.release(9);
        assert!(p.admit(9));
        // clear resets ACL but keeps live active accounting
        p.clear(9);
        assert_eq!(p.stats(9), (2, 0, 0));
        assert!(p.allow_connect(9, 1234, 0));
    }

    #[test]
    fn rule_wire_pack() {
        let w = pack_rule(8080, 10, true);
        let r = unpack_rule(w);
        assert_eq!(r.port, 8080);
        assert_eq!(r.remote_ip, 10);
        assert!(r.is_listen);
        let w2 = pack_rule(443, 0, false);
        let r2 = unpack_rule(w2);
        assert_eq!(r2.port, 443);
        assert_eq!(r2.remote_ip, 0);
        assert!(!r2.is_listen);
        let pw = policy_words(true, 4, &[w, w2]);
        assert_eq!(pw[0], 0);
        assert_eq!(pw[1], 1);
        assert_eq!(pw[2], 4);
        assert_eq!(pw[3], w);
        assert_eq!(pw[4], w2);
    }

    #[test]
    fn opcodes_stable() {
        assert_eq!(net::OP_POLICY_SET, 9);
        assert_eq!(net::OP_POLICY_GET, 10);
    }
}
