#!/usr/bin/env python3
"""Host test for the Python IDL binding generator (P3-2).

Generates `calc.py` from `easy-svc/idl/calc.idl` with `idlgen_py.py`, wires a
fake transport and checks narrow/wide/struct/enum/throws round trips against
the same wire layout as the Rust generator (`tests/idl_safe/test.rs`).
"""
import os, subprocess, sys, tempfile

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
GEN = os.path.join(ROOT, "easy-svc", "idlgen_py.py")
IDL = os.path.join(ROOT, "easy-svc", "idl", "calc.idl")
out_dir = tempfile.mkdtemp(prefix="idl_py_")
out = os.path.join(out_dir, "calc.py")
subprocess.run([sys.executable, GEN, IDL, out], check=True, capture_output=True)
sys.path.insert(0, out_dir)
import calc  # noqa: E402


class Transport:
    def __init__(self):
        self.calls = []
        self.replies = {}

    def call(self, op, words):
        self.calls.append((op, list(words)))
        return 0, [self.replies.get(op, 0)]


t = Transport()
cl = calc.CalcClient(t)
# narrow: add(0x1234, 0xABCD) packs args MSB-first (0x1234ABCD)
assert calc.args_add(0x1234, 0xABCD) == 0x1234ABCD
assert calc.split_add(0x1234ABCD) == (0x1234, 0xABCD)
t.replies[calc.Op["add"]] = 0x1234 + 0xABCD
assert cl.add(0x1234, 0xABCD) == 0x1234 + 0xABCD
assert t.calls[-1] == (calc.Op["add"], [0x1234ABCD])
# struct pack/unpack (narrow)
p = {"x": 3, "y": 4}
assert calc.unpack_Point(calc.pack_Point(p)) == p
assert cl.norm(p) == 0
assert t.calls[-1] == (calc.Op["norm"], [calc.pack_Point(p)])
# enum
assert calc.unpack_Color(calc.pack_Color("Blue")) == "Blue"
t.replies[calc.Op["next_color"]] = calc.pack_Color("Blue")
assert cl.next_color("Red") == "Blue"
# wide struct Seg (2 words) + wide methods enc/dec
s = {"a": {"x": 1, "y": 2}, "b": {"x": 3, "y": 4}}
sw = calc.pack_Seg_w(s)
assert calc.unpack_Seg_w(sw) == s
w = calc.enc_dist2({"x": 1, "y": 2}, {"x": 3, "y": 4})
assert w == [calc.pack_Point({"x": 1, "y": 2}), calc.pack_Point({"x": 3, "y": 4})]
t.replies[calc.Op["dist2"]] = 8
assert cl.dist2({"x": 1, "y": 2}, {"x": 3, "y": 4}) == 8
assert t.calls[-1] == (calc.Op["dist2"], w)
# wide return: make(x,y) -> Point is narrow return (1 word)
t.replies[calc.Op["make"]] = calc.pack_Point({"x": 9, "y": 8})
assert cl.make(9, 8) == {"x": 9, "y": 8}
# throws: error envelope bit 63 -> RuntimeError
t.replies[calc.Op["div"]] = calc.ERR_BIT | 5
try:
    cl.div(1, 0)
    raise AssertionError("expected rpc error")
except RuntimeError:
    pass
# opcodes match the Rust generator (FNV-1a of the method name)
assert calc.Op["add"] == 993596020 and calc.Op["mul"] == 3951357313
print("IDL_PY_BINDING_OK")
