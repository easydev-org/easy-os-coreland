#!/usr/bin/env python3
"""idlgen_py — generate a Python binding for a coreland IDL (P3-2).

Reads the same `.idl` grammar as `idlgen_safe.py` (struct/enum/interface,
`throws`, optional `@op`) and emits a self-contained Python module:

  * `Op` dict: method name -> wire opcode (FNV-1a 32-bit or explicit `@N`);
  * pure codecs mirroring the Rust generator's wire layout:
      - narrow methods (param width <= 32 bits): args packed MSB-first into a
        u32 (`args_<m>`), reply decoded from the low bits (`split_<m>`);
      - wide methods: one u64 word per scalar / struct field (`enc_<m>`),
        replies decoded from a word list (`dec_<m>`);
      - structs <= 32 bits: `pack_<S>`/`unpack_<S>`; wide structs:
        `pack_<S>_w`/`unpack_<S>_w`; enums: `pack_<E>`/`unpack_<E>`;
  * `<Name>Client(transport)`: one typed method per IDL method calling
    `transport.call(op, words)` (the host transport is a Python callable or an
    object with `.call(op, words) -> (status, reply_words)`; the reply envelope
    bit 63 marks an error and the low 32 bits carry the errno).

The generated code is host-testable (`python3 tests/idl_safe/test_py.py`) and
uses only the standard library.

Usage: idlgen_py.py <in.idl> <out.py>
"""
import re, sys

W = {"u8": 8, "u16": 16, "u32": 32, "u64": 64}
MASK64 = (1 << 64) - 1


def fnv1a32(s):
    h = 0x811c9dc5
    for b in s.encode():
        h ^= b
        h = (h * 0x01000193) & 0xffffffff
    return h


class Method:
    def __init__(self, name, params, ret, throws, stop=False):
        self.name = name; self.params = params; self.ret = ret
        self.throws = throws; self.stop = stop; self.op = 0; self.explicit_op = None


def parse(text):
    text = "\n".join(l.split("//", 1)[0] for l in text.splitlines())
    structs = {}
    for sm in re.finditer(r"struct\s+(\w+)\s*\{([^}]*)\}", text, re.S):
        fields = []
        for f in sm.group(2).replace("\n", " ").split(","):
            f = f.strip()
            if not f: continue
            fn_, ft = f.split(":")
            fields.append((fn_.strip(), ft.strip()))
        structs[sm.group(1)] = fields
    enums = {}
    for em in re.finditer(r"enum\s+(\w+)\s*\{([^}]*)\}", text, re.S):
        enums[em.group(1)] = [v.strip() for v in em.group(2).replace("\n", " ").split(",") if v.strip()]
    m = re.search(r"interface\s+(\w+)\s*\{(.*?)\}", text, re.S)
    if not m:
        raise SystemExit("idlgen_py: no interface")
    name, body = m.group(1), m.group(2)

    def width(t):
        if t in W: return W[t]
        if t in enums: return 32
        if t in structs: return sum(width(ft) for _, ft in structs[t])
        if t in ("buffer", "cap"): return 64
        raise SystemExit(f"idlgen_py: unknown type {t}")

    methods = []
    for line in body.split(";"):
        line = line.strip()
        if not line: continue
        if line == "stop":
            methods.append(Method("stop", [], None, [], stop=True)); continue
        mm = re.match(r"(\w+)\s*\(([^)]*)\)\s*->\s*(\w+)(?:\s+throws\s+([\w,\s]+?))?(?:\s*@\s*(\w+))?$", line)
        if not mm:
            raise SystemExit(f"idlgen_py: bad line {line!r}")
        params = []
        if mm.group(2).strip():
            for p in mm.group(2).split(","):
                pn, pt = p.split(":")
                params.append((pn.strip(), pt.strip()))
        throws = [t.strip() for t in mm.group(4).split(",")] if mm.group(4) else []
        mth = Method(mm.group(1), params, mm.group(3), throws)
        if mm.group(5) is not None: mth.explicit_op = mm.group(5)
        methods.append(mth)
    seen = {0: "stop"}
    for mth in methods:
        if mth.stop: mth.op = 0
        elif mth.explicit_op is not None:
            op = int(mth.explicit_op, 0)
            if op in seen: raise SystemExit(f"idlgen_py: opcode collision {mth.name} vs {seen[op]}")
            seen[op] = mth.name; mth.op = op
        else:
            op = fnv1a32(mth.name)
            if op in seen: raise SystemExit(f"idlgen_py: opcode collision {mth.name} vs {seen[op]}")
            seen[op] = mth.name; mth.op = op
    return name, methods, structs, enums, width


def gen(name, methods, structs, enums, width):
    o = []
    a = o.append
    def is_struct(t): return t in structs
    def is_enum(t): return t in enums
    def is_packable(t): return t in structs or t in enums
    def wide_struct(t): return is_struct(t) and width(t) > 32
    def nwords_of(t):
        if t in structs:
            if width(t) <= 32: return 1
            return sum(nwords_of(ft) for _, ft in structs[t])
        return 1
    def is_wide(mth):
        if mth.stop: return False
        return sum(width(t) for _, t in mth.params) > 32

    a(f'"""AUTO-GENERATED from {name}.idl by easy-svc/idlgen_py.py — do not edit."""')
    a("")
    a("MASK64 = (1 << 64) - 1")
    a("ERR_BIT = 1 << 63")
    a("")
    a("Op = {")
    for mth in methods:
        a(f"    {mth.name!r}: {mth.op},")
    a("}")
    a("")
    # structs
    order, seen = [], set()
    def visit(sn):
        if sn in seen or sn not in structs: return
        seen.add(sn)
        for _, ft in structs[sn]:
            if ft in structs: visit(ft)
        order.append(sn)
    for sn in structs: visit(sn)
    for sn in order:
        fields = structs[sn]
        w = width(sn)
        if w <= 32:
            a(f"def pack_{sn}(s):")
            a("    v = 0")
            sh = w
            for fn_, ft in fields:
                fw = width(ft); sh -= fw; mask = (1 << fw) - 1
                expr = f"pack_{ft}(s[{fn_!r}])" if is_packable(ft) else f"(s[{fn_!r}] & 0x{mask:X})"
                a(f"    v |= ({expr} & 0x{mask:X}) << {sh}")
            a("    return v & 0xffffffff")
            a(f"def unpack_{sn}(v):")
            a("    s = {}")
            sh = w
            for fn_, ft in fields:
                fw = width(ft); sh -= fw; mask = (1 << fw) - 1
                raw = f"(v >> {sh}) & 0x{mask:X}" if sh else f"v & 0x{mask:X}"
                expr = f"unpack_{ft}({raw})" if is_packable(ft) else raw
                a(f"    s[{fn_!r}] = {expr}")
            a("    return s")
        else:
            layout = []
            off = 0
            for fn_, ft in fields:
                cnt = nwords_of(ft); layout.append((fn_, ft, cnt, off)); off += cnt
            a(f"def pack_{sn}_w(s):")
            a(f"    w = [0] * {off}")
            for fn_, ft, cnt, off in layout:
                if is_struct(ft) and wide_struct(ft):
                    a(f"    w[{off}:{off+cnt}] = pack_{ft}_w(s[{fn_!r}])")
                elif is_packable(ft):
                    a(f"    w[{off}] = pack_{ft}(s[{fn_!r}]) & MASK64")
                else:
                    a(f"    w[{off}] = s[{fn_!r}] & MASK64")
            a("    return w")
            a(f"def unpack_{sn}_w(w):")
            a("    s = {}")
            for fn_, ft, cnt, off in layout:
                if is_struct(ft) and wide_struct(ft):
                    a(f"    s[{fn_!r}] = unpack_{ft}_w(w[{off}:{off+cnt}])")
                elif is_packable(ft):
                    a(f"    s[{fn_!r}] = unpack_{ft}(w[{off}] & 0xffffffff)")
                else:
                    a(f"    s[{fn_!r}] = w[{off}]")
            a("    return s")
        a("")
    for en, variants in enums.items():
        a(f"{en} = {{")
        for i, v in enumerate(variants):
            a(f"    {v!r}: {i},")
        a("}")
        a(f"def pack_{en}(v):")
        a(f"    return v if isinstance(v, int) else {en}[v]")
        a(f"def unpack_{en}(x):")
        a(f"    inv = {{i: n for n, i in {en}.items()}}")
        a("    return inv.get(int(x), 0)")
        a("")
    # narrow codecs
    for mth in methods:
        if mth.stop or is_wide(mth): continue
        total = sum(width(t) for _, t in mth.params)
        sig = ", ".join(pn for pn, _ in mth.params)
        a(f"def args_{mth.name}({sig}):")
        a("    v = 0")
        sh = total
        for pn, pt in mth.params:
            w = width(pt); sh -= w; mask = (1 << w) - 1
            expr = f"pack_{pt}({pn})" if is_packable(pt) else f"({pn} & 0x{mask:X})"
            a(f"    v |= ({expr} & 0x{mask:X}) << {sh}")
        a("    return v & 0xffffffff")
        a(f"def split_{mth.name}(v):")
        sh = total; parts = []
        for pn, pt in mth.params:
            w = width(pt); sh -= w; mask = (1 << w) - 1
            raw = f"(v >> {sh}) & 0x{mask:X}" if sh else f"v & 0x{mask:X}"
            parts.append(f"unpack_{pt}({raw})" if is_packable(pt) else raw)
        a(f"    return ({', '.join(parts)}{',' if len(parts) == 1 else ''})")
        a("")
    # wide codecs
    for mth in methods:
        if mth.stop or not is_wide(mth): continue
        words, total = [], 0
        for pn, pt in mth.params:
            if is_struct(pt) and wide_struct(pt):
                cnt = nwords_of(pt); words.append(("struct_w", pn, pt, cnt))
            elif pt == "buffer":
                cnt = 8; words.append(("buffer", pn, pt, cnt))
            else:
                cnt = 1; words.append(("one", pn, pt, cnt))
            total += cnt
        sig = ", ".join(pn for pn, _ in mth.params)
        a(f"def enc_{mth.name}({sig}):")
        a(f"    w = [0] * {total}")
        idx = 0
        for kind, pn, pt, cnt in words:
            if kind == "struct_w":
                a(f"    w[{idx}:{idx+cnt}] = pack_{pt}_w({pn})")
            elif kind == "buffer":
                a(f"    n = min(len({pn}), 56)")
                a(f"    w[{idx}] = n")
                a(f"    for i in range(n): w[{idx} + 1 + i // 8] |= ({pn}[i] & 0xff) << ((i % 8) * 8)")
            else:
                expr = f"pack_{pt}({pn})" if is_packable(pt) else f"({pn} & MASK64)"
                a(f"    w[{idx}] = {expr} & MASK64")
            idx += cnt
        a("    return w")
        rt = mth.ret
        rw = nwords_of(rt) if rt not in ("buffer",) else 1
        a(f"def dec_{mth.name}(w):")
        if is_struct(rt) and wide_struct(rt):
            a(f"    return unpack_{rt}_w(w[0:{rw}])")
        elif is_packable(rt):
            a(f"    return unpack_{rt}(w[0] & 0xffffffff)")
        else:
            a("    return w[0]")
        a("")
    # client
    cls = name.capitalize() + "Client"
    a(f"class {cls}:")
    a('    """Typed client over an easy-svc session transport (P3-2 Python binding)."""')
    a("    def __init__(self, transport):")
    a("        self.transport = transport")
    a("")
    a("    def _call(self, op, words):")
    a("        r = self.transport.call(op, words)")
    a("        if isinstance(r, tuple): status, out = r")
    a("        else: status, out = 0, [r]")
    a("        return status, out")
    a("")
    for mth in methods:
        if mth.stop: continue
        sig = ", ".join(pn for pn, _ in mth.params)
        selfsig = ("self, " + sig) if sig else "self"
        a(f"    def {mth.name}({selfsig}):")
        if is_wide(mth):
            a(f"        words = enc_{mth.name}({sig})")
            rw = nwords_of(mth.ret) if mth.ret != "buffer" else 1
            a(f"        status, out = self._call(Op[{mth.name!r}], words)")
            a("        if status != 0 or (out and out[0] & ERR_BIT):")
            a("            raise RuntimeError('rpc error')")
            a(f"        return dec_{mth.name}(out[:{rw}])")
        else:
            call = f"args_{mth.name}({sig})" if sig else "0"
            a(f"        status, out = self._call(Op[{mth.name!r}], [{call}])")
            a("        if status != 0 or not out or (out[0] & ERR_BIT):")
            a("            raise RuntimeError('rpc error')")
            a("        v = out[0] & 0xffffffff")
            if mth.ret in ("u64",):
                a("        return out[0]")
            elif mth.ret in structs or mth.ret in enums:
                a(f"        return unpack_{mth.ret}(v)")
            else:
                a("        return v")
        a("")
    a("")
    return "\n".join(o)


def main():
    if len(sys.argv) != 3:
        raise SystemExit("usage: idlgen_py.py <in.idl> <out.py>")
    name, methods, structs, enums, width = parse(open(sys.argv[1]).read())
    open(sys.argv[2], "w").write(gen(name, methods, structs, enums, width))
    print(f"[idlgen_py] {sys.argv[1]} -> {sys.argv[2]} ({len(methods)} methods)")


if __name__ == "__main__":
    main()
