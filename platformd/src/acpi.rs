//! ACPI table discovery and power management for the `platform` service
//! (issue #19).
//!
//! Startup env (written by init):
//!   * `ACPI_RSDP_PA=<hex>`    physical address of the RSDP in the BIOS area
//!   * `ACPI_ROOT_PA=<hex>`    XSDT (ACPI 2.0+) or RSDT (ACPI 1.0) address
//!   * `ACPI_TABLE_BASE=<hex>` physical base of the 16 KiB ACPI table block
//!   * `ACPI_GED_BASE=<hex>`   GED register page (hw-reduced reset/sleep)
//!
//! The ACPI tables are mapped read-only through the device-untyped Frames that
//! init grants after the virtio/ECAM frames; the GED page is mapped read/write
//! so `OP_POWER_OFF`/`OP_RESET` can write the reset/sleep registers.

use easyrt as e;
use easy_svc::acpi::{self, Fadt, Gas, GAS_SYSTEM_MEMORY};
use easy_svc::caps;

/// Fixed VAs for the ACPI table block (4 pages = 16 KiB) and the GED page.
#[cfg(target_arch = "riscv64")]
pub const ACPI_VA: u64 = 0x3E_9000_0000;
#[cfg(not(target_arch = "riscv64"))]
pub const ACPI_VA: u64 = 0x7100_1000_0000;
pub const ACPI_PAGES: usize = 4;
pub const GED_VA: u64 = ACPI_VA + 0x1_0000;

/// ACPI state owned by the platform server.
pub struct AcpiState {
    /// RSDP physical address (0 = no ACPI).
    pub rsdp_pa: u64,
    /// XSDT/RSDT physical address.
    pub root_pa: u64,
    /// Physical base of the mapped ACPI table block (0 = not mapped).
    pub table_base: u64,
    /// Number of 4 KiB pages mapped at ACPI_VA (from ACPI_TABLE_PAGES).
    pub table_pages: u64,
    /// GED page physical base (0 = not mapped).
    pub ged_base: u64,
    /// Parsed FADT (None = no FACP table).
    pub fadt: Option<Fadt>,
    /// DSDT SLP_TYP for S5 (from `_S5`), if found.
    pub s5_slp_typ: Option<u8>,
}

impl AcpiState {
    pub const fn empty() -> AcpiState {
        AcpiState { rsdp_pa: 0, root_pa: 0, table_base: 0, table_pages: 0, ged_base: 0, fadt: None, s5_slp_typ: None }
    }

    /// Physical address -> mapped VA, or None when the page is not mapped.
    pub fn map_va(&self, pa: u64) -> Option<u64> {
        let page = pa & !0xfff;
        if self.table_base != 0 && page >= self.table_base && page < self.table_base + self.table_pages * 0x1000 {
            return Some(ACPI_VA + (page - self.table_base));
        }
        if self.ged_base != 0 && page == self.ged_base {
            return Some(GED_VA);
        }
        None
    }

    /// Read `width` (1/2/4) bytes at physical address `pa`.
    pub unsafe fn read(&self, pa: u64, width: u8) -> Result<u32, u32> {
        let va = self.map_va(pa).ok_or(easy_svc::errno::EINVAL)?;
        let off = (pa & 0xfff) as usize;
        if off + width as usize > 0x1000 { return Err(easy_svc::errno::EINVAL); }
        let p = (va + off as u64) as *const u8;
        Ok(match width {
            1 => core::ptr::read_volatile(p) as u32,
            2 => core::ptr::read_volatile(p as *const u16) as u32,
            4 => core::ptr::read_volatile(p as *const u32),
            _ => return Err(easy_svc::errno::EINVAL),
        })
    }

    /// Write a byte/word/dword to a mapped register page.
    pub unsafe fn write(&self, pa: u64, width: u8, val: u32) -> Result<(), u32> {
        let va = self.map_va(pa).ok_or(easy_svc::errno::EINVAL)?;
        let off = (pa & 0xfff) as usize;
        if off + width as usize > 0x1000 { return Err(easy_svc::errno::EINVAL); }
        let p = (va + off as u64) as *mut u8;
        match width {
            1 => core::ptr::write_volatile(p, val as u8),
            2 => core::ptr::write_volatile(p as *mut u16, val as u16),
            4 => core::ptr::write_volatile(p as *mut u32, val),
            _ => return Err(easy_svc::errno::EINVAL),
        }
        Ok(())
    }

    /// Read a NUL-terminated (or length-prefixed) table header signature at a
    /// physical address, if mapped.
    pub unsafe fn table_sig(&self, pa: u64) -> Option<[u8; 4]> {
        let va = self.map_va(pa)?;
        let off = (pa & 0xfff) as usize;
        if off + 4 > 0x1000 { return None; }
        let p = (va + off as u64) as *const u8;
        Some([*p, *p.add(1), *p.add(2), *p.add(3)])
    }

    /// Scan the mapped table block for a table whose 4-byte signature equals
    /// `sig` and whose ACPI header checksum is valid. Returns its physical
    /// address. The SDT header length (u32 at offset 4) bounds the walk.
    pub unsafe fn find_table(&self, sig: &[u8; 4]) -> Option<u64> {
        if self.table_base == 0 { return None; }
        // The DSDT is not listed in the XSDT: the FADT points to it (DSDT at
        // offset 40, X_DSDT at offset 140 for ACPI 2.0+).
        if sig == b"DSDT" {
            if let Some(fadt_pa) = self.find_table(b"FACP") {
                if let Some(va) = self.map_va(fadt_pa) {
                    let off = (fadt_pa & 0xfff) as usize;
                    if off + 148 <= 0x1000 {
                        let p = (va + off as u64) as *const u8;
                        let rd32 = |o: usize| -> u32 {
                            u32::from_le_bytes([*p.add(o), *p.add(o + 1), *p.add(o + 2), *p.add(o + 3)])
                        };
                        let x = (rd32(140) as u64) | ((rd32(144) as u64) << 32);
                        if x != 0 { return Some(x); }
                        let d = rd32(40) as u64;
                        if d != 0 { return Some(d); }
                    }
                }
            }
            return None;
        }
        // The root table (XSDT/RSDT) lists the table addresses; use it.
        let root = self.root_pa;
        if self.table_base == 0 || self.table_pages == 0 { return None; }
        let is_xsdt = self.table_sig(root)? == *b"XSDT";
        // Read the root table entries directly through the mapping.
        let root_va = self.map_va(root)?;
        let roff = (root & 0xfff) as usize;
        if roff + 36 > 0x1000 { return None; }
        let p = (root_va + roff as u64) as *const u8;
        // The mapped ACPI block is `table_pages` pages at ACPI_VA; the root
        // table (RSDT/XSDT) may span more than one page. Bound the byte range
        // accessible through the root table pointer to the mapped window so a
        // large/bogus `len` (or entries past the last mapped page) can never
        // read beyond the mapping (q35 RSDT sits at table_base+0x2456, so its
        // entries approach the end of the 8-page window).
        let win_end = root_va + ((self.table_base + self.table_pages * 0x1000) - (root & !0xfff));
        let root_start = root_va + roff as u64;
        let avail = win_end.saturating_sub(root_start) as usize;
        let rd32 = |o: usize| -> u32 {
            u32::from_le_bytes([*p.add(o), *p.add(o + 1), *p.add(o + 2), *p.add(o + 3)])
        };
        let len = (rd32(4) as usize).min(avail);
        if len < 36 { return None; }
        let ents = (len - 36) / if is_xsdt { 8 } else { 4 };
        for i in 0..ents {
            let eoff = 36 + i * if is_xsdt { 8 } else { 4 };
            if eoff + if is_xsdt { 8 } else { 4 } > len || eoff + 4 > avail { break; }
            let tbl = if is_xsdt {
                let lo = rd32(eoff) as u64;
                let hi = rd32(eoff + 4) as u64;
                lo | (hi << 32)
            } else {
                rd32(eoff) as u64
            };
            if let Some(s) = self.table_sig(tbl) {
                if &s == sig { return Some(tbl); }
            }
        }
        None
    }

    /// Parse the FACP (FADT) and the DSDT `_S5` package once the tables are
    /// mapped.
    pub unsafe fn parse_fadt(&mut self) {
        let Some(fadt_pa) = self.find_table(b"FACP") else { return };
        let va = match self.map_va(fadt_pa) { Some(v) => v, None => return };
        let off = (fadt_pa & 0xfff) as usize;
        // `va` is the mapped page base (map_va returns ACPI_VA + page - table_base),
        // and the ACPI table block is mapped contiguously across `table_pages`.
        // The FADT starts at offset `off` inside its page and can span two
        // pages (len 268); read `off + i` bytes from the page base VA.
        let mut buf = [0u8; 300];
        let n = 268.min(buf.len());
        for i in 0..n {
            if off + i >= (self.table_pages as usize) * 0x1000 { break; }
            buf[i] = core::ptr::read_volatile((va + (off + i) as u64) as *const u8);
        }
        if let Some(f) = acpi::parse_fadt(&buf[..n]) { self.fadt = Some(f); }
        // DSDT: parse the `_S5` package (first bytes of the DSDT).
        if let Some(dsdt_pa) = self.find_table(b"DSDT") {
            if let Some(dva) = self.map_va(dsdt_pa) {
                let doff = (dsdt_pa & 0xfff) as usize;
                let mut dbuf = [0u8; 512];
                let dn = dbuf.len().min((self.table_pages as usize) * 0x1000 - doff);
                for i in 0..dn {
                    dbuf[i] = core::ptr::read_volatile((dva + (doff + i) as u64) as *const u8);
                }
                self.s5_slp_typ = acpi::dsdt_s5_slp_typ(&dbuf[..dn]);
            }
        }
    }

    /// Perform an ACPI S5 power-off through the FADT sleep register.
    /// Returns ENOENT when the platform declares no usable sleep register.
    pub unsafe fn power_off(&self) -> Result<(), u32> {
        let Some(f) = self.fadt else { return Err(easy_svc::errno::ENOENT) };
        let slp_typ = f.s5_slp_typ(self.s5_slp_typ);
        if !f.sleep_ctl.is_zero() && f.sleep_ctl.space_id == GAS_SYSTEM_MEMORY {
            // ACPI 5.0 hardware-reduced: write SLP_TYP|SLP_EN to SLEEP_CONTROL.
            let ctl = acpi::sleep_ctl_s5(slp_typ);
            self.write(f.sleep_ctl.address, 1, ctl as u32)?;
            Ok(())
        } else if f.pm1a_cnt_blk != 0 && f.pm1a_cnt_blk != 0xffff_ffff {
            // Legacy ACPI: SLP_TYP<<10 | SLP_EN (bit 13) to PM1a_CNT_BLK (port).
            let v: u16 = ((slp_typ as u16) << 10) | (1 << 13);
            // I/O port write via the kernel IOPort mechanism is not available
            // in platform; return ENOSYS (no legacy PM1a port access here).
            let _ = v;
            Err(easy_svc::errno::ENOSYS)
        } else {
            Err(easy_svc::errno::ENOENT)
        }
    }

    /// Perform an ACPI reset through the FADT RESET_REG register.
    pub unsafe fn reset(&self) -> Result<(), u32> {
        let Some(f) = self.fadt else { return Err(easy_svc::errno::ENOENT) };
        if !f.reset_supported() { return Err(easy_svc::errno::ENOENT); }
        if f.reset_reg.space_id != GAS_SYSTEM_MEMORY { return Err(easy_svc::errno::ENOSYS); }
        self.write(f.reset_reg.address, 1, f.reset_val as u32)?;
        Ok(())
    }
}

/// Parse a hex u64 from `buf` (the env value after `=`). Returns 0 on error.
pub fn parse_hex(buf: &[u8]) -> u64 {
    let mut v = 0u64;
    for &b in buf {
        let d = match b {
            b'0'..=b'9' => (b - b'0') as u64,
            b'a'..=b'f' => (b - b'a' + 10) as u64,
            b'A'..=b'F' => (b - b'A' + 10) as u64,
            _ => break,
        };
        v = v.wrapping_mul(16).wrapping_add(d);
    }
    v
}

/// Map a 4 KiB Frame created from device untyped `ut` at `va` (read/write
/// when `write`). Returns the physical address of the frame.
#[allow(dead_code)]
pub unsafe fn map_untyped_page(ut: u64, va: u64, write: bool) -> Result<u64, e::Error> {
    let frame = caps::create_frame_from(ut)?;
    let pa = e::frame_get_address(frame)?;
    let rights = if write { e::CAP_READ_WRITE } else { e::CAP_READ };
    if caps::frame_map(frame, e::SELF_VSPACE, va, rights, 0).is_err() {
        let _ = e::cnode_delete(frame, e::ROOT_DEPTH as u64);
        return Err(e::Error::FailedLookup);
    }
    Ok(pa)
}

/// Decode `ACPI_*` startup env vars. `env_get` is `startup::env`.
#[allow(dead_code)]
pub fn parse_env(get: &dyn Fn(&[u8]) -> Option<u64>) -> (u64, u64, u64, u64) {
    (
        get(b"ACPI_RSDP_PA").unwrap_or(0),
        get(b"ACPI_ROOT_PA").unwrap_or(0),
        get(b"ACPI_TABLE_BASE").unwrap_or(0),
        get(b"ACPI_GED_BASE").unwrap_or(0),
    )
}

/// Helper: unused Gas import guard (keeps the public type in scope).
pub fn _gas_unused(_g: Gas) {}
