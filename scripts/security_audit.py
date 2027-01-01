#!/usr/bin/env python3
"""security_audit — least-privilege capability audit for an EASYSVM3 manifest (P3-3).

Checks the decoded boot manifest (via capview.parse) against a small policy
derived from the coreland capability model:

  1. every service holds at most one own_ep + own_reply;
  2. raw CNode slots (untyped `raw_slot` caps) are never granted to services;
  3. IRQControl / IOSpace / DMA-untyped / device-untyped caps are only granted
     to the mechanism services that own the corresponding broker:
       IRQControl   -> platformd
       IOSpace      -> platformd
       DMA untyped  -> drivers / platformd (virtio-*, stored, netd, displayd, ...)
       device untyped -> drivers / platformd / init-granted mechanism services
  4. every interface requirement resolves to a provider (root task provides
     IF_INIT_CTL);
  5. no service has both `CAP_IF_OPTIONAL` and a missing required interface;
  6. services with an `interface` cap to IF_INIT_CTL are flagged for review
     (control-plane privilege) and must be in the expected set (zoned,
     dynprobe, resilience, ... probes).

Exit 0 with AUDIT_PASS, 1 with AUDIT_FAIL listing every finding.
Usage: security_audit.py MANIFEST.bin [--json]
"""
import json, os, sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import capview  # noqa: E402

# Mechanism services allowed to hold privileged caps.
IRQ_CONTROL_ALLOWED = {"platformd"}
IOSPACE_ALLOWED = {"platformd"}
DMA_ALLOWED = {"platformd", "stored", "virtio-netd", "netd", "virtio-gpud", "displayd",
               "virtio-inputd", "virtio-blkd", "virtio-rngd", "virtio-balloond", "vmmd"}
INIT_CTL_ALLOWED = {"platformd", "zoned", "dynprobe", "resilience", "zoneprobe", "zonepolicyprobe",
                    "capcheck", "vmmprobe", "vfsprobe", "memcheck", "safecheck", "bigsvc",
                    "bigpool", "dynchild", "archprobe", "unixprobe", "linuxserver"}

def audit(m):
    findings = []
    for s in m["services"]:
        name = s["name"]
        kinds = [c["kind"] for c in s["caps"]]
        if kinds.count("own_ep") > 1: findings.append(f"{name}: multiple own_ep caps")
        if kinds.count("own_reply") > 1: findings.append(f"{name}: multiple own_reply caps")
        for c in s["caps"]:
            k = c["kind"]
            if k == "raw_slot":
                findings.append(f"{name}: raw CNode slot {c['slot']} granted (least privilege violation)")
            elif k == "irq_control" and name not in IRQ_CONTROL_ALLOWED:
                findings.append(f"{name}: IRQControl cap granted (only platformd brokers IRQs)")
            elif k == "io_space" and name not in IOSPACE_ALLOWED:
                findings.append(f"{name}: IOSpace cap granted (only platformd brokers DMA domains)")
            elif k == "dma_untyped" and name not in DMA_ALLOWED:
                findings.append(f"{name}: DMA untyped granted to a non-driver service")
            elif k == "device_untyped" and name not in DMA_ALLOWED and name != "platformd":
                findings.append(f"{name}: device untyped {c['base']} granted to a non-driver service")
            elif k == "interface":
                if not c.get("provided_by") and not c.get("optional"):
                    findings.append(f"{name}: requires {c['name']} but no provider")
                if c["id"] == 12 and name not in INIT_CTL_ALLOWED:
                    findings.append(f"{name}: holds IF_INIT_CTL (control-plane privilege) but is not an expected controller/probe")
            elif k in ("alloc_frame", "untyped"):
                bits = c.get("bits", 0)
                if bits > 28:
                    findings.append(f"{name}: untyped of {bits} bits is unusually large (review quota)")
    return findings

def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    if not args:
        print(__doc__); sys.exit(2)
    m = capview.parse(args[0])
    findings = audit(m)
    if "--json" in sys.argv:
        print(json.dumps({"services": m["count"], "findings": findings}, indent=2))
    else:
        for f in findings:
            print("security_audit:", f)
        if findings:
            print(f"security_audit: {len(findings)} finding(s) across {m['count']} services")
            print("AUDIT_FAIL")
            sys.exit(1)
        print(f"security_audit: {m['count']} services, no least-privilege findings")
        print("AUDIT_PASS")

if __name__ == "__main__":
    main()
