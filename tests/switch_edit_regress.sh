#!/usr/bin/env bash
# switch_edit_regress.sh — switchctl config editing (`--set`) + rollback.
#
# Boot layout:
#   /etc/manifest      gen1: echosrv2 (provides echo2) + echocli2 (wants echo2).
#   /etc/target.manifest gen2: same two services + hello_rs ("extra").
#   /etc/switch        opt-in marker so bootinit spawns switchctl.
#   /etc/switch.argv   "switchctl switch /etc/target.manifest --set drop=cli --set add=extra2:/bin/hello_rs"
#
# So the effective target = gen2 minus `cli` plus `extra2`:
#   diff vs live gen1: added = extra, extra2 (2); removed = cli (1); unchanged = srva (1).
# After SWITCH: srva keeps running, cli is gone, hello_rs runs.
# Then the same boot's switchctl could roll back; a second boot runs
# `switchctl rollback` alone to verify ROLLBACK restores gen1 and logs EF06.
#
# Success = SEQ: SWITCH_EDIT_ALL_PASS.
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."; U=${EASY_USERLAND}; K=${EASY_KERNEL}; W=/tmp/switchedit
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

python3 "$K/testprog/mkmanifest.py" "$W/gen1.bin" \
  "name=srva,path=/bin/echosrv2,persist=1,provides=echo2" \
  "name=cli,path=/bin/echocli2,persist=0,wants=echo2"
python3 "$K/testprog/mkmanifest.py" "$W/gen2.bin" \
  "name=srva,path=/bin/echosrv2,persist=1,provides=echo2" \
  "name=cli,path=/bin/echocli2,persist=0,wants=echo2" \
  "name=extra,path=/bin/hello_rs,persist=0"
cp "$W/gen2.bin" "$W/root/etc/target.manifest"
: > "$W/switch"

run_boot() { # $1=argv-file $2=tag
  local ARGV="$1" TAG="$2"
  pkill -9 qemu-system 2>/dev/null || true; sleep 1
  python3 "$U/tools/mkcpio.py" "$W/boot-$TAG.cpio" \
    "$W/bootinit_rs:/init" "$W/virtio_blk_rs:/bin/blk" "$W/sqfs_rs:/bin/sqfs" \
    "$W/init_rs:/bin/init" "$W/switchctl_rs:/bin/switchctl" \
    "$W/gen1.bin:/etc/manifest" "$W/switch:/etc/switch" "$ARGV:/etc/switch.argv" \
    DIR:/bin DIR:/etc >/dev/null 2>&1
  bash "$HERE/_qemu_run.sh" "$W/serial-$TAG.log" 30 "rdi=50640" -- \
   -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host}" -smp 2 -m 1024M \
    -nographic -no-reboot -global virtio-mmio.force-legacy=false \
    -drive id=hd0,file="$W/disk.img",readonly=on,if=none,format=raw -device virtio-blk-device,drive=hd0 \
    -initrd "$W/boot-$TAG.cpio" -kernel "$K/build/kernel.elf"
  echo "SEQ_DONE_$TAG"
}

mksquashfs "$W/root" "$W/disk.img" -noappend -comp gzip -b 131072 >/dev/null 2>&1

# Boot 1: switch with --set drop=cli --set add=extra2:/bin/hello_rs
printf 'switchctl switch /etc/target.manifest --set drop=cli --set add=extra2:/bin/hello_rs\n' > "$W/argv1"
run_boot "$W/argv1" edit >/dev/null

# Boot 2: rollback alone (staged gen2 is irrelevant: rollback restores gen1)
printf 'switchctl rollback\n' > "$W/argv2"
run_boot "$W/argv2" rollback >/dev/null

python3 - "$W" <<'PY'
import re, sys
W = sys.argv[1]
def load(tag):
    d = open("%s/serial-%s.log" % (W, tag), "rb").read().decode("latin1")
    vals = [int(m.group(1)) for m in re.finditer(r"rdi=(\d+)", d)]
    return d, vals
def has(vals, t): return any((v & 0xffff) == t for v in vals)
def diff_of(vals):
    for v in vals:
        if (v & 0xffff) == 0xC5C0:
            return ((v >> 16) & 0xff, (v >> 24) & 0xff, (v >> 32) & 0xff, (v >> 40) & 0xff)
    return None
d1, v1 = load("edit")
added, removed, changed, same = diff_of(v1) or (0, 0, 0, 0)
edit_ok = (added == 2 and removed == 1 and changed == 0 and same == 1
           and has(v1, 0xC5D1) and has(v1, 0xEF05)
           and "rust-server" in d1            # extra runs (hello_rs)
           and not has(v1, 0x7184))           # cli was dropped, never ran
print("edit: diff(+%d -%d ~%d =%d) switch=%s ef05=%s extra=%s cli_gone=%s" %
      (added, removed, changed, same, has(v1, 0xC5D1), has(v1, 0xEF05),
       "rust-server" in d1, not has(v1, 0x7184)))
d2, v2 = load("rollback")
rb_ok = has(v2, 0xC5D2) and has(v2, 0xEF06) and has(v2, 0x7184)
print("rollback: sent=%s ef06=%s gen1_cli_ok=%s" % (has(v2, 0xC5D2), has(v2, 0xEF06), has(v2, 0x7184)))
print("SEQ: SWITCH_EDIT_ALL_PASS" if (edit_ok and rb_ok) else "SEQ: FAIL")
sys.exit(0 if (edit_ok and rb_ok) else 1)
PY
