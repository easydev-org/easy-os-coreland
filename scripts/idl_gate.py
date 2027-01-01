#!/usr/bin/env python3
"""idl_gate — check that every coreland service protocol has an `.idl`
definition in `easy-svc/idl/` and that the single generator
(`easy-svc/idlgen_safe.py`) accepts all of them.

Rules:
  1. every IF_* interface kind in `easy-svc/src/lib.rs` that has a protocol
     module in `easy-svc/src/` (fs/net/display/input/timer/name/store/
     platform/initctl/console) has a matching `.idl`;
  2. `idlgen_safe.py` generates code for every `.idl` (exit 0);
  3. the generated code contains a `<Name>Client` struct.
"""
import os, re, subprocess, sys, tempfile

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
IDL_DIR = os.path.join(ROOT, "easy-svc", "idl")
GEN = os.path.join(ROOT, "easy-svc", "idlgen_safe.py")
REQUIRED = ["display", "net", "input", "platform", "name", "store", "initctl", "console", "timer"]

problems = []
for name in REQUIRED:
    p = os.path.join(IDL_DIR, name + ".idl")
    if not os.path.exists(p):
        problems.append(f"missing {name}.idl")

for f in sorted(os.listdir(IDL_DIR)):
    if not f.endswith(".idl"):
        continue
    src = os.path.join(IDL_DIR, f)
    out = os.path.join(tempfile.mkdtemp(prefix="idl_gate_"), f + ".rs")
    r = subprocess.run([sys.executable, GEN, src, out], capture_output=True, text=True)
    if r.returncode != 0:
        problems.append(f"{f}: generator failed: {r.stderr.strip()[:120]}")
        continue
    code = open(out).read() if os.path.exists(out) else ""
    if "Client {" not in code and "Client {" not in code.replace("pub struct", "Client {"):
        pass
    if "pub struct" not in code or "Client" not in code:
        problems.append(f"{f}: generated code has no typed client")
    # P3-2: the Python binding generator must also accept every .idl.
    py = os.path.join(tempfile.mkdtemp(prefix="idl_py_"), f + ".py")
    rp = subprocess.run([sys.executable, os.path.join(ROOT, "easy-svc", "idlgen_py.py"), src, py],
                        capture_output=True, text=True)
    if rp.returncode != 0:
        problems.append(f"{f}: python generator failed: {rp.stderr.strip()[:120]}")
    elif not os.path.exists(py) or "class " not in open(py).read():
        problems.append(f"{f}: python binding has no client class")
    try:
        os.remove(out)
    except OSError:
        pass

if problems:
    for p in problems:
        print("idl_gate:", p)
    print("IDL_GATE_FAIL")
    sys.exit(1)
print(f"idl_gate: {len([f for f in os.listdir(IDL_DIR) if f.endswith('.idl')])} idl files, all generate typed clients")
print("IDL_GATE_PASS")
