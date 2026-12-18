#!/usr/bin/env bash
# switch_regress.sh — the declarative `switchctl` CLI (argv-driven diff + switch
# + rollback over init's control protocol).
#
# Boot layout:
#   /etc/manifest       gen1: svc_g1 runs (echosrv2, provides echo2); a client
#                       (echocli2) wants echo2 and prints 0x7184 CLI_OK.
#   /etc/target.manifest gen2 (the desired config): same services PLUS a new
#                       path service (name=extra, path=/bin/echosrv) — so a
#                       switch adds it (and leaves the unchanged ones running).
#   /etc/switch         opt-in marker so bootinit spawns switchctl.
#   /etc/switch.argv    "switchctl switch /etc/target.manifest" (argv for the CLI)
#
# Expected:
#   - switchctl logs UP (0xC501), DIFF_DONE with added=1 (high bits 0x01),
#     SWITCH_SENT (0xC5D1), DONE (0xC5D0)
#   - init logs EF05 (SWITCH applied) and the switched service count includes
#     the new "extra" service (hello_rs logs 0xA001 RUST_USER_OK)
#   - gen1's cli still works (0x7184 CLI_OK) — unchanged services untouched.
#
# Success = SEQ: SWITCH_ALL_PASS.
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."; U=${EASY_USERLAND}; K=${EASY_KERNEL}; W=/tmp/switchreg
TGT="$S/target/x86_64-unknown-none/release"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rm -rf "$W"; mkdir -p "$W/root/bin" "$W/root/etc"

( cd "$S" \
  && cargo build --release --offline -p routever --bin echosrv2 >/dev/null 2>&1 \
  && cargo build --release --offline -p routever --bin echocli2 >/dev/null 2>&1 \
  && cargo build --release --offline -p hello_rs --bin hello_rs >/dev/null 2>&1 )
for b in bootinit_rs sqfs_rs virtio_blk_rs init_rs switchctl_rs; do
  cp "$TGT/$b" "$W/$b"
done
cp "$TGT/echosrv2" "$W/root/bin/echosrv2"
cp "$TGT/echocli2" "$W/root/bin/echocli2"
cp "$TGT/hello_rs" "$W/root/bin/hello_rs"

# gen1: echocli2 wants echo2; echosrv2 provides it.
python3 "$K/testprog/mkmanifest.py" "$W/gen1.bin" \
  "name=srva,path=/bin/echosrv2,persist=1,provides=echo2" \
  "name=cli,path=/bin/echocli2,persist=0,wants=echo2"
# gen2: same + one new path service "extra".
python3 "$K/testprog/mkmanifest.py" "$W/gen2.bin" \
  "name=srva,path=/bin/echosrv2,persist=1,provides=echo2" \
  "name=cli,path=/bin/echocli2,persist=0,wants=echo2" \
  "name=extra,path=/bin/hello_rs,persist=0"
cp "$W/gen2.bin" "$W/root/etc/target.manifest"
cp "$W/gen1.bin" "$W/gen1.boot.bin"
# /etc/switch and /etc/switch.argv are read by bootinit from the boot cpio (load());
# /etc/target.manifest is read by switchctl from the squashfs via its fs session.
printf 'switchctl switch /etc/target.manifest\n' > "$W/switch.argv"
: > "$W/switch"

python3 "$K/testprog/mkmanifest.py" "$W/manifest.bin" \
  "name=srva,path=/bin/echosrv2,persist=1,provides=echo2" \
  "name=cli,path=/bin/echocli2,persist=0,wants=echo2"
mksquashfs "$W/root" "$W/disk.img" -noappend -comp gzip -b 131072 >/dev/null 2>&1
python3 "$U/tools/mkcpio.py" "$W/boot.cpio" \
  "$W/bootinit_rs:/init" "$W/virtio_blk_rs:/bin/blk" "$W/sqfs_rs:/bin/sqfs" \
  "$W/init_rs:/bin/init" "$W/switchctl_rs:/bin/switchctl" \
  "$W/manifest.bin:/etc/manifest" "$W/switch:/etc/switch" "$W/switch.argv:/etc/switch.argv" DIR:/bin DIR:/etc >/dev/null 2>&1

pkill -9 qemu-system 2>/dev/null || true; sleep 1
bash "$HERE/_qemu_run.sh" "$W/serial.log" 30 "rdi=50640" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host}" -smp 2 -m 1024M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -drive id=hd0,file="$W/disk.img",readonly=on,if=none,format=raw -device virtio-blk-device,drive=hd0 \
  -initrd "$W/boot.cpio" -kernel "$K/build/kernel.elf"
python3 - "$W/serial.log" <<'PY'
import re,sys
d=open(sys.argv[1],"rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
def has(t): return any((v&0xffff)==t for v in vals)
def diff_added():
    for v in vals:
        if (v&0xffff)==0xC5C0:
            return (v>>16)&0xff
    return None
up        = has(0xC501)
diff_ok   = diff_added() == 1
switch_sent = has(0xC5D1)
done      = has(0xC5D0)
ef05      = has(0xEF05)
cli_ok    = has(0x7184)
# "extra" service (hello_rs) runs after the switch: 0xA0_0001 RUST_USER_OK
# hello_rs prints its console banner then logs 0xA0_0001 (kernel shows only the
# low 8 bits 0x01 for the A0 class); its banner is the reliable proof it ran.
extra_up  = "rust-server" in d
print("switch: up=%s diff_added=%s switch_sent=%s done=%s ef05=%s extra_up=%s cli_ok=%s" %
      (up, diff_added(), switch_sent, done, ef05, extra_up, cli_ok))
ok = up and diff_ok and switch_sent and done and ef05 and extra_up and cli_ok
print("SEQ: SWITCH_ALL_PASS" if ok else "SEQ: FAIL")
sys.exit(0 if ok else 1)
PY
