//! easy-manifests — builds a boot manifest (`EASYSVM1`) by **scanning server
//! ELFs** for their embedded declarative records (`.easy_svc_meta` section).
//!
//! No server list is hard-coded: any ELF found in ELF_DIR (or passed as an
//! argument) that carries an `EASYMET1` section is included automatically.
//!
//! Usage:
//!   easy-manifests OUT.bin ELF [ELF...]
//!   easy-manifests OUT.bin ELF_DIR           (all *.elf / executables inside)
//!
//! Each ELF's declaration is compiled from its `service.rs` (single source of
//! truth) via `easy_svc::embed_service!(SERVICE)`; the manifest entries mirror
//! exactly what the server declares (name, flags, argv, env, provides bitmask,
//! required capabilities).

use easy_svc::meta::META_MAGIC;

fn parse_meta(blob: &[u8]) -> Option<(Vec<u8>, u32, Vec<u8>, Vec<u8>, u32, Vec<u64>)> {
    let g64 = |o: usize| -> Option<u64> {
        if o + 8 > blob.len() { return None; }
        Some(u64::from_le_bytes(blob[o..o + 8].try_into().unwrap()))
    };
    if g64(0)? != META_MAGIC { return None; }
    let flags = g64(8)? as u32;
    let provides = g64(16)? as u32;
    let mut p = 24usize;
    let read_bytes = |p: &mut usize| -> Option<Vec<u8>> {
        let len = g64(*p)? as usize;
        *p += 8;
        if *p + len > blob.len() { return None; }
        let v = blob[*p..*p + len].to_vec();
        *p = (*p + len + 7) & !7;
        Some(v)
    };
    let name = read_bytes(&mut p)?;
    let argv = read_bytes(&mut p)?;
    let env = read_bytes(&mut p)?;
    let n = g64(p)? as usize;
    p += 8;
    let mut reqs = Vec::with_capacity(n);
    for _ in 0..n {
        reqs.push(g64(p)?);
        p += 8;
    }
    Some((name, flags, argv, env, provides, reqs))
}

/// Minimal ELF64 little-endian section locator: returns (file_offset, size)
/// of the named section in the ELF image.
fn find_section(elf: &[u8], name: &str) -> Option<(usize, usize)> {
    if elf.len() < 64 || &elf[0..4] != b"\x7fELF" || elf[4] != 2 || elf[5] != 1 { return None; }
    let g16 = |o: usize| u16::from_le_bytes([elf[o], elf[o + 1]]) as usize;
    let g32 = |o: usize| u32::from_le_bytes([elf[o], elf[o + 1], elf[o + 2], elf[o + 3]]) as usize;
    let g64 = |o: usize| u64::from_le_bytes(elf[o..o + 8].try_into().unwrap()) as usize;
    let shoff = g64(0x28);
    let shentsize = g16(0x3a);
    let shnum = g16(0x3c);
    let shstrndx = g16(0x3e);
    if shoff == 0 || shentsize < 64 || shnum == 0 { return None; }
    let shstr = shoff + shstrndx * shentsize;
    if shstr + 64 > elf.len() { return None; }
    let strtab_off = g64(shstr + 24);
    let strtab_size = g64(shstr + 32);
    if strtab_off + strtab_size > elf.len() { return None; }
    for i in 0..shnum {
        let sh = shoff + i * shentsize;
        if sh + 64 > elf.len() { break; }
        let name_off = g32(sh);
        let off = g64(sh + 24);
        let size = g64(sh + 32);
        if name_off < strtab_size && off + size <= elf.len() {
            let end = (strtab_off + name_off..strtab_off + strtab_size)
                .find(|&k| elf[k] == 0).unwrap_or(strtab_off + strtab_size);
            let nm = &elf[strtab_off + name_off..end];
            if nm == name.as_bytes() { return Some((off, size)); }
        }
    }
    None
}

fn elf_entry(elf: &[u8]) -> u64 {
    if elf.len() >= 32 && &elf[0..4] == b"\x7fELF" && elf[4] == 2 {
        u64::from_le_bytes(elf[24..32].try_into().unwrap())
    } else { 0 }
}

fn collect_inputs(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for a in args {
        let p = std::path::Path::new(a);
        if p.is_dir() {
            if let Ok(rd) = std::fs::read_dir(p) {
                for e in rd.flatten() {
                    let f = e.path();
                    if !f.is_file() { continue; }
                    let nm = f.file_name().and_then(|s| s.to_str()).unwrap_or("");
                    if nm.ends_with(".elf") || nm.ends_with(".bin") { continue; }
                    out.push(f.to_string_lossy().to_string());
                }
            }
        } else { out.push(a.clone()); }
    }
    out.sort();
    out
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("usage: easy-manifests OUT.bin ELF_OR_DIR...");
        std::process::exit(2);
    }
    let out_path = args[0].clone();
    let inputs = collect_inputs(&args[1..]);
    let mut names: Vec<Vec<u8>> = Vec::new();
    let mut images: Vec<Vec<u8>> = Vec::new();
    let mut metas: Vec<(u32, u64, Vec<u8>, Vec<u64>, u32)> = Vec::new();
    for path in &inputs {
        let elf = match std::fs::read(path) { Ok(v) => v, Err(_) => continue };
        let (off, size) = match find_section(&elf, ".easy_svc_meta") { Some(v) => v, None => continue };
        let (name, flags, argv, env, provides, reqs) = match parse_meta(&elf[off..off + size]) {
            Some(v) => v, None => {
                eprintln!("easy-manifests: bad meta in {}", path);
                continue;
            }
        };
        let mut argblob = argv;
        argblob.extend_from_slice(&env);
        names.push(name);
        images.push(elf);
        metas.push((flags, 0, argblob, reqs, provides));
    }
    // Fill entry from each ELF.
    for i in 0..metas.len() { metas[i].1 = elf_entry(&images[i]); }
    let n = metas.len();
    let mut buf = vec![0u8; 64 << 20];
    {
        let mut tmp: Vec<(&[u8], u32, u64, &[u8], &[u64], u32)> = Vec::new();
        for i in 0..n {
            let (flags, entry, argv, reqs, provides) = &metas[i];
            tmp.push((&names[i], *flags, *entry, argv, reqs, *provides));
        }
        easy_svc::manifest::build_full(&mut buf, &tmp).expect("manifest build");
    }
    let mut end = 16 + n * easy_svc::manifest::RECORD_BYTES;
    for i in 0..n {
        let b = 16 + i * easy_svc::manifest::RECORD_BYTES;
        let g = |o: usize| u32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]) as usize;
        end = end.max(g(b) + g(b + 4));
        end = end.max(g(b + 32) + metas[i].2.len());
        end = end.max(g(b + 36) + g(b + 40) * 8);
    }
    end = (end + 7) & !7;
    for i in 0..n {
        end = easy_svc::manifest::place_image(&mut buf, end, i, &images[i]).unwrap();
    }
    std::fs::write(&out_path, &buf[..end]).unwrap();
    eprintln!("easy-manifests: auto-discovered {} services -> {} ({} bytes)", n, out_path, end);
    for i in 0..n {
        eprintln!("  {} ({} bytes, flags={}, provides=0x{:x}, caps={})",
            String::from_utf8_lossy(&names[i]), images[i].len(), metas[i].0, metas[i].4, metas[i].3.len());
    }
}
