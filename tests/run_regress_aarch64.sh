#!/usr/bin/env bash
# run_regress_aarch64.sh — boot the aarch64-portable microkernel regress tests under
# qemu-system-aarch64 and assert their success markers. The aarch64 analogue of
# run_regress.sh for the tests that need NO virtio-blk (no fs/net/desktop).
#
# Requires EASY_KERNEL (dir with build/kernel-aarch64.elf) and EASY_USERLAND.
# Each test's root task + children are built for aarch64-unknown-none (rust-lld,
# @0x8000000000), the children are embedded into the root's crate src as .elf, and
# the root is booted as the initrd on qemu-system-aarch64.
set -u
: "${EASY_KERNEL:?set EASY_KERNEL}"
: "${EASY_USERLAND:?set EASY_USERLAND}"
S="$EASY_USERLAND/build/deps/easy-os-servers"
R="$EASY_USERLAND/build/deps/easy-os-easyrt"
KERNEL="$EASY_KERNEL/build/kernel-aarch64.elf"
[ -f "$KERNEL" ] || { echo "missing $KERNEL"; exit 1; }
export PATH="$HOME/.cargo/bin:$PATH"
FF="-C panic=abort -C opt-level=2 -C relocation-model=pic -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie -C link-arg=--image-base=0x8000000000 -C link-arg=--build-id=none"
W=/tmp/reg_a64; rm -rf "$W"; mkdir -p "$W"
cd "$S"
rustc --edition 2021 --target aarch64-unknown-none --crate-type lib --crate-name easyrt "$R/src/lib.rs" -o "$W/libeasyrt.rlib" 2>/dev/null
rustc --edition 2021 --target aarch64-unknown-none --crate-type lib --crate-name manifest "$EASY_USERLAND/manifest/src/lib.rs" -o "$W/libmanifest.rlib" 2>/dev/null
cat > "$W/base.dts" <<DTS
/dts-v1/;

/ {
	interrupt-parent = <0x8002>;
	dma-coherent;
	model = "linux,dummy-virt";
	#size-cells = <0x02>;
	#address-cells = <0x02>;
	compatible = "linux,dummy-virt";

	memory@40000000 {
		reg = <0x00 0x40000000 0x00 0x10000000>;
		device_type = "memory";
	};

	platform-bus@c000000 {
		interrupt-parent = <0x8002>;
		ranges = <0x00 0x00 0xc000000 0x2000000>;
		#address-cells = <0x01>;
		#size-cells = <0x01>;
		compatible = "qemu,platform", "simple-bus";
	};

	fw-cfg@9020000 {
		dma-coherent;
		reg = <0x00 0x9020000 0x00 0x18>;
		compatible = "qemu,fw-cfg-mmio";
	};

	virtio_mmio@a000000 {
		dma-coherent;
		interrupts = <0x00 0x10 0x01>;
		reg = <0x00 0xa000000 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a000200 {
		dma-coherent;
		interrupts = <0x00 0x11 0x01>;
		reg = <0x00 0xa000200 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a000400 {
		dma-coherent;
		interrupts = <0x00 0x12 0x01>;
		reg = <0x00 0xa000400 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a000600 {
		dma-coherent;
		interrupts = <0x00 0x13 0x01>;
		reg = <0x00 0xa000600 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a000800 {
		dma-coherent;
		interrupts = <0x00 0x14 0x01>;
		reg = <0x00 0xa000800 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a000a00 {
		dma-coherent;
		interrupts = <0x00 0x15 0x01>;
		reg = <0x00 0xa000a00 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a000c00 {
		dma-coherent;
		interrupts = <0x00 0x16 0x01>;
		reg = <0x00 0xa000c00 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a000e00 {
		dma-coherent;
		interrupts = <0x00 0x17 0x01>;
		reg = <0x00 0xa000e00 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a001000 {
		dma-coherent;
		interrupts = <0x00 0x18 0x01>;
		reg = <0x00 0xa001000 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a001200 {
		dma-coherent;
		interrupts = <0x00 0x19 0x01>;
		reg = <0x00 0xa001200 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a001400 {
		dma-coherent;
		interrupts = <0x00 0x1a 0x01>;
		reg = <0x00 0xa001400 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a001600 {
		dma-coherent;
		interrupts = <0x00 0x1b 0x01>;
		reg = <0x00 0xa001600 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a001800 {
		dma-coherent;
		interrupts = <0x00 0x1c 0x01>;
		reg = <0x00 0xa001800 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a001a00 {
		dma-coherent;
		interrupts = <0x00 0x1d 0x01>;
		reg = <0x00 0xa001a00 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a001c00 {
		dma-coherent;
		interrupts = <0x00 0x1e 0x01>;
		reg = <0x00 0xa001c00 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a001e00 {
		dma-coherent;
		interrupts = <0x00 0x1f 0x01>;
		reg = <0x00 0xa001e00 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a002000 {
		dma-coherent;
		interrupts = <0x00 0x20 0x01>;
		reg = <0x00 0xa002000 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a002200 {
		dma-coherent;
		interrupts = <0x00 0x21 0x01>;
		reg = <0x00 0xa002200 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a002400 {
		dma-coherent;
		interrupts = <0x00 0x22 0x01>;
		reg = <0x00 0xa002400 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a002600 {
		dma-coherent;
		interrupts = <0x00 0x23 0x01>;
		reg = <0x00 0xa002600 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a002800 {
		dma-coherent;
		interrupts = <0x00 0x24 0x01>;
		reg = <0x00 0xa002800 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a002a00 {
		dma-coherent;
		interrupts = <0x00 0x25 0x01>;
		reg = <0x00 0xa002a00 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a002c00 {
		dma-coherent;
		interrupts = <0x00 0x26 0x01>;
		reg = <0x00 0xa002c00 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a002e00 {
		dma-coherent;
		interrupts = <0x00 0x27 0x01>;
		reg = <0x00 0xa002e00 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a003000 {
		dma-coherent;
		interrupts = <0x00 0x28 0x01>;
		reg = <0x00 0xa003000 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a003200 {
		dma-coherent;
		interrupts = <0x00 0x29 0x01>;
		reg = <0x00 0xa003200 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a003400 {
		dma-coherent;
		interrupts = <0x00 0x2a 0x01>;
		reg = <0x00 0xa003400 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a003600 {
		dma-coherent;
		interrupts = <0x00 0x2b 0x01>;
		reg = <0x00 0xa003600 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a003800 {
		dma-coherent;
		interrupts = <0x00 0x2c 0x01>;
		reg = <0x00 0xa003800 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a003a00 {
		dma-coherent;
		interrupts = <0x00 0x2d 0x01>;
		reg = <0x00 0xa003a00 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a003c00 {
		dma-coherent;
		interrupts = <0x00 0x2e 0x01>;
		reg = <0x00 0xa003c00 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	virtio_mmio@a003e00 {
		dma-coherent;
		interrupts = <0x00 0x2f 0x01>;
		reg = <0x00 0xa003e00 0x00 0x200>;
		compatible = "virtio,mmio";
	};

	gpio-restart {
		secure-status = "okay";
		status = "disabled";
		gpios = <0x8005 0x01 0x00>;
		compatible = "gpio-restart";
	};

	gpio-poweroff {
		secure-status = "okay";
		status = "disabled";
		gpios = <0x8005 0x00 0x00>;
		compatible = "gpio-poweroff";
	};

	pl061@90b0000 {
		secure-status = "okay";
		status = "disabled";
		phandle = <0x8005>;
		clock-names = "apb_pclk";
		clocks = <0x8000>;
		interrupts = <0x00 0x00 0x04>;
		gpio-controller;
		#gpio-cells = <0x02>;
		compatible = "arm,pl061", "arm,primecell";
		reg = <0x00 0x90b0000 0x00 0x1000>;
	};

	gpio-keys {
		compatible = "gpio-keys";

		poweroff {
			gpios = <0x8004 0x03 0x00>;
			linux,code = <0x74>;
			label = "GPIO Key Poweroff";
		};
	};

	pl061@9030000 {
		phandle = <0x8004>;
		clock-names = "apb_pclk";
		clocks = <0x8000>;
		interrupts = <0x00 0x07 0x04>;
		gpio-controller;
		#gpio-cells = <0x02>;
		compatible = "arm,pl061", "arm,primecell";
		reg = <0x00 0x9030000 0x00 0x1000>;
	};

	pcie@10000000 {
		interrupt-map-mask = <0x1800 0x00 0x00 0x07>;
		interrupt-map = <0x00 0x00 0x00 0x01 0x8002 0x00 0x00 0x00 0x03 0x04 0x00 0x00 0x00 0x02 0x8002 0x00 0x00 0x00 0x04 0x04 0x00 0x00 0x00 0x03 0x8002 0x00 0x00 0x00 0x05 0x04 0x00 0x00 0x00 0x04 0x8002 0x00 0x00 0x00 0x06 0x04 0x800 0x00 0x00 0x01 0x8002 0x00 0x00 0x00 0x04 0x04 0x800 0x00 0x00 0x02 0x8002 0x00 0x00 0x00 0x05 0x04 0x800 0x00 0x00 0x03 0x8002 0x00 0x00 0x00 0x06 0x04 0x800 0x00 0x00 0x04 0x8002 0x00 0x00 0x00 0x03 0x04 0x1000 0x00 0x00 0x01 0x8002 0x00 0x00 0x00 0x05 0x04 0x1000 0x00 0x00 0x02 0x8002 0x00 0x00 0x00 0x06 0x04 0x1000 0x00 0x00 0x03 0x8002 0x00 0x00 0x00 0x03 0x04 0x1000 0x00 0x00 0x04 0x8002 0x00 0x00 0x00 0x04 0x04 0x1800 0x00 0x00 0x01 0x8002 0x00 0x00 0x00 0x06 0x04 0x1800 0x00 0x00 0x02 0x8002 0x00 0x00 0x00 0x03 0x04 0x1800 0x00 0x00 0x03 0x8002 0x00 0x00 0x00 0x04 0x04 0x1800 0x00 0x00 0x04 0x8002 0x00 0x00 0x00 0x05 0x04>;
		#interrupt-cells = <0x01>;
		ranges = <0x1000000 0x00 0x00 0x00 0x3eff0000 0x00 0x10000 0x2000000 0x00 0x10000000 0x00 0x10000000 0x00 0x2eff0000 0x3000000 0x80 0x00 0x80 0x00 0x80 0x00>;
		reg = <0x40 0x10000000 0x00 0x10000000>;
		msi-map = <0x00 0x8003 0x00 0x10000>;
		dma-coherent;
		bus-range = <0x00 0xff>;
		linux,pci-domain = <0x00>;
		#size-cells = <0x02>;
		#address-cells = <0x03>;
		device_type = "pci";
		compatible = "pci-host-ecam-generic";
	};

	pl031@9010000 {
		clock-names = "apb_pclk";
		clocks = <0x8000>;
		interrupts = <0x00 0x02 0x04>;
		reg = <0x00 0x9010000 0x00 0x1000>;
		compatible = "arm,pl031", "arm,primecell";
	};

	secram@e000000 {
		secure-status = "okay";
		status = "disabled";
		reg = <0x00 0xe000000 0x00 0x1000000>;
		device_type = "memory";
	};

	pl011@9040000 {
		secure-status = "okay";
		status = "disabled";
		clock-names = "uartclk", "apb_pclk";
		clocks = <0x8000 0x8000>;
		interrupts = <0x00 0x08 0x04>;
		reg = <0x00 0x9040000 0x00 0x1000>;
		compatible = "arm,pl011", "arm,primecell";
	};

	pl011@9000000 {
		clock-names = "uartclk", "apb_pclk";
		clocks = <0x8000 0x8000>;
		interrupts = <0x00 0x01 0x04>;
		reg = <0x00 0x9000000 0x00 0x1000>;
		compatible = "arm,pl011", "arm,primecell";
	};

	pmu {
	};

	intc@8000000 {
		phandle = <0x8002>;
		reg = <0x00 0x8000000 0x00 0x10000 0x00 0x8010000 0x00 0x10000>;
		compatible = "arm,cortex-a15-gic";
		ranges;
		#size-cells = <0x02>;
		#address-cells = <0x02>;
		interrupt-controller;
		#interrupt-cells = <0x03>;

		v2m@8020000 {
			phandle = <0x8003>;
			reg = <0x00 0x8020000 0x00 0x1000>;
			msi-controller;
			compatible = "arm,gic-v2m-frame";
		};
	};

	flash@4000000 {
		bank-width = <0x04>;
		reg = <0x00 0x4000000 0x00 0x4000000>;
		compatible = "cfi-flash";
	};

	secflash@0 {
		secure-status = "okay";
		status = "disabled";
		bank-width = <0x04>;
		reg = <0x00 0x00 0x00 0x4000000>;
		compatible = "cfi-flash";
	};

	cpus {
		#size-cells = <0x00>;
		#address-cells = <0x01>;

		cpu-map {

			socket0 {

				cluster0 {

					core0 {
						cpu = <0x8001>;
					};
				};
			};
		};

		cpu@0 {
			phandle = <0x8001>;
			reg = <0x00>;
			compatible = "arm,cortex-a15";
			device_type = "cpu";
		};
	};

	timer {
		interrupts = <0x01 0x0d 0x104 0x01 0x0e 0x104 0x01 0x0b 0x104 0x01 0x0a 0x104>;
		always-on;
		compatible = "arm,armv7-timer";
	};

	apb-pclk {
		phandle = <0x8000>;
		clock-output-names = "clk24mhz";
		clock-frequency = <0x16e3600>;
		#clock-cells = <0x00>;
		compatible = "fixed-clock";
	};

	aliases {
		serial1 = "/pl011@9040000";
		serial0 = "/pl011@9000000";
	};

	secure-chosen {
		stdout-path = "/pl011@9040000";
		rng-seed = <0x97ac58ab 0x114f37d1 0x45de0944 0xcb4075f9 0x147066ab 0x6e9c9da9 0xb81bc378 0x176f64e>;
		kaslr-seed = <0x7f5dd546 0xd03e4050>;
	};

	chosen {
		stdout-path = "/pl011@9000000";
		rng-seed = <0x91e6785a 0x5b533ee 0x4f94de8 0x2c9d3a97 0xa0ef2667 0xc1ae0bd9 0xd678db49 0x94db3ccd>;
		kaslr-seed = <0x82e3e02a 0x1b1bb166>;
	};
};

DTS

buildp() { # out srcpath
  rustc --edition 2021 --target aarch64-unknown-none $FF -C linker=rust-lld \
    --extern easyrt="$W/libeasyrt.rlib" --extern manifest="$W/libmanifest.rlib" \
    -o "$1" "$2" 2>&1 | grep -E "^error" | head -3 || true
}

fail=0
run_test() { # name crate gitkeep... mainsrc marker [child srcpath:elfname]...
  local name="$1" crate_src="$2" mainrel="$3" marker="$4"; shift 4
  local cd="$W/$name"; mkdir -p "$cd"
  for spec in "$@"; do
    IFS=: read -r srcp elfname <<< "$spec"
    buildp "$cd/${elfname%.elf}" "$S/$srcp"
    cp "$cd/${elfname%.elf}" "$S/$crate_src/$elfname"
  done
  buildp "$cd/root" "$S/$mainrel"
  ( cd "$S" && git checkout -- "*.elf" 2>/dev/null || true )
  local sz end; sz=$(stat -c%s "$cd/root"); end=$((0x44000000+sz))
  sed "s|chosen {|chosen { linux,initrd-start = <0x44000000>; linux,initrd-end = <0x$(printf %x $end)>;|" "$W/base.dts" > "$W/t.dts"
  dtc -I dts -O dtb "$W/t.dts" -o "$W/t.dtb" 2>/dev/null
  local log="$cd/serial.log"; : > "$log"
  timeout 25 qemu-system-aarch64 -machine virt,secure=on -cpu cortex-a57 -m 256M -nographic -no-reboot -nic none \
    -device loader,file="$W/t.dtb",addr=0x48000000,force-raw=on \
    -device loader,file="$cd/root",addr=0x44000000,force-raw=on \
    -kernel "$KERNEL" > "$log" 2>&1 || true
  if grep -qaE "$marker" "$log"; then echo "$name :: PASS"; else echo "$name :: FAIL (want $marker)"; fail=1; fi
}

run_test idl        idlver/src     idlver/src/main.rs   "rdi=25408" \
  "calcserver_rs/src/main.rs:calcserver.elf" "calcclient_rs/src/main.rs:calcclient.elf"
run_test session    sessionver/src sessionver/src/main.rs "rdi=25408" \
  "sessionver/src/srv.rs:srv.elf" "sessionver/src/cli.rs:cli.elf"
run_test name       namever/src    namever/src/main.rs  "rdi=25408" \
  "namever/src/ns.rs:ns.elf" "namever/src/p.rs:prov.elf" "namever/src/r.rs:res.elf"
run_test live       livever/src    livever/src/main.rs  "rdi=25488" \
  "livever/src/srv.rs:srv.elf" "livever/src/clia.rs:clia.elf" "livever/src/clib.rs:clib.elf"
run_test reap       reapver/src    reapver/src/main.rs  "rdi=29097" \
  "reapver/src/srv.rs:srv.elf" "reapver/src/cli.rs:cli.elf"
run_test resilience resolverver/src resolverver/src/main.rs "rdi=29072" \
  "resolverver/src/srv1.rs:srv1.elf" "resolverver/src/srv2.rs:srv2.elf" "resolverver/src/cli.rs:cli.elf"

# Build the aarch64 pieces for a service-boot test (bootinit + /bin services + /bin/init),
# pack a cpio, and boot with a virtio-blk disk image. Asserts the marker.
run_fs_test() {
  local name="$1" marker="$2"
  local cd="$W/$name"; mkdir -p "$cd"
  # Build services for aarch64.
  buildp2() { rustc --edition 2021 --target aarch64-unknown-none $FF -C linker=rust-lld \
      --extern easyrt="$W/libeasyrt.rlib" --extern manifest="$W/libmanifest.rlib" "$@" ; }
  local MZ; MZ=$(find "$S/target/aarch64-unknown-none" -name "libminiz_oxide.rlib" 2>/dev/null | head -1)
  local MZD; MZD=$(dirname "$(find "$S/target/aarch64-unknown-none" -name 'libadler2*.rlib'|head -1)")
  buildp2 -o "$cd/bootinit" "$S/bootinit_rs/src/main.rs" 2>/dev/null
  buildp2 -o "$cd/blk" "$S/virtio_blk_rs/src/main.rs" 2>/dev/null
  buildp2 -o "$cd/sqfs" "$S/sqfs_rs/src/main.rs" --extern miniz_oxide="$MZ" -L "$MZD" 2>/dev/null
  buildp2 -o "$cd/init" "$S/fsver/src/main.rs" 2>/dev/null
  buildp2 -o "$cd/switchctl" "$S/switchctl_rs/src/main.rs" 2>/dev/null
  if ! { [ -s "$cd/blk" ] && [ -s "$cd/sqfs" ] && [ -s "$cd/bootinit" ]; }; then
    echo "$name :: FAIL (build: blk/sqfs/bootinit missing; MZ=$MZ)"; fail=1; return
  fi
  # squashfs disk with the fs_regress files.
  rm -rf "$cd/root"; mkdir -p "$cd/root"
  ( cd "$cd/root" && printf "hello\n" > small.txt && : > empty.txt && python3 - <<'PY'
open("frag.txt","wb").write(bytes((i*5+1)&0xff for i in range(3000)))
open("direct7k.bin","wb").write(bytes((i*7+3)&0xff for i in range(7168)))
open("multi.bin","wb").write(bytes((i*11+7)&0xff for i in range(65536)))
open("big1m.bin","wb").write(bytes((i*3+9)&0xff for i in range(1048576)))
open("huge.bin","wb").write(bytes((i*13+2)&0xff for i in range(4000000)))
sv=bytearray(300000)
for i in range(0,3000): sv[i]=(i*17+9)&0xff
for i in range(100000,103000): sv[i]=(i*17+9)&0xff
for i in range(297000,300000): sv[i]=(i*17+9)&0xff
open("sparse.bin","wb").write(bytes(sv))
PY
  )
  mksquashfs "$cd/root" "$cd/disk.img" -noappend -comp gzip -b 131072 >/dev/null 2>&1
  local MK="$EASY_KERNEL/testprog/mkmanifest.py"
  [ -f "$MK" ] || MK="$EASY_KERNEL/../kernel-src/testprog/mkmanifest.py"
  [ -f "$MK" ] || MK="$(find "$EASY_KERNEL" -name mkmanifest.py 2>/dev/null | head -1)"
  if [ -n "$MK" ] && [ -f "$MK" ]; then python3 "$MK" "$cd/manifest.bin" "name=x,path=/bin/none,need=0,persist=0" >/dev/null 2>&1 || true; fi
  [ -f "$cd/manifest.bin" ] || : > "$cd/manifest.bin"
  python3 "$EASY_USERLAND/tools/mkcpio.py" "$cd/boot.cpio" \
    "$cd/bootinit:/init" "$cd/blk:/bin/blk" "$cd/sqfs:/bin/sqfs" "$cd/init:/bin/init" \
    "$cd/switchctl:/bin/switchctl" "$cd/manifest.bin:/etc/manifest" DIR:/bin DIR:/etc >/dev/null 2>&1
  local sz end; sz=$(stat -c%s "$cd/boot.cpio"); end=$((0x44000000+sz))
  sed "s|chosen {|chosen { linux,initrd-start = <0x44000000>; linux,initrd-end = <0x$(printf %x $end)>;|" "$W/base.dts" > "$W/fs.dts"
  dtc -I dts -O dtb "$W/fs.dts" -o "$W/fs.dtb" 2>/dev/null
  local log="$cd/serial.log"; : > "$log"
  timeout 40 qemu-system-aarch64 -machine virt,secure=on -cpu cortex-a57 -m 512M -nographic -no-reboot -nic none \
    -global virtio-mmio.force-legacy=false \
    -drive id=hd0,file="$cd/disk.img",if=none,format=raw -device virtio-blk-device,drive=hd0 \
    -device loader,file="$W/fs.dtb",addr=0x48000000,force-raw=on \
    -device loader,file="$cd/boot.cpio",addr=0x44000000,force-raw=on \
    -kernel "$KERNEL" > "$log" 2>&1 || true
  if grep -qaE "$marker" "$log"; then echo "$name :: PASS"; else echo "$name :: FAIL (want $marker)"; fail=1; fi
}

run_fs_test fs "rdi=25087"
[ "$fail" -eq 0 ] && echo "AARCH64_REGRESS_PASS" || { echo "AARCH64_REGRESS_FAIL"; exit 1; }
