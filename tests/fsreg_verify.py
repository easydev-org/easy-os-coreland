import re, sys
d=open("/tmp/fsreg.log","rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
def g(t): return [v for v in vals if (v&0xffff)==t]
files=["small.txt","frag.txt","direct7k.bin","multi.bin","big1m.bin","huge.bin","sparse.bin"]
host={}
for f in files:
    b=open("/tmp/fsreg/root/"+f,"rb").read()
    h=1469598103934665603
    for c in b: h=((h^c)*1099511628211)&0xffffffffffffffff
    host[f]=(len(b),h&0xffffffff)
ok=True
for i,f in enumerate(files):
    attempt=g(0x6210+i)
    fail=g(0x6260+i)
    llo=g(0x6220+i); lhi=g(0x6230+i); flo=g(0x6240+i); fhi=g(0x6250+i)
    if not llo:
        print("  %-14s %s attempt=%d fail=%d" % (f, "NO DATA", len(attempt), len(fail))); ok=False; continue
    glen=((lhi[0]>>16)&0xffff)<<16 | ((llo[0]>>16)&0xffff)
    guest=(((fhi[0]>>16)&0xffff)<<16) | ((flo[0]>>16)&0xffff)
    hlen,hfnv=host[f]
    match=(glen==hlen and guest==hfnv)
    print("  %-14s guest len=%d fnv=%#010x | host len=%d fnv=%#010x  %s" % (f,glen,guest,hlen,hfnv,"OK" if match else "MISMATCH"))
    if not match: ok=False
print("SEQ:", "ALL_PASS" if ok else "FAIL")
sys.exit(0 if ok else 2)
