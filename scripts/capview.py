#!/usr/bin/env python3
"""capview — inspect an EASYSVM3 boot manifest (P3-1 toolchain).

Usage:
    capview.py MANIFEST.bin [--json] [--check]

Prints, for each service: name, version, priority, restart policy, sc budget/
period, image length/hash, provides interfaces, and the decoded capability
requirements (own endpoint/reply, interface kinds with their provider, device
untyped bases, virtio device ids, frame/untyped sizes). The EASYSVM3 record
layout is defined in easy-svc/src/lib.rs (RECORD_BYTES_V3 = 128, header 32).
"""
import json, struct, sys

CAP_OWN_EP = 1 << 60
CAP_OWN_REPLY = 1 << 59
CAP_IF_KIND = 1 << 61
CAP_IF_OPTIONAL = 1 << 51
CAP_ALLOC_FRAME = 1 << 62
CAP_UNTYPED = 1 << 55
CAP_IRQ_CONTROL = 1 << 54
CAP_IO_SPACE = 1 << 53
CAP_DMA_UNTYPED = 1 << 52
CAP_DEV_BASE = 1 << 57
CAP_DEV_BASE_MASK = (1 << 52) - 1
CAP_DEV_VIRTIO = 1 << 56
CAP_DEV_VIRTIO_ID_MASK = 0xff
CAP_DEV_VIRTIO_BASE_MASK = (1 << 48) - 1

IF_NAMES = {
    1: "IF_FS_OPEN", 2: "IF_FS_OPEN", 4: "IF_NET_REQ", 5: "IF_CONSOLE",
    6: "IF_TIMER", 7: "IF_NAME", 9: "IF_INPUT", 10: "IF_RNG", 12: "IF_INIT_CTL",
    13: "IF_ZONE_CTL", 14: "IF_DISPLAY_MGR", 15: "IF_STORE", 18: "IF_NET_DEV",
    20: "IF_VIRTIO_GPU", 22: "IF_PLATFORM", 23: "IF_ZONE_ADMIN_CTL",
    24: "IF_VMM", 26: "IF_COMPOSITOR",
}

def decode_cap(w):
    if w & CAP_OWN_EP: return {"kind": "own_ep"}
    if w & CAP_OWN_REPLY: return {"kind": "own_reply"}
    if w & CAP_IF_KIND:
        k = w & 0xffff
        d = {"kind": "interface", "id": k, "name": IF_NAMES.get(k, f"IF_{k}")}
        if w & CAP_IF_OPTIONAL: d["optional"] = True
        return d
    if w & CAP_ALLOC_FRAME: return {"kind": "alloc_frame", "bits": w & 0xffff}
    if w & CAP_DEV_VIRTIO:
        return {"kind": "virtio_device", "device_id": (w >> 48) & CAP_DEV_VIRTIO_ID_MASK,
                "base": hex(w & CAP_DEV_VIRTIO_BASE_MASK)}
    if w & CAP_DEV_BASE: return {"kind": "device_untyped", "base": hex(w & CAP_DEV_BASE_MASK)}
    if w & CAP_IRQ_CONTROL: return {"kind": "irq_control"}
    if w & CAP_IO_SPACE: return {"kind": "io_space"}
    if w & CAP_DMA_UNTYPED: return {"kind": "dma_untyped", "bits": w & 0xff}
    if w & CAP_UNTYPED: return {"kind": "untyped", "bits": w & 0xff}
    return {"kind": "raw_slot", "slot": w}

def read_cstr(buf, off, n):
    return buf[off:off + n].decode("utf-8", "replace")

def parse(path):
    buf = open(path, "rb").read()
    if len(buf) < 32 or buf[0:8] != b"EASYSVM3":
        raise SystemExit(f"capview: {path}: not an EASYSVM3 manifest")
    count = struct.unpack_from("<Q", buf, 8)[0]
    gen = struct.unpack_from("<Q", buf, 16)[0]
    flags = struct.unpack_from("<I", buf, 24)[0]
    services = []
    providers = {}
    for i in range(count):
        b = 32 + i * 128
        if b + 128 > len(buf):
            raise SystemExit(f"capview: truncated record {i}")
        (name_off, name_len, rflags, argc, entry, img_off, img_len, argv_off,
         cap_off, cap_n, provides, ver_off, ver_len, deps_off, deps_len) = struct.unpack_from("<IIIIQIIIIIIIIII", buf, b)
        sc_budget, sc_period, priority, restart, image_hash, env_off, env_len, image_len, rootfs_hash, rootfs_len = struct.unpack_from("<QQIIQIIQQQ", buf, b + 64)
        name = read_cstr(buf, name_off, name_len)
        caps = []
        for k in range(cap_n):
            w = struct.unpack_from("<Q", buf, cap_off + k * 8)[0]
            caps.append(decode_cap(w))
        provides_list = [k for k in range(32) if (provides >> k) & 1]
        for k in provides_list:
            providers.setdefault(k, []).append(name)
        services.append({
            "index": i, "name": name, "version": read_cstr(buf, ver_off, ver_len),
            "priority": priority, "restart": ["never", "on_fault", "always"][restart] if restart < 3 else restart,
            "sc_budget": sc_budget, "sc_period": sc_period,
            "image_len": image_len, "image_hash": f"{image_hash:016x}",
            "rootfs_len": rootfs_len,
            "provides": [{"id": k, "name": IF_NAMES.get(k, f"IF_{k}")} for k in provides_list],
            "caps": caps,
        })
    # Root-task provided interfaces: init itself serves IF_INIT_CTL (12).
    ROOT_PROVIDED = {12: ["init (root task)"]}
    for s in services:
        for c in s["caps"]:
            if c["kind"] == "interface":
                c["provided_by"] = providers.get(c["id"], []) or ROOT_PROVIDED.get(c["id"], [])
    return {"generation": gen, "flags": flags, "count": count, "services": services}

def check(m):
    """Validate the manifest: every required (non-optional) interface has a
    provider (root task provides IF_INIT_CTL). Multiple providers are allowed
    (init selects by deps order, e.g. imagefsd/vfsd for IF_FS_OPEN)."""
    problems = []
    for s in m["services"]:
        for c in s["caps"]:
            if c["kind"] == "interface":
                if not c.get("provided_by") and not c.get("optional"):
                    problems.append(f"{s['name']}: requires {c['name']} but no provider")
    return problems

def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    if not args:
        print(__doc__)
        sys.exit(2)
    m = parse(args[0])
    if "--json" in sys.argv:
        print(json.dumps(m, indent=2))
        return
    if "--check" in sys.argv:
        problems = check(m)
        for p in problems:
            print("capview:", p)
        if problems:
            print("CAPVIEW_CHECK_FAIL")
            sys.exit(1)
        print(f"capview: {m['count']} services, all required interfaces provided")
        print("CAPVIEW_CHECK_PASS")
        return
    print(f"EASYSVM3 generation={m['generation']} flags={m['flags']} services={m['count']}")
    for s in m["services"]:
        prov = ",".join(p["name"] for p in s["provides"]) or "-"
        print(f"[{s['index']:2}] {s['name']:<22} v{s['version']:<8} prio={s['priority']:<3} "
              f"restart={s['restart']:<8} img={s['image_len']}B provides={prov}")
        for c in s["caps"]:
            if c["kind"] == "interface":
                opt = " (optional)" if c.get("optional") else ""
                pv = ",".join(c.get("provided_by", [])) or "MISSING"
                print(f"       interface {c['name']:<16} -> {pv}{opt}")
            elif c["kind"] == "raw_slot":
                print(f"       raw slot {c['slot']}")
            else:
                extra = {k: v for k, v in c.items() if k != "kind"}
                print(f"       {c['kind']} {extra if extra else ''}")

if __name__ == "__main__":
    main()
