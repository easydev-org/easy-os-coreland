#!/usr/bin/env python3
"""idlgen_safe — generate a safe-Rust typed client for a coreland IDL.

Reads an `.idl` with the same grammar as the userland generator
(`struct`, `enum`, `interface` with methods returning scalar/struct/enum,
optional `throws`), and emits Rust code that uses only `easyrt::safe`:

  * pure codecs: `pack_<S>`/`unpack_<S>` (<=32-bit structs), `pack_<S>_w`/
    `unpack_<S>_w` (wide structs), `pack_<E>`/`unpack_<E>` (enums),
    `args_<m>`/`split_<m>` (narrow methods), `enc_<m>`/`dec_<m>` (wide);
  * opcodes: `Op` enum with FNV-1a 32-bit hashes of method names (stable
    across reorder/additions, same rule as `idl/idlgen.py`), `stop` = 0;
  * `pub struct <Name>Client { ep: easyrt::safe::Endpoint }` with one
    typed method per IDL method. Narrow methods (<=32-bit args + return)
    pack the args into one word and decode the reply word; wide methods
    send one word per field and decode the reply stream. `throws` methods
    return `Result<T, Error>` using the session reply envelope
    (bit 63 = error, low 32 bits = errno; wide: first reply word status).

Usage: idlgen_safe.py <in.idl> <out.rs>
"""
import re
import sys

W = {"u8": 8, "u16": 16, "u32": 32, "u64": 64}


def fnv1a32(s):
    h = 0x811c9dc5
    for b in s.encode():
        h = ((h ^ b) * 0x01000193) & 0xffffffff
    return h


class Method:
    def __init__(self, name, params, ret, throws, stop=False):
        self.name = name
        self.params = params
        self.ret = ret
        self.throws = throws
        self.stop = stop
        self.op = 0


def parse(text):
    text = "\n".join(l.split("//", 1)[0] for l in text.splitlines())
    structs = {}
    for sm in re.finditer(r"struct\s+(\w+)\s*\{([^}]*)\}", text, re.S):
        fields = []
        for f in sm.group(2).replace("\n", " ").split(","):
            f = f.strip()
            if not f:
                continue
            fn_, ft = f.split(":")
            fields.append((fn_.strip(), ft.strip()))
        structs[sm.group(1)] = fields
    enums = {}
    for em in re.finditer(r"enum\s+(\w+)\s*\{([^}]*)\}", text, re.S):
        enums[em.group(1)] = [v.strip() for v in em.group(2).replace("\n", " ").split(",") if v.strip()]
    m = re.search(r"interface\s+(\w+)\s*\{(.*?)\}", text, re.S)
    if not m:
        raise SystemExit("idlgen_safe: no interface")
    name, body = m.group(1), m.group(2)

    def width(t):
        if t in W:
            return W[t]
        if t in enums:
            return 32
        if t in structs:
            return sum(width(ft) for _, ft in structs[t])
        # `buffer` (variable-length byte slice) and `cap` (capability slot
        # handle) travel as one word each in the wide transport.
        if t == "buffer" or t == "cap":
            return 64
        raise SystemExit(f"idlgen_safe: unknown type {t}")

    methods = []
    for line in body.split(";"):
        line = line.strip()
        if not line:
            continue
        if line == "stop":
            methods.append(Method("stop", [], None, [], stop=True))
            continue
        mm = re.match(r"(\w+)\s*\(([^)]*)\)\s*->\s*(\w+)(?:\s+throws\s+([\w,\s]+?))?(?:\s*@\s*(\w+))?$", line)
        if not mm:
            raise SystemExit(f"idlgen_safe: bad line {line!r}")
        params = []
        if mm.group(2).strip():
            for p in mm.group(2).split(","):
                pn, pt = p.split(":")
                params.append((pn.strip(), pt.strip()))
        throws = [t.strip() for t in mm.group(4).split(",")] if mm.group(4) else []
        methods.append(Method(mm.group(1), params, mm.group(3), throws))
        if mm.group(5) is not None:
            methods[-1].explicit_op = mm.group(5)
    seen = {0: "stop"}
    for mth in methods:
        if mth.stop:
            mth.op = 0
        elif getattr(mth, "explicit_op", None) is not None:
            op = int(mth.explicit_op, 0)
            if op in seen:
                raise SystemExit(f"idlgen_safe: opcode collision {mth.name} vs {seen[op]}")
            seen[op] = mth.name
            mth.op = op
        else:
            op = fnv1a32(mth.name)
            if op in seen:
                raise SystemExit(f"idlgen_safe: opcode collision {mth.name} vs {seen[op]}")
            seen[op] = mth.name
            mth.op = op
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
            if width(t) <= 32:
                return 1
            return sum(nwords_of(ft) for _, ft in structs[t])
        return 1

    a(f"// AUTO-GENERATED from {name}.idl by easy-svc/idlgen_safe.py — do not edit.")
    a("// (module included inside a service crate or test module)")
    a("")
    a("use easyrt::safe::Endpoint;")
    a("")
    a("/// Wire opcode (FNV-1a 32-bit of the method name; `stop` = 0).")
    a("#[derive(Clone, Copy, PartialEq, Eq, Debug)]")
    a("#[repr(u32)]")
    a("pub enum Op {")
    for mth in methods:
        a(f"    {mth.name.capitalize()} = {mth.op},")
    a("}")
    a("impl Op { pub fn code(self) -> u32 { self as u32 } }")
    a("")

    # structs (topological order)
    order, seen = [], set()

    def visit(sn):
        if sn in seen or sn not in structs:
            return
        seen.add(sn)
        for _, ft in structs[sn]:
            if ft in structs:
                visit(ft)
        order.append(sn)

    for sn in structs:
        visit(sn)

    def field_width(ft):
        if ft in W:
            return W[ft]
        if ft in enums:
            return 32
        if ft in structs:
            return width(ft)
        return 0

    for sn in order:
        fields = structs[sn]
        a("#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]")
        a(f"pub struct {sn} {{")
        for fn_, ft in fields:
            a(f"    pub {fn_}: {ft},")
        a("}")
        if width(sn) <= 32:
            total = width(sn)
            a(f"pub fn pack_{sn}(s: {sn}) -> u32 {{")
            a("    let mut v: u32 = 0;")
            sh = total
            for fn_, ft in fields:
                w = field_width(ft); sh -= w; mask = (1 << w) - 1
                expr = f"pack_{ft}(s.{fn_})" if (ft in structs or ft in enums) else f"(s.{fn_} as u32)"
                if sh:
                    a(f"    v |= ({expr} & 0x{mask:X}) << {sh};")
                else:
                    a(f"    v |= {expr} & 0x{mask:X};")
            a("    v")
            a("}")
            a(f"pub fn unpack_{sn}(v: u32) -> {sn} {{")
            a(f"    let mut s = {sn}::default();")
            sh = total
            for fn_, ft in fields:
                w = field_width(ft); sh -= w; mask = (1 << w) - 1
                raw = f"((v >> {sh}) & 0x{mask:X}) as u32" if sh else f"(v & 0x{mask:X}) as u32"
                if ft in structs or ft in enums:
                    a(f"    s.{fn_} = unpack_{ft}({raw});")
                else:
                    a(f"    s.{fn_} = {raw} as {ft};")
            a("    s")
            a("}")
        else:
            layout, nw = [], 0
            for fn_, ft in fields:
                cnt = nwords_of(ft) if ft in structs else 1
                layout.append((fn_, ft, cnt, nw))
                nw += cnt
            a(f"pub fn pack_{sn}_w(s: {sn}) -> [u64; {nw}] {{")
            a(f"    let mut w = [0u64; {nw}];")
            for fn_, ft, cnt, off in layout:
                if ft in structs and wide_struct(ft):
                    a(f"    let t = pack_{ft}_w(s.{fn_}); w[{off}..{off+cnt}].copy_from_slice(&t);")
                elif ft in structs or ft in enums:
                    a(f"    w[{off}] = pack_{ft}(s.{fn_}) as u64;")
                else:
                    a(f"    w[{off}] = s.{fn_} as u64;")
            a("    w")
            a("}")
            a(f"pub fn unpack_{sn}_w(w: &[u64]) -> {sn} {{")
            a(f"    let mut s = {sn}::default();")
            for fn_, ft, cnt, off in layout:
                if ft in structs and wide_struct(ft):
                    a(f"    s.{fn_} = unpack_{ft}_w(&w[{off}..{off+cnt}]);")
                elif ft in structs or ft in enums:
                    a(f"    s.{fn_} = unpack_{ft}(w[{off}] as u32);")
                else:
                    a(f"    s.{fn_} = w[{off}] as {ft};")
            a("    s")
            a("}")
        a("")

    for en, variants in enums.items():
        a("#[allow(non_camel_case_types)]")
        a("#[derive(Clone, Copy, PartialEq, Eq, Debug)]")
        a("#[repr(u32)]")
        a(f"pub enum {en} {{")
        for i, v in enumerate(variants):
            a(f"    {v} = {i},")
        a("}")
        a(f"impl {en} {{")
        a(f"    pub fn from_u32(x: u32) -> Option<{en}> {{")
        for i, v in enumerate(variants):
            a(f"        if x == {i} {{ return Some({en}::{v}); }}")
        a("        None")
        a("    }")
        a("}")
        a(f"pub fn pack_{en}(v: {en}) -> u32 {{ v as u32 }}")
        a(f"pub fn unpack_{en}(x: u32) -> {en} {{ {en}::from_u32(x).unwrap_or({en}::{variants[0]}) }}")
        a("")

    # error enum
    errs = []
    for mth in methods:
        for e in mth.throws:
            if e not in errs:
                errs.append(e)
    if errs:
        a("#[allow(non_camel_case_types)]")
        a("#[derive(Clone, Copy, PartialEq, Eq, Debug)]")
        a("#[repr(u8)]")
        a("pub enum Error {")
        for i, e in enumerate(errs, 1):
            a(f"    {e} = {i},")
        a("}")
        a("")

    def is_wide(mth):
        # The session wire format carries one packed argument word (<=32 bits)
        # and one 64-bit reply word for narrow calls; wide calls use one word
        # per parameter and one reply word per return field.
        if mth.stop:
            return False
        return sum(width(t) for _, t in mth.params) > 32

    # narrow codecs
    for mth in methods:
        if mth.stop or is_wide(mth):
            continue
        total = sum(width(t) for _, t in mth.params)
        sig = ", ".join(f"{pn}: {pt}" for pn, pt in mth.params)
        a(f"pub fn args_{mth.name}({sig}) -> u32 {{")
        a("    let mut v: u32 = 0;" if mth.params else "    let v: u32 = 0;")
        sh = total
        for pn, pt in mth.params:
            w = width(pt); sh -= w; mask = (1 << w) - 1
            expr = f"pack_{pt}({pn})" if is_packable(pt) else f"({pn} as u32)"
            if sh:
                a(f"    v |= ({expr} & 0x{mask:X}) << {sh};")
            else:
                a(f"    v |= {expr} & 0x{mask:X};")
        a("    v")
        a("}")
        tup = ", ".join(t for _, t in mth.params)
        trail = "," if len(mth.params) == 1 else ""
        a(f"pub fn split_{mth.name}({'v' if mth.params else '_v'}: u32) -> ({tup}{trail}) {{")
        sh = total
        parts = []
        for pn, pt in mth.params:
            w = width(pt); sh -= w; mask = (1 << w) - 1
            raw = f"((v >> {sh}) & 0x{mask:X}) as u32" if sh else f"(v & 0x{mask:X}) as u32"
            parts.append(f"unpack_{pt}({raw})" if is_packable(pt) else f"{raw} as {pt}")
        a(f"    ({', '.join(parts)}{trail})")
        a("}")
        a("")

    # wide codecs
    for mth in methods:
        if mth.stop or not is_wide(mth):
            continue
        words, total = [], 0
        for pn, pt in mth.params:
            if is_struct(pt) and wide_struct(pt):
                cnt = nwords_of(pt)
                words.append(("struct_w", pn, pt, cnt))
            elif pt == "buffer":
                # A `buffer` param is variable length: one length word + up to
                # 56 bytes packed 8 per word (same layout as the old generator).
                cnt = 8
                words.append(("buffer", pn, pt, cnt))
            else:
                cnt = 1
                words.append(("one", pn, pt, cnt))
            total += cnt
        def rust_ty(t):
            if t == "buffer": return "&[u8]"
            if t == "cap": return "u64"
            return t
        sig = ", ".join(f"{pn}: {rust_ty(pt)}" for pn, pt in mth.params)
        a(f"pub fn enc_{mth.name}({sig}) -> [u64; {total}] {{")
        a(f"    let mut w = [0u64; {total}];")
        idx = 0
        for kind, pn, pt, cnt in words:
            if kind == "struct_w":
                a(f"    let t = pack_{pt}_w({pn});")
                a(f"    w[{idx}..{idx+cnt}].copy_from_slice(&t);")
                idx += cnt
            elif kind == "buffer":
                a(f"    let n = {pn}.len().min(56);")
                a(f"    w[{idx}] = n as u64;")
                a(f"    let mut i = 0usize; while i < n {{ w[{idx} + 1 + i/8] |= ({pn}[i] as u64) << ((i % 8) * 8); i += 1; }}")
                idx += cnt
            else:
                expr = f"pack_{pt}({pn}) as u64" if is_packable(pt) else f"{pn} as u64"
                a(f"    w[{idx}] = {expr};")
                idx += 1
        a("    w")
        a("}")
        rt = mth.ret
        rt_rs = "u64" if rt == "cap" else rt
        a(f"pub fn dec_{mth.name}(w: &[u64]) -> {rt_rs} {{")
        if is_struct(rt) and wide_struct(rt):
            a(f"    unpack_{rt}_w(w)")
        elif is_struct(rt) or is_enum(rt):
            a(f"    unpack_{rt}(w[0] as u32)")
        else:
            a(f"    w[0] as {rt}")
        a("}")
        a("")
        # Client-side expected reply encoder for host codec round-trip tests.
        a(f"pub fn expect_{mth.name}(v: {rt_rs}) -> [u64; {max(1, nwords_of(rt))}] {{")
        if is_struct(rt) and wide_struct(rt):
            a(f"    pack_{rt}_w(v)")
        elif is_struct(rt) or is_enum(rt):
            a("    let mut w = [0u64; 1];")
            a(f"    w[0] = pack_{rt}(v) as u64;")
            a("    w")
        else:
            a("    let mut w = [0u64; 1];")
            a("    w[0] = v as u64;")
            a("    w")
        a("}")
        a("")

    # client
    a(f"/// Typed safe client for the `{name}` interface over an `Endpoint`.")
    a(f"pub struct {name.capitalize()}Client {{")
    a("    ep: Endpoint,")
    a("}")
    a(f"impl {name.capitalize()}Client {{")
    a("    /// Wrap the interface endpoint capability granted by the manifest.")
    a(f"    pub fn new(ep: Endpoint) -> {name.capitalize()}Client {{ {name.capitalize()}Client {{ ep }} }}")
    a("")
    a("    /// Call a narrow method: one packed argument word, one reply word.")
    a("    fn rpc_word(&self, op: Op, arg: u32) -> u64 {")
    a("        let m = self.ep.call(op.code() as u64, &[arg as u64]);")
    a("        m.word(0)")
    a("    }")
    a("")
    a("    /// Call a wide method: one word per field, reply words decoded in order.")
    a("    fn rpc_words(&self, op: Op, words: &[u64]) -> [u64; 16] {")
    a("        let m = self.ep.call(op.code() as u64, words);")
    a("        let mut out = [0u64; 16];")
    a("        let n = if m.len > 16 { 16 } else { m.len };")
    a("        for i in 0..n { out[i] = m.word(i); }")
    a("        out")
    a("    }")
    a("")
    a("    /// Decode a narrow session reply (bit 63 = error, low 32 bits = errno).")
    a("    fn decode_err(word: u64) -> u64 { word & 0x7fff_ffff_ffff_ffff }")
    a("")
    a("    fn is_err(word: u64) -> bool { word >> 63 != 0 }")
    a("")
    a("    fn errno(word: u64) -> u32 { (word & 0xffff_ffff) as u32 }")
    a("")
    for mth in methods:
        if mth.stop:
            a("    /// Stop the server.")
            a("    pub fn stop(&self) {")
            a("        let _ = self.ep.call(Op::Stop.code() as u64, &[]);")
            a("    }")
            a("")
            continue
        def rust_ty(t):
            if t == "buffer": return "&[u8]"
            if t == "cap": return "u64"
            return t
        sig = ", ".join(f"{pn}: {rust_ty(pt)}" for pn, pt in mth.params)
        call_args = ", ".join(pn for pn, _ in mth.params)
        self_sig = ("&self, " + sig) if sig else "&self"
        rt = rust_ty(mth.ret)
        if is_wide(mth):
            if mth.throws:
                a(f"    pub fn {mth.name}({self_sig}) -> Result<{rt}, u32> {{")
                a(f"        let w = enc_{mth.name}({call_args});")
                a(f"        let out = self.rpc_words(Op::{mth.name.capitalize()}, &w);")
                a("        let st = (out[0] >> 56) as u8;")
                a(f"        if st != 0 {{ return Err(st as u32); }}")
                a(f"        Ok(dec_{mth.name}(&out[1..]))")
                a("    }")
            else:
                a(f"    pub fn {mth.name}({self_sig}) -> {rt} {{")
                a(f"        let w = enc_{mth.name}({call_args});")
                a(f"        let out = self.rpc_words(Op::{mth.name.capitalize()}, &w);")
                a(f"        dec_{mth.name}(&out)")
                a("    }")
            a("")
        else:
            if mth.throws:
                a(f"    pub fn {mth.name}({self_sig}) -> Result<{rt}, u32> {{")
                a(f"        let r = self.rpc_word(Op::{mth.name.capitalize()}, args_{mth.name}({call_args}));")
                a(f"        if Self::is_err(r) {{ return Err(Self::errno(r)); }}")
                dec = f"unpack_{rt}(Self::decode_err(r) as u32)" if is_packable(rt) else f"Self::decode_err(r) as {rt}"
                a(f"        Ok({dec})")
                a("    }")
            else:
                a(f"    pub fn {mth.name}({self_sig}) -> {rt} {{")
                a(f"        let r = self.rpc_word(Op::{mth.name.capitalize()}, args_{mth.name}({call_args}));")
                if is_packable(rt):
                    a(f"        unpack_{rt}(Self::decode_err(r) as u32)")
                else:
                    a(f"        Self::decode_err(r) as {rt}")
                a("    }")
            a("")
    a("}")
    a("")
    return "\n".join(o) + "\n"


def main():
    if len(sys.argv) != 3:
        raise SystemExit("usage: idlgen_safe.py <in.idl> <out.rs>")
    name, methods, structs, enums, width = parse(open(sys.argv[1]).read())
    open(sys.argv[2], "w").write(gen(name, methods, structs, enums, width))
    print(f"[idlgen_safe] {sys.argv[1]} -> {sys.argv[2]} ({len(methods)} methods)")


if __name__ == "__main__":
    main()
