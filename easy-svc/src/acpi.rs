//! ACPI table discovery helpers (issue #19).
//!
//! Pure, host-testable parsing of the ACPI structures ring-3 needs for
//! platform discovery and power management:
//!
//!   * RSDP (ACPI 1.0 `rsdt_address` / ACPI 2.0+ `xsdt_address`), located in
//!     the legacy BIOS area (seL4 `acpi_get_rsdp` scans 0xe0000..0x100000);
//!   * SDT headers (signature, length, checksum);
//!   * XSDT / RSDT entry lists (64-bit / 32-bit physical table addresses);
//!   * FADT power-management registers: the ACPI 2.0+ `RESET_REG`/
//!     `RESET_VALUE` (offset 116/128), the `SLEEP_CONTROL_REG`/`SLEEP_STATUS_REG`
//!     GAS (offset 244/256, ACPI 5.0 hardware-reduced sleep) and the legacy
//!     PM1a control block (offset 64).
//!
//! No I/O happens here: the caller maps the table pages (device untyped Frames)
//! and passes byte slices in. This keeps the parser testable on the host.

pub const RSDP_SIG: [u8; 8] = *b"RSD PTR ";
pub const SDT_HEADER_LEN: usize = 36;
/// ACPI 1.0 RSDP length.
pub const RSDP_V1_LEN: usize = 20;
/// ACPI 2.0+ RSDP length (includes xsdt_address + extended checksum).
pub const RSDP_V2_LEN: usize = 36;
/// Legacy BIOS area scanned for the RSDP (seL4 BIOS_PADDR_START..BIOS_PADDR_END).
pub const BIOS_AREA_START: u64 = 0xe0000;
pub const BIOS_AREA_END: u64 = 0x100000;

/// GAS address space IDs (ACPI 6.x 20.2.3.1).
pub const GAS_SYSTEM_MEMORY: u8 = 0;
pub const GAS_SYSTEM_IO: u8 = 1;

/// Parsed Root System Description Pointer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rsdp {
    pub revision: u8,
    /// ACPI 1.0 RSDT physical address (0 for ACPI 2.0+ when unused).
    pub rsdt_address: u32,
    /// ACPI 2.0+ XSDT physical address (0 for ACPI 1.0).
    pub xsdt_address: u64,
}

/// Sum of bytes must be 0 for a valid ACPI checksum.
pub fn checksum_ok(buf: &[u8]) -> bool {
    let mut sum: u8 = 0;
    for &b in buf { sum = sum.wrapping_add(b); }
    sum == 0
}

/// Parse an RSDP from `buf` (at least 20 bytes; 36 for ACPI 2.0+). Validates
/// the signature and both checksums exactly like seL4 `acpi_validate_rsdp`.
pub fn parse_rsdp(buf: &[u8]) -> Option<Rsdp> {
    if buf.len() < RSDP_V1_LEN || buf[..8] != RSDP_SIG { return None; }
    if !checksum_ok(&buf[..RSDP_V1_LEN]) { return None; }
    let revision = buf[15];
    let rsdt_address = u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]);
    if revision >= 2 {
        if buf.len() < RSDP_V2_LEN { return None; }
        if !checksum_ok(&buf[..RSDP_V2_LEN]) { return None; }
        let xsdt_address = u64::from_le_bytes([
            buf[24], buf[25], buf[26], buf[27], buf[28], buf[29], buf[30], buf[31],
        ]);
        Some(Rsdp { revision, rsdt_address, xsdt_address })
    } else {
        Some(Rsdp { revision, rsdt_address, xsdt_address: 0 })
    }
}

/// Scan a mapped memory window for the RSDP signature at 16-byte alignment
/// (seL4 `acpi_get_rsdp`). Returns `(offset_in_window, rsdp)`.
pub fn scan_rsdp(window: &[u8]) -> Option<(usize, Rsdp)> {
    let mut off = 0usize;
    while off + RSDP_V1_LEN <= window.len() {
        if window[off..off + 8] == RSDP_SIG {
            if let Some(r) = parse_rsdp(&window[off..]) { return Some((off, r)); }
        }
        off += 16;
    }
    None
}

/// SDT header (common to every ACPI table).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SdtHeader {
    pub signature: [u8; 4],
    pub length: u32,
    pub revision: u8,
}

/// Parse a 36-byte SDT header from `buf`.
pub fn parse_header(buf: &[u8]) -> Option<SdtHeader> {
    if buf.len() < SDT_HEADER_LEN { return None; }
    let signature = [buf[0], buf[1], buf[2], buf[3]];
    let length = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
    if length < SDT_HEADER_LEN as u32 { return None; }
    Some(SdtHeader { signature, length, revision: buf[8] })
}

/// Signature comparison helper: `sig(b"FACP")`.
pub fn sig_is(header: &SdtHeader, sig: &[u8; 4]) -> bool { &header.signature == sig }

/// Iterate the table physical addresses of an XSDT (`is_xsdt`) or RSDT.
/// `buf` is the whole table starting at its header.
pub fn sdt_entries(buf: &[u8], is_xsdt: bool) -> SdtEntries<'_> {
    let len = parse_header(buf).map(|h| h.length as usize).unwrap_or(0).min(buf.len());
    let start = SDT_HEADER_LEN;
    let count = if len > start {
        (len - start) / if is_xsdt { 8 } else { 4 }
    } else { 0 };
    SdtEntries { buf, is_xsdt, pos: 0, count }
}

pub struct SdtEntries<'a> {
    buf: &'a [u8],
    is_xsdt: bool,
    pos: usize,
    count: usize,
}

impl Iterator for SdtEntries<'_> {
    type Item = u64;
    fn next(&mut self) -> Option<u64> {
        if self.pos >= self.count { return None; }
        let off = SDT_HEADER_LEN + self.pos * if self.is_xsdt { 8 } else { 4 };
        self.pos += 1;
        if self.is_xsdt {
            let b = &self.buf[off..off + 8];
            Some(u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
        } else {
            let b = &self.buf[off..off + 4];
            Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as u64)
        }
    }
}

/// One ACPI MCFG allocation entry (PCIe ECAM window): 16 bytes after the
/// 36-byte SDT header + 8 reserved bytes.  Layout: base u64, segment u16,
/// start_bus u8, end_bus u8, reserved u32.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct McfgEntry {
    pub base: u64,
    pub segment: u16,
    pub start_bus: u8,
    pub end_bus: u8,
}

/// Parse an ACPI MCFG table (header + allocation entries) into ECAM windows.
/// `buf` is the raw MCFG table bytes starting at its header.
pub fn parse_mcfg(buf: &[u8]) -> Option<(u16, McfgEntry)> {
    let h = parse_header(buf)?;
    if &h.signature != b"MCFG" { return None; }
    let len = (h.length as usize).min(buf.len());
    if len < 44 + 16 { return None; }
    let off = 44usize;
    let b = &buf[off..off + 16];
    let base = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
    let segment = u16::from_le_bytes([b[8], b[9]]);
    let start_bus = b[10];
    let end_bus = b[11];
    Some((segment, McfgEntry { base, segment, start_bus, end_bus }))
}

/// ACPI Generic Address Structure (12 bytes, ACPI 6.x 20.2.3.1).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Gas {
    pub space_id: u8,
    pub bit_width: u8,
    pub bit_offset: u8,
    pub access_width: u8,
    pub address: u64,
}

impl Gas {
    pub fn parse(b: &[u8]) -> Option<Gas> {
        if b.len() < 12 { return None; }
        let address = u64::from_le_bytes([b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11]]);
        Some(Gas { space_id: b[0], bit_width: b[1], bit_offset: b[2], access_width: b[3], address })
    }
    pub fn is_zero(&self) -> bool { self.space_id == 0 && self.address == 0 }
}

/// FADT fields used by ring-3 power management.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Fadt {
    /// Legacy PM1a control block (port or memory per `pm1a_cnt_blk`); 0 when
    /// hardware-reduced ACPI (QEMU microvm) has no PM1a block.
    pub pm1a_cnt_blk: u32,
    /// ACPI 2.0+ reset register (GAS) and value (offset 116 / 128).
    pub reset_reg: Gas,
    pub reset_val: u8,
    /// ACPI 5.0 hardware-reduced sleep control/status registers (offset
    /// 244 / 256): the `_S5` SLP_TYP write goes to `sleep_ctl.address`.
    pub sleep_ctl: Gas,
    pub sleep_sts: Gas,
    /// FADT flags dword (offset 112): ACPI 6.x Table 5-9: bit 10 =
    /// RESET_REG_SUP, bit 20 = HW_REDUCED_ACPI (QEMU microvm sets both:
    /// flags = 0x100400).
    pub flags: u32,
}

pub const FADT_FLAG_RESET_REG_SUP: u32 = 1 << 10;
pub const FADT_FLAG_HW_REDUCED: u32 = 1 << 20;

impl Fadt {
    pub fn hw_reduced(&self) -> bool { self.flags & FADT_FLAG_HW_REDUCED != 0 }
    pub fn reset_supported(&self) -> bool {
        self.flags & FADT_FLAG_RESET_REG_SUP != 0 && !self.reset_reg.is_zero()
    }
    /// SLP_TYP value for S5: from the DSDT `_S5` package. QEMU microvm
    /// (hw-reduced ACPI) uses 5 (`ACPI_GED_SLP_TYP_S5`).
    pub fn s5_slp_typ(&self, dsdt_s5: Option<u8>) -> u8 {
        dsdt_s5.unwrap_or(if self.hw_reduced() { 5 } else { 0 })
    }
}

/// Parse a FADT (at least 148 bytes for the ACPI 2.0+ reset register; the
/// hardware-reduced sleep registers need 268 bytes).
pub fn parse_fadt(buf: &[u8]) -> Option<Fadt> {
    let h = parse_header(buf)?;
    if !sig_is(&h, b"FACP") || buf.len() < 148 { return None; }
    let pm1a_cnt_blk = u32::from_le_bytes([buf[64], buf[65], buf[66], buf[67]]);
    let flags = u32::from_le_bytes([buf[112], buf[113], buf[114], buf[115]]);
    let reset_reg = Gas::parse(&buf[116..128])?;
    let reset_val = buf[128];
    let (sleep_ctl, sleep_sts) = if buf.len() >= 268 {
        (Gas::parse(&buf[244..256])?, Gas::parse(&buf[256..268])?)
    } else {
        (Gas { space_id: 0, bit_width: 0, bit_offset: 0, access_width: 0, address: 0 },
         Gas { space_id: 0, bit_width: 0, bit_offset: 0, access_width: 0, address: 0 })
    };
    Some(Fadt { pm1a_cnt_blk, reset_reg, reset_val, sleep_ctl, sleep_sts, flags })
}

/// Encode the hardware-reduced `SLEEP_CONTROL` byte for S5: SLP_TYPx in bits
/// 2..4 and SLP_EN (bit 5) set (ACPI 6.x 4.8.3.7; QEMU GED `_S5` = 5).
pub const fn sleep_ctl_s5(slp_typ: u8) -> u8 {
    ((slp_typ & 0x7) << 2) | 0x20
}

/// Find the `_S5` package SLP_TYP in a DSDT AML byte stream (best effort):
/// looks for the `_S5` NameOp (`08 5F 53 35`) followed by a PackageOp
/// (`12 ...`) and returns the first integer element. Handles the QEMU
/// microvm form `_S5 { 5, 0, 0, 0 }` (08 5F 53 35 12 06 04 0A 05 00 00 00).
pub fn dsdt_s5_slp_typ(dsdt: &[u8]) -> Option<u8> {
    let needle = [0x08u8, b'_', b'S', b'5'];
    let mut i = 0usize;
    while i + 4 <= dsdt.len() {
        if dsdt[i..i + 4] == needle {
            // PackageOp 0x12: pkglength(1 or 2+), NumElements, then elements.
            let mut p = i + 4;
            if p < dsdt.len() && dsdt[p] == 0x12 {
                p += 1;
                // PkgLength: top 2 bits = byte count of the length field.
                if p >= dsdt.len() { return None; }
                let lead = dsdt[p];
                let extra = (lead >> 6) as usize;
                p += 1 + extra;
                if p >= dsdt.len() { return None; }
                p += 1; // NumElements
                if p >= dsdt.len() { return None; }
                // Integer element: 0x0A (byte), 0x0B (word), 0x0C (dword), 0x0E (qword).
                match dsdt[p] {
                    0x0A if p + 1 < dsdt.len() => return Some(dsdt[p + 1]),
                    0x0B if p + 2 < dsdt.len() => return Some(dsdt[p + 1]),
                    0x0C if p + 4 < dsdt.len() => return Some(dsdt[p + 1]),
                    _ => {}
                }
            }
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rsdp_v2(xsdt: u64, rsdt: u32) -> [u8; 36] {
        let mut b = [0u8; 36];
        b[..8].copy_from_slice(&RSDP_SIG);
        b[8] = 0; // checksum placeholder
        b[9..15].copy_from_slice(b"BOCHS ");
        b[15] = 2;
        b[16..20].copy_from_slice(&rsdt.to_le_bytes());
        b[20..24].copy_from_slice(&36u32.to_le_bytes());
        b[24..32].copy_from_slice(&xsdt.to_le_bytes());
        b[32] = 0;
        let sum: u8 = b[..20].iter().fold(0u8, |a, &x| a.wrapping_add(x));
        b[8] = b[8].wrapping_sub(sum);
        let sum2: u8 = b.iter().fold(0u8, |a, &x| a.wrapping_add(x));
        b[32] = b[32].wrapping_sub(sum2);
        b
    }

    #[test]
    fn rsdp_parse_and_checksum() {
        let b = rsdp_v2(0x3fffff97, 0x3ffffe31);
        let r = parse_rsdp(&b).unwrap();
        assert_eq!(r.revision, 2);
        assert_eq!(r.xsdt_address, 0x3fffff97);
        assert_eq!(r.rsdt_address, 0x3ffffe31);
        // Corrupt one byte -> checksum fails.
        let mut bad = b;
        bad[20] ^= 0xff;
        assert!(parse_rsdp(&bad).is_none());
        // Wrong signature.
        let mut bad2 = b;
        bad2[0] = b'X';
        assert!(parse_rsdp(&bad2).is_none());
    }

    #[test]
    fn scan_rsdp_16_byte_aligned() {
        let mut page = [0u8; 4096];
        let b = rsdp_v2(0x3fffff97, 0x3ffffe31);
        page[0x560..0x560 + 36].copy_from_slice(&b);
        let (off, r) = scan_rsdp(&page).unwrap();
        assert_eq!(off, 0x560);
        assert_eq!(r.xsdt_address, 0x3fffff97);
        // A misaligned copy is not found (seL4 scans 16-byte steps).
        let mut page2 = [0u8; 4096];
        page2[0x565..0x565 + 36].copy_from_slice(&b);
        assert!(scan_rsdp(&page2).is_none());
    }

    #[test]
    fn sdt_entries_xsdt_and_rsdt() {
        // XSDT with two entries.
        let mut x = [0u8; 36 + 16];
        x[..4].copy_from_slice(b"XSDT");
        x[4..8].copy_from_slice(&(52u32).to_le_bytes());
        x[36..44].copy_from_slice(&0x3ffffe31u64.to_le_bytes());
        x[44..52].copy_from_slice(&0x3fffff3du64.to_le_bytes());
        let mut it = sdt_entries(&x, true);
        assert_eq!(it.next(), Some(0x3ffffe31));
        assert_eq!(it.next(), Some(0x3fffff3d));
        assert_eq!(it.next(), None);
        // RSDT with two entries.
        let mut r = [0u8; 36 + 8];
        r[..4].copy_from_slice(b"RSDT");
        r[4..8].copy_from_slice(&(44u32).to_le_bytes());
        r[36..40].copy_from_slice(&0x3ffffe31u32.to_le_bytes());
        r[40..44].copy_from_slice(&0x3fffff3du32.to_le_bytes());
        let mut it = sdt_entries(&r, false);
        assert_eq!(it.next(), Some(0x3ffffe31));
        assert_eq!(it.next(), Some(0x3fffff3d));
        assert_eq!(it.next(), None);
        // Truncated / garbage header -> no entries.
        assert_eq!(sdt_entries(&[0u8; 8], true).count(), 0);
    }

    #[test]
    fn fadt_hw_reduced_reset_and_sleep() {
        // Layout as emitted by QEMU microvm: hw-reduced, reset GAS at
        // 0xfea00202 / val 0x42, sleep ctl at 0xfea00200, status at 0xfea00201.
        let mut f = [0u8; 268];
        f[..4].copy_from_slice(b"FACP");
        f[4..8].copy_from_slice(&268u32.to_le_bytes());
        f[112..116].copy_from_slice(&((1u32 << 20) | (1u32 << 10)).to_le_bytes());
        // reset_reg GAS: space 0, width 8, addr 0xfea00202.
        f[116] = GAS_SYSTEM_MEMORY; f[117] = 8; f[118] = 0; f[119] = 2;
        f[120..128].copy_from_slice(&0xfea00202u64.to_le_bytes());
        f[128] = 0x42;
        // sleep_ctl GAS at 244: addr 0xfea00200.
        f[244] = GAS_SYSTEM_MEMORY; f[245] = 8;
        f[248..256].copy_from_slice(&0xfea00200u64.to_le_bytes());
        // sleep_sts GAS at 256: addr 0xfea00201.
        f[256] = GAS_SYSTEM_MEMORY; f[257] = 8;
        f[260..268].copy_from_slice(&0xfea00201u64.to_le_bytes());
        let fadt = parse_fadt(&f).unwrap();
        assert!(fadt.hw_reduced());
        assert!(fadt.reset_supported());
        assert_eq!(fadt.reset_reg.address, 0xfea00202);
        assert_eq!(fadt.reset_val, 0x42);
        assert_eq!(fadt.sleep_ctl.address, 0xfea00200);
        assert_eq!(fadt.sleep_sts.address, 0xfea00201);
        assert_eq!(fadt.pm1a_cnt_blk, 0);
        assert_eq!(fadt.s5_slp_typ(None), 5);
        assert_eq!(fadt.s5_slp_typ(Some(7)), 7);
        assert_eq!(sleep_ctl_s5(5), (5 << 2) | 0x20);
        assert_eq!(sleep_ctl_s5(5), 0x34);
        // Legacy FADT (ACPI 1.0, no hw-reduced): PM1a_CNT_BLK at offset 64.
        let mut l = [0u8; 148];
        l[..4].copy_from_slice(b"FACP");
        l[4..8].copy_from_slice(&148u32.to_le_bytes());
        l[64..68].copy_from_slice(&0x604u32.to_le_bytes());
        let lf = parse_fadt(&l).unwrap();
        assert!(!lf.hw_reduced());
        assert_eq!(lf.pm1a_cnt_blk, 0x604);
        assert!(!lf.reset_supported());
        // Wrong signature.
        f[0] = b'X';
        assert!(parse_fadt(&f).is_none());
    }

    #[test]
    fn mcfg_ecam_window() {
        // Header (36) + reserved (8) + one allocation entry.
        let mut t = [0u8; 60];
        t[0..4].copy_from_slice(b"MCFG");
        let len = 60u32;
        t[4..8].copy_from_slice(&len.to_le_bytes());
        let base: u64 = 0xb000_0000;
        t[44..52].copy_from_slice(&base.to_le_bytes());
        t[52..54].copy_from_slice(&0u16.to_le_bytes());
        t[54] = 0; t[55] = 0xff;
        let (seg, e) = parse_mcfg(&t).unwrap();
        assert_eq!(seg, 0);
        assert_eq!(e.base, 0xb000_0000);
        assert_eq!(e.start_bus, 0);
        assert_eq!(e.end_bus, 0xff);
        // Wrong signature is rejected.
        t[0] = b'X';
        assert!(parse_mcfg(&t).is_none());
    }

    #[test]
    fn dsdt_s5_package() {
        // QEMU microvm DSDT tail: `_S5 { 5, 0, 0, 0 }`.
        let aml = [0x08u8, b'_', b'S', b'5', 0x12, 0x06, 0x04, 0x0A, 0x05, 0x00, 0x00, 0x00];
        assert_eq!(dsdt_s5_slp_typ(&aml), Some(5));
        // No _S5 -> None.
        assert_eq!(dsdt_s5_slp_typ(&[0x08, b'_', b'S', b'3', 0x12, 0x06, 0x04, 0x0A, 0x01]), None);
        // Garbage -> None.
        assert_eq!(dsdt_s5_slp_typ(&[]), None);
    }
}
